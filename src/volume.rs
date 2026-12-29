use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{File, Metadata, OpenOptions},
    io,
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Component, Path, PathBuf, Prefix},
    ptr::null_mut,
};
use windows_sys::Win32::{
    Storage::FileSystem::*,
    System::WindowsProgramming::{DRIVE_CDROM, DRIVE_FIXED, DRIVE_RAMDISK, DRIVE_REMOVABLE},
};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Volume {
    pub guid: String,
    pub serial: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mount {
    pub path: PathBuf,
    pub label: String,
}

pub type Online = BTreeMap<Volume, Mount>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Folder {
    pub volume: Volume,
    pub relative: PathBuf,
    pub last: Mount,
}

fn utf16z(value: &str) -> Vec<u16> {
    value.encode_utf16().chain([0]).collect()
}

fn check(success: i32) -> io::Result<()> {
    if success == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub fn skipped(meta: &Metadata) -> bool {
    meta.file_attributes()
        & (FILE_ATTRIBUTE_REPARSE_POINT
            | FILE_ATTRIBUTE_OFFLINE
            | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
            | FILE_ATTRIBUTE_RECALL_ON_OPEN)
        != 0
}

pub fn valid_relative(path: &Path) -> bool {
    path.components().all(|part| {
        matches!(part, Component::Normal(name) if name.to_str()
            .is_some_and(|s| !s.contains([':', '\0']) && !s.ends_with([' ', '.'])))
    })
}

fn final_path(file: &File) -> Result<(String, PathBuf)> {
    let mut buffer = vec![0u16; 512];
    loop {
        let len = unsafe {
            GetFinalPathNameByHandleW(
                file.as_raw_handle(),
                buffer.as_mut_ptr(),
                buffer.len() as u32,
                VOLUME_NAME_GUID,
            )
        } as usize;
        if len == 0 {
            return Err(io::Error::last_os_error()).context("No local Windows volume GUID");
        }
        if len >= buffer.len() {
            buffer.resize(len + 1, 0);
            continue;
        }
        let full = String::from_utf16(&buffer[..len])?;
        let (prefix, relative) = full.split_once("}\\").context("Not a volume path")?;
        let guid = format!("{prefix}}}\\");
        ensure!(valid_guid(&guid), "Not a volume GUID");
        return Ok((guid, PathBuf::from(relative)));
    }
}

fn valid_guid(guid: &str) -> bool {
    guid.strip_prefix(r"\\?\Volume{")
        .and_then(|s| s.strip_suffix("}\\"))
        .is_some_and(|s| {
            s.len() == 36
                && s.bytes().enumerate().all(|(i, b)| {
                    if matches!(i, 8 | 13 | 18 | 23) {
                        b == b'-'
                    } else {
                        b.is_ascii_hexdigit()
                    }
                })
        })
}

fn directory(path: &Path) -> Result<File> {
    let handle = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .with_context(|| format!("Cannot open {}", path.display()))?;
    let meta = handle.metadata()?;
    ensure!(
        meta.is_dir() && !skipped(&meta),
        "Choose an existing local folder, not a link or placeholder"
    );
    Ok(handle)
}

fn identify(guid: &str) -> Result<(Volume, Mount)> {
    ensure!(valid_guid(guid), "Invalid volume identifier");
    let root = utf16z(guid);
    let mut label = [0u16; 261];
    let mut serial = 0;
    let mut paths = vec![0u16; 512];
    let mut length = 0;
    unsafe {
        ensure!(
            matches!(
                GetDriveTypeW(root.as_ptr()),
                DRIVE_FIXED | DRIVE_REMOVABLE | DRIVE_CDROM | DRIVE_RAMDISK
            ),
            "Not a mounted local volume"
        );
        check(GetVolumeInformationW(
            root.as_ptr(),
            label.as_mut_ptr(),
            label.len() as u32,
            &mut serial,
            null_mut(),
            null_mut(),
            null_mut(),
            0,
        ))?;
        let ok = GetVolumePathNamesForVolumeNameW(
            root.as_ptr(),
            paths.as_mut_ptr(),
            paths.len() as u32,
            &mut length,
        );
        if ok == 0 && length as usize > paths.len() {
            paths.resize(length as usize, 0);
            check(GetVolumePathNamesForVolumeNameW(
                root.as_ptr(),
                paths.as_mut_ptr(),
                paths.len() as u32,
                &mut length,
            ))?;
        } else {
            check(ok)?;
        }
    }
    let path = paths
        .split(|&v| v == 0)
        .take_while(|p| !p.is_empty())
        .min_by_key(|p| p.len())
        .context("The volume has no mount point")?;
    let label = String::from_utf16_lossy(
        &label[..label.iter().position(|v| *v == 0).unwrap_or(label.len())],
    );
    Ok((
        Volume {
            guid: guid.to_owned(),
            serial,
        },
        Mount {
            path: String::from_utf16(path)?.into(),
            label,
        },
    ))
}

impl Volume {
    pub fn probe(&self) -> Option<Mount> {
        let (live, mount) = identify(&self.guid).ok()?;
        (live == *self).then_some(mount)
    }

    pub fn short(&self) -> String {
        format!("{:04X}-{:04X}", self.serial >> 16, self.serial & 0xffff)
    }
}

impl Folder {
    pub fn select(path: &Path) -> Result<Self> {
        ensure!(
            path.is_absolute()
                && matches!(path.components().next(),
            Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))),
            "Choose a local drive or folder"
        );
        let handle = directory(path)?;
        let (guid, relative) = final_path(&handle)?;
        ensure!(valid_relative(&relative), "Unsupported folder name");
        let (volume, last) = identify(&guid)?;
        let folder = Self {
            volume,
            relative,
            last,
        };
        folder.validate(&handle, Path::new(""))?;
        Ok(folder)
    }

    pub fn display(&self, online: &Online) -> PathBuf {
        online
            .get(&self.volume)
            .unwrap_or(&self.last)
            .path
            .join(&self.relative)
    }

    pub fn title(&self) -> String {
        let label = if self.last.label.is_empty() {
            "Volume"
        } else {
            &self.last.label
        };
        format!("{}  ·  {}", label, self.volume.short())
    }

    // Access the GUID path directly. The displayed letter is never an authority for I/O.
    pub fn stable(&self) -> Result<PathBuf> {
        ensure!(
            valid_guid(&self.volume.guid) && valid_relative(&self.relative),
            "Invalid stored volume path"
        );
        Ok(Path::new(&self.volume.guid).join(&self.relative))
    }

    pub fn open(&self) -> Result<File> {
        ensure!(
            self.volume.probe().is_some(),
            "Volume disconnected or changed"
        );
        let handle = directory(&self.stable()?)?;
        self.validate(&handle, Path::new(""))?;
        Ok(handle)
    }

    pub fn validate(&self, file: &File, relative: &Path) -> Result<()> {
        let (guid, path) = final_path(file)?;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        unsafe {
            check(GetFileInformationByHandle(file.as_raw_handle(), &mut info))?;
        }
        ensure!(
            guid == self.volume.guid
                && info.dwVolumeSerialNumber == self.volume.serial
                && path == self.relative.join(relative),
            "Resolved location changed; check for links or a different volume"
        );
        Ok(())
    }
}
