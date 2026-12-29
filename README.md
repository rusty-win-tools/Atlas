# Rusty Atlas

![Rusty Atlas](docs/images/banner.svg)

[Download Atlas for Windows](https://github.com/rusty-win-tools/Atlas/releases/latest)

Atlas keeps a searchable local index of files on drives that are not always attached. It does **not** back up the files.

## Use Atlas

1. Choose **Add folder** or drop a folder into Atlas. Select a drive root to catalog a volume. A fast scan records paths, byte sizes and modification times. Optionally enable SHA-256 fingerprints to read file contents and compare copies.
2. Search **Catalog** by a case-insensitive part of the file name or path inside the selected folder. Filter by folder and copy clue. Page through the matches. Select a row for its last known path; right-click for actions.
3. **Volumes** shows connection state, last observation, scan date and skipped entries. **Rescan** replaces a snapshot after confirmation; stop a scan to keep the old snapshot. **Forget** removes just that snapshot, not the originals or separate retrieval requests.
4. Double-click a file or choose **Retrieve**. Choose an existing local destination folder and confirm **Queue copy**, even if the source is offline. Keep Atlas running, or reopen it later. As soon as both volumes are connected, Atlas copies the file under its original name. Review progress, failures and completed copies in **Retrievals**.

**Shortcuts:** Ctrl+O add folder · Ctrl+F search · Ctrl+R retrieve selection · F5 refresh connections · Ctrl+B toggle sidebar. The sidebar also switches light/dark themes.

## Interpret copy clues

| Clue | Evidence in **other cataloged volumes** |
| --- | --- |
| No other known | No matching evidence: no equal length, or known hashes differ. |
| Size only | At least one equal-length candidate lacks a comparable fingerprint. This does not prove a copy. |
| Hash match | A full SHA-256 matched at scan time. This does not establish current availability or health. |

For comparison Atlas requires distinct volume GUIDs **and** serials. Copies in overlapping folders on the same volume do not count. Different volumes might still share a physical disk. A stale or partial catalog cannot prove uniqueness. Keep independent backups and rescan to refresh the evidence. A retrieval is not indexed automatically.

## Safety and limits

- A Windows volume GUID and filesystem serial identify each source and destination. Atlas checks known volumes roughly every four seconds when idle and resolves current mount points; the drive letter and label are **not** used to authorize a copy. A changed or unavailable identity stays offline. Reformatting or cloning can change or duplicate identifiers.
- Requests retain the original snapshot metadata. Atlas checks opened handles, location, size and write time, plus the original hash when recorded. **Metadata alone cannot detect same-size edits with preserved timestamps.** For version-sensitive files, use a fingerprint scan first.
- Atlas stages the primary data stream in the destination, compares SHA-256 after reading it back, and publishes it with a no-replace move. Existing names stop the request. Resolve conflicts and retry, or remove and queue a new request. Stopping a copy does not remove an existing destination. Interrupted processes can leave a `.atlas-*.part` file. File permissions, timestamps and alternate streams are not cloned.
- Local mounted Windows volumes only. The scanner skips reparse points, offline placeholders, unreadable entries, unsupported names and Atlas storage. Inaccessible subfolders count as skipped entries; unreadable file contents may have metadata only. A rescan can drop inaccessible entries. Scans are not filesystem snapshots, and Atlas does not continuously rescan content. Scans and copies run serially off the UI thread; previous snapshots remain searchable.
- The local, unencrypted `%LOCALAPPDATA%\Atlas\atlas.redb` database contains paths, volume metadata, optional hashes and retrieval history. It uses a bounded database cache, transactions and a background paged substring search. No file-content archive, cloud service, telemetry or account is required.

## Build

Use Windows 10/11, current stable Rust MSVC, MSVC build tools and the Windows SDK. Dependencies include the vendored `pulse_ui`/eframe UI, `redb`, `sha2`, `serde`, `rfd`, `tempfile`, `chrono`, `windows-sys` and `winresource`.

```powershell
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
.\release.ps1
```

The release script supports x64 and ARM64 (`-Architecture arm64` with the corresponding Rust target and MSVC tools). Tests create isolated project-local folders, use real Windows volume handles and simulate mount/identity changes without altering system configuration.
