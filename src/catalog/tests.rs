use super::*;
use crate::volume::Volume;
use std::sync::atomic::{AtomicBool, Ordering};

struct Fixture {
    _temp: tempfile::TempDir,
    db: PathBuf,
    source: PathBuf,
    target: PathBuf,
}

impl Fixture {
    fn new() -> Result<Self> {
        let root = tempfile::Builder::new()
            .prefix("atlas-test-")
            .tempdir_in(std::env::current_dir()?)?;
        let db = root.path().join("catalog");
        let source = root.path().join("source");
        let target = root.path().join("target");
        for dir in [&db, &source, &target] {
            fs::create_dir(dir)?;
        }
        Ok(Self {
            _temp: root,
            db,
            source,
            target,
        })
    }
}

fn task() -> Activity<'static> {
    static CANCEL: AtomicBool = AtomicBool::new(false);
    Activity::new(&CANCEL, &|_| {})
}

#[test]
fn real_identity_survives_mount_change_but_rejects_another_serial() -> Result<()> {
    let f = Fixture::new()?;
    let catalog = Catalog::open(&f.db)?;
    let folder = Folder::select(&f.source)?;
    let selected = catalog.scan(folder.clone(), None, false, &mut task())?;
    let volume = folder.volume.clone();
    let actual = volume.probe().context("Test volume unavailable")?;
    let mut other = folder.clone();
    other.volume.serial ^= 1;
    assert_eq!(other.volume.probe(), None);
    assert!(other.open().is_err());
    let mut renamed = actual.clone();
    renamed.path = PathBuf::from("changed-mount");
    let new_mount = Online::from([(volume.clone(), renamed.clone())]);
    let now = selected.seen + 10;
    catalog.observe(&new_mount, &Online::new(), now)?;
    let remounted = catalog.libraries()?.remove(&selected.id).unwrap();
    assert_eq!(
        remounted.folder.display(&new_mount),
        renamed.path.join(&folder.relative)
    );
    assert_eq!(remounted.folder.stable()?, folder.stable()?);
    let impostor = Online::from([(other.volume, actual)]);
    catalog.observe(&impostor, &new_mount, now + 1)?;
    catalog.observe(&impostor, &impostor, now + 100)?;
    assert_eq!(catalog.libraries()?[&selected.id].seen, now);
    Ok(())
}

#[test]
fn persistent_paged_search_and_cancelled_rescan_keep_the_last_snapshot() -> Result<()> {
    let f = Fixture::new()?;
    let dir = f.source.join("nested");
    fs::create_dir(&dir)?;
    for n in 0..(PAGE + 3) {
        fs::write(dir.join(format!("Été {n:03}.txt")), b"test")?;
    }
    let folder = Folder::select(&f.source)?;
    let catalog = Catalog::open(&f.db)?;
    let library = catalog.scan(folder.clone(), None, false, &mut task())?;
    drop(catalog);
    fs::remove_dir_all(&dir)?;
    let catalog = Catalog::open(&f.db)?;
    let mut query = Query {
        text: "NESTED\\éTÉ".into(),
        ..Default::default()
    };
    let page = catalog.search(&query, || false)?;
    assert_eq!(page.len(), PAGE + 1);
    query.after = Some((library.id, page[PAGE - 1].entry.path.clone()));
    assert_eq!(catalog.search(&query, || false)?.len(), 3);
    let cancel = AtomicBool::new(false);
    let abort = |_: String| cancel.store(true, Ordering::Relaxed);
    let mut work = Activity::new(&cancel, &abort);
    assert!(
        catalog
            .scan(folder.clone(), Some(library.id), false, &mut work)
            .is_err()
    );
    assert_eq!(catalog.search(&query, || false)?.len(), 3);
    catalog.scan(folder, Some(library.id), false, &mut task())?;
    assert!(catalog.search(&Query::default(), || false)?.is_empty());
    Ok(())
}

#[test]
fn coverage_distinguishes_equal_sizes_hashes_and_same_volume_duplicates() -> Result<()> {
    let f = Fixture::new()?;
    for (name, a, b) in [("a", "same", "same"), ("b", "hello", "world")] {
        fs::write(f.source.join(name), a)?;
        fs::write(f.target.join(name), b)?;
    }
    let catalog = Catalog::open(&f.db)?;
    let one = catalog.scan(Folder::select(&f.source)?, None, true, &mut task())?;
    let mut two = catalog.scan(Folder::select(&f.target)?, None, true, &mut task())?;
    assert_eq!(one.hashed, 2);
    let results = || {
        catalog.search(
            &Query {
                library: Some(one.id),
                ..Default::default()
            },
            || false,
        )
    };
    assert!(results()?.iter().all(|h| h.coverage == Coverage::Alone));
    // Give the second snapshot a distinct synthetic volume, without touching OS mounts.
    let other = Volume {
        guid: "another-volume".into(),
        serial: !one.folder.volume.serial,
    };
    let change_volume = |library: &mut Library| -> Result<()> {
        library.folder.volume = other.clone();
        let tx = catalog.db.begin_write()?;
        put_library(&tx, library)?;
        tx.commit()?;
        Ok(())
    };
    change_volume(&mut two)?;
    let hits = results()?;
    assert_eq!(hits[0].coverage, Coverage::Matched);
    assert_eq!(hits[1].coverage, Coverage::Alone);
    catalog.forget(two.id, &mut task())?;
    let mut metadata_only = catalog.scan(Folder::select(&f.target)?, None, false, &mut task())?;
    change_volume(&mut metadata_only)?;
    assert!(results()?.iter().all(|h| h.coverage == Coverage::Possible));
    Ok(())
}

#[test]
fn persisted_retrieval_requires_both_volumes_validates_contents_and_never_clobbers() -> Result<()> {
    let f = Fixture::new()?;
    let path = f.source.join("notes.txt");
    let out = f.target.join("notes.txt");
    fs::write(&path, "original")?;
    let folder = Folder::select(&f.source)?;
    let catalog = Catalog::open(&f.db)?;
    catalog.scan(folder.clone(), None, true, &mut task())?;
    let hit = catalog.search(&Query::default(), || false)?.remove(0);
    catalog.queue(hit, Folder::select(&f.target)?)?;
    drop(catalog);
    let catalog = Catalog::open(&f.db)?;
    let job = catalog.jobs()?.remove(0);
    let mut changed = folder.last.clone();
    changed.path = PathBuf::from("different-letter");
    let online = Online::from([(folder.volume.clone(), changed)]);
    let mut wrong = job.clone();
    wrong.source.volume.serial ^= 1;
    assert!(!wrong.ready(&online));
    wrong = job.clone();
    wrong.destination.volume.serial ^= 1;
    assert!(!wrong.ready(&online));
    assert!(job.copy(&Online::new(), &mut task()).is_err());
    for path in ["..\\escape.txt", "name.txt:stream"] {
        let mut invalid = job.clone();
        invalid.entry.path = path.into();
        assert!(invalid.copy(&online, &mut task()).is_err());
    }
    wrong = job.clone();
    wrong.entry.hash = Some([1; 32]);
    assert!(wrong.copy(&online, &mut task()).is_err());
    assert_eq!(fs::read_dir(&f.target)?.count(), 0);
    let canceled = AtomicBool::new(false);
    let late_collision = |_: String| fs::write(&out, "new arrival").unwrap();
    assert!(
        job.copy(&online, &mut Activity::new(&canceled, &late_collision))
            .is_err()
    );
    assert_eq!(fs::read_to_string(&out)?, "new arrival");
    assert_eq!(fs::read_dir(&f.target)?.count(), 1);
    fs::remove_file(&out)?;
    job.copy(&online, &mut task())?;
    assert_eq!(fs::read_to_string(&out)?, "original");
    fs::write(&out, "leave this alone")?;
    assert!(job.copy(&online, &mut task()).is_err());
    assert_eq!(fs::read_to_string(&out)?, "leave this alone");
    fs::remove_file(&out)?;
    fs::write(&path, "modified source")?;
    assert!(job.copy(&online, &mut task()).is_err());
    assert!(!out.exists());
    Ok(())
}

#[test]
fn worker_resumes_a_waiting_copy_after_restart_using_the_identity_not_the_old_mount() -> Result<()>
{
    use crate::{
        copies::Status,
        worker::{Event, Worker},
    };
    use std::time::Duration;
    let f = Fixture::new()?;
    fs::write(f.source.join("item.bin"), b"payload")?;
    let catalog = Catalog::open(&f.db)?;
    catalog.scan(Folder::select(&f.source)?, None, false, &mut task())?;
    let hit = catalog.search(&Query::default(), || false)?.remove(0);
    catalog.queue(hit, Folder::select(&f.target)?)?;
    let mut job = catalog.jobs()?.remove(0);
    job.source.last.path = PathBuf::from("old-mount");
    catalog.save_job(&job)?;
    drop(catalog);

    let worker = Worker::spawn(f.db.clone(), &pulse_ui::egui::Context::default());
    loop {
        match worker.events.recv_timeout(Duration::from_secs(10))? {
            Event::Finished(Ok(_), _) => break,
            Event::Finished(Err(e), _) | Event::Fatal(e) => anyhow::bail!(e),
            _ => {}
        }
    }
    drop(worker);
    assert_eq!(fs::read(f.target.join("item.bin"))?, b"payload");
    assert!(matches!(
        Catalog::open(&f.db)?.jobs()?[0].status,
        Status::Complete(_)
    ));
    Ok(())
}
