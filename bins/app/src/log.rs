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
    pub text: String,
    pub count: u32,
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
    capacity: usize,
}

impl EventLog {
    pub fn new(capacity: usize) -> Self {
        EventLog { entries: VecDeque::new(), capacity }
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
        self.entries.push_back(Entry { kind, text, count: 1 });
        while self.entries.len() > self.capacity {
            self.entries.pop_front();
        }
    }

    /// The chat so far, received on joining. It goes before everything else; what the log
    /// already has of it (joined the same room again) is not added twice.
    pub fn add_history(&mut self, history: Vec<String>) {
        let shown: Vec<&str> = self
            .entries
            .iter()
            .filter(|e| e.kind == LogKind::Chat)
            .map(|e| e.text.as_str())
            .collect();
        if shown.is_empty() {
            let room = self.capacity.saturating_sub(self.entries.len());
            for text in history.into_iter().rev().take(room) {
                self.entries.push_front(Entry { kind: LogKind::Chat, text, count: 1 });
            }
            return;
        }
        // The history begins with the last lines shown: the rest was said meanwhile.
        let known = (0..=shown.len().min(history.len()))
            .rev()
            .find(|n| shown[shown.len() - n..].iter().eq(history[..*n].iter()))
            .unwrap_or(0);
        for text in history.into_iter().skip(known) {
            self.push(LogKind::Chat, text);
        }
    }

    /// Out of the room: what was said and done there is not the next one's. Errors stay,
    /// they may tell why.
    pub fn leave_room(&mut self) {
        self.entries.retain(|e| e.kind == LogKind::Error);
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

    #[test]
    fn repeated_notices_collapse() {
        let mut log = EventLog::new(10);
        for _ in 0..10 {
            log.push(LogKind::Notice, "Yaroslav resumed".into());
        }
        log.push(LogKind::Chat, "bob: hi".into());
        log.push(LogKind::Notice, "Yaroslav resumed".into());
        let lines: Vec<String> = log.iter().map(|e| e.display()).collect();
        assert_eq!(lines, vec!["Yaroslav resumed ×10", "bob: hi", "Yaroslav resumed"]);
    }

    #[test]
    fn chat_lines_never_collapse() {
        let mut log = EventLog::new(10);
        log.push(LogKind::Chat, "bob: lol".into());
        log.push(LogKind::Chat, "bob: lol".into());
        assert_eq!(log.iter().count(), 2);
    }

    #[test]
    fn capacity_and_history() {
        let mut log = EventLog::new(3);
        for i in 0..5 {
            log.push(LogKind::Error, format!("m{i}"));
        }
        log.add_history(vec!["old".into()]);
        let lines: Vec<String> = log.iter().map(|e| e.display()).collect();
        assert_eq!(lines, vec!["m2", "m3", "m4"], "the log is full: older history is dropped");
        assert_eq!(log.last_notice(), None);
    }

    #[test]
    fn history_goes_first_and_is_added_once() {
        let mut log = EventLog::new(5);
        log.push(LogKind::Notice, "bob joined".into());
        let history = |lines: &[&str]| lines.iter().map(|l| (*l).to_owned()).collect::<Vec<_>>();
        log.add_history(history(&["a", "b"]));
        let lines = |log: &EventLog| log.iter().map(|e| e.text.clone()).collect::<Vec<_>>();
        assert_eq!(lines(&log), ["a", "b", "bob joined"]);
        log.add_history(history(&["b", "c"]));
        assert_eq!(lines(&log), ["a", "b", "bob joined", "c"]);
        log.add_history(history(&["b", "c"]));
        log.add_history(Vec::new());
        assert_eq!(lines(&log), ["a", "b", "bob joined", "c"]);
    }

    #[test]
    fn leaving_a_room_keeps_only_errors() {
        let mut log = EventLog::new(5);
        for (kind, text) in [
            (LogKind::Chat, "bob: hi"),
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
