use crate::{
    catalog::{Coverage, Hit, Library, PAGE, Query},
    copies::Status,
    worker::{Command, Event, Snapshot, Worker},
};
use chrono::{DateTime, Local};
use pulse_ui::{self as p, eframe, egui::*};
use std::{path::PathBuf, sync::Arc};

enum Prompt {
    Scan {
        path: String,
        verify: bool,
        refresh: Option<u64>,
    },
    Retrieve {
        hit: Hit,
        path: String,
    },
    Forget(u64),
    Remove(u64),
}

enum FileAction {
    Retrieve,
    Reveal,
    Path,
}

pub struct Atlas {
    shell: p::Shell,
    worker: Worker,
    page: usize,
    snapshot: Arc<Snapshot>,
    busy: Option<String>,
    fatal: Option<String>,
    error: Option<String>,
    prompt: Option<Prompt>,
    picker: Option<Arc<p::Latest<Option<PathBuf>>>>,
    query: Query,
    generation: u64,
    searching: bool,
    previous: Vec<Option<(u64, String)>>,
    hits: Vec<Hit>,
    selected: usize,
}

fn time(seconds: i64) -> String {
    DateTime::from_timestamp(seconds, 0)
        .map(|v| v.with_timezone(&Local).format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_else(|| "Unknown".into())
}

fn short(ui: &mut Ui, value: String) {
    ui.add(Label::new(value.as_str()).truncate())
        .on_hover_text(value);
}

fn scan_prompt(path: String) -> Prompt {
    Prompt::Scan {
        path,
        verify: false,
        refresh: None,
    }
}

fn library_name(library: &Library) -> String {
    let path = library.folder.last.path.join(&library.folder.relative);
    format!("{}  ·  {}", path.display(), library.folder.volume.short())
}

impl Atlas {
    pub fn new(cc: &eframe::CreationContext<'_>, shell: p::Shell) -> Self {
        let worker = Worker::spawn(shell.dir.clone(), &cc.egui_ctx);
        let query = Query::default();
        let generation = worker.search(query.clone());
        Self {
            shell,
            worker,
            page: 0,
            snapshot: Arc::default(),
            busy: None,
            fatal: None,
            error: None,
            prompt: None,
            picker: None,
            query,
            generation,
            searching: true,
            previous: Vec::new(),
            hits: Vec::new(),
            selected: 0,
        }
    }

    fn search(&mut self, reset: bool) {
        if reset {
            self.previous.clear();
            self.query.after = None;
        }
        self.hits.clear();
        self.selected = 0;
        self.generation = self.worker.search(self.query.clone());
        self.searching = true;
    }

    fn send(&mut self, command: Command) {
        self.error = None;
        self.busy = Some("Waiting for worker…".into());
        self.worker.send(command);
    }

    fn receive(&mut self) {
        while let Ok(event) = self.worker.events.try_recv() {
            match event {
                Event::Snapshot(data) => {
                    if self
                        .query
                        .library
                        .is_some_and(|id| !data.libraries.contains_key(&id))
                    {
                        self.query.library = None;
                        self.search(true);
                    }
                    self.snapshot = data;
                }
                Event::Results(id, result) if id == self.generation => {
                    self.searching = false;
                    match result {
                        Ok(hits) => self.hits = hits,
                        Err(error) => self.error = Some(error),
                    }
                }
                Event::Results(..) => {}
                Event::Started(message) => self.busy = Some(message),
                Event::Finished(result, reindex) => {
                    self.busy = None;
                    match result {
                        Ok(message) => {
                            self.shell.notice(message);
                            if reindex {
                                self.search(true);
                            }
                        }
                        Err(error) => self.error = Some(error),
                    }
                }
                Event::Fatal(error) => self.fatal = Some(error),
            }
        }
        if self.busy.is_some()
            && let Some(message) = self.worker.progress()
        {
            self.busy = Some(message);
        }
    }

    fn activity(&mut self, ui: &mut Ui) {
        if let Some(message) = &self.busy {
            ui.horizontal(|ui| {
                ui.spinner();
                if ui.button("Stop").clicked() {
                    self.worker.cancel();
                }
                short(ui, message.clone());
            });
        }
        if let Some(error) = self.error.clone() {
            ui.horizontal(|ui| {
                if ui.button("Dismiss").clicked() {
                    self.error = None;
                }
                ui.add(Label::new(RichText::new(&error).color(self.shell.t.danger)).truncate())
                    .on_hover_text(error);
            });
        }
    }

    fn add(&mut self, ui: &mut Ui) {
        ui.add_enabled_ui(self.busy.is_none(), |ui| {
            if p::primary(ui, self.shell.t, "Add folder")
                .on_hover_text("Select a drive root or folder  (Ctrl+O)")
                .clicked()
            {
                self.prompt = Some(scan_prompt(String::new()));
            }
        });
    }

    fn catalog(&mut self, ui: &mut Ui) {
        let t = self.shell.t;
        p::header(ui, "Catalog", |ui| {
            self.add(ui);
            let count = self
                .snapshot
                .libraries
                .values()
                .map(|v| v.files)
                .sum::<u64>();
            p::badge(ui, t, &format!("{count} files"));
        });
        if self.snapshot.libraries.is_empty() && !self.searching {
            p::empty(
                ui,
                t,
                "\u{e7b8}",
                "Search your drives, even offline",
                "Drop a folder here or choose Add folder. Select a whole drive by choosing its root.",
            );
            ui.add_space(p::GAP);
            p::panel(ui, t, |ui| {
                ui.label(p::section("What stays here"));
                ui.label("Atlas saves file names, sizes and dates. Choose content fingerprints to compare copies across volumes.");
                ui.label(p::small(
                    t,
                    "Your catalog is local. Scans never move or modify originals.",
                ));
            });
            return;
        }
        let before = self.query.clone();
        ui.horizontal(|ui| {
            p::search(
                ui,
                &mut self.query.text,
                "Name or path in a folder",
                ui.available_width() - 380.,
            );
            if p::glyph_button(ui, "\u{e711}", "Clear search and filters").clicked() {
                self.query = Query::default();
            }
            let roots = &self.snapshot.libraries;
            ComboBox::from_id_salt("source")
                .width(148.)
                .truncate()
                .selected_text(
                    self.query
                        .library
                        .and_then(|v| roots.get(&v))
                        .map(library_name)
                        .unwrap_or_else(|| "All folders".into()),
                )
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.query.library, None, "All folders");
                    for root in roots.values() {
                        ui.selectable_value(
                            &mut self.query.library,
                            Some(root.id),
                            library_name(root),
                        );
                    }
                });
            ComboBox::from_id_salt("copies")
                .width(146.)
                .truncate()
                .selected_text(
                    self.query
                        .coverage
                        .map(Coverage::label)
                        .unwrap_or("All copy clues"),
                )
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.query.coverage, None, "All copy clues");
                    for kind in [Coverage::Alone, Coverage::Possible, Coverage::Matched] {
                        ui.selectable_value(&mut self.query.coverage, Some(kind), kind.label());
                    }
                });
        });
        if self.query != before {
            self.search(true);
        }
        let count = self.hits.len().min(PAGE);
        ui.horizontal(|ui| {
            if ui.add_enabled(!self.previous.is_empty(), Button::new("Back")).clicked() {
                self.query.after = self.previous.pop().flatten();
                self.search(false);
            }
            if ui.add_enabled(self.hits.len() > PAGE, Button::new("Next")).clicked() {
                let last = &self.hits[PAGE - 1];
                self.previous.push(self.query.after.take());
                self.query.after = Some((last.library, last.entry.path.clone()));
                self.search(false);
            }
            if self.searching {
                ui.spinner();
            } else {
                ui.label(p::small(t, format!("Page {}  ·  {count} shown", self.previous.len() + 1)));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(p::small(t, "Other volumes in this catalog only")).on_hover_text(
                    "No other known: no matching catalog evidence. Size only: possible, not verified. Hash match: same SHA-256 at scan time. None proves a backup.");
            });
        });
        if self.hits.is_empty() {
            if !self.searching {
                p::empty(
                    ui,
                    t,
                    "\u{e721}",
                    "No matching files",
                    "Clear filters or try a different name.",
                );
            }
            return;
        }
        let mut action = None;
        let idle = self.busy.is_none();
        ui.spacing_mut().item_spacing.y = p::UNIT;
        p::row(
            ui,
            t,
            &[
                ("File", 0.33, Align::Min),
                ("Size", 0.15, Align::Max),
                ("Volume", 0.18, Align::Min),
                ("State", 0.14, Align::Min),
                ("Copy clue", 0.20, Align::Min),
            ],
            true,
            false,
        );
        let height = (ui.available_height() - 128.).max(p::ROW);
        ScrollArea::vertical()
            .id_salt(("hits", self.generation))
            .max_height(height)
            .auto_shrink([false, false])
            .show_rows(ui, p::ROW, count, |ui, rows| {
                for i in rows {
                    let hit = &self.hits[i];
                    let Some(root) = self.snapshot.libraries.get(&hit.library) else {
                        continue;
                    };
                    let connected = self.snapshot.online.contains_key(&root.folder.volume);
                    let state = if connected { "Online" } else { "Offline" };
                    let path = root
                        .folder
                        .display(&self.snapshot.online)
                        .join(&hit.entry.path);
                    let row = p::row(
                        ui,
                        t,
                        &[
                            (hit.entry.name(), 0.33, Align::Min),
                            (&p::bytes(hit.entry.size), 0.15, Align::Max),
                            (&root.folder.volume.short(), 0.18, Align::Min),
                            (state, 0.14, Align::Min),
                            (hit.coverage.label(), 0.20, Align::Min),
                        ],
                        false,
                        i == self.selected,
                    )
                    .on_hover_text(format!(
                        "{}\n{}",
                        path.display(),
                        root.folder.title()
                    ));
                    if row.clicked() || row.secondary_clicked() {
                        self.selected = i;
                    }
                    if row.double_clicked() && idle {
                        action = Some(FileAction::Retrieve);
                    }
                    row.context_menu(|ui| {
                        if ui.add_enabled(idle, Button::new("Retrieve…")).clicked() {
                            action = Some(FileAction::Retrieve);
                            ui.close();
                        }
                        if ui
                            .add_enabled(idle && connected, Button::new("Show in Explorer"))
                            .clicked()
                        {
                            action = Some(FileAction::Reveal);
                            ui.close();
                        }
                        if ui.button("Copy path").clicked() {
                            action = Some(FileAction::Path);
                            ui.close();
                        }
                    });
                }
            });
        let hit = &self.hits[self.selected];
        let Some(root) = self.snapshot.libraries.get(&hit.library) else {
            return;
        };
        let connected = self.snapshot.online.contains_key(&root.folder.volume);
        let path = root
            .folder
            .display(&self.snapshot.online)
            .join(&hit.entry.path);
        p::panel(ui, t, |ui| {
            short(ui, path.display().to_string());
            let state = if connected {
                root.folder.title()
            } else {
                format!("Last seen {}", time(root.seen))
            };
            let method = if hit.entry.hash.is_some() {
                "SHA-256"
            } else {
                "Metadata only"
            };
            let date = time((hit.entry.written / 10_000_000) as i64 - 11_644_473_600);
            ui.add(
                Label::new(p::small(
                    t,
                    format!("{state}  ·  Modified {date}  ·  {method}"),
                ))
                .truncate(),
            );
            ui.horizontal(|ui| {
                ui.add_enabled_ui(idle, |ui| {
                    if p::primary(ui, t, "Retrieve…")
                        .on_hover_text("Choose a destination  (Ctrl+R)")
                        .clicked()
                    {
                        action = Some(FileAction::Retrieve);
                    }
                });
                if ui
                    .add_enabled(idle && connected, Button::new("Show in Explorer"))
                    .clicked()
                {
                    action = Some(FileAction::Reveal);
                }
                if ui
                    .button("Copy path")
                    .on_hover_text("Offline paths use the last mount point.")
                    .clicked()
                {
                    action = Some(FileAction::Path);
                }
            });
        });
        if idle && self.prompt.is_none() && ui.input_mut(|i| i.consume_key(Modifiers::CTRL, Key::R))
        {
            action = Some(FileAction::Retrieve);
        }
        match action {
            Some(FileAction::Retrieve) => {
                self.prompt = Some(Prompt::Retrieve {
                    hit: hit.clone(),
                    path: String::new(),
                })
            }
            Some(FileAction::Reveal) => self.send(Command::Reveal(hit.clone())),
            Some(FileAction::Path) => {
                ui.ctx().copy_text(path.display().to_string());
                self.shell.notice("Path copied");
            }
            None => {}
        }
    }

    fn volumes(&mut self, ui: &mut Ui) {
        let t = self.shell.t;
        p::header(ui, "Volumes", |ui| {
            self.add(ui);
            if ui
                .add_enabled(self.busy.is_none(), Button::new("Refresh"))
                .on_hover_text("Check connections  (F5)")
                .clicked()
            {
                self.send(Command::Refresh);
            }
        });
        ui.label(p::small(
            t,
            "Connections are checked by Windows volume GUID and serial, never by drive letter.",
        ));
        if self.snapshot.libraries.is_empty() {
            p::empty(
                ui,
                t,
                "\u{eda2}",
                "No folders cataloged",
                "Choose a folder or drive to create a local snapshot.",
            );
        }
        let mut filter = None;
        ScrollArea::vertical().id_salt("volumes").show(ui, |ui| {
            for root in self.snapshot.libraries.values() {
                p::panel(ui, t, |ui| {
                    let online = self.snapshot.online.contains_key(&root.folder.volume);
                    ui.horizontal(|ui| {
                        p::badge(ui, t, if online { "Connected" } else { "Offline" });
                        short(ui, root.folder.title());
                    });
                    short(
                        ui,
                        root.folder
                            .display(&self.snapshot.online)
                            .display()
                            .to_string(),
                    );
                    ui.label(p::small(
                        t,
                        format!(
                            "{} files  ·  {}  ·  Scanned {}  ·  Last seen {}",
                            root.files,
                            p::bytes(root.bytes),
                            time(root.scanned),
                            time(root.seen)
                        ),
                    ))
                    .on_hover_text(&root.folder.volume.guid);
                    let mode = if root.verify {
                        format!(
                            "{} fingerprints  ·  {} unreadable",
                            root.hashed,
                            root.files - root.hashed
                        )
                    } else {
                        "Metadata only".into()
                    };
                    ui.label(p::small(
                        t,
                        format!("{mode}  ·  {} entries skipped", root.skipped),
                    ));
                    ui.horizontal(|ui| {
                        if ui.button("Search here").clicked() {
                            filter = Some(root.id);
                        }
                        if ui
                            .add_enabled(online && self.busy.is_none(), Button::new("Rescan…"))
                            .clicked()
                        {
                            self.prompt = Some(Prompt::Scan {
                                path: root
                                    .folder
                                    .display(&self.snapshot.online)
                                    .display()
                                    .to_string(),
                                verify: root.verify,
                                refresh: Some(root.id),
                            });
                        }
                        if ui
                            .add_enabled(self.busy.is_none(), Button::new("Forget…"))
                            .clicked()
                        {
                            self.prompt = Some(Prompt::Forget(root.id));
                        }
                    });
                });
            }
        });
        if filter.is_some() {
            self.page = 0;
            self.query = Query {
                library: filter,
                ..Default::default()
            };
            self.search(true);
        }
    }

    fn jobs(&mut self, ui: &mut Ui) {
        let t = self.shell.t;
        p::header(ui, "Retrievals", |ui| {
            let waiting = self
                .snapshot
                .jobs
                .iter()
                .filter(|j| j.status == Status::Waiting)
                .count();
            p::badge(ui, t, &format!("{waiting} waiting"));
        });
        ui.label(p::small(
            t,
            "Keep Atlas open. Copies start automatically when both volumes are connected.",
        ));
        if self.snapshot.jobs.is_empty() {
            p::empty(
                ui,
                t,
                "\u{e896}",
                "Nothing queued",
                "Choose a file in Catalog and select Retrieve, even if the drive is offline.",
            );
        }
        let mut retry = None;
        ScrollArea::vertical().id_salt("jobs").show(ui, |ui| {
            for job in self.snapshot.jobs.iter().rev() {
                p::panel(ui, t, |ui| {
                    let online = &self.snapshot.online;
                    let status = match &job.status {
                        Status::Complete(at) => format!("Copied {}", time(*at)),
                        Status::Failed(_) => "Needs attention".into(),
                        Status::Waiting if !online.contains_key(&job.source.volume) => {
                            "Waiting for source".into()
                        }
                        Status::Waiting if !online.contains_key(&job.destination.volume) => {
                            "Waiting for destination".into()
                        }
                        Status::Waiting => "Ready".into(),
                    };
                    ui.horizontal(|ui| {
                        p::badge(ui, t, &status);
                        short(ui, job.entry.name().into());
                    });
                    short(
                        ui,
                        format!(
                            "From  ·  {}  ·  {}",
                            job.source.volume.short(),
                            job.source.display(online).join(&job.entry.path).display()
                        ),
                    );
                    short(
                        ui,
                        format!(
                            "To  ·  {}  ·  {}",
                            job.destination.volume.short(),
                            job.destination.display(online).display()
                        ),
                    );
                    if let Status::Failed(reason) = &job.status {
                        ui.colored_label(t.warning, reason);
                    }
                    ui.add_enabled_ui(self.busy.is_none(), |ui| {
                        ui.horizontal(|ui| {
                            if matches!(job.status, Status::Failed(_))
                                && ui.button("Retry").clicked()
                            {
                                retry = Some(job.id);
                            }
                            if ui.button("Remove…").clicked() {
                                self.prompt = Some(Prompt::Remove(job.id));
                            }
                            ui.label(p::small(t, p::bytes(job.entry.size)));
                        });
                    });
                });
            }
        });
        if let Some(id) = retry {
            self.send(Command::Retry(id));
        }
    }

    fn guide(&self, ui: &mut Ui) {
        let t = self.shell.t;
        ui.heading("Catalog guide");
        ScrollArea::vertical().show(ui, |ui| {
            for (title, detail) in [
                ("Compare snapshots, not backups", "No other known means no matching evidence on a different cataloged volume. Size only is inconclusive. Hash match compares full SHA-256 at scan time, not current health. Different volumes can share a physical disk. Keep independent backups."),
                ("Choose a scan", "Metadata scans are fast. Enable fingerprints on both volumes for content comparison. Locked files may have no fingerprint. Links, offline placeholders, inaccessible entries and Atlas storage are skipped. Rescan to replace a snapshot."),
                ("Safe retrieval", "Retrieve queues a copy into an existing folder. Atlas checks both volume identities, source size and modification time, plus the snapshot hash if available. It verifies the staged copy and never replaces existing files. Metadata alone cannot detect all edits."),
                ("Shortcuts", "Ctrl+O   Add folder      Ctrl+F   Search      Ctrl+R   Retrieve\nF5   Refresh connections      Ctrl+B   Toggle sidebar\nDouble-click a file to retrieve it or right-click for more actions."),
            ] {
                p::panel(ui, t, |ui| {
                    ui.label(p::section(title));
                    ui.label(detail);
                });
            }
            ui.label(p::small(t, format!("Local catalog: {}", self.shell.dir.display())));
        });
    }

    fn dialog(&mut self, ctx: &Context) {
        let Some(prompt) = &mut self.prompt else {
            return;
        };
        let t = self.shell.t;
        let title = match prompt {
            Prompt::Scan { refresh: None, .. } => "Catalog a folder or drive",
            Prompt::Scan { .. } => "Replace this snapshot?",
            Prompt::Retrieve { .. } => "Queue an automatic copy",
            Prompt::Forget(_) => "Forget this catalog?",
            Prompt::Remove(_) => "Remove this retrieval?",
        };
        let mut submit = None;
        let closed = p::dialog(ctx, t, title, |ui| {
            let mut valid = true;
            let label = match prompt {
                Prompt::Scan {
                    path,
                    verify,
                    refresh,
                } => {
                    if refresh.is_some() {
                        short(ui, path.clone());
                        ui.label("The new scan replaces the old index, including any entries no longer accessible.");
                    } else {
                        ui.label("Select a local folder, or a drive root for the whole volume.");
                        folder_input(ui, path, &mut self.picker);
                        valid = !path.trim().is_empty();
                    }
                    ui.checkbox(verify, "Compute SHA-256 fingerprints");
                    ui.label(p::small(t, "Optional. Reads every accessible file and can take longer. Leave off for a fast metadata scan."));
                    "Scan"
                }
                Prompt::Retrieve { hit, path } => {
                    short(ui, hit.entry.path.clone());
                    ui.label("Choose an existing destination folder. Atlas will copy as soon as both volumes are available. Existing files are never replaced.");
                    folder_input(ui, path, &mut self.picker);
                    if hit.entry.hash.is_none() {
                        ui.colored_label(
                            t.warning,
                            "Metadata scan: only size and modified time identify this version.",
                        );
                    }
                    valid = !path.trim().is_empty();
                    "Queue copy"
                }
                Prompt::Forget(_) => {
                    ui.label("Remove the saved snapshot, not the files. Existing retrievals keep their own copy requests.");
                    "Forget"
                }
                Prompt::Remove(_) => {
                    ui.label("Cancel this request or clear its history. No source or destination files will be removed.");
                    "Remove"
                }
            };
            ui.horizontal(|ui| {
                if ui.button("Cancel").clicked() {
                    return true;
                }
                ui.add_enabled_ui(
                    valid && self.picker.is_none() && self.busy.is_none(),
                    |ui| {
                        if p::primary(ui, t, label).clicked() {
                            submit = Some(match prompt {
                                Prompt::Scan {
                                    path,
                                    verify,
                                    refresh: None,
                                } => Command::Scan(path.trim().into(), *verify),
                                Prompt::Scan {
                                    verify,
                                    refresh: Some(id),
                                    ..
                                } => Command::Rescan(*id, *verify),
                                Prompt::Retrieve { hit, path } => {
                                    Command::Queue(hit.clone(), path.trim().into())
                                }
                                Prompt::Forget(id) => Command::Forget(*id),
                                Prompt::Remove(id) => Command::Remove(*id),
                            });
                        }
                    },
                );
                submit.is_some()
            })
            .inner
        });
        if closed {
            self.prompt = None;
            self.picker = None;
        }
        if let Some(command) = submit {
            if matches!(command, Command::Queue(..)) {
                self.page = 2;
            }
            self.send(command);
        }
    }
}

fn folder_input(
    ui: &mut Ui,
    path: &mut String,
    picker: &mut Option<Arc<p::Latest<Option<PathBuf>>>>,
) {
    if let Some(value) = picker.as_ref().and_then(|v| v.take()) {
        if let Some(folder) = value {
            *path = folder.display().to_string();
        }
        *picker = None;
    }
    ui.horizontal(|ui| {
        ui.add(
            TextEdit::singleline(path)
                .hint_text("Absolute folder path")
                .desired_width(310.),
        );
        if picker.is_some() {
            ui.spinner();
        } else if ui.button("Browse…").clicked() {
            let response = p::Latest::new(ui.ctx());
            *picker = Some(response.clone());
            std::thread::spawn(move || response.post(rfd::FileDialog::new().pick_folder()));
        }
    });
}

impl eframe::App for Atlas {
    fn update(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        self.receive();
        if self.prompt.is_none() && self.fatal.is_none() {
            if ctx.input(|i| i.modifiers.ctrl && i.key_pressed(Key::F)) {
                self.page = 0;
            }
            if self.busy.is_none() {
                if ctx.input_mut(|i| i.consume_key(Modifiers::CTRL, Key::O)) {
                    self.prompt = Some(scan_prompt(String::new()));
                } else if let Some(path) = p::dropped(ctx).into_iter().next() {
                    self.prompt = Some(scan_prompt(path.display().to_string()));
                } else if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::F5)) {
                    self.send(Command::Refresh);
                }
            }
        }
        self.shell.nav(
            ctx,
            &mut self.page,
            &[
                ("\u{e721}", "Catalog"),
                ("\u{eda2}", "Volumes"),
                ("\u{e896}", "Retrievals"),
                ("\u{e897}", "Guide"),
            ],
            "Ctrl+F  Search\nCtrl+O  Add folder",
        );
        let t = self.shell.t;
        p::body(t).show(ctx, |ui| {
            if let Some(error) = &self.fatal {
                p::empty(ui, t, "\u{e7ba}", "Catalog could not be opened", error);
                return;
            }
            self.activity(ui);
            match self.page {
                0 => self.catalog(ui),
                1 => self.volumes(ui),
                2 => self.jobs(ui),
                _ => self.guide(ui),
            }
        });
        self.dialog(ctx);
        self.shell.finish(ctx);
    }
}
