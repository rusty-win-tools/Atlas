#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod catalog;
mod copies;
mod volume;
mod worker;

use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

struct Activity<'a> {
    cancel: &'a AtomicBool,
    notify: &'a dyn Fn(String),
    next: Instant,
}

impl<'a> Activity<'a> {
    fn new(cancel: &'a AtomicBool, notify: &'a dyn Fn(String)) -> Self {
        Self {
            cancel,
            notify,
            next: Instant::now(),
        }
    }

    fn check(&self) -> anyhow::Result<()> {
        anyhow::ensure!(!self.cancel.load(Ordering::Relaxed), "Operation stopped");
        Ok(())
    }

    fn report(&mut self, status: impl FnOnce() -> String) -> anyhow::Result<()> {
        self.check()?;
        if Instant::now() >= self.next {
            (self.notify)(status());
            self.next = Instant::now() + Duration::from_millis(150);
        }
        Ok(())
    }
}

fn main() {
    pulse_ui::run("Atlas", app::Atlas::new);
}
