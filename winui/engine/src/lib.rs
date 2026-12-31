//! Shared catalog and retrieval logic. The two presentation helpers stay UI independent.
// `--all-targets` also requests a lib test harness even with test=false. Use the
// engine's integration tests, not the classic window-dependent test module.
#![cfg(not(test))]

use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

pub mod catalog {
    use crate as pulse_ui;
    include!(r"..\..\..\src\catalog.rs");
}
pub mod copies {
    use crate as pulse_ui;
    include!(r"..\..\..\src\copies.rs");
}
#[path = r"..\..\..\src\volume.rs"]
pub mod volume;

pub fn bytes(value: u64) -> String {
    let mut amount = value as f64;
    for suffix in ["B", "KiB", "MiB", "GiB", "TiB", "PiB"] {
        if amount < 1024.0 {
            return if suffix == "B" {
                format!("{value} B")
            } else {
                format!("{amount:.1} {suffix}")
            };
        }
        amount /= 1024.0;
    }
    format!("{amount:.1} EiB")
}

pub struct TextFilter {
    query: String,
    lowercase: String,
}

impl TextFilter {
    pub fn new(query: &str) -> Self {
        Self {
            query: query.to_lowercase(),
            lowercase: String::new(),
        }
    }

    pub fn matches(&mut self, path: &str) -> bool {
        if self.query.is_empty() {
            return true;
        }
        self.lowercase.clear();
        self.lowercase
            .extend(path.chars().flat_map(char::to_lowercase));
        self.lowercase.contains(&self.query)
    }
}

pub struct Activity<'a> {
    stop: &'a AtomicBool,
    update: &'a dyn Fn(String),
    next: Instant,
}

impl<'a> Activity<'a> {
    pub fn new(stop: &'a AtomicBool, update: &'a dyn Fn(String)) -> Self {
        Self {
            stop,
            update,
            next: Instant::now(),
        }
    }

    pub fn check(&self) -> anyhow::Result<()> {
        anyhow::ensure!(!self.stop.load(Ordering::Relaxed), "Operation stopped");
        Ok(())
    }

    pub fn report(&mut self, text: impl FnOnce() -> String) -> anyhow::Result<()> {
        self.check()?;
        if Instant::now() >= self.next {
            (self.update)(text());
            self.next = Instant::now() + Duration::from_millis(140);
        }
        Ok(())
    }
}
