use crate::{
    Activity,
    catalog::{Catalog, Entry, Hash, Hit},
    volume::{Folder, Online, skipped, valid_relative},
};
use anyhow::{Context, Result, ensure};
use redb::{ReadableDatabase, ReadableTable, TableDefinition};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{File, OpenOptions},
    io::{Read, Seek, Write},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAG_SEQUENTIAL_SCAN, FILE_SHARE_READ,
};

pub const JOBS: TableDefinition<u64, &str> = TableDefinition::new("retrievals");

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Status {
    Waiting,
    Failed(String),
    Complete(i64),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Job {
    pub id: u64,
    pub source: Folder,
    pub entry: Entry,
    pub destination: Folder,
    pub status: Status,
}

impl Catalog {
    pub fn jobs(&self) -> Result<Vec<Job>> {
        let tx = self.db.begin_read()?;
        let mut jobs = Vec::new();
        for row in tx.open_table(JOBS)?.iter()? {
            jobs.push(serde_json::from_str(row?.1.value())?);
        }
        Ok(jobs)
    }

    pub fn queue(&self, hit: Hit, destination: Folder) -> Result<()> {
        self.check_user_folder(&destination.stable()?)?;
        let source = self.source(&hit)?;
        let jobs = self.jobs()?;
        ensure!(
            !jobs.iter().any(|v| {
                v.status == Status::Waiting
                    && v.destination.volume == destination.volume
                    && v.destination.relative == destination.relative
                    && v.entry.name().eq_ignore_ascii_case(hit.entry.name())
            }),
            "This destination name is already queued"
        );
        let job = Job {
            id: jobs.last().map_or(1, |j| j.id + 1),
            source,
            entry: hit.entry,
            destination,
            status: Status::Waiting,
        };
        self.save_job(&job)
    }

    pub fn save_job(&self, job: &Job) -> Result<()> {
        let tx = self.db.begin_write()?;
        tx.open_table(JOBS)?
            .insert(job.id, serde_json::to_string(job)?.as_str())?;
        tx.commit()?;
        Ok(())
    }

    pub fn remove_job(&self, id: u64) -> Result<()> {
        let tx = self.db.begin_write()?;
        tx.open_table(JOBS)?.remove(id)?;
        tx.commit()?;
        Ok(())
    }
}

impl Job {
    pub fn ready(&self, online: &Online) -> bool {
        self.status == Status::Waiting
            && online.contains_key(&self.source.volume)
            && online.contains_key(&self.destination.volume)
    }

    pub fn copy(&self, online: &Online, work: &mut Activity<'_>) -> Result<()> {
        ensure!(self.ready(online), "Waiting for both volumes");
        work.check()?;
        let _source_dir = self.source.open()?;
        let target_dir = self.destination.open()?;
        let entry = &self.entry;
        let mut source = open_file(&self.source, &entry.path, entry.size, entry.written)?;
        let directory = self.destination.stable()?;
        let target = directory.join(entry.name());
        ensure!(
            !target.try_exists()?,
            "Destination exists. Nothing was overwritten."
        );

        let mut stage = tempfile::Builder::new()
            .prefix(".atlas-")
            .suffix(".part")
            .tempfile_in(&directory)?;
        let temporary = stage.path().file_name().context("No temporary file name")?;
        self.destination
            .validate(stage.as_file(), Path::new(temporary))?;
        let mut buffer = vec![0; 256 * 1024];
        let digest = transfer(
            &mut source,
            Some(stage.as_file_mut()),
            entry.size,
            "Copying",
            &mut buffer,
            work,
        )?;
        ensure!(
            entry.hash.is_none_or(|expected| digest == expected),
            "Contents changed since scan. Rescan before retrieving."
        );
        stage.as_file_mut().sync_all()?;
        stage.as_file_mut().rewind()?;
        let check = transfer(
            stage.as_file_mut(),
            None,
            entry.size,
            "Checking copy",
            &mut buffer,
            work,
        )?;
        ensure!(digest == check, "Copy failed verification");
        self.destination.validate(&target_dir, Path::new(""))?;
        self.source.validate(&source, Path::new(&entry.path))?;
        work.check()?;
        // Windows MoveFileEx without REPLACE_EXISTING also guards a late name collision.
        stage
            .persist_noclobber(&target)
            .context("Cannot publish copy without overwriting")?;
        Ok(())
    }
}

pub fn open_file(folder: &Folder, relative: &str, size: u64, written: u64) -> Result<File> {
    let relative = Path::new(relative);
    ensure!(
        valid_relative(relative) && relative.file_name().is_some(),
        "Invalid stored file path"
    );
    let file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_SEQUENTIAL_SCAN)
        .open(folder.stable()?.join(relative))
        .context("Cannot read the source file")?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && !skipped(&meta),
        "Not an ordinary local file"
    );
    folder.validate(&file, relative)?;
    ensure!(
        (meta.len(), meta.last_write_time()) == (size, written),
        "Source changed since scan. Rescan before retrieving."
    );
    Ok(file)
}

pub fn fingerprint(
    folder: &Folder,
    relative: &str,
    size: u64,
    written: u64,
    buffer: &mut [u8],
    work: &mut Activity<'_>,
) -> Result<Hash> {
    let mut file = open_file(folder, relative, size, written)?;
    transfer(&mut file, None, size, "Hashing", buffer, work)
}

fn transfer(
    file: &mut File,
    mut output: Option<&mut File>,
    size: u64,
    stage: &str,
    buffer: &mut [u8],
    work: &mut Activity<'_>,
) -> Result<Hash> {
    let mut hash = Sha256::new();
    let mut read = 0;
    loop {
        work.report(|| {
            format!(
                "{stage}  ·  {} of {}",
                pulse_ui::bytes(read),
                pulse_ui::bytes(size)
            )
        })?;
        let len = file.read(buffer)?;
        if len == 0 {
            break;
        }
        read += len as u64;
        ensure!(read <= size, "File grew while reading");
        hash.update(&buffer[..len]);
        if let Some(writer) = &mut output {
            writer.write_all(&buffer[..len])?;
        }
    }
    ensure!(read == size, "File ended early");
    Ok(hash.finalize().into())
}
