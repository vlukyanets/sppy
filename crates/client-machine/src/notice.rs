//! Human-readable text for server notices (also shown as OSD).

use sppy_proto::{
    ControlMode, Item, ItemId, LagPolicy, NoticeAction, ParticipantId, Repeat, RoomState,
    SkipReason,
};

pub const NO_PERMISSION: &str = "Only those who control the room can do that";

/// `h:mm:ss` or `m:ss`.
pub fn fmt_time(ms: u64) -> String {
    let s = ms / 1000;
    let (h, m, s) = (s / 3600, (s / 60) % 60, s % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

pub fn nickname(room: &RoomState, pid: ParticipantId) -> String {
    room.participants
        .iter()
        .find(|p| p.id == pid)
        .map(|p| p.nickname.clone())
        .unwrap_or_else(|| "someone".into())
}

fn title(playlist: &[Item], id: ItemId) -> String {
    playlist
        .iter()
        .find(|i| i.item_id == id)
        .map(|i| i.title.clone())
        .unwrap_or_else(|| "item".into())
}

/// Whether a notice deserves the player's OSD: what others did to playback, item changes and
/// waits. Joins, playlist edits and settings only go to the app's event log.
pub fn osd_worthy(action: &NoticeAction, actor_is_me: bool) -> bool {
    match action {
        NoticeAction::Paused
        | NoticeAction::Resumed
        | NoticeAction::Seeked { .. }
        | NoticeAction::SpeedChanged { .. }
        | NoticeAction::ReadyChanged { .. } => !actor_is_me,
        NoticeAction::ItemChanged { .. }
        | NoticeAction::WaitStarted { .. }
        | NoticeAction::WaitEnded
        | NoticeAction::ItemSkipped { .. }
        | NoticeAction::WentBackFor { .. }
        | NoticeAction::KeepsDelaying { .. }
        | NoticeAction::Kicked { .. } => true,
        NoticeAction::PlaylistAdded { .. }
        | NoticeAction::PlaylistRemoved { .. }
        | NoticeAction::PlaylistMoved { .. }
        | NoticeAction::PlaylistShuffled
        | NoticeAction::RepeatChanged { .. }
        | NoticeAction::Joined
        | NoticeAction::Left
        | NoticeAction::ControlModeChanged { .. }
        | NoticeAction::LagPolicyChanged { .. }
        | NoticeAction::ReadyCheckChanged { .. }
        | NoticeAction::CanControlChanged { .. }
        | NoticeAction::WaitChanged { .. }
        | NoticeAction::DeliveryFellBack { .. } => false,
    }
}

/// "Waiting for: you (downloading 45%), yaroslav (buffering), ann (loading)".
pub fn waiting_line(
    wait: &sppy_proto::Wait,
    room: &RoomState,
    progress: &std::collections::HashMap<ParticipantId, sppy_proto::ProgressEntry>,
    me: Option<ParticipantId>,
) -> String {
    use sppy_proto::PlayerReport;
    let wants_ready = room.ready_needed() && wait.reason.wants_ready();
    let percent = |e: &sppy_proto::ProgressEntry| e.delivery.download_percent();
    let line = |pid: &ParticipantId| {
        let name = if Some(*pid) == me { "you".to_owned() } else { nickname(room, *pid) };
        let p = room.participants.iter().find(|p| p.id == *pid);
        let detail = match (p.map(|p| &p.status), progress.get(pid).and_then(percent)) {
            (_, Some(percent)) => format!("downloading {percent}%"),
            (Some(PlayerReport::Stalled), _) => "buffering".into(),
            (Some(PlayerReport::Loading), _) => "loading".into(),
            _ if wants_ready && p.is_some_and(|p| !p.ready) => "not ready".into(),
            _ => String::new(),
        };
        (detail.is_empty(), if detail.is_empty() { name } else { format!("{name} ({detail})") })
    };
    // The server no longer waits for those who dropped out (see `takes_part`).
    let all: Vec<(bool, String)> = wait
        .waiting_for
        .iter()
        .filter(|pid| room.participants.iter().any(|p| p.id == **pid && p.takes_part()))
        .map(line)
        .collect();
    if all.is_empty() {
        return "Waiting for a player to open the item".into();
    }
    // Only those the room still waits for; everyone if that leaves nobody.
    let blocking: Vec<&str> =
        all.iter().filter(|(done, _)| !done).map(|(_, text)| text.as_str()).collect();
    let parts: Vec<&str> = if blocking.is_empty() {
        all.iter().map(|(_, text)| text.as_str()).collect()
    } else {
        blocking
    };
    format!("Waiting for: {}", parts.join(", "))
}

pub fn render_notice(
    actor: Option<&str>,
    action: &NoticeAction,
    room: &RoomState,
    playlist: &[Item],
) -> String {
    let who = actor.unwrap_or("Someone");
    match action {
        NoticeAction::Paused => format!("{who} paused"),
        NoticeAction::Resumed => format!("{who} resumed"),
        NoticeAction::Seeked { to_ms, .. } => format!("{who} jumped to {}", fmt_time(*to_ms)),
        NoticeAction::SpeedChanged { speed } => format!("{who} set speed to {speed}×"),
        NoticeAction::ItemChanged { item_id } if room.ready_needed() => {
            format!("Now playing: {}. Press Ready in sppy", title(playlist, *item_id))
        }
        NoticeAction::ItemChanged { item_id } => {
            format!("Now playing: {}", title(playlist, *item_id))
        }
        NoticeAction::PlaylistAdded { item_ids } => match item_ids.len() {
            1 => format!("{who} added {}", title(playlist, item_ids[0])),
            n => format!("{who} added {n} items"),
        },
        NoticeAction::PlaylistRemoved { .. } => format!("{who} removed an item"),
        NoticeAction::PlaylistMoved { .. } => format!("{who} reordered the playlist"),
        NoticeAction::PlaylistShuffled => format!("{who} shuffled the playlist"),
        NoticeAction::RepeatChanged { repeat } => match repeat {
            Repeat::Off => format!("{who} turned repeat off"),
            Repeat::All => format!("{who} set the playlist to repeat"),
            Repeat::One => format!("{who} set the current item to repeat"),
        },
        NoticeAction::Joined => format!("{who} joined"),
        NoticeAction::Left => format!("{who} left"),
        NoticeAction::Kicked { participant_id } => {
            format!("{} was removed by {who}", nickname(room, *participant_id))
        }
        NoticeAction::ControlModeChanged { mode } => match mode {
            ControlMode::Everyone => "Everyone can control playback".into(),
            ControlMode::HostOnly => "Only the host can control playback".into(),
            ControlMode::Selected => "Only selected participants can control playback".into(),
        },
        NoticeAction::LagPolicyChanged { policy } => match policy {
            LagPolicy::CatchUpAlone => "Whoever falls behind now catches up alone".into(),
            LagPolicy::FollowSlowest => "The room now waits for whoever falls behind".into(),
        },
        NoticeAction::WentBackFor { participant_id, back_ms } => format!(
            "Went back {:.1} s for {}",
            *back_ms as f64 / 1000.0,
            nickname(room, *participant_id)
        ),
        NoticeAction::ReadyChanged { ready: true } => format!("{who} is ready"),
        NoticeAction::ReadyChanged { ready: false } => format!("{who} is not ready"),
        NoticeAction::ReadyCheckChanged { on: true } => {
            "New items now start once everyone has pressed Ready".into()
        }
        NoticeAction::ReadyCheckChanged { on: false } => {
            "New items now start once everyone has loaded them".into()
        }
        NoticeAction::CanControlChanged { participant_id, allowed } => {
            let n = nickname(room, *participant_id);
            if *allowed {
                format!("{n} can now control playback")
            } else {
                format!("{n} can no longer control playback")
            }
        }
        NoticeAction::WaitChanged { participant_id, wait } => {
            let n = nickname(room, *participant_id);
            if *wait {
                format!("The room waits for {n} again")
            } else {
                format!("The room no longer waits for {n}")
            }
        }
        NoticeAction::KeepsDelaying { participant_id } => {
            format!("{} keeps delaying the room", nickname(room, *participant_id))
        }
        NoticeAction::WaitStarted { wait } => {
            let names: Vec<String> = wait.waiting_for.iter().map(|p| nickname(room, *p)).collect();
            format!("Waiting for {}", names.join(", "))
        }
        NoticeAction::WaitEnded => "Everyone is ready".into(),
        NoticeAction::ItemSkipped { item_id, reason } => match reason {
            SkipReason::FileMissing => {
                format!("Skipped {}: the file is missing", title(playlist, *item_id))
            }
            SkipReason::AllFailed => {
                format!("Skipped {}: nobody could open it", title(playlist, *item_id))
            }
        },
        NoticeAction::DeliveryFellBack { participant_id } => {
            format!("{}: download failed, streaming instead", nickname(room, *participant_id))
        }
    }
}

/// Why the server refused us. A different protocol version gets its own explanation; the
/// server's own words otherwise.
/// The server could not read a message from this app and closed the connection.
pub const PROTOCOL_ERROR: &str = "The server could not read a message from this app and \
     disconnected it. Make sure this app and the server run the same version of sppy: update \
     the one that is older.";

pub fn reject_text(code: &sppy_proto::ErrorCode, server_message: &str) -> String {
    use sppy_proto::ErrorCode;
    match code {
        ErrorCode::VersionMismatch { server_protocol } => {
            let ours = sppy_proto::PROTOCOL_VERSION;
            let versions = format!("protocol v{server_protocol}, this app v{ours}");
            match server_protocol.cmp(&ours) {
                std::cmp::Ordering::Greater => {
                    format!("This server runs a newer sppy ({versions}). Update this app to join.")
                }
                std::cmp::Ordering::Less => format!(
                    "This server runs an older sppy ({versions}). Ask the host to update sppy on \
                     it."
                ),
                std::cmp::Ordering::Equal => format!(
                    "This server runs a different version of sppy ({versions}). Use the same \
                     sppy version on both sides."
                ),
            }
        }
        ErrorCode::BadToken => {
            "This invite link is not valid any more. Ask the host for a new invite link.".into()
        }
        ErrorCode::SessionExpired => "Your place in the room has expired. Connect again.".into(),
        ErrorCode::NicknameTaken => {
            "Someone in the room already has this nickname. Choose another one.".into()
        }
        ErrorCode::RoomFull => "The room is full. Ask the host when there is room again.".into(),
        // The only thing a join can get wrong.
        ErrorCode::InvalidRequest => format!(
            "The server did not take this nickname. Use 1 to {} visible characters on one line.",
            sppy_proto::MAX_NICKNAME_CHARS
        ),
        other if server_message.is_empty() => format!("The server refused: {other:?}."),
        _ => server_message.to_owned(),
    }
}

/// What to tell the user when the server refused a request.
pub fn denied_text(code: &sppy_proto::ErrorCode) -> String {
    use sppy_proto::ErrorCode;
    match code {
        ErrorCode::NotPermitted => NO_PERMISSION.to_owned(),
        ErrorCode::NotHost => "Only the host can do that".to_owned(),
        ErrorCode::RunOver => "Another item started in the meantime. Try again".to_owned(),
        ErrorCode::UnknownFile => "That file is no longer in the library".to_owned(),
        ErrorCode::MediaFolder { problem } => folder_problem_text(*problem).to_owned(),
        ErrorCode::TooManyRequests => "Too many changes at once: wait a moment".to_owned(),
        ErrorCode::PlaylistFull { max_items } => {
            format!("The playlist is full ({max_items} items). Remove some items first")
        }
        ErrorCode::PlaylistTooBig { max_bytes } => format!(
            "The playlist is full: its links take more than {} KiB. Remove some items first",
            max_bytes / 1024
        ),
        other => format!("Request rejected: {other:?}"),
    }
}

/// What to tell the host when a folder change is refused.
pub fn folder_problem_text(problem: sppy_proto::MediaFolderProblem) -> &'static str {
    use sppy_proto::MediaFolderProblem::*;
    match problem {
        ChangesDisabled => "This server does not allow changing its folders from the app",
        NotAbsolute => "Enter the full path of a folder on the server",
        NotFound => "There is no such folder on the server",
        NotAFolder => "That path is a file, not a folder",
        AlreadyShared => "That folder is already shared",
        NameTaken => "Another shared folder has that name",
        UnknownFolder => "No shared folder with that name",
        CannotSave => "The server could not save its config file; see the server log",
        OutsideMediaRoot => "Only folders inside the server's media_root can be shared",
        NoMediaRoot => "To share folders from the app, set media_root in the server's server.toml",
    }
}

#[cfg(test)]
mod tests {
    use sppy_proto::*;

    use super::*;

    /// A refused join says why and what to do, not the code's name.
    #[test]
    fn join_refusals_are_explained() {
        for code in [
            ErrorCode::BadToken,
            ErrorCode::SessionExpired,
            ErrorCode::NicknameTaken,
            ErrorCode::RoomFull,
            ErrorCode::InvalidRequest,
        ] {
            let text = reject_text(&code, "invalid nickname");
            assert!(!text.contains(&format!("{code:?}")), "{text}");
            assert!(text.ends_with('.'), "a sentence: {text}");
        }
        assert!(reject_text(&ErrorCode::InvalidRequest, "").contains("32"));
        assert!(reject_text(&ErrorCode::NicknameTaken, "").contains("another"));
        assert!(reject_text(&ErrorCode::BadToken, "").contains("new invite link"));
    }

    /// Who has to update: this app for a newer server, the host for an older one.
    #[test]
    fn a_version_mismatch_says_who_updates() {
        let newer =
            reject_text(&ErrorCode::VersionMismatch { server_protocol: PROTOCOL_VERSION + 1 }, "");
        assert!(newer.contains("newer") && newer.contains("Update this app"), "{newer}");
        let older =
            reject_text(&ErrorCode::VersionMismatch { server_protocol: PROTOCOL_VERSION - 1 }, "");
        assert!(older.contains("older") && older.contains("Ask the host"), "{older}");
        for text in [newer, older] {
            assert!(text.contains(&format!("this app v{PROTOCOL_VERSION}")), "{text}");
            assert!(text.ends_with('.'), "a sentence: {text}");
        }
    }

    #[test]
    fn a_request_about_the_item_before_says_what_to_do() {
        assert_eq!(
            denied_text(&ErrorCode::RunOver),
            "Another item started in the meantime. Try again"
        );
    }

    #[test]
    fn a_file_that_is_gone_is_named_the_reason() {
        let text = denied_text(&ErrorCode::UnknownFile);
        assert_eq!(text, "That file is no longer in the library");
    }

    #[test]
    fn full_playlist_says_what_to_do() {
        assert_eq!(
            denied_text(&ErrorCode::PlaylistFull { max_items: 1000 }),
            "The playlist is full (1000 items). Remove some items first"
        );
    }

    #[test]
    fn a_playlist_too_big_says_what_to_do() {
        assert_eq!(
            denied_text(&ErrorCode::PlaylistTooBig { max_bytes: 1 << 20 }),
            "The playlist is full: its links take more than 1024 KiB. Remove some items first"
        );
    }

    #[test]
    fn lag_notices_say_what_happened() {
        let r = room();
        let went_back =
            NoticeAction::WentBackFor { participant_id: ParticipantId(2), back_ms: 1_540 };
        assert_eq!(render_notice(None, &went_back, &r, &playlist()), "Went back 1.5 s for bob");
        let follow = NoticeAction::LagPolicyChanged { policy: LagPolicy::FollowSlowest };
        assert_eq!(
            render_notice(Some("alice"), &follow, &r, &playlist()),
            "The room now waits for whoever falls behind"
        );
        let alone = NoticeAction::LagPolicyChanged { policy: LagPolicy::CatchUpAlone };
        assert_eq!(
            render_notice(Some("alice"), &alone, &r, &playlist()),
            "Whoever falls behind now catches up alone"
        );
    }

    #[test]
    fn playlist_mode_notices() {
        let r = room();
        let said = |a: NoticeAction| render_notice(Some("bob"), &a, &r, &playlist());
        assert_eq!(said(NoticeAction::PlaylistShuffled), "bob shuffled the playlist");
        assert_eq!(
            said(NoticeAction::RepeatChanged { repeat: Repeat::All }),
            "bob set the playlist to repeat"
        );
        assert_eq!(
            said(NoticeAction::RepeatChanged { repeat: Repeat::One }),
            "bob set the current item to repeat"
        );
        assert_eq!(
            said(NoticeAction::RepeatChanged { repeat: Repeat::Off }),
            "bob turned repeat off"
        );
        assert!(!osd_worthy(&NoticeAction::PlaylistShuffled, false));
    }

    #[test]
    fn ready_notices_say_who_and_what_to_do() {
        let mut r = room();
        let ready = NoticeAction::ReadyChanged { ready: true };
        assert_eq!(render_notice(Some("bob"), &ready, &r, &playlist()), "bob is ready");
        let not = NoticeAction::ReadyChanged { ready: false };
        assert_eq!(render_notice(Some("bob"), &not, &r, &playlist()), "bob is not ready");
        assert!(osd_worthy(&ready, false) && !osd_worthy(&ready, true));
        let on = NoticeAction::ReadyCheckChanged { on: true };
        assert_eq!(
            render_notice(Some("alice"), &on, &r, &playlist()),
            "New items now start once everyone has pressed Ready"
        );
        let off = NoticeAction::ReadyCheckChanged { on: false };
        assert_eq!(
            render_notice(Some("alice"), &off, &r, &playlist()),
            "New items now start once everyone has loaded them"
        );
        assert!(!osd_worthy(&on, false));
        let changed = NoticeAction::ItemChanged { item_id: ItemId(5) };
        assert_eq!(render_notice(None, &changed, &r, &playlist()), "Now playing: Movie");
        r.ready_check = true;
        assert_eq!(
            render_notice(None, &changed, &r, &playlist()),
            "Now playing: Movie. Press Ready in sppy"
        );
        r.participants[1].connected = false;
        assert_eq!(
            render_notice(None, &changed, &r, &playlist()),
            "Now playing: Movie",
            "alone: no Ready"
        );
    }

    #[test]
    fn the_wait_names_who_has_not_pressed_ready() {
        let mut r = room();
        r.ready_check = true;
        r.participants[0].status = PlayerReport::Ready;
        r.participants[1].status = PlayerReport::Ready;
        r.participants[1].ready = true;
        let wait = Wait {
            reason: WaitReason::ItemStart,
            waiting_for: vec![ParticipantId(1), ParticipantId(2)],
            then_play: true,
        };
        let line = waiting_line(&wait, &r, &Default::default(), Some(ParticipantId(2)));
        assert_eq!(line, "Waiting for: alice (not ready)");
    }

    /// Only those the server still waits for: not someone whose connection dropped, whose
    /// player is closed or failed on the item.
    #[test]
    fn the_wait_leaves_out_who_is_not_waited_for() {
        let mut r = room();
        r.participants[1].connected = false;
        let gone = Wait {
            reason: WaitReason::ItemStart,
            waiting_for: vec![ParticipantId(1), ParticipantId(2)],
            then_play: true,
        };
        let line = waiting_line(&gone, &r, &Default::default(), None);
        assert_eq!(line, "Waiting for: alice (loading)");
        r.participants[1].connected = true;
        for status in [PlayerReport::Closed, PlayerReport::Failed { message: "x".into() }] {
            r.participants[1].status = status;
            let line = waiting_line(&gone, &r, &Default::default(), None);
            assert_eq!(line, "Waiting for: alice (loading)");
        }
    }

    /// Nobody's player was open when the item started: the room waits for the first one.
    #[test]
    fn an_empty_wait_says_what_it_waits_for() {
        let wait = Wait { reason: WaitReason::ItemStart, waiting_for: vec![], then_play: true };
        let line = waiting_line(&wait, &room(), &Default::default(), Some(ParticipantId(2)));
        assert_eq!(line, "Waiting for a player to open the item");
        // The same once everyone it waited for has gone or closed the player.
        let mut r = room();
        for p in &mut r.participants {
            p.status = PlayerReport::Closed;
        }
        let ids = vec![ParticipantId(1), ParticipantId(7)];
        let wait = Wait { waiting_for: ids, ..wait };
        let line = waiting_line(&wait, &r, &Default::default(), None);
        assert_eq!(line, "Waiting for a player to open the item");
    }

    fn room() -> RoomState {
        let p = |id, nick: &str| Participant {
            id: ParticipantId(id),
            nickname: nick.into(),
            is_host: false,
            can_control: false,
            waited_for: true,
            connected: true,
            status: PlayerReport::Loading,
            ready: false,
        };
        RoomState {
            room_id: RoomId::main(),
            participants: vec![p(1, "alice"), p(2, "bob")],
            control_mode: ControlMode::Everyone,
            lag_policy: LagPolicy::default(),
            ready_check: false,
            repeat: Default::default(),
            settings: RoomSettings { stall_hold_secs: 10, resume_buffer_secs: 10 },
        }
    }

    fn playlist() -> Vec<Item> {
        vec![Item {
            item_id: ItemId(5),
            source: Source::Url { url: "u".into() },
            title: "Movie".into(),
            duration_ms: None,
            fingerprint: None,
            subtitles: vec![],
            added_by: ParticipantId(1),
            watched: false,
        }]
    }

    #[test]
    fn notice_rendering() {
        let r = room();
        assert_eq!(
            render_notice(Some("alice"), &NoticeAction::Paused, &r, &playlist()),
            "alice paused"
        );
        assert_eq!(
            render_notice(Some("alice"), &NoticeAction::Resumed, &r, &playlist()),
            "alice resumed"
        );
        assert_eq!(
            render_notice(
                Some("bob"),
                &NoticeAction::Seeked { from_ms: 0, to_ms: 3_725_000 },
                &r,
                &playlist()
            ),
            "bob jumped to 1:02:05"
        );
        let wait = Wait {
            reason: WaitReason::Stalled,
            waiting_for: vec![ParticipantId(2)],
            then_play: true,
        };
        assert_eq!(
            render_notice(None, &NoticeAction::WaitStarted { wait }, &r, &playlist()),
            "Waiting for bob"
        );
        let wait = Wait {
            reason: WaitReason::ItemStart,
            waiting_for: vec![ParticipantId(1), ParticipantId(2)],
            then_play: true,
        };
        assert_eq!(
            render_notice(None, &NoticeAction::WaitStarted { wait }, &r, &playlist()),
            "Waiting for alice, bob"
        );
        assert_eq!(
            render_notice(None, &NoticeAction::ItemChanged { item_id: ItemId(5) }, &r, &playlist()),
            "Now playing: Movie"
        );
        assert_eq!(
            render_notice(
                Some("alice"),
                &NoticeAction::Kicked { participant_id: ParticipantId(2) },
                &r,
                &playlist()
            ),
            "bob was removed by alice"
        );
        assert_eq!(render_notice(None, &NoticeAction::Paused, &r, &playlist()), "Someone paused");
        assert_eq!(
            render_notice(
                Some("alice"),
                &NoticeAction::SpeedChanged { speed: 1.25 },
                &r,
                &playlist()
            ),
            "alice set speed to 1.25×"
        );
    }

    #[test]
    fn format_time() {
        assert_eq!(fmt_time(0), "0:00");
        assert_eq!(fmt_time(65_000), "1:05");
        assert_eq!(fmt_time(3_600_000), "1:00:00");
    }
}

#[cfg(test)]
mod v2_tests {
    use std::collections::HashMap;

    use sppy_proto::*;

    use super::*;

    #[test]
    fn osd_shows_only_what_matters() {
        let other = |a: NoticeAction| osd_worthy(&a, false);
        assert!(other(NoticeAction::Paused));
        assert!(other(NoticeAction::Resumed));
        assert!(other(NoticeAction::Seeked { from_ms: 0, to_ms: 1 }));
        assert!(other(NoticeAction::SpeedChanged { speed: 1.5 }));
        assert!(other(NoticeAction::ItemChanged { item_id: ItemId(1) }));
        assert!(other(NoticeAction::WaitStarted {
            wait: Wait { reason: WaitReason::Stalled, waiting_for: vec![], then_play: true }
        }));
        assert!(other(NoticeAction::WaitEnded));
        assert!(!other(NoticeAction::Joined));
        assert!(!other(NoticeAction::Left));
        assert!(!other(NoticeAction::PlaylistAdded { item_ids: vec![] }));
        assert!(!other(NoticeAction::PlaylistMoved { item_id: ItemId(1) }));
        assert!(!other(NoticeAction::ControlModeChanged { mode: ControlMode::Everyone }));
        assert!(!other(NoticeAction::LagPolicyChanged { policy: LagPolicy::FollowSlowest }));
        // A jump back everyone sees in their player.
        assert!(other(NoticeAction::WentBackFor { participant_id: ParticipantId(2), back_ms: 1 }));
        // My own actions are already visible in my player.
        assert!(!osd_worthy(&NoticeAction::Paused, true));
        assert!(!osd_worthy(&NoticeAction::Seeked { from_ms: 0, to_ms: 1 }, true));
        // ...except the room changing item (the player is about to reload).
        assert!(osd_worthy(&NoticeAction::ItemChanged { item_id: ItemId(1) }, true));
    }

    fn room() -> RoomState {
        let p = |id, nick: &str, status| Participant {
            id: ParticipantId(id),
            nickname: nick.into(),
            is_host: false,
            can_control: false,
            waited_for: true,
            connected: true,
            status,
            ready: false,
        };
        RoomState {
            room_id: RoomId::main(),
            participants: vec![
                p(1, "me", PlayerReport::Loading),
                p(2, "yaroslav", PlayerReport::Stalled),
                p(3, "ann", PlayerReport::Loading),
            ],
            control_mode: ControlMode::Everyone,
            lag_policy: LagPolicy::default(),
            ready_check: false,
            repeat: Default::default(),
            settings: RoomSettings { stall_hold_secs: 10, resume_buffer_secs: 10 },
        }
    }

    #[test]
    fn waiting_line_explains_each_participant() {
        let wait = Wait {
            reason: WaitReason::ItemStart,
            waiting_for: vec![ParticipantId(1), ParticipantId(2), ParticipantId(3)],
            then_play: true,
        };
        let mut progress = HashMap::new();
        progress.insert(
            ParticipantId(1),
            ProgressEntry {
                participant_id: ParticipantId(1),
                item_id: ItemId(1),
                delivery: Delivery::Download { bytes: 45, total: 100 },
                drift_ms: None,
            },
        );
        assert_eq!(
            waiting_line(&wait, &room(), &progress, Some(ParticipantId(1))),
            "Waiting for: you (downloading 45%), yaroslav (buffering), ann (loading)"
        );
    }

    /// The numbers come from another participant, who may send any.
    #[test]
    fn a_download_of_any_size_has_a_percentage() {
        let wait = Wait {
            reason: sppy_proto::WaitReason::ItemStart,
            waiting_for: vec![ParticipantId(2)],
            then_play: true,
        };
        let entry = ProgressEntry {
            participant_id: ParticipantId(2),
            item_id: ItemId(1),
            delivery: Delivery::Download { bytes: u64::MAX - 1, total: u64::MAX },
            drift_ms: None,
        };
        let progress = HashMap::from([(ParticipantId(2), entry)]);
        let line = waiting_line(&wait, &room(), &progress, None);
        assert!(line.contains("downloading 99%"), "{line}");
    }
}
