//! What a server sends is cut to what the window can show before anything else sees it. Our
//! server keeps these limits itself; another need not, and a text of megabytes laid out in
//! every frame would stop the window.

use sppy_common::text::one_line;
use sppy_proto::{
    ChatMessage, Event, FolderAdding, Item, LibraryNode, MAX_CHAT_CHARS, MAX_NICKNAME_CHARS,
    PlayerReport, RoomState, ServerMsg, Subtitle, Welcome,
};

/// The server's or another player's explanation of a failure.
const MAX_MESSAGE_CHARS: usize = 300;
/// Titles, files, subtitle labels.
const MAX_NAME_CHARS: usize = 1_000;
const MAX_PATH_CHARS: usize = 4_096;
const MAX_MOTD_CHARS: usize = 1_000;

fn cut(text: &mut String, max: usize) {
    if let Some((end, _)) = text.char_indices().nth(max) {
        text.truncate(end);
    }
}

fn line(text: &mut String, max: usize) {
    *text = one_line(text, max);
}

/// The name of a file: invisible characters stay, some scripts and emoji need them.
fn name(text: &mut String) {
    cut(text, MAX_NAME_CHARS);
    if text.contains(char::is_control) {
        *text = text.replace(char::is_control, " ");
    }
}

pub(crate) fn message(text: &str) -> String {
    one_line(text, MAX_MESSAGE_CHARS)
}

fn chat(message: &mut ChatMessage) {
    line(&mut message.nickname, MAX_NICKNAME_CHARS);
    line(&mut message.text, MAX_CHAT_CHARS);
}

fn room(room: &mut RoomState) {
    for p in &mut room.participants {
        line(&mut p.nickname, MAX_NICKNAME_CHARS);
        if let PlayerReport::Failed { message } = &mut p.status {
            line(message, MAX_MESSAGE_CHARS);
        }
    }
}

fn subtitles(subtitles: &mut [Subtitle]) {
    subtitles.iter_mut().filter_map(|s| s.label.as_mut()).for_each(name);
}

fn item(item: &mut Item) {
    name(&mut item.title);
    subtitles(&mut item.subtitles);
}

fn library(nodes: &mut [LibraryNode]) {
    for node in nodes {
        match node {
            LibraryNode::Dir { name: n, children } => {
                name(n);
                library(children);
            }
            LibraryNode::File { name: n, subtitles: s, .. } => {
                name(n);
                subtitles(s);
            }
        }
    }
}

/// It may have several lines.
fn motd(text: &str) -> String {
    let start: String = text.trim().chars().take(MAX_MOTD_CHARS).collect();
    let lines: Vec<String> = start.lines().map(|l| one_line(l, MAX_MOTD_CHARS)).collect();
    lines.join("\n").trim().to_owned()
}

pub(crate) fn welcome(w: &mut Welcome) {
    room(&mut w.room);
    w.playlist.iter_mut().for_each(item);
    w.chat_history.iter_mut().for_each(chat);
    w.motd = w.motd.take().map(|m| motd(&m)).filter(|m| !m.is_empty());
}

pub(crate) fn server_msg(msg: &mut ServerMsg) {
    match msg {
        ServerMsg::Room(r) => room(r),
        ServerMsg::Playlist { items } => items.iter_mut().for_each(item),
        ServerMsg::ItemChanged { item: i } => item(i),
        ServerMsg::Event(Event::Chat(c)) => chat(c),
        ServerMsg::Library { roots } => library(roots),
        ServerMsg::MediaFolders { folders, adding, .. } => {
            for f in folders {
                // A folder is removed by its name: it stays as it is.
                cut(&mut f.name, MAX_NAME_CHARS);
                cut(&mut f.path, MAX_PATH_CHARS);
            }
            if let FolderAdding::Within { root } = adding {
                cut(root, MAX_PATH_CHARS);
            }
        }
        // No text the window shows; a welcome and a rejection come on ways of their own.
        ServerMsg::Welcome(_)
        | ServerMsg::Reject { .. }
        | ServerMsg::Playback(_)
        | ServerMsg::ProgressBatch { .. }
        | ServerMsg::Event(Event::Notice { .. })
        | ServerMsg::Denied { .. }
        | ServerMsg::InviteToken { .. }
        | ServerMsg::Closing { .. }
        | ServerMsg::Pong { .. } => {}
    }
}
