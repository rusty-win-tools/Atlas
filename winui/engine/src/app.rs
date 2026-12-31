use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Local, Utc};
use rusty_atlas_engine::{
    Activity, bytes,
    catalog::{Catalog, Coverage, Hit, PAGE, Query},
    copies::{self, Job, Status},
    volume::{self, Folder, Online},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    os::windows::ffi::OsStrExt,
    path::{Component, Path, Prefix},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
};

struct Running {
    progress: Arc<Mutex<String>>,
    stop: Arc<AtomicBool>,
    worker: JoinHandle<Result<String>>,
    changes_index: bool,
}

struct PendingSearch {
    stop: Arc<AtomicBool>,
    worker: JoinHandle<Result<Vec<Hit>>>,
}

#[derive(Default)]
pub struct Engine {
    catalog: Option<Arc<Catalog>>,
    online: Online,
    task: Option<Running>,
    closing: Arc<AtomicBool>,
    hits: Vec<Hit>,
    revision: u64,
    search: Option<PendingSearch>,
}

fn local_folder(text: &str) -> Result<Folder> {
    use windows_sys::Win32::{
        Storage::FileSystem::GetDriveTypeW,
        System::WindowsProgramming::{DRIVE_CDROM, DRIVE_FIXED, DRIVE_RAMDISK, DRIVE_REMOVABLE},
    };
    let path = Path::new(text);
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        bail!("Use an absolute local folder path.")
    };
    let Prefix::Disk(letter) = prefix.kind() else {
        bail!("Choose a local drive, not a device or share.")
    };
    ensure!(
        path.is_absolute()
            && text.encode_utf16().count() <= 4096
            && !text.chars().any(char::is_control)
            && !text.contains('/')
            && !text.split('\\').any(|part| matches!(part, "." | ".."))
            && volume::valid_relative(Path::new(&text[3..])),
        "Choose an absolute local path without streams or relative components."
    );
    let root = [letter as u16, 58, 92, 0];
    ensure!(
        matches!(
            unsafe { GetDriveTypeW(root.as_ptr()) },
            DRIVE_FIXED | DRIVE_REMOVABLE | DRIVE_RAMDISK | DRIVE_CDROM
        ),
        "Network and unavailable drives cannot be used."
    );
    let mut ancestors: Vec<_> = path.ancestors().collect();
    ancestors.reverse();
    for ancestor in ancestors {
        let meta = std::fs::symlink_metadata(ancestor)?;
        ensure!(
            meta.is_dir() && !volume::skipped(&meta),
            "Choose a local folder outside links, junctions or offline placeholders."
        );
    }
    Folder::select(path)
}

fn reviewed_folder(r: &Value) -> Result<Folder> {
    let folder = local_folder(r["path"].as_str().context("Choose a folder")?)?;
    ensure!(
        r["review"]["volume"] == json!(folder.volume)
            && r["review"]["relative"] == json!(folder.relative),
        "The reviewed volume or folder changed. Select it again."
    );
    Ok(folder)
}

fn date(seconds: i64) -> String {
    DateTime::from_timestamp(seconds, 0)
        .map(|time| {
            time.with_timezone(&Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_else(|| "Unknown".to_owned())
}

fn reveal(catalog: &Catalog, hit: &Hit) -> Result<()> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::{
        System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize},
        UI::Shell::{SHOpenFolderAndSelectItems, SHParseDisplayName},
    };
    let folder = catalog.source(hit)?;
    let mount = folder.volume.probe().context("Volume is offline")?;
    let entry = &hit.entry;
    let _guard = copies::open_file(&folder, &entry.path, entry.size, entry.written)?;
    let path = mount.path.join(folder.relative).join(&entry.path);
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    unsafe {
        ensure!(
            CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) >= 0,
            "Explorer unavailable"
        );
        let mut id = null_mut();
        let mut hr = SHParseDisplayName(wide.as_ptr(), null_mut(), &mut id, 0, null_mut());
        if hr >= 0 && !id.is_null() {
            hr = SHOpenFolderAndSelectItems(id, 0, null(), 0);
        }
        CoTaskMemFree(id.cast());
        CoUninitialize();
        ensure!(
            hr >= 0 && !id.is_null(),
            "Explorer could not reveal the selected file"
        );
    }
    Ok(())
}

impl Engine {
    fn database(&mut self) -> Result<Arc<Catalog>> {
        if let Some(db) = &self.catalog {
            return Ok(db.clone());
        }
        let db = Arc::new(Catalog::open(&crate::data_dir()?)?);
        self.catalog = Some(db.clone());
        Ok(db)
    }

    fn launch(
        &mut self,
        label: String,
        changes_index: bool,
        run: impl FnOnce(&mut Activity<'_>) -> Result<String> + Send + 'static,
    ) {
        let progress = Arc::new(Mutex::new(label));
        let stop = Arc::new(AtomicBool::new(false));
        let cancel = stop.clone();
        let output = progress.clone();
        let worker = thread::spawn(move || {
            let update = |msg| *output.lock().unwrap() = msg;
            run(&mut Activity::new(&cancel, &update))
        });
        self.task = Some(Running {
            progress,
            stop,
            worker,
            changes_index,
        });
    }

    fn copy(&mut self, db: Arc<Catalog>, mut job: Job) {
        let online = self.online.clone();
        let closing = self.closing.clone();
        self.launch(
            format!("Retrieving {}", job.entry.name()),
            false,
            move |work| {
                let message = match job.copy(&online, work) {
                    Ok(()) => {
                        job.status = Status::Complete(Utc::now().timestamp());
                        format!("Copied and verified {}", job.entry.name())
                    }
                    Err(_) if closing.load(Ordering::Relaxed) => return Ok("Copy paused".into()),
                    Err(_)
                        if work.check().is_ok()
                            && (job.source.volume.probe().is_none()
                                || job.destination.volume.probe().is_none()) =>
                    {
                        return Ok("Volume disconnected. Waiting for both volumes.".into());
                    }
                    Err(error) => {
                        job.status = Status::Failed(format!("{error:#}"));
                        db.save_job(&job)?;
                        return Err(error);
                    }
                };
                db.save_job(&job)?;
                Ok(message)
            },
        );
    }

    fn snapshot(&mut self, db: Arc<Catalog>, run_queue: bool) -> Result<Value> {
        let mut message = None;
        let mut error = None;
        let mut changed = false;
        if self
            .task
            .as_ref()
            .is_some_and(|job| job.worker.is_finished())
        {
            let task = self.task.take().context("Missing task")?;
            match task
                .worker
                .join()
                .map_err(|_| anyhow::anyhow!("Worker stopped unexpectedly"))?
            {
                Ok(result) => {
                    message = Some(result);
                    changed = task.changes_index;
                    if changed {
                        self.cancel_search();
                        self.hits.clear();
                    }
                }
                Err(e) => error = Some(format!("{e:#}")),
            }
        }
        if let Some(task) = &self.task {
            return Ok(json!({"busy":true,"progress":*task.progress.lock().unwrap()}));
        }
        let mut libraries = db.libraries()?;
        let jobs = db.jobs()?;
        let volumes: BTreeSet<_> = libraries
            .values()
            .map(|l| &l.folder.volume)
            .chain(
                jobs.iter()
                    .filter(|j| !matches!(j.status, Status::Complete(_)))
                    .flat_map(|j| [&j.source.volume, &j.destination.volume]),
            )
            .collect();
        let online: Online = volumes
            .into_iter()
            .filter_map(|v| v.probe().map(|mount| (v.clone(), mount)))
            .collect();
        if db.observe(&online, &self.online, Utc::now().timestamp())? {
            libraries = db.libraries()?;
        }
        let connections_changed = self.online != online;
        self.online = online;
        let volumes: Vec<_> = libraries.values().map(|l| json!({
            "id":l.id, "path":l.folder.display(&self.online), "title":l.folder.title(),
            "serial":l.folder.volume.short(), "guid":l.folder.volume.guid,
            "connected":self.online.contains_key(&l.folder.volume), "scanned":date(l.scanned),
            "seen":date(l.seen), "files":l.files, "size":bytes(l.bytes),"skipped":l.skipped,
            "verify":l.verify, "hashed":l.hashed,
        })).collect();
        let queue: Vec<_> = jobs.iter().rev().map(|job| {
            let (state, details) = match &job.status {
                Status::Complete(when) => ("Complete",date(*when)),
                Status::Waiting => ("Waiting",if !self.online.contains_key(&job.source.volume) {
                    "Waiting for source"
                } else if !self.online.contains_key(&job.destination.volume) {
                    "Waiting for destination"
                } else {"Ready"}.to_owned()),
                Status::Failed(msg) => ("Failed",msg.clone()),
            };
            json!({"id":job.id,"source":job.source.display(&self.online).join(&job.entry.path),
                "destination":job.destination.display(&self.online).join(job.entry.name()),
                "fromVolume":job.source.volume.short(),"toVolume":job.destination.volume.short(),
                "name":job.entry.name(),"size":bytes(job.entry.size),"state":state,"details":details})
        }).collect();
        if run_queue && let Some(job) = jobs.into_iter().find(|job| job.ready(&self.online)) {
            self.copy(db, job);
        }
        let progress = self
            .task
            .as_ref()
            .map(|t| t.progress.lock().unwrap().clone());
        Ok(
            json!({"volumes":volumes,"jobs":queue,"busy":self.task.is_some(),"progress":progress,
            "changed":changed,"connectionsChanged":connections_changed,"message":message,"error":error}),
        )
    }

    fn cancel_search(&mut self) {
        if let Some(search) = self.search.take() {
            search.stop.store(true, Ordering::Relaxed);
            let _ = search.worker.join();
        }
    }

    fn begin_search(&mut self, db: Arc<Catalog>, r: &Value) -> Result<Value> {
        let query = Query {
            text: r["query"].as_str().unwrap_or("").to_owned(),
            library: r["library"].as_u64(),
            coverage: match r["coverage"].as_str() {
                Some("No other known") => Some(Coverage::Alone),
                Some("Size only") => Some(Coverage::Possible),
                Some("Hash match") => Some(Coverage::Matched),
                _ => None,
            },
            after: r["after"]
                .as_array()
                .map(|_| serde_json::from_value(r["after"].clone()))
                .transpose()?,
        };
        self.cancel_search();
        self.hits.clear();
        self.revision += 1;
        let stop = Arc::new(AtomicBool::new(false));
        let stale = stop.clone();
        let worker = thread::Builder::new()
            .name("Catalog search".into())
            .spawn(move || db.search(&query, || stale.load(Ordering::Relaxed)))?;
        self.search = Some(PendingSearch { stop, worker });
        Ok(json!({"revision":self.revision}))
    }

    fn results(&mut self, db: &Catalog, r: &Value) -> Result<Value> {
        if r["revision"].as_u64() != Some(self.revision) || self.search.is_none() {
            return Ok(json!({"stale":true}));
        }
        if self
            .search
            .as_ref()
            .is_some_and(|s| !s.worker.is_finished())
        {
            return Ok(json!({"pending":true}));
        }
        let mut hits = self
            .search
            .take()
            .context("No active search")?
            .worker
            .join()
            .map_err(|_| anyhow::anyhow!("Catalog search stopped unexpectedly"))??;
        let more = hits.len() > PAGE;
        hits.truncate(PAGE);
        let libraries = db.libraries()?;
        let mut rows = vec![];
        for hit in &hits {
            let library = libraries
                .get(&hit.library)
                .context("Catalog changed. Search again.")?;
            let entry = &hit.entry;
            let hash = entry.hash.map(|digest| {
                digest
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect::<String>()
            });
            rows.push(json!({
                "library":hit.library,"relative":entry.path,"name":entry.name(),
                "path":library.folder.display(&self.online).join(&entry.path),
                "size":bytes(entry.size),"volume":library.folder.title(),"coverage":hit.coverage.label(),
                "connected":self.online.contains_key(&library.folder.volume),"seen":date(library.seen),
                "serial":library.folder.volume.short(),
                "modified":date((entry.written/10_000_000) as i64 - 11_644_473_600),"hash":hash,
            }));
        }
        self.hits = hits;
        Ok(json!({"rows":rows, "more":more, "revision":self.revision}))
    }

    fn selected(&self, r: &Value) -> Result<Hit> {
        ensure!(
            r["revision"].as_u64() == Some(self.revision),
            "Results changed. Select the file again."
        );
        self.hits
            .iter()
            .find(|hit| {
                Some(hit.library) == r["library"].as_u64()
                    && Some(hit.entry.path.as_str()) == r["relative"].as_str()
            })
            .cloned()
            .context("File is no longer in the current results")
    }

    pub fn handle(&mut self, r: &Value) -> Result<Value> {
        let db = self.database()?;
        let op = r["op"].as_str().context("A command is required")?;
        match op {
            "status" => return self.snapshot(db, r["runQueue"] == true),
            "search" => return self.begin_search(db, r),
            "results" => return self.results(&db, r),
            "checkFolder" => {
                let paths = r["paths"].as_array().context("Choose one folder.")?;
                ensure!(
                    paths.len() == 1,
                    "Choose one folder or drive to review at a time."
                );
                let path = paths[0].as_str().context("Choose a local folder.")?;
                let folder = local_folder(path)?;
                db.check_user_folder(&folder.stable()?)?;
                let existing = db.libraries()?.into_values().find(|library| {
                    library.folder.volume == folder.volume
                        && library.folder.relative == folder.relative
                });
                return Ok(
                    json!({"path":path,"volume":folder.volume,"relative":folder.relative,"title":folder.title(),
                    "existing":existing.as_ref().map(|v|v.id),"verify":existing.is_some_and(|v|v.verify)}),
                );
            }
            "stop" => {
                if let Some(task) = &self.task {
                    task.stop.store(true, Ordering::Relaxed);
                }
                return Ok(json!(true));
            }
            "reveal" => {
                ensure!(
                    self.task.is_none(),
                    "Wait for the current operation to finish."
                );
                reveal(&db, &self.selected(r)?)?;
                return Ok(json!(true));
            }
            _ => {}
        }
        ensure!(
            self.task.is_none(),
            "Wait for the current operation or stop it first."
        );
        ensure!(r["confirmed"] == true, "Review and confirm this operation");
        let id = || r["id"].as_u64().context("Select a record");
        match op {
            "scan" | "rescan" => {
                let folder = reviewed_folder(r)?;
                let replace = (op == "rescan").then(id).transpose()?;
                ensure!(
                    r["review"]["existing"] == json!(replace),
                    "Review the snapshot again."
                );
                let verify = r["verify"] == true;
                self.launch("Preparing catalog…".to_owned(), true, move |work| {
                    let library = db.scan(folder, replace, verify, work)?;
                    Ok(format!(
                        "Cataloged {} files · {} skipped · {} fingerprints",
                        library.files, library.skipped, library.hashed
                    ))
                });
            }
            "forget" => {
                let id = id()?;
                self.launch("Removing snapshot…".into(), true, move |work| {
                    db.forget(id, work)?;
                    Ok("Snapshot removed. No source files changed.".into())
                });
            }
            "queue" => db.queue(self.selected(r)?, reviewed_folder(r)?)?,
            "retry" => {
                let id = id()?;
                let mut job = db
                    .jobs()?
                    .into_iter()
                    .find(|job| job.id == id)
                    .context("Retrieval missing")?;
                ensure!(
                    matches!(job.status, Status::Failed(_)),
                    "Only failed retrievals can be retried"
                );
                job.status = Status::Waiting;
                db.save_job(&job)?;
            }
            "remove" => db.remove_job(id()?)?,
            _ => bail!("Unknown Atlas command"),
        }
        Ok(json!(true))
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.closing.store(true, Ordering::Relaxed);
        self.cancel_search();
        if let Some(task) = self.task.take() {
            task.stop.store(true, Ordering::Relaxed);
            let _ = task.worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn isolated(dir: &Path) -> Result<Engine> {
        let mut engine = Engine::default();
        engine.catalog = Some(Arc::new(Catalog::open(dir)?));
        Ok(engine)
    }

    fn settle(engine: &mut Engine) -> Result<Value> {
        while engine
            .task
            .as_ref()
            .is_some_and(|task| !task.worker.is_finished())
        {
            thread::yield_now();
        }

        engine.handle(&json!({"op":"status"}))
    }

    fn search(engine: &mut Engine, request: Value) -> Result<Value> {
        let page = engine.handle(&request)?;
        while engine
            .search
            .as_ref()
            .is_some_and(|s| !s.worker.is_finished())
        {
            thread::yield_now();
        }
        engine.handle(&json!({"op":"results","revision":page["revision"]}))
    }

    #[test]
    fn confirmed_queue_survives_restart_verifies_and_refuses_collision() -> Result<()> {
        let dir = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
        let db = dir.path().join("storage");
        let source = dir.path().join("source");
        let target = dir.path().join("target");
        for path in [&source, &target, &db] {
            fs::create_dir(path)?;
        }
        fs::write(source.join("file.txt"), "payload")?;
        let mut engine = isolated(&db)?;
        let review = engine.handle(&json!({"op":"checkFolder","paths":[source]}))?;
        engine.handle(
            &json!({"op":"scan","confirmed":true,"path":source,"verify":true,"review":review}),
        )?;
        let state = settle(&mut engine)?;
        assert_eq!(state["volumes"][0]["hashed"], 1);
        let data = search(&mut engine, json!({"op":"search","query":"FILE"}))?;
        let destination = engine.handle(&json!({"op":"checkFolder","paths":[target]}))?;
        let mut queue = json!({"op":"queue","revision":data["revision"],"library":data["rows"][0]["library"],
            "relative":"file.txt","path":target,"review":destination});
        assert!(engine.handle(&queue).is_err());
        queue["confirmed"] = json!(true);
        engine.handle(&queue)?;
        drop(engine);
        let mut engine = isolated(&db)?;
        engine.handle(&json!({"op":"status","runQueue":true}))?;
        assert_eq!(settle(&mut engine)?["jobs"][0]["state"], "Complete");
        assert_eq!(fs::read(target.join("file.txt"))?, b"payload");
        fs::write(target.join("file.txt"), "keep")?;
        search(&mut engine, json!({"op":"search"}))?;
        engine.handle(&queue)?;
        engine.handle(&json!({"op":"status","runQueue":true}))?;
        assert_eq!(settle(&mut engine)?["jobs"][0]["state"], "Failed");
        assert_eq!(fs::read(target.join("file.txt"))?, b"keep");
        Ok(())
    }

    #[test]
    fn metadata_search_survives_missing_source_and_forget_only_removes_index() -> Result<()> {
        let dir = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
        let db = dir.path().join("storage");
        let folder = dir.path().join("files");
        fs::create_dir(&db)?;
        fs::create_dir(&folder)?;
        fs::write(folder.join("keep"), "safe")?;
        let mut engine = isolated(&db)?;
        let review = engine.handle(&json!({"op":"checkFolder","paths":[folder]}))?;
        engine.handle(&json!({"op":"scan","confirmed":true,"path":folder,"review":review}))?;
        let state = settle(&mut engine)?;
        let moved = dir.path().join("detached");
        fs::rename(&folder, &moved)?;
        let data = search(&mut engine, json!({"op":"search"}))?;
        assert_eq!(data["rows"][0]["name"], "keep");
        engine.handle(&json!({"op":"forget","confirmed":true,"id":state["volumes"][0]["id"]}))?;
        assert_eq!(settle(&mut engine)?["volumes"], json!([]));
        assert_eq!(fs::read(moved.join("keep"))?, b"safe");
        Ok(())
    }

    #[test]
    fn review_binds_folder_identity_and_superseded_searches_cannot_supply_results() -> Result<()> {
        let dir = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
        let db = dir.path().join("db");
        let folder = dir.path().join("catalog");
        let other = dir.path().join("other");
        for root in [&db, &folder, &other] {
            fs::create_dir(root)?;
        }
        fs::write(folder.join("draft.txt"), b"one")?;
        let mut engine = isolated(&db)?;
        for paths in [
            json!([]),
            json!([db]),
            json!([folder.join("draft.txt")]),
            json!([r"\\host\share"]),
            json!([folder, other]),
        ] {
            assert!(
                engine
                    .handle(&json!({"op":"checkFolder","paths":paths}))
                    .is_err()
            );
        }
        let review = engine.handle(&json!({"op":"checkFolder","paths":[folder]}))?;
        assert!(review["existing"].is_null());
        assert!(
            engine
                .handle(&json!({"op":"scan","confirmed":true,"review":review,"path":other}))
                .is_err()
        );
        engine.handle(&json!({"op":"scan","confirmed":true,"review":review,"path":folder}))?;
        let state = settle(&mut engine)?;
        let repeat = engine.handle(&json!({"op":"checkFolder","paths":[folder]}))?;
        assert_eq!(repeat["existing"], state["volumes"][0]["id"]);
        let old = engine.handle(&json!({"op":"search","query":"not present"}))?;
        let current = search(&mut engine, json!({"op":"search","query":"draft"}))?;
        assert_eq!(current["rows"][0]["connected"], true);
        let late = engine.handle(&json!({"op":"results","revision":old["revision"]}))?;
        assert_eq!(late["stale"], true);
        assert!(
            engine
                .handle(
                    &json!({"op":"queue","confirmed":true,"library":repeat["existing"],
            "relative":"draft.txt","revision":current["revision"],"review":review,"path":other})
                )
                .is_err()
        );
        assert!(!other.join("draft.txt").exists());
        Ok(())
    }
}
