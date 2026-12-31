//! Preload downloader: one file at a time, current item first, resume via Range, retries (spec §7.1).

use std::collections::VecDeque;
use std::io::SeekFrom;
use std::path::{Path, PathBuf};
use std::time::Duration;

use futures_util::StreamExt;
use reqwest::StatusCode;
use sppy_proto::FileId;
use tokio::io::{AsyncSeekExt, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::Instant;

pub const DEFAULT_BACKOFF: [Duration; 5] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(10),
    Duration::from_secs(30),
];
/// Spec §5.3: progress is reported at most once per second.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(1000);
/// The longest one step on the cache's disk may take: a network drive whose server is gone
/// never answers, and a sleeping disk has long spun up by then.
const DISK_WAIT: Duration = Duration::from_secs(30);

/// The disk of the cache, and how long it may take for a step.
#[derive(Clone, Copy)]
struct Disk(Duration);

impl Disk {
    async fn done<T>(self, step: impl Future<Output = std::io::Result<T>>) -> Result<T, Failure> {
        match tokio::time::timeout(self.0, step).await {
            Ok(result) => result.map_err(|e| Failure::Retry(e.to_string())),
            Err(_) => Err(Failure::Final("the disk of the cache does not answer".into())),
        }
    }
}

pub use sppy_client_machine::io::{DownloadInput, DownloadJob, Priority};

/// `<dest>.part`
pub fn part_path(dest: &Path) -> PathBuf {
    let mut s = dest.as_os_str().to_owned();
    s.push(".part");
    PathBuf::from(s)
}

enum Cmd {
    Enqueue(DownloadJob, Priority),
    Cancel(FileId),
    Pause(bool),
}

#[derive(Clone)]
pub struct Downloader {
    tx: mpsc::UnboundedSender<Cmd>,
}

impl Downloader {
    pub fn spawn(client: reqwest::Client) -> (Downloader, mpsc::UnboundedReceiver<DownloadInput>) {
        Self::with_backoff(client, DEFAULT_BACKOFF.to_vec())
    }

    /// `backoff[i]` is the pause after failed attempt `i + 1`; its length is the attempt limit.
    /// An attempt that got further than those before it starts the count again.
    pub fn with_backoff(
        client: reqwest::Client,
        backoff: Vec<Duration>,
    ) -> (Downloader, mpsc::UnboundedReceiver<DownloadInput>) {
        Self::with_disk_wait(client, backoff, DISK_WAIT)
    }

    #[doc(hidden)]
    pub fn with_disk_wait(
        client: reqwest::Client,
        backoff: Vec<Duration>,
        wait: Duration,
    ) -> (Downloader, mpsc::UnboundedReceiver<DownloadInput>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let (ev_tx, ev_rx) = mpsc::unbounded_channel();
        tokio::spawn(worker(client, backoff, Disk(wait), rx, ev_tx));
        (Downloader { tx }, ev_rx)
    }

    pub fn enqueue(&self, job: DownloadJob, priority: Priority) {
        let _ = self.tx.send(Cmd::Enqueue(job, priority));
    }

    pub fn cancel(&self, file_id: &FileId) {
        let _ = self.tx.send(Cmd::Cancel(file_id.clone()));
    }

    #[doc(hidden)]
    pub fn pause_for_test(&self, paused: bool) {
        let _ = self.tx.send(Cmd::Pause(paused));
    }
}

struct Active {
    job: DownloadJob,
    priority: Priority,
    handle: JoinHandle<()>,
}

async fn worker(
    client: reqwest::Client,
    backoff: Vec<Duration>,
    disk: Disk,
    mut rx: mpsc::UnboundedReceiver<Cmd>,
    ev_tx: mpsc::UnboundedSender<DownloadInput>,
) {
    let mut queue: VecDeque<(DownloadJob, Priority)> = VecDeque::new();
    let mut active: Option<Active> = None;
    let mut paused = false;
    loop {
        if active.is_none() && !paused {
            let next = queue
                .iter()
                .position(|(_, p)| *p == Priority::Current)
                .or((!queue.is_empty()).then_some(0));
            if let Some(i) = next {
                let (job, priority) = queue.remove(i).expect("index from position");
                let handle = tokio::spawn(run_job(
                    client.clone(),
                    backoff.clone(),
                    disk,
                    job.clone(),
                    ev_tx.clone(),
                ));
                active = Some(Active { job, priority, handle });
            }
        }
        let finished = async {
            match &mut active {
                Some(a) => {
                    let _ = (&mut a.handle).await;
                }
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            _ = finished => active = None,
            cmd = rx.recv() => match cmd {
                None => {
                    if let Some(a) = active.take() {
                        a.handle.abort();
                    }
                    return;
                }
                Some(Cmd::Pause(p)) => paused = p,
                Some(Cmd::Cancel(id)) => {
                    queue.retain(|(j, _)| j.file_id != id);
                    if active.as_ref().is_some_and(|a| a.job.file_id == id) {
                        active.take().expect("checked").handle.abort();
                    }
                }
                Some(Cmd::Enqueue(job, priority)) => {
                    if active.as_ref().is_some_and(|a| a.job.file_id == job.file_id) {
                        if let Some(a) = active.as_mut() && priority == Priority::Current {
                            a.priority = Priority::Current;
                        }
                        continue;
                    }
                    if let Some(entry) = queue.iter_mut().find(|(j, _)| j.file_id == job.file_id) {
                        if priority == Priority::Current {
                            entry.1 = Priority::Current;
                        }
                        continue;
                    }
                    // The current item preempts a running prefetch; the prefetch resumes later.
                    if priority == Priority::Current
                        && active.as_ref().is_some_and(|a| a.priority == Priority::Prefetch)
                    {
                        let a = active.take().expect("checked");
                        a.handle.abort();
                        queue.push_back((a.job, Priority::Prefetch));
                    }
                    queue.push_back((job, priority));
                }
            },
        }
    }
}

async fn run_job(
    client: reqwest::Client,
    backoff: Vec<Duration>,
    disk: Disk,
    job: DownloadJob,
    ev_tx: mpsc::UnboundedSender<DownloadInput>,
) {
    let limit = backoff.len().max(1) as u32;
    let size = async |path: &Path| disk.done(tokio::fs::metadata(path)).await.map(|m| m.len());
    let on_disk = async || size(&part_path(&job.dest)).await;
    let mut furthest = match on_disk().await {
        Err(silent @ Failure::Final(_)) => {
            tracing::warn!("download of {} not started: {silent}", job.url);
            let _ = ev_tx.send(DownloadInput::Failed { file_id: job.file_id, attempts: 1 });
            return;
        }
        part => part.unwrap_or(0),
    };
    // What was there before may be of a file replaced since, and be thrown away. Only once:
    // one that never matches its fingerprint is thrown away each time, and must end.
    let mut old_part = furthest > 0;
    let mut attempts = 0;
    loop {
        match download_once(&client, disk, &job, &ev_tx).await {
            Ok(()) => break,
            Err(e) => {
                // A long file over a poor connection may take many tries: only those in a
                // row that got no further count.
                let last = matches!(e, Failure::Final(_));
                let got_to = if last { 0 } else { on_disk().await.unwrap_or(0) };
                if got_to > furthest {
                    furthest = got_to;
                    attempts = 0;
                } else if got_to < furthest && std::mem::take(&mut old_part) {
                    furthest = got_to;
                }
                attempts += 1;
                let line = format!("download of {} failed (attempt {attempts}): {e}", job.url);
                tracing::warn!("{line}");
                if attempts >= limit || last {
                    let _ = ev_tx.send(DownloadInput::Failed { file_id: job.file_id, attempts });
                    return;
                }
                tokio::time::sleep(backoff[attempts as usize - 1]).await;
            }
        }
    }
    let video = size(&job.dest).await.unwrap_or(job.max_bytes);
    let budget = job.max_bytes.saturating_sub(video);
    fetch_all_subtitles(&client, disk, &job.subs, budget).await;
    let _ = ev_tx.send(DownloadInput::Done { file_id: job.file_id });
}

/// Total size from `Content-Range: bytes a-b/T` (or `bytes */T`).
fn content_range_total(resp: &reqwest::Response) -> Option<u64> {
    resp.headers()
        .get(reqwest::header::CONTENT_RANGE)?
        .to_str()
        .ok()?
        .rsplit('/')
        .next()?
        .parse()
        .ok()
}

fn content_range_start(resp: &reqwest::Response) -> Option<u64> {
    let v = resp.headers().get(reqwest::header::CONTENT_RANGE)?.to_str().ok()?;
    v.strip_prefix("bytes ")?.split('-').next()?.parse().ok()
}

/// Why a download attempt failed.
#[derive(Debug)]
enum Failure {
    /// Another try may work (network, server error).
    Retry(String),
    /// Another try would end the same way: the size is wrong or does not fit.
    Final(String),
}

impl From<String> for Failure {
    fn from(e: String) -> Self {
        Failure::Retry(e)
    }
}

impl From<&str> for Failure {
    fn from(e: &str) -> Self {
        Failure::Retry(e.to_owned())
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Failure::Retry(e) | Failure::Final(e) => f.write_str(e),
        }
    }
}

async fn download_once(
    client: &reqwest::Client,
    disk: Disk,
    job: &DownloadJob,
    ev_tx: &mpsc::UnboundedSender<DownloadInput>,
) -> Result<(), Failure> {
    let part = part_path(&job.dest);
    if let Some(dir) = job.dest.parent() {
        disk.done(tokio::fs::create_dir_all(dir)).await?;
    }
    let have = match disk.done(tokio::fs::metadata(&part)).await {
        Ok(part) => part.len(),
        Err(Failure::Retry(_)) => 0,
        Err(silent) => return Err(silent),
    };
    let mut req = client.get(&job.url);
    if have > 0 {
        req = req.header(reqwest::header::RANGE, format!("bytes={have}-"));
    }
    let resp = req.send().await.map_err(|e| e.to_string())?;
    let (mut bytes, total) = match resp.status() {
        StatusCode::PARTIAL_CONTENT if content_range_start(&resp) == Some(have) => {
            let total = content_range_total(&resp).ok_or("206 without Content-Range")?;
            (have, total)
        }
        StatusCode::OK => {
            let total = resp.content_length().or(job.total_hint).ok_or("unknown size")?;
            (0, total)
        }
        StatusCode::RANGE_NOT_SATISFIABLE if content_range_total(&resp) == Some(have) => {
            // The part file is already complete.
            finish(disk, &part, have, job).await?;
            let _ = ev_tx.send(DownloadInput::Progress {
                file_id: job.file_id.clone(),
                bytes: have,
                total: have,
            });
            return Ok(());
        }
        status => {
            if status == StatusCode::RANGE_NOT_SATISFIABLE || status == StatusCode::PARTIAL_CONTENT
            {
                let _ = disk.done(tokio::fs::remove_file(&part)).await;
            }
            return Err(format!("HTTP {status}").into());
        }
    };
    if job.total_hint.is_some_and(|hint| hint != total) {
        return Err(Failure::Final(format!(
            "the server announces {total} bytes, the fingerprint says otherwise"
        )));
    }
    if total > job.max_bytes {
        return Err(Failure::Final(format!("{total} bytes do not fit into the cache")));
    }
    let mut options = tokio::fs::OpenOptions::new();
    options.create(true).write(true).truncate(bytes == 0);
    let mut file = disk.done(options.open(&part)).await?;
    // Not to its end: a write given up on, or cut short by a cancel, may still come through.
    // It has the same bytes for the same place.
    disk.done(file.seek(SeekFrom::Start(bytes))).await?;
    let mut stream = resp.bytes_stream();
    let mut last = Instant::now();
    while let Some(chunk) = stream.next().await {
        let chunk = match chunk {
            Ok(chunk) => chunk,
            Err(e) => {
                // What came so far is where the next try goes on from.
                disk.done(file.flush()).await?;
                return Err(Failure::Retry(e.to_string()));
            }
        };
        if bytes + chunk.len() as u64 > total {
            return Err(Failure::Final(format!(
                "the server sends more than the {total} bytes it announced"
            )));
        }
        disk.done(file.write_all(&chunk)).await?;
        bytes += chunk.len() as u64;
        if last.elapsed() >= PROGRESS_INTERVAL {
            last = Instant::now();
            let _ =
                ev_tx.send(DownloadInput::Progress { file_id: job.file_id.clone(), bytes, total });
        }
    }
    disk.done(file.flush()).await?;
    drop(file);
    if bytes != total {
        return Err(format!("incomplete download: {bytes} of {total} bytes").into());
    }
    finish(disk, &part, total, job).await?;
    let _ = ev_tx.send(DownloadInput::Progress { file_id: job.file_id.clone(), bytes, total });
    Ok(())
}

/// Moves the finished part into place if it has the size announced and is the file the
/// fingerprint describes. One that is not (a part left from what the file held before the
/// host replaced it, finished with the new content) is removed, and the next try starts
/// afresh.
async fn finish(disk: Disk, part: &Path, total: u64, job: &DownloadJob) -> Result<(), Failure> {
    // The fingerprint is of the ends only.
    let size = disk.done(tokio::fs::metadata(part)).await?.len();
    if size != total {
        disk.done(tokio::fs::remove_file(part)).await?;
        return Err(format!("the file has {size} bytes instead of {total}").into());
    }
    if let Some(hash) = &job.hash {
        let path = part.to_owned();
        let read = tokio::task::spawn_blocking(move || sppy_common::media::fingerprint(&path));
        let got = disk.done(async { read.await.map_err(std::io::Error::other)? }).await?;
        if &got.hash != hash {
            let _ = disk.done(tokio::fs::remove_file(part)).await;
            return Err("the file is not the one the server lists".to_owned().into());
        }
    }
    disk.done(tokio::fs::rename(part, &job.dest)).await
}

/// Fetches subtitles in turn, together into at most `budget` bytes: the server decides how
/// many an item has and how big they are, and they share the cache limit with their video.
/// Best effort: one that fails or does not fit is left out.
pub async fn fetch_subtitles(client: &reqwest::Client, files: &[(String, PathBuf)], budget: u64) {
    fetch_all_subtitles(client, Disk(DISK_WAIT), files, budget).await;
}

async fn fetch_all_subtitles(
    client: &reqwest::Client,
    disk: Disk,
    files: &[(String, PathBuf)],
    budget: u64,
) {
    let mut left = budget;
    for (url, path) in files {
        if left == 0 {
            tracing::warn!("subtitle {url} left out: the item's files fill the cache limit");
            continue;
        }
        match fetch_to_file(client, disk, url, path, left).await {
            Ok(bytes) => left = left.saturating_sub(bytes),
            // Nor would it for the others: the item does not wait for each of them.
            Err(e @ Failure::Final(_)) => {
                tracing::warn!("cannot download the subtitles from {url} on: {e}");
                return;
            }
            Err(e) => tracing::warn!("cannot download subtitle {url}: {e}"),
        }
    }
}

/// Download `url` into `path` piece by piece (never the whole body in memory), through
/// `<path>.part`. More than the announced size or than `max_bytes` is refused and the part
/// removed. Returns the size of the file; the failure is final if the disk does not answer.
async fn fetch_to_file(
    client: &reqwest::Client,
    disk: Disk,
    url: &str,
    path: &Path,
    max_bytes: u64,
) -> Result<u64, Failure> {
    let resp = client.get(url).send().await.map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()).into());
    }
    let limit = resp.content_length().unwrap_or(max_bytes);
    if limit > max_bytes {
        return Err(format!("{limit} bytes do not fit into the cache").into());
    }
    if let Some(dir) = path.parent() {
        disk.done(tokio::fs::create_dir_all(dir)).await?;
    }
    let part = part_path(path);
    let result = async {
        let mut file = disk.done(tokio::fs::File::create(&part)).await?;
        let mut stream = resp.bytes_stream();
        let mut bytes = 0u64;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| e.to_string())?;
            bytes += chunk.len() as u64;
            if bytes > limit {
                return Err(format!("more than {limit} bytes").into());
            }
            disk.done(file.write_all(&chunk)).await?;
        }
        disk.done(file.flush()).await?;
        Ok(bytes)
    }
    .await;
    match result {
        Ok(bytes) => {
            disk.done(tokio::fs::rename(&part, path)).await?;
            Ok(bytes)
        }
        Err(e) => {
            if matches!(e, Failure::Retry(_)) {
                let _ = disk.done(tokio::fs::remove_file(&part)).await;
            }
            Err(e)
        }
    }
}
