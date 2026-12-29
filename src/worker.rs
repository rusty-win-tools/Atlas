use crate::{
    Activity,
    catalog::{Catalog, Hit, Libraries, Query},
    copies::{self, Job, Status},
    volume::{Folder, Online},
};
use anyhow::{Context, Result, ensure};
use chrono::Utc;
use pulse_ui::{Latest, egui};
use std::{
    collections::BTreeSet,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    thread,
    time::Duration,
};

pub enum Command {
    Scan(PathBuf, bool),
    Rescan(u64, bool),
    Forget(u64),
    Queue(Hit, PathBuf),
    Retry(u64),
    Remove(u64),
    Reveal(Hit),
    Refresh,
    Stop,
}

#[derive(Default, PartialEq, Eq)]
pub struct Snapshot {
    pub libraries: Libraries,
    pub online: Online,
    pub jobs: Vec<Job>,
}

pub enum Event {
    Snapshot(Arc<Snapshot>),
    Results(u64, Result<Vec<Hit>, String>),
    Started(String),
    Finished(Result<String, String>, bool),
    Fatal(String),
}

struct Signals {
    ctx: egui::Context,
    events: Sender<Event>,
    progress: Arc<Latest<String>>,
    query_id: AtomicU64,
    cancel: AtomicBool,
    stop: AtomicBool,
}

impl Signals {
    fn post(&self, event: Event) {
        let _ = self.events.send(event);
        self.ctx.request_repaint();
    }

    fn begin(&self, message: &str) {
        self.cancel.store(false, Relaxed);
        if self.stop.load(Relaxed) {
            self.cancel.store(true, Relaxed);
        }
        self.progress.take();
        self.post(Event::Started(message.to_owned()));
    }
}

pub struct Worker {
    pub events: Receiver<Event>,
    commands: Sender<Command>,
    requests: Sender<(u64, Query)>,
    signals: Arc<Signals>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Worker {
    pub fn spawn(path: PathBuf, ctx: &egui::Context) -> Self {
        let (commands, inbox) = mpsc::channel();
        let (requests, searches) = mpsc::channel();
        let (tx, events) = mpsc::channel();
        let signals = Arc::new(Signals {
            ctx: ctx.clone(),
            events: tx,
            progress: Latest::new(ctx),
            query_id: AtomicU64::new(0),
            cancel: AtomicBool::new(false),
            stop: AtomicBool::new(false),
        });
        let output = signals.clone();
        let handle = thread::spawn(move || {
            let result = Catalog::open(&path).and_then(|catalog| {
                thread::scope(|scope| {
                    scope.spawn(|| run_search(&catalog, searches, &output));
                    let result = run(&catalog, inbox, &output);
                    output.stop.store(true, Relaxed);
                    result
                })
            });
            if let Err(e) = result {
                output.post(Event::Fatal(format!("Catalog unavailable: {e:#}")));
            }
        });
        Self {
            events,
            commands,
            requests,
            signals,
            handle: Some(handle),
        }
    }

    pub fn send(&self, command: Command) {
        let _ = self.commands.send(command);
    }

    pub fn search(&self, query: Query) -> u64 {
        let id = self.signals.query_id.fetch_add(1, Relaxed) + 1;
        let _ = self.requests.send((id, query));
        id
    }

    pub fn progress(&self) -> Option<String> {
        self.signals.progress.take()
    }

    pub fn cancel(&self) {
        self.signals.cancel.store(true, Relaxed);
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.signals.stop.store(true, Relaxed);
        self.cancel();
        self.send(Command::Stop);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn run_search(catalog: &Catalog, queries: Receiver<(u64, Query)>, output: &Signals) {
    while !output.stop.load(Relaxed) {
        let (id, query) = match queries.recv_timeout(Duration::from_millis(200)) {
            Ok(request) => request,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        let stale = || output.query_id.load(Relaxed) != id || output.stop.load(Relaxed);
        if !stale() {
            let results = catalog.search(&query, stale).map_err(|e| format!("{e:#}"));
            if !stale() {
                output.post(Event::Results(id, results));
            }
        }
    }
}

fn snapshot(catalog: &Catalog, previous: &Online) -> Result<Snapshot> {
    let mut libraries = catalog.libraries()?;
    let jobs = catalog.jobs()?;
    let volumes: BTreeSet<_> = libraries
        .values()
        .map(|v| &v.folder.volume)
        .chain(
            jobs.iter()
                .filter(|j| !matches!(j.status, Status::Complete(_)))
                .flat_map(|j| [&j.source.volume, &j.destination.volume]),
        )
        .collect();
    let online = volumes
        .into_iter()
        .filter_map(|v| v.probe().map(|m| (v.clone(), m)))
        .collect();
    if catalog.observe(&online, previous, Utc::now().timestamp())? {
        libraries = catalog.libraries()?;
    }
    Ok(Snapshot {
        libraries,
        online,
        jobs,
    })
}

fn run(catalog: &Catalog, inbox: Receiver<Command>, output: &Signals) -> Result<()> {
    let mut previous = Arc::new(Snapshot::default());
    let mut initial = true;
    let notify = |msg| output.progress.post(msg);
    while !output.stop.load(Relaxed) {
        let view = snapshot(catalog, &previous.online)?;
        if initial || view != *previous {
            previous = Arc::new(view);
            output.post(Event::Snapshot(previous.clone()));
            initial = false;
        }
        let job = previous
            .jobs
            .iter()
            .find(|j| j.ready(&previous.online))
            .cloned();
        let wait = if job.is_some() {
            Duration::ZERO
        } else {
            Duration::from_secs(4)
        };
        let command = match inbox.recv_timeout(wait) {
            Ok(Command::Stop) | Err(RecvTimeoutError::Disconnected) => break,
            Ok(command) => Some(command),
            Err(RecvTimeoutError::Timeout) => None,
        };
        if output.stop.load(Relaxed) {
            break;
        }
        let mut work = Activity::new(&output.cancel, &notify);
        if let Some(command) = command {
            output.begin("Updating catalog…");
            let reindex = matches!(
                command,
                Command::Scan(..) | Command::Rescan(..) | Command::Forget(_)
            );
            let result = execute(catalog, command, &mut work).map_err(|e| format!("{e:#}"));
            output.post(Event::Finished(result, reindex));
        } else if let Some(mut job) = job {
            output.begin(&format!("Retrieving {}", job.entry.name()));
            let outcome = match job.copy(&previous.online, &mut work) {
                Ok(()) => {
                    job.status = Status::Complete(Utc::now().timestamp());
                    Ok(format!("Copied and checked {}", job.entry.name()))
                }
                Err(_) if output.stop.load(Relaxed) => break,
                Err(_)
                    if !output.cancel.load(Relaxed)
                        && (job.source.volume.probe().is_none()
                            || job.destination.volume.probe().is_none()) =>
                {
                    Ok("Copy interrupted. Waiting for both volumes.".into())
                }
                Err(error) => {
                    job.status = Status::Failed(format!("{error:#}"));
                    Err(format!("{}: {error:#}", job.entry.name()))
                }
            };
            catalog.save_job(&job)?;
            output.post(Event::Finished(outcome, false));
        }
    }
    Ok(())
}

fn execute(catalog: &Catalog, command: Command, work: &mut Activity<'_>) -> Result<String> {
    match command {
        Command::Scan(path, verify) => {
            let folder = Folder::select(&path)?;
            let root = catalog.scan(folder, None, verify, work)?;
            Ok(format!(
                "Cataloged {} files · {} skipped",
                root.files, root.skipped
            ))
        }
        Command::Rescan(id, verify) => {
            let root = catalog
                .libraries()?
                .remove(&id)
                .context("Catalog missing")?;
            let root = catalog.scan(root.folder, Some(id), verify, work)?;
            Ok(format!(
                "Updated {} files · {} skipped",
                root.files, root.skipped
            ))
        }
        Command::Forget(id) => {
            catalog.forget(id, work)?;
            Ok("Removed snapshot. Original files are unchanged.".into())
        }
        Command::Queue(hit, path) => {
            catalog.queue(hit, Folder::select(&path)?)?;
            Ok("Queued. Copy starts when both volumes are connected.".into())
        }
        Command::Retry(id) => {
            let mut job = catalog
                .jobs()?
                .into_iter()
                .find(|j| j.id == id)
                .context("Job missing")?;
            ensure!(
                matches!(job.status, Status::Failed(_)),
                "Only failed retrievals can be retried"
            );
            job.status = Status::Waiting;
            catalog.save_job(&job)?;
            Ok("Retrieval requeued".into())
        }
        Command::Remove(id) => {
            catalog.remove_job(id)?;
            Ok("Removed from queue. Files are unchanged.".into())
        }
        Command::Reveal(hit) => {
            let folder = catalog.source(&hit)?;
            let mount = folder.volume.probe().context("Volume offline")?;
            let entry = hit.entry;
            let _file = copies::open_file(&folder, &entry.path, entry.size, entry.written)?;
            pulse_ui::native::reveal(&mount.path.join(folder.relative).join(entry.path))?;
            Ok("Opened in File Explorer".into())
        }
        Command::Refresh => Ok("Rechecking known volumes…".into()),
        Command::Stop => unreachable!(),
    }
}
