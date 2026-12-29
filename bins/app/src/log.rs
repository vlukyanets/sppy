//! The app's event log: chat, notices and errors; repeated notices collapse into one line.

use std::collections::VecDeque;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogKind {
    Chat,
    Notice,
    Error,
    /// The server owner's message of the day.
    Motd,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub kind: LogKind,
    /// Who said it, for [`LogKind::Chat`].
    pub from: Option<String>,
    pub text: String,
    pub count: u32,
}

/// One chat message. The nickname stays apart from the text: it may have anything in it, also
/// what looks like another one's line.
#[derive(Debug, Clone, PartialEq)]
pub struct ChatLine {
    pub from: String,
    pub text: String,
}

impl From<ChatLine> for Entry {
    fn from(line: ChatLine) -> Entry {
        Entry { kind: LogKind::Chat, from: Some(line.from), text: line.text, count: 1 }
    }
}

impl Entry {
    /// `Yaroslav resumed ×10` for collapsed repeats.
    pub fn display(&self) -> String {
        if self.count > 1 { format!("{} ×{}", self.text, self.count) } else { self.text.clone() }
    }
}

#[derive(Debug, Clone)]
pub struct EventLog {
    entries: VecDeque<Entry>,
    /// The last chat lines of this room, also those that notices pushed out of `entries`.
    chat: VecDeque<Entry>,
    capacity: usize,
}

impl EventLog {
    pub fn new(capacity: usize) -> Self {
        EventLog { entries: VecDeque::new(), chat: VecDeque::new(), capacity }
    }

    pub fn push(&mut self, kind: LogKind, text: String) {
        if kind == LogKind::Notice
            && let Some(last) = self.entries.back_mut()
            && last.kind == LogKind::Notice
            && last.text == text
        {
            last.count += 1;
            return;
        }
        self.add(Entry { kind, from: None, text, count: 1 });
    }

    pub fn push_chat(&mut self, line: ChatLine) {
        self.add_chat(line.into());
    }

    fn add_chat(&mut self, line: Entry) {
        self.remember(line.clone());
        self.add(line);
    }

    fn remember(&mut self, line: Entry) {
        self.chat.push_back(line);
        while self.chat.len() > self.capacity {
            self.chat.pop_front();
        }
    }

    fn add(&mut self, entry: Entry) {
        self.entries.push_back(entry);
        while self.entries.len() > self.capacity {
            self.entries.pop_front();
        }
    }

    /// The chat so far, received on joining. It goes before everything else; what the log
    /// already had of it (joined the same room again) is not added twice.
    pub fn add_history(&mut self, history: Vec<ChatLine>) {
        let history: Vec<Entry> = history.into_iter().map(Entry::from).collect();
        let heard: Vec<&Entry> = self.chat.iter().collect();
        if heard.is_empty() {
            history.iter().for_each(|line| self.remember(line.clone()));
            let room = self.capacity.saturating_sub(self.entries.len());
            for line in history.into_iter().rev().take(room) {
                self.entries.push_front(line);
            }
            return;
        }
        // The last lines heard are somewhere in the history, and what follows them was said
        // meanwhile. The history may also begin before the log, which forgets its oldest
        // lines. Of several such places the one with the most lines in common.
        let mut known = 0;
        let mut most = 0;
        for end in 1..=history.len() {
            let common = end.min(heard.len());
            let last = heard[heard.len() - common..].iter().copied();
            if common > most && last.eq(&history[end - common..end]) {
                (known, most) = (end, common);
            }
        }
        for line in history.into_iter().skip(known) {
            self.add_chat(line);
        }
    }

    /// Out of the room: what was said and done there is not the next one's. Errors stay,
    /// they may tell why.
    pub fn leave_room(&mut self) {
        self.entries.retain(|e| e.kind == LogKind::Error);
        self.chat.clear();
    }

    pub fn iter(&self) -> impl Iterator<Item = &Entry> {
        self.entries.iter()
    }

    pub fn last_notice(&self) -> Option<&Entry> {
        self.entries.iter().rev().find(|e| e.kind == LogKind::Notice)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(text: &str) -> ChatLine {
        ChatLine { from: "bob".into(), text: text.into() }
    }

    #[test]
    fn repeated_notices_collapse_but_chat_does_not() {
        let mut log = EventLog::new(20);
        for _ in 0..10 {
            log.push(LogKind::Notice, "Yaroslav resumed".into());
        }
        log.push_chat(said("hi"));
        log.push_chat(said("hi"));
        log.push(LogKind::Notice, "Yaroslav resumed".into());
        let lines: Vec<String> = log.iter().map(|e| e.display()).collect();
        assert_eq!(lines, ["Yaroslav resumed ×10", "hi", "hi", "Yaroslav resumed"]);
    }

    #[test]
    fn capacity_and_history() {
        let mut log = EventLog::new(3);
        for i in 0..5 {
            log.push(LogKind::Error, format!("m{i}"));
        }
        log.add_history(vec![said("old")]);
        let lines: Vec<String> = log.iter().map(|e| e.display()).collect();
        assert_eq!(lines, vec!["m2", "m3", "m4"], "the log is full: older history is dropped");
        assert_eq!(log.last_notice(), None);
    }

    #[test]
    fn history_goes_first_and_is_added_once() {
        let mut log = EventLog::new(5);
        log.push(LogKind::Notice, "bob joined".into());
        let history = |lines: &[&str]| lines.iter().map(|l| said(l)).collect::<Vec<_>>();
        log.add_history(history(&["a", "b"]));
        let lines = |log: &EventLog| log.iter().map(|e| e.text.clone()).collect::<Vec<_>>();
        assert_eq!(lines(&log), ["a", "b", "bob joined"]);
        log.add_history(history(&["b", "c"]));
        assert_eq!(lines(&log), ["a", "b", "bob joined", "c"]);
        log.add_history(history(&["b", "c"]));
        log.add_history(Vec::new());
        assert_eq!(lines(&log), ["a", "b", "bob joined", "c"]);
    }

    /// The log holds fewer lines than the server remembers once notices pushed them out.
    #[test]
    fn history_that_begins_before_the_log_is_not_added_twice() {
        let history = |lines: &[&str]| lines.iter().map(|l| said(l)).collect::<Vec<_>>();
        for (shown, told, after) in [
            (["c", "d"], &["a", "b", "c", "d", "e"][..], &["c", "d", "e"][..]),
            (["c", "d"], &["a", "b", "c", "d"], &["c", "d"]),
            (["b", "a"], &["a", "b", "a", "c"], &["b", "a", "c"]),
            // The same line said again meanwhile is a new one.
            (["a", "a"], &["a", "a", "a"], &["a", "a", "a"]),
            // Nothing in common: all of it was said meanwhile.
            (["a", "b"], &["x", "y"], &["a", "b", "x", "y"]),
        ] {
            let mut log = EventLog::new(20);
            history(&shown).into_iter().for_each(|line| log.push_chat(line));
            log.add_history(history(told));
            let lines: Vec<_> = log.iter().map(|e| e.text.as_str()).collect();
            assert_eq!(lines, after, "{shown:?} + {told:?}");
        }
    }

    /// What was said is remembered also when notices have pushed it out of the log.
    #[test]
    fn history_after_chat_was_pushed_out_adds_only_what_is_new() {
        let history = |lines: &[&str]| lines.iter().map(|l| said(l)).collect::<Vec<_>>();
        for notices in [5, 6] {
            let mut log = EventLog::new(6);
            log.add_history(history(&["ok", "a", "b", "ok"]));
            for i in 0..notices {
                log.push(LogKind::Notice, format!("n{i}"));
            }
            let before = log.iter().last().cloned();
            log.add_history(history(&["ok", "a", "b", "ok"]));
            assert_eq!(log.iter().last(), before.as_ref(), "{notices} notices: nothing new");
            log.add_history(history(&["ok", "a", "b", "ok", "new"]));
            let lines: Vec<_> = log.iter().map(|e| e.text.as_str()).collect();
            assert_eq!(lines[4..], [&*format!("n{}", notices - 1), "new"], "{notices} notices");
        }
    }

    /// The next room's chat is not compared with this one's.
    #[test]
    fn history_of_the_next_room_is_added_whole() {
        let mut log = EventLog::new(5);
        log.push_chat(said("hi"));
        log.leave_room();
        log.add_history(vec![said("hi"), said("there")]);
        let lines: Vec<_> = log.iter().map(|e| e.text.as_str()).collect();
        assert_eq!(lines, ["hi", "there"]);
    }

    #[test]
    fn leaving_a_room_keeps_only_errors() {
        let mut log = EventLog::new(5);
        log.push_chat(said("hi"));
        for (kind, text) in [
            (LogKind::Notice, "bob paused"),
            (LogKind::Motd, "Movie night"),
            (LogKind::Error, "You were removed from the room"),
        ] {
            log.push(kind, text.into());
        }
        log.leave_room();
        assert!(log.iter().all(|e| e.kind == LogKind::Error) && log.iter().count() == 1);
    }
}
