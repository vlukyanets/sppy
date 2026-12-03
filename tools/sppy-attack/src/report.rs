//! What an attack found, printed as it goes.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// The target held.
    Ok,
    /// The target gave way: a weakness.
    Weak,
    /// Nothing to judge (the attack could not run, or this is how it is set up).
    Info,
}

pub struct Report {
    pub name: &'static str,
    pub verdict: Verdict,
    pub summary: String,
}

impl Report {
    pub fn new(name: &'static str, what: &str) -> Report {
        println!("\n== {name}: {what}");
        Report { name, verdict: Verdict::Info, summary: String::new() }
    }

    pub fn line(&mut self, text: impl AsRef<str>) {
        println!("   {}", text.as_ref());
    }

    fn verdict(&mut self, verdict: Verdict, text: impl Into<String>) {
        self.verdict = verdict;
        self.summary = text.into();
        let tag = match verdict {
            Verdict::Ok => "OK  ",
            Verdict::Weak => "WEAK",
            Verdict::Info => "INFO",
        };
        println!("   [{tag}] {}", self.summary);
    }

    pub fn ok(&mut self, text: impl Into<String>) {
        self.verdict(Verdict::Ok, text);
    }

    pub fn weak(&mut self, text: impl Into<String>) {
        self.verdict(Verdict::Weak, text);
    }

    pub fn info(&mut self, text: impl Into<String>) {
        self.verdict(Verdict::Info, text);
    }
}
