//! The connection to the server and the room's state as the server sent it.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use sppy_common::link::{ServerAddress, parse_address};
use sppy_common::weblink::WebLink;
use sppy_proto::{
    Action, ClientMsg, CloseReason, Event, Item, LibraryNode, ParticipantId, PlaybackState,
    ProgressEntry, ReqId, Right, RoomState, RunId, ServerMsg, Source, Welcome,
};

use crate::ClientMachine;
use crate::api::{AuthToken, ConnState, DelayHint, ServerFolders, UiCommand, UiEvent};
use crate::io::{ConnInput, Effect};
use crate::notice::{denied_text, nickname, osd_worthy, reject_text, render_notice};
use crate::received;

/// Where the local client should connect to reach a server listening on `listen`
/// (`0.0.0.0` / `::` are not connectable: use the matching loopback).
pub fn local_connect_addr(listen: SocketAddr) -> SocketAddr {
    let ip: IpAddr = match listen.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => Ipv4Addr::LOCALHOST.into(),
        IpAddr::V6(ip) if ip.is_unspecified() => Ipv6Addr::LOCALHOST.into(),
        ip => ip,
    };
    SocketAddr::new(ip, listen.port())
}

/// The connection and everything the server told on it. All of it belongs to one server:
/// a new connection starts from nothing.
#[derive(Debug, Default)]
pub(crate) struct Conn {
    pub state: ConnState,
    /// A connection exists: what is sent goes out on it (or waits for its reconnect).
    pub open: bool,
    /// A Welcome came: the server knows me, its media can be fetched.
    pub joined: bool,
    /// The local relay to the server's media (it adds the pin check and the session token).
    pub relay_base: Option<String>,
    pub pin_warned: bool,
    /// `server − local` ms.
    pub clock_offset: Option<i64>,
    pub next_req: ReqId,
    pub me: Option<ParticipantId>,
    pub is_host: bool,
    pub room: Option<RoomState>,
    pub playlist: Vec<Item>,
    pub playback: Option<PlaybackState>,
    pub progress: HashMap<ParticipantId, ProgressEntry>,
    pub library: Option<Vec<LibraryNode>>,
    pub invite_token: Option<String>,
    pub server_folders: Option<ServerFolders>,
    /// Whom the server says keep holding the room up, and in which run of an item. Asked
    /// about one after the other.
    pub keeps_delaying: Vec<(ParticipantId, RunId)>,
}

impl Conn {
    pub fn item(&self, id: sppy_proto::ItemId) -> Option<&Item> {
        self.playlist.iter().find(|i| i.item_id == id)
    }

    /// The server's clock at local time `now_ms`, once the clock is estimated.
    pub fn server_ms(&self, now_ms: u64) -> Option<u64> {
        self.clock_offset.map(|o| now_ms.saturating_add_signed(o))
    }
}

impl ClientMachine {
    pub(crate) fn emit(&mut self, ev: UiEvent) {
        self.out.push(Effect::Emit(ev));
    }

    pub(crate) fn send(&mut self, msg: ClientMsg) {
        if self.conn.open {
            self.out.push(Effect::Send(msg));
        }
    }

    pub(crate) fn request(&mut self, action: Action) -> ReqId {
        self.conn.next_req += 1;
        let req = self.conn.next_req;
        // A position is one in the item as it plays now: should another start before the
        // server reads this, it must not be taken there.
        let has_position = matches!(
            action,
            Action::Seek { .. }
                | Action::Play { position_ms: Some(_) }
                | Action::Pause { position_ms: Some(_) }
        );
        let run = self.conn.playback.as_ref().map(|p| p.run).filter(|_| has_position);
        self.send(ClientMsg::Command { req_id: req, run, action });
        req
    }

    /// Commands that only ask the server for something.
    pub(crate) fn on_request_command(&mut self, cmd: UiCommand) {
        match cmd {
            UiCommand::Play => {
                self.request(Action::Play { position_ms: None });
            }
            UiCommand::Pause => {
                self.request(Action::Pause { position_ms: None });
            }
            UiCommand::SetSpeed(speed) => {
                self.request(Action::SetSpeed { speed });
            }
            UiCommand::PlaylistAdd(sources) => {
                self.own_links.extend(sources.iter().filter_map(|s| match s {
                    Source::Url { url } => WebLink::parse(url),
                    Source::File { .. } => None,
                }));
                self.request(Action::PlaylistAdd { sources, after: None });
            }
            UiCommand::PlaylistRemove(item_id) => {
                self.request(Action::PlaylistRemove { item_id });
            }
            UiCommand::PlaylistMove { item_id, after } => {
                self.request(Action::PlaylistMove { item_id, after });
            }
            UiCommand::PlaylistSelect(item_id) => {
                self.request(Action::PlaylistSelect { item_id });
            }
            UiCommand::PlaylistShuffle => {
                self.request(Action::PlaylistShuffle);
            }
            UiCommand::SetWatched(item_id, watched) => {
                self.request(Action::SetWatched { item_id, watched });
            }
            UiCommand::SetRepeat(repeat) => {
                self.request(Action::SetRepeat { repeat });
            }
            UiCommand::Chat(text) => self.send(ClientMsg::Chat { text }),
            UiCommand::SetLagPolicy(policy) => {
                self.request(Action::SetLagPolicy { policy });
            }
            UiCommand::SetReadyCheck(on) => {
                self.request(Action::SetReadyCheck { on });
            }
            UiCommand::SetReady(ready) => self.reports.ready = ready,
            UiCommand::SetControlMode(mode) => {
                self.request(Action::SetControlMode { mode });
            }
            UiCommand::SetCanControl(participant_id, allowed) => {
                self.request(Action::SetCanControl { participant_id, allowed });
            }
            UiCommand::Kick(participant_id) => {
                self.request(Action::Kick { participant_id });
            }
            UiCommand::RotateInvite => {
                self.request(Action::RotateInvite);
            }
            UiCommand::AddServerFolder { path, name } => {
                self.request(Action::AddMediaFolder { path, name });
            }
            UiCommand::RemoveServerFolder { name } => {
                self.request(Action::RemoveMediaFolder { name });
            }
            UiCommand::RescanLibrary => {
                self.request(Action::RescanLibrary);
            }
            UiCommand::SetWait(participant_id, wait) => {
                self.request(Action::SetWait { participant_id, wait });
            }
            UiCommand::StartWithoutWaiting => {
                self.request(Action::StartWithoutWaiting);
            }
            _ => unreachable!("not a request: {cmd:?}"),
        }
    }

    pub(crate) fn connect(&mut self, address: &str, nickname: String) {
        match parse_address(address) {
            Ok(addr) => match addr.token.clone() {
                Some(token) => self.start_connection(addr, AuthToken::Invite(token), nickname),
                None => self.emit(UiEvent::Error("The invite link has no token".into())),
            },
            Err(e) => self.emit(UiEvent::Error(e.to_string())),
        }
    }

    pub(crate) fn connect_as_host(
        &mut self,
        listen: SocketAddr,
        token: String,
        nickname: String,
        pin: String,
    ) {
        let target = local_connect_addr(listen);
        let addr = ServerAddress {
            host: target.ip().to_string(),
            port: target.port(),
            token: None,
            pin: Some(pin),
        };
        self.start_connection(addr, AuthToken::Host(token), nickname);
    }

    fn start_connection(&mut self, addr: ServerAddress, auth: AuthToken, nickname: String) {
        self.forget_server();
        self.settings.nickname = nickname.clone();
        self.conn.open = true;
        self.conn.state = ConnState::Connecting;
        self.out.push(Effect::Connect { addr, auth, nickname });
    }

    pub(crate) fn disconnect(&mut self) {
        self.forget_server();
    }

    /// The server has let me go: as if I had left, but `state` tells why.
    fn room_over(&mut self, state: ConnState) {
        self.forget_server();
        self.conn.state = state;
    }

    /// Ids, tokens and the room belong to one server: forget them when leaving it.
    fn forget_server(&mut self) {
        if self.conn.open {
            self.out.push(Effect::Disconnect);
        }
        self.conn = Conn::default();
        self.epoch += 1;
        self.leave_server_media();
        self.reports = Default::default();
        self.follow_forget_server();
    }

    pub(crate) fn on_relay(&mut self, relay: Result<String, String>) {
        if !self.conn.open {
            return;
        }
        match relay {
            Ok(base) => {
                self.conn.relay_base = Some(base);
                if self.conn.joined {
                    self.apply_playback();
                }
            }
            Err(e) => self.emit(UiEvent::Error(format!("Cannot relay the media: {e}"))),
        }
    }

    pub(crate) fn on_conn(&mut self, ev: ConnInput) {
        if !self.conn.open {
            return;
        }
        match ev {
            ConnInput::Connected { welcome, resumed } => self.on_welcome(welcome, resumed),
            ConnInput::Message(mut msg) => {
                received::server_msg(&mut msg);
                self.follow_on_server_heard();
                self.on_server_msg(msg);
            }
            ConnInput::Disconnected { reason } => {
                tracing::info!("disconnected: {reason}");
                self.conn.state = ConnState::Reconnecting { attempt: 0, refused: None };
                self.osd("Connection lost");
                self.follow_on_connection_lost();
            }
            ConnInput::Reconnecting { attempt, reason, refused } => {
                tracing::debug!("reconnecting (attempt {attempt}): {reason}");
                if reason.contains(crate::PIN_MISMATCH) && !self.conn.pin_warned {
                    self.conn.pin_warned = true;
                    self.emit(UiEvent::Error(
                        "The server's certificate does not match the invite link: it may not be \
                         the server the link was made for. Ask the host for a new link."
                            .into(),
                    ));
                }
                self.conn.state = ConnState::Reconnecting { attempt, refused };
            }
            ConnInput::Rejected { code, message } => {
                self.emit(UiEvent::Error(reject_text(&code, &message)));
                self.room_over(ConnState::Rejected(code));
            }
            ConnInput::Ended => self.room_over(ConnState::Idle),
        }
    }

    fn on_welcome(&mut self, mut welcome: Welcome, resumed: bool) {
        received::welcome(&mut welcome);
        self.follow_before_welcome(&welcome.room, resumed);
        let c = &mut self.conn;
        c.state = ConnState::Connected;
        c.joined = true;
        c.me = Some(welcome.participant_id);
        c.is_host = welcome.is_host();
        // A host gets the folders right after the welcome.
        c.server_folders = None;
        c.room = Some(welcome.room);
        c.playlist = welcome.playlist;
        c.playback = Some(welcome.playback);
        // For a newcomer, participants and runs may be numbered anew: the server restarted.
        if !resumed {
            c.keeps_delaying.clear();
        }
        if !welcome.chat_history.is_empty() {
            self.emit(UiEvent::ChatHistory(welcome.chat_history));
        }
        // A resumed session has seen it already.
        if !resumed && let Some(motd) = welcome.motd {
            self.emit(UiEvent::Motd(motd));
        }
        self.reports_on_joined(resumed);
        self.follow_a_stop();
        self.on_joined();
    }

    /// The hint about who keeps holding the room up, for as long as it is about this item
    /// and there is something I can do about it.
    pub(crate) fn delay_hint(&self) -> Option<DelayHint> {
        let room = self
            .conn
            .room
            .as_ref()
            .filter(|r| self.conn.me.is_some_and(|me| r.allows(me, Right::Control)))?;
        let run = self.conn.playback.as_ref()?.run;
        let waited_for = |id| room.participants.iter().any(|p| p.id == id && p.waited_for);
        let (participant_id, _) = *self
            .conn
            .keeps_delaying
            .iter()
            .find(|(id, during)| *during == run && waited_for(*id))?;
        Some(DelayHint { participant_id, nickname: nickname(room, participant_id) })
    }

    pub(crate) fn dismiss_delay_hint(&mut self) {
        if let Some(hint) = self.delay_hint() {
            self.conn.keeps_delaying.retain(|(id, _)| *id != hint.participant_id);
        }
    }

    fn on_server_msg(&mut self, msg: ServerMsg) {
        match msg {
            ServerMsg::Playback(p) => {
                self.conn.playback = Some(p);
                self.on_playback_changed();
            }
            ServerMsg::Room(r) => {
                // Waited for again later, they are not the talk of the room any more.
                self.conn
                    .keeps_delaying
                    .retain(|(pid, _)| r.participants.iter().any(|p| p.id == *pid && p.waited_for));
                if let Some(me) = self.conn.me
                    && let Some(p) = r.participants.iter().find(|p| p.id == me)
                {
                    self.conn.is_host = p.is_host;
                }
                self.follow_on_room(&r);
                self.conn.room = Some(r);
            }
            ServerMsg::Playlist { items } => {
                self.conn.playlist = items;
                self.on_playlist_changed();
            }
            ServerMsg::ItemChanged { item } => {
                if let Some(mine) =
                    self.conn.playlist.iter_mut().find(|i| i.item_id == item.item_id)
                {
                    *mine = item;
                    self.recheck_link();
                    self.maybe_prefetch();
                }
            }
            ServerMsg::ProgressBatch { entries } => {
                self.conn.progress = entries.into_iter().map(|e| (e.participant_id, e)).collect();
            }
            ServerMsg::Event(Event::Chat(c)) => {
                let line = format!("{}: {}", c.nickname, c.text);
                let from_me = Some(c.from) == self.conn.me;
                self.emit(UiEvent::Chat(c));
                if !from_me {
                    self.osd(&line);
                }
            }
            ServerMsg::Event(Event::Notice { actor, action }) => {
                if let sppy_proto::NoticeAction::Seeked { from_ms, to_ms } = action {
                    self.offer_undo(actor, from_ms, to_ms);
                }
                if let sppy_proto::NoticeAction::KeepsDelaying { participant_id } = action {
                    let run = self.conn.playback.as_ref().map(|p| p.run);
                    self.conn
                        .keeps_delaying
                        .retain(|(id, during)| Some(*during) == run && *id != participant_id);
                    self.conn.keeps_delaying.extend(run.map(|run| (participant_id, run)));
                }
                let Some(room) = &self.conn.room else { return };
                let name = actor.map(|a| nickname(room, a));
                let text = render_notice(name.as_deref(), &action, room, &self.conn.playlist);
                let mine = actor.is_some() && actor == self.conn.me;
                self.emit(UiEvent::Notice(text.clone()));
                if osd_worthy(&action, mine) {
                    self.osd(&text);
                }
            }
            ServerMsg::Denied { req_id, code } => {
                self.on_denied(req_id);
                let text = denied_text(&code);
                self.osd(&text);
                self.emit(UiEvent::Error(text));
            }
            ServerMsg::Library { roots } => self.conn.library = Some(roots),
            ServerMsg::InviteToken { token } => {
                let before = self.conn.invite_token.replace(token);
                if before.is_some() && before != self.conn.invite_token {
                    self.emit(UiEvent::Notice(
                        "The invite link has changed, old ones no longer work. Copy invite \
                         link gives the new one"
                            .into(),
                    ));
                }
            }
            ServerMsg::MediaFolders { folders, editable, adding } => {
                self.conn.server_folders = Some(ServerFolders { folders, editable, adding });
            }
            ServerMsg::Closing { reason } => match reason {
                CloseReason::Kicked => {
                    self.emit(UiEvent::Error("You were removed from the room".into()));
                    self.room_over(ConnState::Idle);
                }
                CloseReason::ServerShutdown => {
                    self.emit(UiEvent::Notice("The server is shutting down".into()));
                }
                CloseReason::ProtocolError => {
                    self.emit(UiEvent::Error(crate::notice::PROTOCOL_ERROR.into()));
                }
            },
            ServerMsg::Welcome(_) | ServerMsg::Reject { .. } | ServerMsg::Pong { .. } => {}
        }
    }
}
