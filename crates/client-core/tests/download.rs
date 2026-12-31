use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use sppy_client_core::download::{DownloadInput, DownloadJob, Downloader, Priority};
use sppy_proto::FileId;
use tokio::sync::mpsc;
use tower::ServiceExt;
use tower_http::services::ServeFile;

#[derive(Clone)]
struct Srv {
    file: PathBuf,
    fail_first: Arc<AtomicUsize>,
    ranges: Arc<Mutex<Vec<Option<String>>>>,
}

async fn serve(State(s): State<Srv>, req: Request) -> Response {
    s.ranges
        .lock()
        .unwrap()
        .push(req.headers().get("range").map(|v| v.to_str().unwrap().to_owned()));
    if s.fail_first.load(Ordering::SeqCst) > 0 {
        s.fail_first.fetch_sub(1, Ordering::SeqCst);
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    ServeFile::new(&s.file).oneshot(req).await.unwrap().map(Body::new)
}

async fn serve_full(State(s): State<Srv>) -> Response {
    tokio::fs::read(&s.file).await.unwrap().into_response()
}

/// A hostile server: 64 KiB chunks forever, no Content-Length.
async fn serve_endless() -> Response {
    let chunk = axum::body::Bytes::from(vec![0u8; 64 * 1024]);
    let stream = futures_util::stream::repeat_with(move || Ok::<_, std::io::Error>(chunk.clone()));
    Body::from_stream(stream).into_response()
}

fn content(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i * 7 % 256) as u8).collect()
}

async fn start(dir: &Path, data: &[u8], fail_first: usize) -> (SocketAddr, Srv) {
    let file = dir.join("source.bin");
    std::fs::write(&file, data).unwrap();
    let srv =
        Srv { file, fail_first: Arc::new(AtomicUsize::new(fail_first)), ranges: Arc::default() };
    let app = Router::new()
        .route("/f", get(serve))
        .route("/full", get(serve_full))
        .route("/endless", get(serve_endless))
        .with_state(srv.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (addr, srv)
}

fn job(id: &str, url: String, dest: PathBuf) -> DownloadJob {
    DownloadJob {
        file_id: FileId(id.into()),
        url,
        dest,
        subs: vec![],
        total_hint: None,
        hash: None,
        max_bytes: u64::MAX,
    }
}

fn fast() -> Vec<Duration> {
    vec![Duration::from_millis(10); 5]
}

async fn until_final(
    rx: &mut mpsc::UnboundedReceiver<DownloadInput>,
) -> (DownloadInput, Vec<DownloadInput>) {
    let mut seen = Vec::new();
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(10), rx.recv()).await.unwrap().unwrap();
        if matches!(ev, DownloadInput::Done { .. } | DownloadInput::Failed { .. }) {
            return (ev, seen);
        }
        seen.push(ev);
    }
}

#[tokio::test]
async fn a_file_arrives_whole_with_progress_and_subtitles() {
    let dir = tempfile::tempdir().unwrap();
    let data = content(300_000);
    let (addr, _) = start(dir.path(), &data, 0).await;
    let (dl, mut rx) = Downloader::with_backoff(reqwest::Client::new(), fast());
    let dest = dir.path().join("out/a");
    let subtitle = dir.path().join("a.sub0.srt");
    let mut j = job("a", format!("http://{addr}/f"), dest.clone());
    j.subs = vec![(format!("http://{addr}/full"), subtitle.clone())];
    dl.enqueue(j, Priority::Current);
    let (ev, seen) = until_final(&mut rx).await;
    assert_eq!(ev, DownloadInput::Done { file_id: FileId("a".into()) });
    assert_eq!(std::fs::read(&dest).unwrap(), data);
    assert!(!dest.with_extension("part").exists());
    assert_eq!(std::fs::read(&subtitle).unwrap(), data);
    let last = seen.iter().rev().find_map(|e| match e {
        DownloadInput::Progress { bytes, total, .. } => Some((*bytes, *total)),
        _ => None,
    });
    assert_eq!(last, Some((300_000, 300_000)), "final progress is always reported: {seen:?}");
}

#[tokio::test]
async fn resumes_partial_with_range() {
    let dir = tempfile::tempdir().unwrap();
    let data = content(200_000);
    let (addr, srv) = start(dir.path(), &data, 0).await;
    let dest = dir.path().join("a");
    std::fs::write(sppy_client_core::download::part_path(&dest), &data[..80_000]).unwrap();
    let (dl, mut rx) = Downloader::with_backoff(reqwest::Client::new(), fast());
    dl.enqueue(job("a", format!("http://{addr}/f"), dest.clone()), Priority::Current);
    let (ev, _) = until_final(&mut rx).await;
    assert!(matches!(ev, DownloadInput::Done { .. }));
    assert_eq!(srv.ranges.lock().unwrap()[0].as_deref(), Some("bytes=80000-"));
    assert_eq!(std::fs::read(&dest).unwrap(), data);
}

#[tokio::test]
async fn restarts_when_server_ignores_range() {
    let dir = tempfile::tempdir().unwrap();
    let data = content(50_000);
    let (addr, _) = start(dir.path(), &data, 0).await;
    let dest = dir.path().join("a");
    std::fs::write(sppy_client_core::download::part_path(&dest), b"garbage!").unwrap();
    let (dl, mut rx) = Downloader::with_backoff(reqwest::Client::new(), fast());
    dl.enqueue(job("a", format!("http://{addr}/full"), dest.clone()), Priority::Current);
    let (ev, _) = until_final(&mut rx).await;
    assert!(matches!(ev, DownloadInput::Done { .. }));
    assert_eq!(std::fs::read(&dest).unwrap(), data);
}

#[tokio::test]
async fn retries_then_succeeds() {
    let dir = tempfile::tempdir().unwrap();
    let data = content(10_000);
    let (addr, _) = start(dir.path(), &data, 3).await;
    let (dl, mut rx) = Downloader::with_backoff(reqwest::Client::new(), fast());
    dl.enqueue(job("a", format!("http://{addr}/f"), dir.path().join("a")), Priority::Current);
    let (ev, _) = until_final(&mut rx).await;
    assert!(matches!(ev, DownloadInput::Done { .. }));
}

#[tokio::test]
async fn fails_after_5_attempts() {
    let dir = tempfile::tempdir().unwrap();
    let (addr, srv) = start(dir.path(), &content(10), 100).await;
    let (dl, mut rx) = Downloader::with_backoff(reqwest::Client::new(), fast());
    dl.enqueue(job("a", format!("http://{addr}/f"), dir.path().join("a")), Priority::Current);
    let (ev, _) = until_final(&mut rx).await;
    assert_eq!(ev, DownloadInput::Failed { file_id: FileId("a".into()), attempts: 5 });
    assert_eq!(srv.ranges.lock().unwrap().len(), 5);
}

#[tokio::test]
async fn current_priority_before_prefetch() {
    let dir = tempfile::tempdir().unwrap();
    let data = content(1_000);
    let (addr, _) = start(dir.path(), &data, 0).await;
    let (dl, mut rx) = Downloader::with_backoff(reqwest::Client::new(), fast());
    dl.pause_for_test(true);
    dl.enqueue(job("p", format!("http://{addr}/f"), dir.path().join("p")), Priority::Prefetch);
    dl.enqueue(job("c", format!("http://{addr}/f"), dir.path().join("c")), Priority::Current);
    dl.pause_for_test(false);
    let (first, _) = until_final(&mut rx).await;
    let (second, _) = until_final(&mut rx).await;
    assert_eq!(first, DownloadInput::Done { file_id: FileId("c".into()) });
    assert_eq!(second, DownloadInput::Done { file_id: FileId("p".into()) });
}

fn files(dir: &Path) -> Vec<(String, u64)> {
    let mut v: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| (e.file_name().into_string().unwrap(), e.metadata().unwrap().len()))
        .collect();
    v.sort();
    v
}

#[tokio::test]
async fn stops_when_the_server_sends_more_than_announced() {
    let dir = tempfile::tempdir().unwrap();
    let (addr, _) = start(dir.path(), &content(10), 0).await;
    let (dl, mut rx) = Downloader::with_backoff(reqwest::Client::new(), fast());
    let mut j = job("a", format!("http://{addr}/endless"), dir.path().join("a"));
    j.total_hint = Some(100_000);
    dl.enqueue(j, Priority::Current);
    let (last, _) = until_final(&mut rx).await;
    assert!(matches!(last, DownloadInput::Failed { .. }), "{last:?}");
    assert!(!dir.path().join("a").exists());
    assert!(files(dir.path()).iter().all(|(_, size)| *size <= 100_000), "{:?}", files(dir.path()));
}

#[tokio::test]
async fn a_file_of_a_wrong_size_is_refused_at_once() {
    // Bigger than the cache, or not what the fingerprint says.
    for (max_bytes, total_hint) in [(50_000, None), (u64::MAX, Some(99_999))] {
        let dir = tempfile::tempdir().unwrap();
        let (addr, srv) = start(dir.path(), &content(100_000), 0).await;
        let (dl, mut rx) = Downloader::with_backoff(reqwest::Client::new(), fast());
        let mut j = job("a", format!("http://{addr}/f"), dir.path().join("a"));
        (j.max_bytes, j.total_hint) = (max_bytes, total_hint);
        dl.enqueue(j, Priority::Current);
        let (last, _) = until_final(&mut rx).await;
        assert_eq!(last, DownloadInput::Failed { file_id: FileId("a".into()), attempts: 1 });
        assert!(!dir.path().join("a").exists() && !dir.path().join("a.part").exists());
        assert_eq!(srv.ranges.lock().unwrap().len(), 1, "a size refusal is not retried");
    }
}

/// A part left from what the file held before (the host replaced it) is not finished with
/// the new content into a mix of both: the fingerprint tells, and the file is fetched
/// afresh.
#[tokio::test]
async fn a_part_of_what_the_file_held_before_is_not_finished_into_a_mix() {
    let dir = tempfile::tempdir().unwrap();
    let data = content(200_000);
    let (addr, srv) = start(dir.path(), &data, 0).await;
    let fingerprint = sppy_common::media::fingerprint(&srv.file).unwrap();
    let dest = dir.path().join("a");
    std::fs::write(sppy_client_core::download::part_path(&dest), vec![9u8; 80_000]).unwrap();
    let (dl, mut rx) = Downloader::with_backoff(reqwest::Client::new(), fast());
    let mut j = job("a", format!("http://{addr}/f"), dest.clone());
    j.total_hint = Some(fingerprint.size);
    j.hash = Some(fingerprint.hash);
    dl.enqueue(j, Priority::Current);
    let (last, _) = until_final(&mut rx).await;
    assert!(matches!(last, DownloadInput::Done { .. }), "{last:?}");
    assert_eq!(std::fs::read(&dest).unwrap(), data, "fetched afresh, not a mix");
}

#[tokio::test]
async fn an_endless_subtitle_is_cut_off_and_removed() {
    let dir = tempfile::tempdir().unwrap();
    let (addr, _) = start(dir.path(), &content(1_000), 0).await;
    let (dl, mut rx) = Downloader::with_backoff(reqwest::Client::new(), fast());
    let mut j = job("a", format!("http://{addr}/f"), dir.path().join("a"));
    j.max_bytes = 1 << 20;
    j.subs = vec![(format!("http://{addr}/endless"), dir.path().join("a.sub0.srt"))];
    dl.enqueue(j, Priority::Current);
    let (last, _) = until_final(&mut rx).await;
    assert_eq!(last, DownloadInput::Done { file_id: FileId("a".into()) });
    assert!(dir.path().join("a").exists(), "the video itself is fine");
    let left: Vec<_> = files(dir.path()).into_iter().filter(|(n, _)| n.contains(".sub0")).collect();
    assert!(left.is_empty(), "nothing of the subtitle is left: {left:?}");
}

/// Subtitles share the cache limit with their video: however many the server lists, and
/// however big, an item's files together never take more than the limit.
#[tokio::test]
async fn an_items_subtitles_together_stay_within_the_cache_limit() {
    let dir = tempfile::tempdir().unwrap();
    let (addr, _) = start(dir.path(), &content(600), 0).await;
    let (dl, mut rx) = Downloader::with_backoff(reqwest::Client::new(), fast());
    let out = dir.path().join("cache");
    let mut j = job("a", format!("http://{addr}/f"), out.join("a"));
    j.max_bytes = 1_000;
    j.subs = (0..5)
        .map(|i| (format!("http://{addr}/full"), out.join(format!("a.sub{i}.srt"))))
        .collect();
    dl.enqueue(j, Priority::Current);
    let (last, _) = until_final(&mut rx).await;
    assert_eq!(last, DownloadInput::Done { file_id: FileId("a".into()) });
    let on_disk = files(&out);
    assert!(on_disk.iter().map(|(_, size)| size).sum::<u64>() <= 1_000, "{on_disk:?}");
    assert!(on_disk.iter().all(|(name, _)| !name.ends_with(".part")), "{on_disk:?}");
}

/// Sends the next tenth of a file of `total` bytes on each connection, then drops it.
async fn serve_in_tenths(listener: tokio::net::TcpListener, total: usize) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    while let Ok((mut connection, _)) = listener.accept().await {
        let mut request = vec![0u8; 8192];
        let n = connection.read(&mut request).await.unwrap();
        let request = String::from_utf8_lossy(&request[..n]).to_lowercase();
        let from = request
            .split_once("bytes=")
            .map_or(0, |(_, range)| range.split('-').next().unwrap().parse().unwrap());
        let status = match from {
            _ if from >= total => {
                let head = format!(
                    "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{total}\r\n\
                     Content-Length: 0\r\nConnection: close\r\n\r\n"
                );
                connection.write_all(head.as_bytes()).await.unwrap();
                continue;
            }
            0 => "200 OK".to_owned(),
            _ => {
                format!("206 Partial Content\r\nContent-Range: bytes {from}-{}/{total}", total - 1)
            }
        };
        let head = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\n\r\n", total - from);
        connection.write_all(head.as_bytes()).await.unwrap();
        connection.write_all(&vec![1; (total / 10).min(total - from)]).await.unwrap();
    }
}

/// A long film over a poor connection: only tries that bring nothing count as failed.
#[tokio::test]
async fn a_download_that_gets_on_is_not_given_up() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/f", listener.local_addr().unwrap());
    tokio::spawn(serve_in_tenths(listener, 100_000));
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("a");
    let (dl, mut rx) = Downloader::with_backoff(reqwest::Client::new(), fast());
    dl.enqueue(job("a", url, dest.clone()), Priority::Current);
    let (ev, _) = until_final(&mut rx).await;
    assert_eq!(ev, DownloadInput::Done { file_id: FileId("a".into()) });
    assert_eq!(std::fs::metadata(&dest).unwrap().len(), 100_000);
}

/// The part on disk is of a longer file that the host has replaced: how far that one had got
/// says nothing about this one.
#[tokio::test]
async fn a_part_of_a_replaced_file_does_not_hide_that_it_gets_on() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/f", listener.local_addr().unwrap());
    tokio::spawn(serve_in_tenths(listener, 100_000));
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("a");
    std::fs::write(dir.path().join("a.part"), vec![2; 150_000]).unwrap();
    let (dl, mut rx) = Downloader::with_backoff(reqwest::Client::new(), fast());
    dl.enqueue(job("a", url, dest.clone()), Priority::Current);
    let (ev, _) = until_final(&mut rx).await;
    assert_eq!(ev, DownloadInput::Done { file_id: FileId("a".into()) });
    assert_eq!(std::fs::read(&dest).unwrap(), vec![1; 100_000]);
}

/// Opens the pipe for whoever waits to write to it. Never waits itself: it is both ends.
#[cfg(unix)]
fn let_go(pipe: &Path) {
    std::fs::OpenOptions::new().read(true).write(true).open(pipe).unwrap();
}

/// A server that, asked for the rest of a file, first adds `late` to the part of it here:
/// the write of a try given up on because the disk did not answer comes through at last.
async fn start_with_a_late_write(data: Vec<u8>, part: PathBuf, late: Vec<u8>) -> String {
    let answer = async move |headers: axum::http::HeaderMap| {
        let Some(range) = headers.get("range") else { return data.into_response() };
        let from = range.to_str().unwrap()["bytes=".len()..].trim_end_matches('-');
        let from: usize = from.parse().unwrap();
        use std::io::Write;
        let mut part = std::fs::OpenOptions::new().append(true).open(&part).unwrap();
        part.write_all(&late).unwrap();
        let range = format!("bytes {from}-{}/{}", data.len() - 1, data.len());
        let range = [("content-range", range)];
        (StatusCode::PARTIAL_CONTENT, range, data[from..].to_vec()).into_response()
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/f", listener.local_addr().unwrap());
    let app = Router::new().route("/f", get(answer));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

/// The fingerprint is of both ends of a file: a piece twice in the middle has the same.
#[tokio::test]
async fn a_write_that_comes_through_late_does_no_harm() {
    let data = content(100_000);
    // What it was to write, and more than the file has room for.
    for late in [data[40_000..50_000].to_vec(), vec![9; 70_000]] {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("a");
        let part = sppy_client_core::download::part_path(&dest);
        std::fs::write(&part, &data[..40_000]).unwrap();
        let url = start_with_a_late_write(data.clone(), part, late).await;
        let (dl, mut rx) = Downloader::with_backoff(reqwest::Client::new(), fast());
        dl.enqueue(job("a", url, dest.clone()), Priority::Current);
        let (ev, _) = until_final(&mut rx).await;
        assert!(matches!(ev, DownloadInput::Done { .. }), "{ev:?}");
        assert!(std::fs::read(&dest).unwrap() == data, "the file is damaged");
    }
}

/// Each would be waited for by itself, and the item with them.
#[cfg(unix)]
#[tokio::test]
async fn a_disk_that_does_not_answer_is_not_tried_for_every_subtitle() {
    let dir = tempfile::tempdir().unwrap();
    let (addr, srv) = start(dir.path(), &content(1_000), 0).await;
    let subs: Vec<_> = (0..3).map(|i| dir.path().join(format!("a.sub{i}.srt"))).collect();
    let pipes: Vec<_> = subs.iter().map(|sub| sppy_client_core::download::part_path(sub)).collect();
    for pipe in &pipes {
        assert!(std::process::Command::new("mkfifo").arg(pipe).status().unwrap().success());
    }
    let (dl, mut rx) =
        Downloader::with_disk_wait(reqwest::Client::new(), fast(), Duration::from_millis(200));
    let mut j = job("a", format!("http://{addr}/full"), dir.path().join("a"));
    j.subs = subs.into_iter().map(|sub| (format!("http://{addr}/f"), sub)).collect();
    dl.enqueue(j, Priority::Current);
    let end = tokio::spawn(async move { until_final(&mut rx).await.0 }).await;
    for pipe in pipes.iter().filter(|pipe| pipe.exists()) {
        let_go(pipe);
    }
    assert_eq!(end.unwrap(), DownloadInput::Done { file_id: FileId("a".into()) });
    assert_eq!(srv.ranges.lock().unwrap().len(), 1, "subtitles asked for");
}

/// A network drive whose server is gone never answers: the item would stay at downloading.
/// Once the download has failed, it is streamed.
#[cfg(unix)]
#[tokio::test]
async fn a_disk_that_does_not_answer_fails_the_download() {
    let dir = tempfile::tempdir().unwrap();
    let data = content(50_000);
    let (addr, _) = start(dir.path(), &data, 0).await;
    let dest = dir.path().join("a");
    // Whoever opens a named pipe to write waits for a reader.
    let pipe = sppy_client_core::download::part_path(&dest);
    assert!(std::process::Command::new("mkfifo").arg(&pipe).status().unwrap().success());
    let (dl, mut rx) =
        Downloader::with_disk_wait(reqwest::Client::new(), fast(), Duration::from_millis(200));
    dl.enqueue(job("a", format!("http://{addr}/full"), dest), Priority::Current);
    let end = tokio::spawn(async move { until_final(&mut rx).await.0 }).await;
    // Lets go of the thread that waits, whatever came of it: the runtime would wait for it.
    let_go(&pipe);
    let ev = end.unwrap();
    assert!(matches!(ev, DownloadInput::Failed { .. }), "{ev:?}");
}
