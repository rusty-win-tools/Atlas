use crate::{
    Activity, copies,
    volume::{Folder, Online, skipped, valid_relative},
};
use anyhow::{Context, Result, ensure};
use chrono::Utc;
use pulse_ui::TextFilter;
use redb::{
    Database, MultimapTableDefinition, ReadTransaction, ReadableDatabase, ReadableTable,
    TableDefinition, WriteTransaction,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    ops::Bound::{Excluded, Included},
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
};

#[cfg(test)]
mod tests;

pub type Hash = [u8; 32];
type FileValue<'a> = (u64, u64, Option<&'a Hash>);
const ROOTS: TableDefinition<u64, &str> = TableDefinition::new("libraries");
const FILES: TableDefinition<(u64, &str), FileValue<'_>> = TableDefinition::new("files");
const SIZES: MultimapTableDefinition<u64, (u64, bool)> = MultimapTableDefinition::new("sizes");
const HASHES: MultimapTableDefinition<&Hash, u64> = MultimapTableDefinition::new("hashes");
pub const PAGE: usize = 100;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Library {
    pub id: u64,
    pub folder: Folder,
    pub scanned: i64,
    pub seen: i64,
    pub files: u64,
    pub bytes: u64,
    pub skipped: u64,
    pub verify: bool,
    pub hashed: u64,
}

pub type Libraries = BTreeMap<u64, Library>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub path: String,
    pub size: u64,
    pub written: u64,
    pub hash: Option<Hash>,
}

impl Entry {
    pub fn name(&self) -> &str {
        self.path.rsplit('\\').next().unwrap_or(&self.path)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Coverage {
    Alone,
    Possible,
    Matched,
}

impl Coverage {
    pub fn label(self) -> &'static str {
        match self {
            Self::Alone => "No other known",
            Self::Possible => "Size only",
            Self::Matched => "Hash match",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Hit {
    pub library: u64,
    pub entry: Entry,
    pub coverage: Coverage,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Query {
    pub text: String,
    pub library: Option<u64>,
    pub coverage: Option<Coverage>,
    pub after: Option<(u64, String)>,
}

pub struct Catalog {
    pub db: Database,
    exclude: Option<PathBuf>,
}

impl Catalog {
    pub fn open(directory: &Path) -> Result<Self> {
        let db = Database::builder()
            .set_cache_size(48 * 1024 * 1024)
            .create(directory.join("atlas.redb"))?;
        let tx = db.begin_write()?;
        tx.open_table(ROOTS)?;
        tx.open_table(FILES)?;
        tx.open_multimap_table(SIZES)?;
        tx.open_multimap_table(HASHES)?;
        tx.open_table(copies::JOBS)?;
        tx.commit()?;
        let exclude = Folder::select(&std::path::absolute(directory)?)
            .and_then(|v| v.stable())
            .ok();
        Ok(Self { db, exclude })
    }

    pub fn libraries(&self) -> Result<Libraries> {
        read_libraries(&self.db.begin_read()?)
    }

    pub fn observe(&self, current: &Online, previous: &Online, now: i64) -> Result<bool> {
        let mut changed = Vec::new();
        for mut library in self.libraries()?.into_values() {
            let key = &library.folder.volume;
            if let Some(mount) = current.get(key) {
                if previous.contains_key(key)
                    && library.folder.last == *mount
                    && (0..60).contains(&(now - library.seen))
                {
                    continue;
                }
                library.folder.last = mount.clone();
            } else {
                continue;
            }
            library.seen = now;
            changed.push(library);
        }
        if changed.is_empty() {
            return Ok(false);
        }
        let tx = self.db.begin_write()?;
        for library in changed {
            put_library(&tx, &library)?;
        }
        tx.commit()?;
        Ok(true)
    }

    pub fn forget(&self, id: u64, work: &mut Activity<'_>) -> Result<()> {
        let tx = self.db.begin_write()?;
        clear_files(&tx, id, work)?;
        tx.open_table(ROOTS)?.remove(id)?;
        work.check()?;
        tx.commit()?;
        Ok(())
    }

    pub fn scan(
        &self,
        mut folder: Folder,
        refresh: Option<u64>,
        verify: bool,
        work: &mut Activity<'_>,
    ) -> Result<Library> {
        let libraries = self.libraries()?;
        let same = libraries
            .values()
            .find(|v| v.folder.volume == folder.volume && v.folder.relative == folder.relative);
        ensure!(
            same.map(|v| v.id) == refresh,
            "Already cataloged or changed. Use Rescan from Volumes."
        );
        let id = refresh.unwrap_or_else(|| libraries.keys().next_back().copied().unwrap_or(0) + 1);
        let guard = folder.open()?;
        let root = folder.stable()?;
        self.check_user_folder(&root)?;
        let mut library = Library {
            id,
            folder: folder.clone(),
            verify,
            bytes: 0,
            files: 0,
            skipped: 0,
            scanned: 0,
            seen: 0,
            hashed: 0,
        };

        // Readers keep the previous snapshot until traversal and all secondary indexes commit.
        let tx = self.db.begin_write()?;
        if refresh.is_some() {
            clear_files(&tx, id, work)?;
        }
        {
            let mut files = tx.open_table(FILES)?;
            let mut sizes = tx.open_multimap_table(SIZES)?;
            let mut hashes = tx.open_multimap_table(HASHES)?;
            let mut stack = vec![root.clone()];
            let mut buffer = vec![0u8; 256 * 1024];
            while let Some(path) = stack.pop() {
                work.check()?;
                let entries = match fs::read_dir(&path) {
                    Ok(entries) => entries,
                    Err(e) if path == root => return Err(e).context("Cannot read selected folder"),
                    Err(_) => {
                        library.skipped += 1;
                        continue;
                    }
                };
                for entry in entries {
                    work.report(|| {
                        format!(
                            "Indexing  ·  {} files  ·  {} skipped",
                            library.files, library.skipped
                        )
                    })?;
                    let Ok((entry, meta)) = entry.and_then(|e| e.metadata().map(|m| (e, m))) else {
                        library.skipped += 1;
                        continue;
                    };
                    let path = entry.path();
                    if skipped(&meta)
                        || self.exclude.as_ref() == Some(&path)
                        || !valid_relative(Path::new(&entry.file_name()))
                    {
                        library.skipped += 1;
                        continue;
                    }
                    if meta.is_dir() {
                        stack.push(path);
                        continue;
                    }
                    if !meta.is_file() {
                        library.skipped += 1;
                        continue;
                    }
                    let relative = path
                        .strip_prefix(&root)?
                        .to_str()
                        .context("Unsupported path")?;
                    let size = meta.len();
                    let written = meta.last_write_time();
                    let hash = if verify {
                        let result = copies::fingerprint(
                            &folder,
                            relative,
                            size,
                            written,
                            &mut buffer,
                            work,
                        );
                        work.check()?;
                        result.ok()
                    } else {
                        None
                    };
                    files.insert((id, relative), (size, written, hash.as_ref()))?;
                    sizes.insert(size, (id, hash.is_some()))?;
                    if let Some(hash) = hash {
                        hashes.insert(&hash, id)?;
                        library.hashed += 1;
                    }
                    library.files += 1;
                    library.bytes = library.bytes.saturating_add(size);
                }
            }
        }
        folder.validate(&guard, Path::new(""))?;
        folder.last = folder
            .volume
            .probe()
            .context("Volume disconnected during scan")?;
        library.folder = folder;
        library.scanned = Utc::now().timestamp();
        library.seen = library.scanned;
        put_library(&tx, &library)?;
        work.check()?;
        tx.commit()?;
        Ok(library)
    }

    pub fn check_user_folder(&self, path: &Path) -> Result<()> {
        ensure!(
            self.exclude
                .as_ref()
                .is_none_or(|data| !path.starts_with(data)),
            "Choose a folder outside Atlas storage"
        );
        Ok(())
    }

    pub fn source(&self, hit: &Hit) -> Result<Folder> {
        let tx = self.db.begin_read()?;
        let table = tx.open_table(FILES)?;
        let entry = &hit.entry;
        let value = table
            .get((hit.library, entry.path.as_str()))?
            .context("File no longer cataloged")?;
        ensure!(
            value.value() == (entry.size, entry.written, entry.hash.as_ref()),
            "Snapshot changed. Search again."
        );
        Ok(read_libraries(&tx)?
            .remove(&hit.library)
            .context("Catalog removed")?
            .folder)
    }

    pub fn search(&self, query: &Query, cancelled: impl Fn() -> bool) -> Result<Vec<Hit>> {
        let tx = self.db.begin_read()?;
        let libraries = read_libraries(&tx)?;
        let files = tx.open_table(FILES)?;
        let sizes = tx.open_multimap_table(SIZES)?;
        let hashes = tx.open_multimap_table(HASHES)?;
        let mut filter = TextFilter::new(query.text.trim());
        let mut results = Vec::with_capacity(PAGE + 1);
        for (&id, library) in &libraries {
            if query.library.is_some_and(|v| v != id) {
                continue;
            }
            let start = match &query.after {
                Some((prev, _)) if id < *prev => continue,
                Some((prev, key)) if id == *prev => Excluded((id, key.as_str())),
                _ => Included((id, "")),
            };
            let different = |other: u64| {
                libraries.get(&other).is_some_and(|other| {
                    other.folder.volume.guid != library.folder.volume.guid
                        && other.folder.volume.serial != library.folder.volume.serial
                })
            };
            let multiple = libraries.keys().any(|&other| different(other));
            for row in files.range((start, Excluded((id + 1, ""))))? {
                if cancelled() {
                    return Ok(Vec::new());
                }
                let (key, value) = row?;
                let path = key.value().1;
                if !filter.matches(path) {
                    continue;
                }
                let (size, written, hash) = value.value();
                let mut coverage = Coverage::Alone;
                if multiple {
                    if let Some(hash) = hash {
                        for other in hashes.get(hash)? {
                            if different(other?.value()) {
                                coverage = Coverage::Matched;
                                break;
                            }
                        }
                    }
                    if coverage != Coverage::Matched {
                        for row in sizes.get(size)? {
                            let (other, hashed) = row?.value();
                            if different(other) && (!hashed || hash.is_none()) {
                                coverage = Coverage::Possible;
                                break;
                            }
                        }
                    }
                }
                if query.coverage.is_some_and(|v| coverage != v) {
                    continue;
                }
                results.push(Hit {
                    library: id,
                    coverage,
                    entry: Entry {
                        path: path.into(),
                        size,
                        written,
                        hash: hash.copied(),
                    },
                });
                if results.len() > PAGE {
                    return Ok(results);
                }
            }
        }
        Ok(results)
    }
}

fn read_libraries(tx: &ReadTransaction) -> Result<Libraries> {
    let mut libraries = Libraries::new();
    for result in tx.open_table(ROOTS)?.iter()? {
        let (key, data) = result?;
        libraries.insert(key.value(), serde_json::from_str(data.value())?);
    }
    Ok(libraries)
}

fn put_library(tx: &WriteTransaction, library: &Library) -> Result<()> {
    tx.open_table(ROOTS)?
        .insert(library.id, serde_json::to_string(library)?.as_str())?;
    Ok(())
}

fn clear_files(tx: &WriteTransaction, id: u64, work: &mut Activity<'_>) -> Result<()> {
    let mut files = tx.open_table(FILES)?;
    let mut sizes = tx.open_multimap_table(SIZES)?;
    let mut hashes = tx.open_multimap_table(HASHES)?;
    for row in files.extract_from_if((id, "")..(id + 1, ""), |_, _| true)? {
        work.report(|| "Updating previous index…".into())?;
        let (_, value) = row?;
        let (size, _, hash) = value.value();
        sizes.remove(size, (id, hash.is_some()))?;
        if let Some(hash) = hash {
            hashes.remove(hash, id)?;
        }
    }
    Ok(())
}
