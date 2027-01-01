<p align="center"><img src="docs/images/banner.svg" width="100%" alt="Rusty Atlas: Search and retrieve files across disconnected drives"></p>
<h1 align="center"><img src="docs/images/icon.svg" width="40" height="40" align="middle" alt=""> Rusty Atlas</h1>
<p align="center">
  <a href="https://github.com/rusty-win-tools/Atlas/actions/workflows/windows.yml"><img src="https://github.com/rusty-win-tools/Atlas/actions/workflows/windows.yml/badge.svg?branch=main" alt="Windows CI and release"></a>
  <a href="https://github.com/rusty-win-tools/Atlas/actions/workflows/security.yml"><img src="https://github.com/rusty-win-tools/Atlas/actions/workflows/security.yml/badge.svg?branch=main" alt="Repository security"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue" alt="MIT license"></a>
</p>
<p align="center"><a href="#windows-downloads">Install</a> &middot; <a href="#use-atlas">Use Atlas</a> &middot; <a href="#build">Build</a> &middot; <a href="https://github.com/rusty-win-tools/Atlas/blob/main/docs/images/icon.ico?raw=true">Windows icon</a></p>

Atlas keeps a searchable local index of files on drives that are not always attached. It does **not** back up the files.

## Windows downloads

Choose the download that matches **Settings > System > About > System type**. No GitHub account is required.

| Your PC | Installer | Portable |
| --- | --- | --- |
| Intel or AMD (x64) | [Install x64](https://github.com/rusty-win-tools/Atlas/releases/latest/download/Atlas-windows-x64.msi) | [x64 ZIP](https://github.com/rusty-win-tools/Atlas/releases/latest/download/Atlas-windows-x64.zip) |
| Windows on Arm (ARM64) | [Install ARM64](https://github.com/rusty-win-tools/Atlas/releases/latest/download/Atlas-windows-arm64.msi) | [ARM64 ZIP](https://github.com/rusty-win-tools/Atlas/releases/latest/download/Atlas-windows-arm64.zip) |

- **Installer:** Close the app before updating. Run the MSI, then open **Rusty Atlas** from Start. It installs for your account only. Uninstall in **Settings > Apps** without removing your data or portable copies.
- **Portable:** Extract the **entire ZIP** into a new folder and run `Atlas.exe`. Keep `rusty-atlas-engine.exe`, the runtime, resources and subfolders together.

Both formats contain the WinUI 3 app, its local Rust engine, .NET and the Windows App SDK.
`Atlas.exe` alone is not a portable copy. To check the download in PowerShell, run
`Get-FileHash .\Atlas-windows-x64.msi -Algorithm SHA256`, replacing the filename with your MSI or ZIP.
Compare the hash with the entry in [SHA256SUMS.txt](https://github.com/rusty-win-tools/Atlas/releases/latest/download/SHA256SUMS.txt) from the same release.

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
- The local, unencrypted `%LOCALAPPDATA%\Rusty\Atlas.WinUI\atlas.redb` database contains paths, volume metadata, optional hashes and retrieval history. It uses a bounded database cache, transactions and a background paged substring search. No file-content archive, cloud service, telemetry or account is required.

## App updates

**App updates > Check for updates** compares this copy with the latest stable release on GitHub.
Turn on **Check automatically** for daily checks while the app is open and an in-app notice for each new version.
Checks are optional and off by default. They request only this app's public release address, never upload
your files or install anything. Check preferences and results are saved locally.

## Worksets and offline guide

Open **Worksets** from the sidebar or press **Ctrl+Alt+J**. Search page names,
saved worksets and the built-in guide. Press Enter to open the first matching page.
Choose **Build**, add pages in the order you use them, rearrange the steps and
save a named workset. Reopen it under **Saved** and choose a step to go there.
Press **Ctrl+Alt+J** again to pick up at the next step. A step changes the view;
it never automatically runs a command. Up to 24 worksets are stored locally in
`worksets.txt` alongside appearance settings.

To reuse inputs, drop them into the app first. **Attach last drop** adds up to
64 local paths to a draft. Saving records the paths in plain text, not the files
or unsaved changes. Review the list and use **Open inputs in this view** to send
it through the normal drop handler. Existing format and item limits still apply.
Removing a workset never removes source files.

From Hub or a shortcut, `Atlas.exe --handoff "C:\Example\input"` routes local
paths through the same import flow at startup. Use supported input types only.

## WinUI 3 and local builds

The Windows downloads use WinUI 3 and a local Rust engine. Settings and
Worksets live in `%LOCALAPPDATA%\Rusty\Atlas.WinUI`, separate from the classic app.

For a framework-dependent build, use the .NET 10 SDK, Windows App Runtime 2, stable Rust
for MSVC, Visual C++ tools and the Windows SDK:

```powershell
dotnet build .\winui\RustyAtlas.csproj -c Release -r win-x64 -p:Platform=x64
cargo test --locked --release --manifest-path .\winui\engine\Cargo.toml
```

Open `Atlas.exe` in the build output. Keep `rusty-atlas-engine.exe` and
the other output files beside it. Press **Ctrl+Alt+J** for Worksets and help.

For a self-contained build, run `.\release.ps1` from the repository root.
It checks the Rust engine, publishes the WinUI project and verifies the ZIP
under `dist`. The root Cargo project also contains the classic interface.
GitHub Actions builds x64 and ARM64, checks the installers against the ZIPs,
and publishes both formats and checksums only for the PR merge at the tip of `main`.

## Build

Use Windows 10/11, current stable Rust MSVC, MSVC build tools and the Windows SDK. Dependencies include the vendored `pulse_ui`/eframe UI, `redb`, `sha2`, `serde`, `rfd`, `tempfile`, `chrono`, `windows-sys` and `winresource`.

```powershell
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
.\release.ps1
```

The release script supports x64 and ARM64 (`-Architecture arm64` with the corresponding Rust target and MSVC tools). Tests create isolated project-local folders, use real Windows volume handles and simulate mount/identity changes without altering system configuration.

### Build the Windows installer

From the repository root in PowerShell 7.3 or later, with the .NET 10 SDK:

```powershell
.\release.ps1 -Architecture x64
.\installer\build.ps1 -Architecture x64
```

Use `arm64` in both commands for Windows on Arm. The installer script restores WiX 5.0.2
in a temporary folder and checks every installed file against the ZIP before writing
the MSI to `dist`.
