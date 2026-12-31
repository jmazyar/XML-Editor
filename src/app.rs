//! The window: the menu bar, the open file with its tables, and the compare
//! view.

use crate::chrome;
use crate::colors::Colors;
use crate::compare_view::CompareView;
use crate::field;
use crate::grid::{Command, Grid, Setting};
use crate::scroll::{file_size, grouped};
use crate::settings::{self, Settings};
use crate::tools_view::{Answer, Form, Kind, Wanted};
use crate::update::{self, Update};
use eframe::egui;
use egui::{Context, Frame, Id, Key, KeyboardShortcut, Modifiers, Panel, Ui};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use xml_core::check::{Problem, check};
use xml_core::convert::to_utf8;
use xml_core::edits::Edits;
use xml_core::find::{Hit, find};
use xml_core::path::{Found, Path as Wish, Search};
use xml_core::rows::{Encoding, Place, Table, is_utf16, start_of};
use xml_core::save::{Saving, Stamp};
use xml_core::task::Task;
use xml_core::tools::{Source, Tool};
use xml_core::validate::{Report, validate};

const OPEN: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::O);
const SAVE: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::S);
const SAVE_AS: KeyboardShortcut =
    KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::S);
const UNDO: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::Z);
const REDO: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::Y);
const REDO_TOO: KeyboardShortcut =
    KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::Z);
const EDIT: KeyboardShortcut = KeyboardShortcut::new(Modifiers::NONE, Key::F2);
const INSERT: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::I);
const DUPLICATE: KeyboardShortcut =
    KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::D);
const DELETE: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::Delete);
const FIND: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::F);
const FIND_PATH: KeyboardShortcut =
    KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::F);
const FIND_NEXT: KeyboardShortcut = KeyboardShortcut::new(Modifiers::NONE, Key::F3);
const REPLACE: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::H);
const GO_TO: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::G);
const COMPARE: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::D);
const RELOAD: KeyboardShortcut = KeyboardShortcut::new(Modifiers::NONE, Key::F5);
const NESTED: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::E);
const ABOUT: KeyboardShortcut = KeyboardShortcut::new(Modifiers::NONE, Key::F1);
const UP: KeyboardShortcut = KeyboardShortcut::new(Modifiers::ALT, Key::ArrowUp);

/// An element that is, or was, shown as a table.
struct Level {
    place: Place,
    table: Option<Table>,
    grid: Grid,
    search: Option<Task<Option<Hit>>>,
}

impl Level {
    fn new(place: Place) -> Self {
        Self {
            place,
            table: None,
            grid: Grid::default(),
            search: None,
        }
    }
}

struct Document {
    path: PathBuf,
    /// As it was when it was opened.
    stamp: Stamp,
    encoding: Encoding,
    /// From the root element down to the innermost table.
    levels: Vec<Level>,
    current: usize,
    edits: Edits,
    /// Goes on after the last element that was found by its path.
    by_path: Option<Search>,
}

impl Document {
    fn open(path: &Path) -> std::io::Result<Self> {
        let stamp = Stamp::of(path)?;
        let start = start_of(path)?;
        let levels: Vec<Level> = start.path.into_iter().map(Level::new).collect();
        Ok(Self {
            stamp,
            edits: Edits::default(),
            path: path.to_owned(),
            encoding: start.encoding,
            current: levels.len() - 1,
            levels,
            by_path: None,
        })
    }

    /// Takes over what is being typed.
    fn commit(&mut self) {
        let grid = &mut self.levels[self.current].grid;
        grid.commit(&mut self.edits, self.encoding);
    }

    fn unsaved(&self) -> bool {
        !self.edits.is_empty() || self.levels[self.current].grid.is_editing()
    }

    /// Closes the file, and reads it again when its tables are shown.
    fn read_again(&mut self) {
        for level in &mut self.levels {
            level.search = None;
            if level.table.take().is_some() {
                level.grid.keep_place();
            }
        }
    }

    /// Goes on with the file at `path`, which has all changes now.
    fn saved(&mut self, path: PathBuf) -> std::io::Result<()> {
        let stamp = Stamp::of(&path)?;
        // The tables are at other places in it.
        let moved = |level: &Level| self.edits.moved(level.place.offset);
        let places: Vec<u64> = self.levels.iter().map_while(moved).collect();
        self.levels.truncate(places.len().max(1));
        for (level, offset) in self.levels.iter_mut().zip(places) {
            level.place.offset = offset;
        }
        self.current = self.current.min(self.levels.len() - 1);
        self.edits = Edits::default();
        self.by_path = None;
        self.stamp = stamp;
        self.path = path;
        Ok(())
    }

    /// Shows an element that was found, with the tables around it.
    fn show(&mut self, found: Found) {
        self.commit();
        let known = self.levels.iter().zip(&found.tables);
        let known = known.take_while(|(level, table)| level.place == **table).count();
        // Those that are open already stay as they are.
        self.levels.truncate(known);
        self.levels.extend(found.tables.into_iter().skip(known).map(Level::new));
        self.current = self.levels.len() - 1;
        let grid = &mut self.levels[self.current].grid;
        grid.find = found.row;
        grid.find_column = found.column;
        grid.notice = None;
    }

    /// Shows an element inside of the current table.
    fn enter(&mut self, place: Place) {
        self.commit();
        self.levels.truncate(self.current + 1);
        self.levels.push(Level::new(place));
        self.current += 1;
    }
}

#[derive(Clone, Copy, PartialEq)]
enum View {
    Table,
    Compare,
}

/// What to do after changes were saved, or given up.
#[derive(Clone)]
enum Leave {
    Exit,
    /// Starts the new app at this path.
    Restart(PathBuf),
    CloseFile,
    Reload,
    Open(PathBuf),
    /// Shows the row at a position of the file.
    ShowIn(PathBuf, u64),
}

/// What a file is written for.
enum Purpose {
    Save,
    /// With the number that the tool counts.
    Tool(Kind, Arc<AtomicU64>),
    Convert,
}

/// A file that is being written.
struct Job {
    purpose: Purpose,
    saving: Saving,
    target: PathBuf,
    then: Option<Leave>,
}

enum Dialog {
    /// There are changes that were not saved.
    Unsaved(Leave),
    /// What did not work, and why.
    Error(&'static str, String),
    /// With the text typed so far.
    GoTo(String),
    About,
    /// The path to look for, and what is wrong with it.
    Path(String, Option<String>),
    /// What checking a file against a schema found.
    Validated(Report),
    Tool(Form),
    /// What checking a file found.
    Checked(Option<Problem>),
}

pub struct App {
    icon: egui::TextureHandle,
    view: View,
    document: Option<Document>,
    error: Option<String>,
    compare: CompareView,
    dialog: Option<Dialog>,
    colors: Colors,
    /// The usual colors, while those that the app was started in are shown.
    usual: Option<Colors>,
    /// The settings as they are in the file next to the app, if there is one.
    kept: Option<Settings>,
    /// What the task bar shows.
    title: String,
    job: Option<Job>,
    /// The file is being looked through for mistakes.
    checking: Option<Task<Option<Problem>>>,
    /// The file is checked against a schema.
    validating: Option<Task<Report>>,
    /// An element is looked for by its path.
    path_search: Option<Task<(Search, Option<Found>)>>,
    /// The last path, and whether it was looked for after `wanted`.
    path_text: String,
    path_was_last: bool,
    /// What was looked for last.
    wanted: Option<Wanted>,
    /// A file that has to be converted before it can be opened.
    utf16: Option<PathBuf>,
    /// Keep the old file when saving.
    backup: bool,
    update: Update,
    /// Show the elements inside of rows in place.
    nested: bool,
    /// The window may close.
    leaving: bool,
}

impl App {
    pub fn new(ctx: &Context) -> Self {
        // Drawn for small sizes, at twice the size it is shown in.
        let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/app_icon_small.png"))
            .expect("the icon is a PNG file");
        let size = [icon.width as usize, icon.height as usize];
        let image = egui::ColorImage::from_rgba_unmultiplied(size, &icon.rgba);
        let mut app = Self {
            icon: ctx.load_texture("icon", image, egui::TextureOptions::LINEAR),
            view: View::Table,
            document: None,
            error: None,
            compare: CompareView::default(),
            dialog: None,
            colors: Colors::default(),
            usual: None,
            kept: None,
            title: String::new(),
            job: None,
            checking: None,
            validating: None,
            path_search: None,
            path_text: String::new(),
            path_was_last: false,
            wanted: None,
            utf16: None,
            backup: false,
            update: Update::default(),
            nested: false,
            leaving: false,
        };
        match settings::path().and_then(|path| settings::load(&path)) {
            Ok(kept) => app.kept = kept,
            Err(error) => {
                app.dialog = Some(Dialog::Error("The settings were not read", error.to_string()));
            }
        }
        let settings = app.kept.unwrap_or_default();
        app.backup = settings.backup;
        app.nested = settings.nested;
        app.compare.options.ignore_space = settings.ignore_space;
        app.set_colors(ctx, settings.colors);
        app
    }

    fn set_colors(&mut self, ctx: &Context, colors: Colors) {
        self.colors = colors;
        colors.apply(ctx);
    }

    /// Shows other colors than usual, without keeping them.
    pub fn start_in(&mut self, ctx: &Context, colors: Colors) {
        self.usual = Some(self.colors);
        self.set_colors(ctx, colors);
    }

    fn settings(&self) -> Settings {
        Settings {
            colors: self.usual.unwrap_or(self.colors),
            backup: self.backup,
            nested: self.nested,
            ignore_space: self.compare.options.ignore_space,
        }
    }

    /// Makes the settings file, or removes it.
    fn keep_settings(&mut self, keep: bool) {
        let settings = self.settings();
        let done = settings::path().and_then(|path| {
            if keep {
                settings::save(&path, &settings)
            } else {
                settings::remove(&path)
            }
        });
        match done {
            Ok(()) => self.kept = keep.then_some(settings),
            Err(error) => {
                let what = if keep {
                    "The settings were not saved"
                } else {
                    "The settings file was not removed"
                };
                let text = format!("{error}\n\nIt is {} in the folder of the app.", settings::FILE);
                self.dialog = Some(Dialog::Error(what, text));
            }
        }
    }

    /// Writes the settings file, if there is one, when something was changed.
    fn update_settings(&mut self) {
        let settings = self.settings();
        if self.kept.is_some_and(|kept| kept != settings) {
            // Also if it fails, so that it is not tried again all the time.
            self.kept = Some(settings);
            self.keep_settings(true);
        }
    }

    pub fn open(&mut self, path: &Path) {
        self.view = View::Table;
        self.error = None;
        // First, so that work on the last file ends.
        self.document = None;
        self.checking = None;
        self.validating = None;
        self.path_search = None;
        self.utf16 = is_utf16(path).then(|| path.to_owned());
        match Document::open(path) {
            Ok(document) => self.document = Some(document),
            Err(error) => self.error = Some(format!("{}: {error}", path.display())),
        }
    }

    pub fn compare(&mut self, left: &Path, right: &Path) {
        self.view = View::Compare;
        self.compare.set_path(0, left);
        self.compare.set_path(1, right);
        self.compare.start();
    }

    fn choose_file(&mut self, ctx: &Context) {
        let dialog = rfd::FileDialog::new()
            .add_filter(
                "XML files",
                &["xml", "xsd", "xsl", "xslt", "svg", "rss", "kml", "gpx"],
            )
            .add_filter("All files", &["*"]);
        if let Some(path) = dialog.pick_file() {
            self.leave(ctx, Leave::Open(path));
        }
    }

    /// Asks first if there are changes that would be lost.
    fn leave(&mut self, ctx: &Context, leave: Leave) {
        if self.document.as_ref().is_some_and(Document::unsaved) {
            self.dialog = Some(Dialog::Unsaved(leave));
        } else {
            self.leave_now(ctx, leave);
        }
    }

    fn leave_now(&mut self, ctx: &Context, leave: Leave) {
        match leave {
            // It has buttons to save or discard them.
            Leave::Exit | Leave::Restart(_) if self.compare.unsaved() => {
                self.view = View::Compare;
                self.compare.notice =
                    Some("Save or discard the changes to the compared files first.".into());
            }
            Leave::Exit => {
                self.leaving = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            Leave::Restart(app) => {
                let file = self.document.as_ref().map(|d| d.path.as_path());
                match update::restart(&app, file) {
                    Ok(()) => self.leave_now(ctx, Leave::Exit),
                    Err(_) => {
                        let text = "The new build is in place. Close the app and start it again.";
                        self.dialog = Some(Dialog::Error("The app did not start again", text.into()));
                    }
                }
            }
            Leave::CloseFile => self.document = None,
            Leave::Reload => {
                if let Some(path) = self.document.as_ref().map(|d| d.path.clone()) {
                    self.open(&path);
                }
            }
            Leave::Open(path) => self.open(&path),
            Leave::ShowIn(path, offset) => {
                self.open(&path);
                self.show_position(offset);
            }
        }
    }

    fn show_position(&mut self, offset: u64) {
        self.view = View::Table;
        if let Some(document) = &mut self.document {
            document.commit();
            document.levels[document.current].grid.find = Some(offset);
        }
    }

    /// Does what the compare view asked for.
    fn after_compare(&mut self, ctx: &Context) {
        if let Some((path, offset)) = self.compare.show_in_table.take() {
            // The same file stays open, with its changes.
            if self.document.as_ref().is_some_and(|d| d.path == path) {
                self.show_position(offset);
            } else {
                self.leave(ctx, Leave::ShowIn(path, offset));
            }
        }
        for path in std::mem::take(&mut self.compare.saved) {
            let shown = |d: &Document| d.path == path && !d.unsaved();
            if self.document.as_ref().is_some_and(shown) {
                self.open(&path);
                self.view = View::Compare;
            }
        }
    }

    /// Writes the file, under another name if `target` has one.
    fn save(&mut self, target: Option<PathBuf>, then: Option<Leave>) {
        let Some(document) = &mut self.document else {
            return;
        };
        document.commit();
        if target.is_none() && document.edits.is_empty() {
            return;
        }
        let target = target.unwrap_or_else(|| document.path.clone());
        let edits = document.edits.clone();
        match Saving::start(&document.path, document.stamp, edits, &target) {
            Ok(saving) => {
                self.job = Some(Job {
                    purpose: Purpose::Save,
                    saving,
                    target,
                    then,
                });
            }
            Err(error) => self.dialog = Some(Dialog::Error(NOT_SAVED, not_saved(&target, &error))),
        }
    }

    fn save_as(&mut self) {
        let Some(document) = &self.document else {
            return;
        };
        let name = document.path.file_name().unwrap_or_default();
        let mut dialog = rfd::FileDialog::new().set_file_name(name.to_string_lossy());
        if let Some(folder) = document.path.parent() {
            dialog = dialog.set_directory(folder);
        }
        if let Some(path) = dialog.save_file() {
            self.save(Some(path), None);
        }
    }

    /// Shows how far saving is, and ends it.
    fn saving(&mut self, ctx: &Context) {
        let Some(job) = &self.job else {
            return;
        };
        if !job.saving.written() {
            let shown = egui::Modal::new(Id::unique("saving")).show(ctx, |ui| {
                ui.set_width(300.0);
                ui.heading("Saving…");
                ui.add_space(6.0);
                ui.add(egui::ProgressBar::new(job.saving.progress()).show_percentage());
                ui.weak("The old file stays as it is until the new one is complete.");
                ui.add_space(6.0);
                ui.button("Stop").clicked()
            });
            if shown.inner {
                self.job = None;
            }
            ctx.request_repaint_after(Duration::from_millis(50));
            return;
        }
        let Some(job) = self.job.take() else {
            return;
        };
        if !matches!(job.purpose, Purpose::Save) {
            self.tool_done(ctx, job);
            ctx.request_repaint();
            return;
        }
        let Some(document) = &mut self.document else {
            return;
        };
        document.read_again();
        let result = job.saving.finish(self.backup);
        match result.and_then(|()| document.saved(job.target.clone())) {
            Ok(()) => {
                if let Some(leave) = job.then {
                    self.leave_now(ctx, leave);
                }
            }
            Err(error) => self.dialog = Some(Dialog::Error(NOT_SAVED, not_saved(&job.target, &error))),
        }
        ctx.request_repaint();
    }

    /// Puts the file that a tool wrote in its place, and goes on with it.
    fn tool_done(&mut self, ctx: &Context, job: Job) {
        let real = |path: &Path| path.canonicalize().ok();
        // The open file itself may be replaced.
        let own = self
            .document
            .as_mut()
            .filter(|d| real(&d.path).is_some_and(|path| Some(path) == real(&job.target)));
        let is_own = own.is_some();
        if let Some(document) = own {
            document.read_again();
        }
        if let Err(error) = job.saving.finish(self.backup) {
            self.dialog = Some(Dialog::Error(NOT_SAVED, not_saved(&job.target, &error)));
            return;
        }
        let (opens, notice) = match &job.purpose {
            Purpose::Tool(kind, count) => {
                let count = grouped(count.load(Ordering::Relaxed));
                (kind.opens(), kind.result(&count))
            }
            Purpose::Save | Purpose::Convert => (true, String::new()),
        };
        if is_own {
            self.open(&job.target);
        } else if opens {
            self.leave(ctx, Leave::Open(job.target));
        }
        if let Some(document) = &mut self.document
            && !notice.is_empty()
        {
            document.levels[document.current].grid.notice = Some(notice);
        }
    }

    /// Asks for the name of a new file beside `path`.
    fn new_file(path: &Path, mark: &str, ending: Option<&str>) -> Option<PathBuf> {
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        let old = path.extension().map(|e| e.to_string_lossy().into_owned());
        let ending = ending.map(str::to_owned).or(old).unwrap_or("xml".into());
        let mut dialog = rfd::FileDialog::new().set_file_name(format!("{stem}{mark}.{ending}"));
        if let Some(folder) = path.parent() {
            dialog = dialog.set_directory(folder);
        }
        dialog.save_file()
    }

    fn ask_tool(&mut self, kind: Kind) {
        if let Some(document) = &mut self.document {
            document.commit();
            let column = document.levels[document.current].grid.selected_column();
            let form = Form::new(kind, column, self.wanted.as_ref());
            self.dialog = Some(Dialog::Tool(form));
        }
    }

    fn run_tool(&mut self, kind: Kind, tool: Tool) {
        let Some(document) = &self.document else {
            return;
        };
        let (mark, ending) = match kind {
            Kind::Csv => ("", Some("csv")),
            Kind::Json => ("", Some("json")),
            Kind::Split => ("-1", None),
            _ => ("-new", None),
        };
        let Some(target) = Self::new_file(&document.path, mark, ending) else {
            return;
        };
        let source = Source {
            path: document.path.clone(),
            stamp: document.stamp,
            edits: document.edits.clone(),
            table: document.levels[document.current].place.offset,
            encoding: document.encoding,
        };
        match source.start(tool, &target) {
            Ok((saving, count)) => {
                self.job = Some(Job {
                    purpose: Purpose::Tool(kind, count),
                    saving,
                    target,
                    then: None,
                });
            }
            Err(error) => self.dialog = Some(Dialog::Error(NOT_SAVED, not_saved(&target, &error))),
        }
    }

    fn convert(&mut self, path: &Path) {
        let Some(target) = Self::new_file(path, "-utf8", None) else {
            return;
        };
        match to_utf8(path, &target) {
            Ok(saving) => {
                self.job = Some(Job {
                    purpose: Purpose::Convert,
                    saving,
                    target,
                    then: None,
                });
            }
            Err(error) => self.dialog = Some(Dialog::Error(NOT_SAVED, not_saved(&target, &error))),
        }
    }

    /// Looks for the next match, from the selected row on, or after it.
    fn search(&mut self, skip: bool) {
        let (Some(document), Some(wanted)) = (&mut self.document, &self.wanted) else {
            return;
        };
        document.commit();
        let (path, encoding) = (document.path.clone(), document.encoding);
        let level = &mut document.levels[document.current];
        let row = level.grid.selected_in_file();
        let seen = level.table.as_mut().and_then(|t| t.row(row));
        let from = (seen.map(|(rows, at)| rows[at].offset), skip);
        let (table, matcher) = (level.place.offset, wanted.matcher());
        let size = document.stamp.len.saturating_sub(table);
        let task = Task::start(size, move |progress| {
            find(&path, encoding, table, from, &matcher, progress)
        });
        match task {
            Ok(task) => level.search = Some(task),
            Err(error) => level.grid.notice = Some(error.to_string()),
        }
    }

    /// Finds the next one of what was looked for last.
    fn find_next(&mut self) {
        if self.path_was_last {
            self.search_path();
        } else if self.wanted.is_some() {
            self.search(true);
        } else {
            self.ask_tool(Kind::Find);
        }
    }

    /// Looks for the next element with the last path.
    fn search_path(&mut self) {
        let Some(document) = &mut self.document else {
            return;
        };
        document.commit();
        let mut search = match (document.by_path.take(), Wish::parse(&self.path_text)) {
            (Some(search), _) => search,
            (None, Ok(path)) => Search::new(path, document.encoding),
            (None, Err(why)) => {
                self.dialog = Some(Dialog::Path(self.path_text.clone(), Some(why)));
                return;
            }
        };
        let path = document.path.clone();
        let task = Task::start(document.stamp.len, move |progress| {
            let found = search.next(&path, progress)?;
            Ok((search, found))
        });
        match task {
            Ok(task) => self.path_search = Some(task),
            Err(error) => self.notice(error.to_string()),
        }
    }

    /// Shows a message below the table.
    fn notice(&mut self, text: String) {
        if let Some(document) = &mut self.document {
            document.levels[document.current].grid.notice = Some(text);
        }
    }

    fn start_validating(&mut self) {
        let Some(document) = &mut self.document else {
            return;
        };
        document.commit();
        let mut dialog = rfd::FileDialog::new()
            .set_title("Choose the schema")
            .add_filter("XSD schemas", &["xsd"])
            .add_filter("All files", &["*"]);
        if let Some(folder) = document.path.parent() {
            dialog = dialog.set_directory(folder);
        }
        let Some(schema) = dialog.pick_file() else {
            return;
        };
        let (path, encoding) = (document.path.clone(), document.encoding);
        let task = Task::start(document.stamp.len, move |progress| {
            validate(&path, encoding, &schema, progress)
        });
        match task {
            Ok(task) => self.validating = Some(task),
            Err(error) => self.notice(error.to_string()),
        }
    }

    /// Shows how far reading the file for a path or a schema is, and ends it.
    fn reading(&mut self, ctx: &Context) {
        if let Some(task) = &self.path_search {
            match task.take() {
                None => {
                    if wait(ctx, "Searching…", task.progress()) {
                        self.path_search = None;
                    }
                }
                Some(result) => {
                    self.path_search = None;
                    ctx.request_repaint();
                    match result {
                        Ok((search, Some(found))) => {
                            if let Some(document) = &mut self.document {
                                document.show(found);
                                document.by_path = Some(search);
                            }
                        }
                        Ok((_, None)) => self.notice(
                            "Nothing more was found. F3 starts at the top of the file.".into(),
                        ),
                        Err(error) => self.notice(error.to_string()),
                    }
                }
            }
        }
        if let Some(task) = &self.validating {
            match task.take() {
                None => {
                    if wait(ctx, "Checking against the schema…", task.progress()) {
                        self.validating = None;
                    }
                }
                Some(result) => {
                    self.validating = None;
                    ctx.request_repaint();
                    self.dialog = Some(match result {
                        Ok(report) => Dialog::Validated(report),
                        Err(error) => Dialog::Error("The file was not checked", error.to_string()),
                    });
                }
            }
        }
    }

    fn start_check(&mut self) {
        let Some(document) = &mut self.document else {
            return;
        };
        document.commit();
        let (path, encoding) = (document.path.clone(), document.encoding);
        let task = Task::start(document.stamp.len, move |progress| {
            check(&path, encoding, progress)
        });
        match task {
            Ok(task) => self.checking = Some(task),
            Err(error) => {
                document.levels[document.current].grid.notice = Some(error.to_string());
            }
        }
    }

    /// Shows how far checking is, and what it found.
    fn checking(&mut self, ctx: &Context) {
        let Some(task) = &self.checking else {
            return;
        };
        if let Some(result) = task.take() {
            self.checking = None;
            match result {
                Ok(found) => self.dialog = Some(Dialog::Checked(found)),
                Err(error) => {
                    if let Some(document) = &mut self.document {
                        let grid = &mut document.levels[document.current].grid;
                        grid.notice = Some(error.to_string());
                    }
                }
            }
            ctx.request_repaint();
            return;
        }
        let shown = egui::Modal::new(Id::unique("checking")).show(ctx, |ui| {
            ui.set_width(300.0);
            ui.heading("Checking the XML…");
            ui.add_space(6.0);
            ui.add(egui::ProgressBar::new(task.progress()).show_percentage());
            ui.add_space(6.0);
            ui.button("Stop").clicked()
        });
        if shown.inner {
            self.checking = None;
        }
        ctx.request_repaint_after(Duration::from_millis(50));
    }

    fn undo(&mut self, redo: bool) {
        if let Some(document) = &mut self.document {
            document.commit();
            if redo {
                document.edits.redo();
            } else {
                document.edits.undo();
            }
        }
    }

    fn command(&mut self, command: Command) {
        if let Some(document) = &mut self.document {
            document.commit();
            document.levels[document.current].grid.command = Some(command);
        }
    }

    fn show_compare(&mut self) {
        self.view = View::Compare;
        if let Some(document) = &self.document
            && self.compare.paths[0].is_empty()
        {
            self.compare.set_path(0, &document.path);
        }
    }

    fn up(&mut self) {
        if let Some(document) = &mut self.document {
            document.commit();
            document.current = document.current.saturating_sub(1);
        }
    }

    fn shortcuts(&mut self, ctx: &Context) {
        let pressed = |keys: &KeyboardShortcut| ctx.input_mut(|i| i.consume_shortcut(keys));
        if pressed(&ABOUT) {
            self.dialog = Some(Dialog::About);
        }
        if pressed(&OPEN) {
            self.choose_file(ctx);
        }
        // Before Compare, which has the same letter.
        let has_table = self.view == View::Table && self.document.is_some();
        if has_table && pressed(&DUPLICATE) {
            self.command(Command::DuplicateRow);
        }
        if pressed(&COMPARE) {
            self.show_compare();
        }
        if has_table && pressed(&NESTED) {
            self.nested = !self.nested;
        }
        if has_table {
            if pressed(&SAVE_AS) {
                self.save_as();
            }
            if pressed(&SAVE) {
                self.save(None, None);
            }
            // A text field has its own.
            if !ctx.text_edit_focused() {
                if pressed(&REDO) || pressed(&REDO_TOO) {
                    self.undo(true);
                }
                if pressed(&UNDO) {
                    self.undo(false);
                }
            }
            if pressed(&INSERT) {
                self.command(Command::InsertRow);
            }
            // Before Find, which has the same letter.
            if pressed(&FIND_PATH) {
                self.dialog = Some(Dialog::Path(self.path_text.clone(), None));
            }
            if pressed(&FIND) {
                self.ask_tool(Kind::Find);
            }
            if pressed(&REPLACE) {
                self.ask_tool(Kind::Replace);
            }
            if pressed(&FIND_NEXT) {
                self.find_next();
            }
            if pressed(&GO_TO) {
                self.dialog = Some(Dialog::GoTo(String::new()));
            }
            if pressed(&RELOAD) {
                self.leave(ctx, Leave::Reload);
            }
            if pressed(&UP) {
                self.up();
            }
        }
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            let files = i.raw.dropped_files.iter();
            files.map(|f| f.path().to_owned()).collect()
        });
        match &dropped[..] {
            [] => {}
            // Its changes have to be saved or discarded first.
            _ if self.view == View::Compare && self.compare.unsaved() => {}
            [left, right, ..] => {
                if self.compare.unsaved() {
                    self.view = View::Compare;
                } else {
                    self.compare(left, right);
                }
            }
            [file] if self.view == View::Compare => {
                // Fills the first empty side.
                let side = usize::from(!self.compare.paths[0].is_empty());
                self.compare.set_path(side, file);
            }
            [file] => self.leave(ctx, Leave::Open(file.clone())),
        }
    }

    fn menus(&mut self, ui: &mut Ui) {
        ui.spacing_mut().interact_size.y = chrome::HEIGHT;
        egui::MenuBar::new().ui(ui, |ui| {
            ui.add_space(if chrome::OWN_BUTTONS {
                8.0
            } else {
                chrome::MAC_BUTTONS
            });
            let icon = egui::Image::new(&self.icon).fit_to_exact_size(egui::vec2(18.0, 18.0));
            ui.add(icon);
            ui.add_space(2.0);
            let item = |ui: &mut Ui, enabled: bool, text: &str, keys: &KeyboardShortcut| {
                let keys = ui.ctx().format_shortcut(keys);
                let button = egui::Button::new(text).shortcut_text(keys);
                let clicked = ui.add_enabled(enabled, button).clicked();
                if clicked {
                    ui.close();
                }
                clicked
            };
            let has_table = self.view == View::Table && self.document.is_some();
            ui.menu_button("File", |ui| {
                let ctx = ui.ctx().clone();
                if item(ui, true, "Open…", &OPEN) {
                    self.choose_file(&ctx);
                }
                if item(ui, has_table, "Reload", &RELOAD) {
                    self.leave(&ctx, Leave::Reload);
                }
                ui.separator();
                let unsaved = self.document.as_ref().is_some_and(Document::unsaved);
                if item(ui, has_table && unsaved, "Save", &SAVE) {
                    self.save(None, None);
                }
                if item(ui, has_table, "Save as…", &SAVE_AS) {
                    self.save_as();
                }
                ui.checkbox(&mut self.backup, "Keep the old file as .bak")
                    .on_hover_text("When saving");
                ui.separator();
                let mut keep = self.kept.is_some();
                let hint = "In the file xml-editor.ini. Without this, the app forgets them when it is closed, and the file is removed.";
                if ui
                    .checkbox(&mut keep, "Keep the settings next to the app")
                    .on_hover_text(hint)
                    .changed()
                {
                    self.keep_settings(keep);
                }
                ui.separator();
                if ui
                    .add_enabled(has_table, egui::Button::new("Close file"))
                    .clicked()
                {
                    self.leave(&ctx, Leave::CloseFile);
                    ui.close();
                }
                ui.separator();
                if ui.button("Exit").clicked() {
                    self.leave(&ctx, Leave::Exit);
                    ui.close();
                }
            });
            ui.menu_button("Edit", |ui| {
                let edits = self.document.as_ref().map(|d| &d.edits);
                let undo = has_table && edits.is_some_and(Edits::can_undo);
                let redo = has_table && edits.is_some_and(Edits::can_redo);
                if item(ui, undo, "Undo", &UNDO) {
                    self.undo(false);
                }
                if item(ui, redo, "Redo", &REDO) {
                    self.undo(true);
                }
                ui.separator();
                for (text, keys, command) in [
                    ("Edit value", &EDIT, Command::Edit),
                    ("Insert row below", &INSERT, Command::InsertRow),
                    ("Duplicate row", &DUPLICATE, Command::DuplicateRow),
                    ("Delete row, or bring it back", &DELETE, Command::DeleteRow),
                ] {
                    if item(ui, has_table, text, keys) {
                        self.command(command);
                    }
                }
                let large = egui::Button::new("Edit value in a window…");
                if ui.add_enabled(has_table, large).clicked() {
                    self.command(Command::EditLarge);
                    ui.close();
                }
                ui.separator();
                if item(ui, has_table, "Find…", &FIND) {
                    self.ask_tool(Kind::Find);
                }
                if item(ui, has_table, "Find by path…", &FIND_PATH) {
                    self.dialog = Some(Dialog::Path(self.path_text.clone(), None));
                }
                let again = self.path_was_last || self.wanted.is_some();
                if item(ui, has_table && again, "Find next", &FIND_NEXT) {
                    self.find_next();
                }
                if item(ui, has_table, "Replace…", &REPLACE) {
                    self.ask_tool(Kind::Replace);
                }
            });
            ui.menu_button("View", |ui| {
                if choice(ui, true, self.view == View::Table, "Table", None) {
                    self.view = View::Table;
                }
                if choice(ui, true, self.view == View::Compare, "Compare", None) {
                    self.show_compare();
                }
                ui.separator();
                let text = "Open all nested elements in the rows";
                if choice(ui, has_table, self.nested, text, Some(&NESTED)) {
                    self.nested = !self.nested;
                }
                ui.separator();
                // In line with the items that can have a check mark.
                let room = egui::Atom::custom(egui::IdSalt::new("mark"), egui::vec2(12.0, 12.0));
                ui.menu_button((room, "Color style"), |ui| {
                    for colors in Colors::ALL {
                        if choice(ui, true, self.colors == colors, colors.name(), None) {
                            self.usual = None;
                            self.set_colors(ui.ctx(), colors);
                        }
                        if colors == Colors::System {
                            ui.separator();
                        }
                    }
                });
            });
            ui.menu_button("Go", |ui| {
                if item(ui, has_table, "Go to row…", &GO_TO) {
                    self.dialog = Some(Dialog::GoTo(String::new()));
                }
                if item(ui, has_table, "Up to the outer table", &UP) {
                    self.up();
                }
            });
            ui.menu_button("Tools", |ui| {
                if item(ui, true, "Compare files…", &COMPARE) {
                    self.show_compare();
                }
                let plain = |ui: &mut Ui, text: String| {
                    let clicked = ui.add_enabled(has_table, egui::Button::new(text)).clicked();
                    if clicked {
                        ui.close();
                    }
                    clicked
                };
                if plain(ui, "Check the XML".to_owned()) {
                    self.start_check();
                }
                if plain(ui, "Check against a schema (XSD)…".to_owned()) {
                    self.start_validating();
                }
                for group in [
                    &[Kind::Sort, Kind::Filter, Kind::Unique][..],
                    &[Kind::Fill, Kind::Rename, Kind::Remove],
                    &[Kind::Split, Kind::Join],
                    &[Kind::Csv, Kind::Json],
                ] {
                    ui.separator();
                    for &kind in group {
                        if plain(ui, format!("{}…", kind.title())) {
                            self.ask_tool(kind);
                        }
                    }
                }
            });
            ui.menu_button("Help", |ui| {
                if item(ui, true, "About and updates", &ABOUT) {
                    self.dialog = Some(Dialog::About);
                }
            });
            chrome::bar(ui, &self.title);
        });
    }

    fn set_title(&mut self, ctx: &Context) {
        let title = match (&self.document, self.view) {
            (_, View::Compare) => "Compare files".to_owned(),
            (Some(document), View::Table) => {
                let name = document.path.file_name().unwrap_or_default();
                let mark = if document.unsaved() { "• " } else { "" };
                format!("{mark}{}", name.to_string_lossy())
            }
            (None, View::Table) => String::new(),
        };
        if title != self.title {
            let full = if title.is_empty() {
                "XML Editor".to_owned()
            } else {
                format!("{title} - XML Editor")
            };
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(full));
            self.title = title;
        }
    }

    fn table(&mut self, ui: &mut Ui, keys: bool) {
        let Some(document) = &mut self.document else {
            let mut convert = None;
            ui.vertical_centered(|ui| {
                ui.add_space(ui.available_height() * 0.35);
                if let Some(error) = &self.error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                    ui.add_space(8.0);
                }
                if let Some(path) = &self.utf16 {
                    ui.label("The file is in UTF-16. A copy in UTF-8 can be opened.");
                    if ui.button("Make a UTF-8 copy…").clicked() {
                        convert = Some(path.clone());
                    }
                    ui.add_space(16.0);
                }
                ui.heading("Open an XML file of any size");
                ui.weak("Drop a file here, or two files to compare them.");
                ui.add_space(8.0);
                if ui.button("Open…").clicked() {
                    let ctx = ui.ctx().clone();
                    self.choose_file(&ctx);
                }
            });
            if let Some(path) = convert {
                self.convert(&path);
            }
            return;
        };

        // The path to the current table.
        let mut current = document.current;
        Panel::top("path").show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                for (n, level) in document.levels.iter().enumerate() {
                    if n > 0 {
                        ui.weak("›");
                    }
                    let name = level.place.name.as_str();
                    if ui.selectable_label(n == document.current, name).clicked() {
                        current = n;
                    }
                }
            });
        });

        if current != document.current {
            document.commit();
            document.current = current;
        }

        let level = &mut document.levels[document.current];
        if level.table.is_none() {
            match Table::open(&document.path, level.place.offset, document.encoding) {
                Ok(table) => level.table = Some(table),
                Err(error) => {
                    ui.colored_label(ui.visuals().error_fg_color, error.to_string());
                    return;
                }
            }
        }
        let Some(table) = &mut level.table else {
            return;
        };
        if let Some(search) = &level.search {
            let result = search.take();
            if result.is_none() {
                let stop = Panel::bottom("search").show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label("Searching…");
                        let bar = egui::ProgressBar::new(search.progress()).desired_width(160.0);
                        ui.add(bar);
                        ui.button("Stop").clicked()
                    })
                    .inner
                });
                ui.ctx().request_repaint_after(Duration::from_millis(50));
                if stop.inner {
                    level.search = None;
                }
            } else {
                level.search = None;
            }
            level.grid.notice = match result {
                None => level.grid.notice.take(),
                Some(Ok(Some(hit))) => {
                    level.grid.find = Some(hit.row);
                    level.grid.find_column = Some(hit.column);
                    None
                }
                Some(Ok(None)) => Some("Nothing was found.".to_owned()),
                Some(Err(error)) => Some(error.to_string()),
            };
        }
        let (size, path) = (document.stamp.len, &document.path);
        let notice = level.grid.notice.as_deref();
        Panel::bottom("status").show(ui, |ui| {
            ui.horizontal(|ui| status(ui, table, notice, size, path));
        });
        let setting = Setting {
            table,
            edits: &mut document.edits,
            offset: level.place.offset,
            nested: self.nested,
            keys,
        };
        let opened = egui::CentralPanel::no_frame()
            .show(ui, |ui| level.grid.show(ui, setting))
            .inner;
        if let Some(place) = opened {
            document.enter(place);
            ui.ctx().request_repaint();
        }
    }

    fn dialogs(&mut self, ctx: &Context) {
        let mut then = None;
        let mut answer = None;
        let mut show = None;
        let mut restart = None;
        let mut path = None;
        let columns = match (&self.dialog, &self.document) {
            (Some(Dialog::Tool(_)), Some(d)) => d.levels[d.current].grid.column_names(),
            _ => Vec::new(),
        };
        let close = match &mut self.dialog {
            None => return,
            Some(Dialog::Unsaved(leave)) => {
                let shown = egui::Modal::new(Id::unique("unsaved")).show(ctx, |ui| {
                    ui.set_width(340.0);
                    ui.heading("Save the changes?");
                    ui.add_space(6.0);
                    ui.label("The file has changes that were not saved. They will be lost otherwise.");
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button("Save").clicked() {
                            then = Some((true, leave.clone()));
                        }
                        if ui.button("Don't save").clicked() {
                            then = Some((false, leave.clone()));
                        }
                        ui.button("Cancel").clicked()
                    })
                    .inner
                });
                shown.inner || shown.should_close() || then.is_some()
            }
            Some(Dialog::Error(what, text)) => {
                let shown = egui::Modal::new(Id::unique("error")).show(ctx, |ui| {
                    ui.set_width(380.0);
                    ui.heading(*what);
                    ui.add_space(6.0);
                    ui.label(text.as_str());
                    ui.add_space(8.0);
                    ui.button("OK").clicked()
                });
                shown.inner || shown.should_close()
            }
            Some(Dialog::GoTo(text)) => {
                let shown = egui::Modal::new(Id::unique("go to row")).show(ctx, |ui| {
                    ui.set_width(240.0);
                    ui.heading("Go to row");
                    ui.add_space(6.0);
                    let edit = egui::TextEdit::singleline(text).hint_text("Row number");
                    let edit = field::show(ui, edit);
                    let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                    if !enter {
                        edit.request_focus();
                    }
                    ui.add_space(6.0);
                    enter || ui.button("Go").clicked()
                });
                if shown.inner {
                    let digits: String = text.chars().filter(char::is_ascii_digit).collect();
                    if let Ok(row) = digits.parse::<u64>()
                        && let Some(document) = &mut self.document
                    {
                        let level = &mut document.levels[document.current];
                        let rows = level.table.as_ref().map_or(0, |t| t.index.rows());
                        let row = row.clamp(1, rows.max(1)) - 1;
                        level.grid.go_to(row);
                    }
                }
                shown.inner || shown.should_close()
            }
            Some(Dialog::Path(text, wrong)) => {
                let shown = egui::Modal::new(Id::unique("find by path")).show(ctx, |ui| {
                    ui.set_width(460.0);
                    ui.heading("Find by path");
                    ui.add_space(6.0);
                    let edit = egui::TextEdit::singleline(text)
                        .hint_text("//order[city='Linz']/total")
                        .desired_width(f32::INFINITY);
                    let edit = field::show(ui, edit);
                    if edit.changed() {
                        *wrong = None;
                    }
                    let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                    if !enter {
                        edit.request_focus();
                    }
                    if let Some(wrong) = wrong {
                        ui.colored_label(ui.visuals().error_fg_color, wrong.as_str());
                    }
                    ui.add_space(6.0);
                    for (example, what) in PATHS {
                        ui.horizontal(|ui| {
                            ui.monospace(example);
                            ui.weak(what);
                        });
                    }
                    ui.weak("This looks through the whole file, as it was last saved.");
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        let find = ui.button("Find").clicked();
                        (enter || find, ui.button("Cancel").clicked())
                    })
                    .inner
                });
                let (find, cancel) = shown.inner;
                if find {
                    match Wish::parse(text) {
                        Ok(_) => path = Some(text.clone()),
                        Err(why) => *wrong = Some(why),
                    }
                }
                path.is_some() || cancel || shown.should_close()
            }
            Some(Dialog::Validated(report)) => {
                let shown = egui::Modal::new(Id::unique("validated")).show(ctx, |ui| {
                    ui.set_width(600.0);
                    let count = report.problems.len();
                    ui.heading(match count {
                        0 => "The file fits the schema".to_owned(),
                        1 => "1 problem was found".to_owned(),
                        _ if report.stopped => format!("The first {count} problems"),
                        _ => format!("{count} problems were found"),
                    });
                    ui.add_space(6.0);
                    egui::ScrollArea::vertical()
                        .max_height(380.0)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            for problem in &report.problems {
                                ui.horizontal_wrapped(|ui| {
                                    if ui.small_button("Show").clicked() {
                                        show = Some(problem.offset);
                                    }
                                    if problem.line > 0 {
                                        ui.weak(format!("Line {}", grouped(problem.line)));
                                    }
                                    ui.label(problem.text.as_str());
                                });
                            }
                            if !report.notes.is_empty() {
                                ui.add_space(6.0);
                                ui.strong("Not checked, because the app does not support it or it is missing:");
                                for note in &report.notes {
                                    ui.weak(format!("• {note}"));
                                }
                            }
                        });
                    ui.add_space(6.0);
                    ui.button("OK").clicked()
                });
                shown.inner || shown.should_close() || show.is_some()
            }
            Some(Dialog::Tool(form)) => match form.show(ctx, &columns) {
                Answer::None => false,
                given => {
                    answer = Some((form.kind, given));
                    true
                }
            },
            Some(Dialog::Checked(found)) => {
                let shown = egui::Modal::new(Id::unique("checked")).show(ctx, |ui| {
                    ui.set_width(380.0);
                    let Some(problem) = found else {
                        ui.heading("No mistakes were found");
                        ui.add_space(6.0);
                        ui.label("The tags, attributes and references of the saved file are right.");
                        ui.add_space(8.0);
                        return ui.button("OK").clicked();
                    };
                    ui.heading("The XML has a mistake");
                    ui.add_space(6.0);
                    ui.label(problem.text.as_str());
                    let byte = grouped(problem.offset);
                    ui.weak(match problem.line {
                        0 => format!("At byte {byte}"),
                        line => format!("In line {}, at byte {byte}", grouped(line)),
                    });
                    ui.weak("There may be more after it.");
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button("Show in the table").clicked() {
                            show = Some(problem.offset);
                        }
                        ui.button("OK").clicked()
                    })
                    .inner
                });
                shown.inner || shown.should_close() || show.is_some()
            }
            Some(Dialog::About) => {
                let shown = egui::Modal::new(Id::unique("about")).show(ctx, |ui| {
                    ui.set_width(320.0);
                    ui.heading("XML Editor");
                    // Set by the workflow that builds the releases.
                    ui.weak(match option_env!("XML_EDITOR_BUILD_DATE") {
                        Some(date) => format!("Built on {date}"),
                        None => "Development build".to_owned(),
                    });
                    ui.add_space(6.0);
                    ui.label("Opens, edits, and compares very large files.");
                    ui.hyperlink(env!("CARGO_PKG_REPOSITORY"));
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        ui.label("Built with");
                        ui.colored_label(HEART, "❤");
                        ui.label("by Javad Mazyar");
                    });
                    ui.add_space(4.0);
                    // What it is built with, and below that how to support it.
                    for row in BADGES.chunks(2) {
                        ui.horizontal(|ui| {
                            for &(left, right, color, page) in row {
                                badge(ui, left, right, color, page);
                            }
                        });
                    }
                    ui.add_space(8.0);
                    ui.separator();
                    ui.add_space(4.0);
                    restart = self.update.show(ui);
                    ui.add_space(8.0);
                    let close = egui::Button::new("Close");
                    ui.add_enabled(!self.update.installing(), close).clicked()
                });
                let close = shown.inner || shown.should_close();
                restart.is_some() || (close && !self.update.installing())
            }
        };
        if close {
            self.dialog = None;
        }
        if let Some(offset) = show {
            self.show_position(offset);
        }
        if let Some(path) = path {
            self.path_text = path;
            self.path_was_last = true;
            if let Some(document) = &mut self.document {
                document.by_path = None;
            }
            self.search_path();
        }
        if let Some(app) = restart {
            self.leave(ctx, Leave::Restart(app));
        }
        match answer {
            Some((_, Answer::Find(wanted))) => {
                self.wanted = Some(wanted);
                self.path_was_last = false;
                self.search(false);
            }
            Some((kind, Answer::Run(tool))) => self.run_tool(kind, tool),
            _ => {}
        }
        match then {
            Some((true, leave)) => {
                if let Some(document) = &mut self.document {
                    document.commit();
                }
                // Nothing may have been changed after all.
                if self.document.as_ref().is_some_and(Document::unsaved) {
                    self.save(None, Some(leave));
                } else {
                    self.leave_now(ctx, leave);
                }
            }
            Some((false, leave)) => self.leave_now(ctx, leave),
            None => {}
        }
    }
}

/// Examples of paths to find.
const PATHS: [(&str, &str); 5] = [
    ("//order", "at any depth"),
    ("/shop/orders/order[3]", "from the root, the third one"),
    ("//order[@id='7']", "with this attribute"),
    ("//order[city='Linz' and total>100]", "with these values"),
    ("//order[contains(city, 'burg')]/@id", "with a part of a text"),
];

/// A window for work that takes some time. Returns true when it should stop.
fn wait(ctx: &Context, title: &str, progress: f32) -> bool {
    let shown = egui::Modal::new(Id::unique("wait")).show(ctx, |ui| {
        ui.set_width(300.0);
        ui.heading(title);
        ui.add_space(6.0);
        ui.add(egui::ProgressBar::new(progress).show_percentage());
        ui.add_space(6.0);
        ui.button("Stop").clicked()
    });
    ctx.request_repaint_after(Duration::from_millis(50));
    shown.inner
}

const HEART: egui::Color32 = egui::Color32::from_rgb(0xE2, 0x4A, 0x5A);

/// What About links to: two words, the color of the second one, and the page.
const BADGES: [(&str, &str, egui::Color32, &str); 4] = [
    (
        "built with",
        "Rust",
        egui::Color32::from_rgb(0xCE, 0x42, 0x2B),
        "https://www.rust-lang.org/",
    ),
    (
        "built with",
        "egui",
        egui::Color32::from_rgb(0x4B, 0x6E, 0xAF),
        "https://www.egui.rs/",
    ),
    (
        "❤",
        "Sponsor",
        egui::Color32::from_rgb(0xC8, 0x33, 0x8A),
        "https://github.com/sponsors/jmazyar",
    ),
    (
        "donate with",
        "PayPal",
        egui::Color32::from_rgb(0x00, 0x30, 0x87),
        "https://paypal.me/JMazyar",
    ),
];

/// A menu item with a check mark if it is chosen, and room for one if not.
fn choice(
    ui: &mut Ui,
    enabled: bool,
    chosen: bool,
    text: &str,
    keys: Option<&KeyboardShortcut>,
) -> bool {
    let button = |ui: &mut Ui| {
        let mark = egui::IdSalt::new("mark");
        let room = egui::Atom::custom(mark, egui::vec2(12.0, 12.0));
        let mut button = egui::Button::new((room, text));
        if let Some(keys) = keys {
            button = button.shortcut_text(ui.ctx().format_shortcut(keys));
        }
        let shown = button.atom_ui(ui);
        if chosen && let Some(rect) = shown.rect(mark) {
            let color = ui.style().interact(&shown.response).text_color();
            let points = [(-4.5, 0.5), (-1.5, 3.5), (4.5, -3.5)];
            let points = points.map(|(x, y)| rect.center() + egui::vec2(x, y));
            let line = egui::Stroke::new(2.0, color);
            ui.painter().line(points.to_vec(), line);
        }
        let response = shown.response;
        response.widget_info(|| {
            let kind = egui::Role::Button;
            egui::WidgetInfo::selected(kind, ui.is_enabled(), chosen, text)
        });
        response
    };
    let clicked = ui.add_enabled(enabled, button).clicked();
    if clicked {
        ui.close();
    }
    clicked
}

/// A small label in two colors, which opens a page in the browser.
fn badge(ui: &mut Ui, left: &str, right: &str, color: egui::Color32, page: &str) {
    const SPACE: f32 = 6.0;
    let white = egui::Color32::WHITE;
    let lay_out = |ui: &Ui, text: &str| {
        let font = egui::FontId::proportional(11.5);
        ui.painter().layout_no_wrap(text.to_owned(), font, white)
    };
    let (first, second) = (lay_out(ui, left), lay_out(ui, right));
    let middle = first.size().x + 2.0 * SPACE;
    let size = egui::vec2(middle + second.size().x + 2.0 * SPACE, 20.0);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    let painter = ui.painter();
    painter.rect_filled(rect, 4.0, color);
    let mut dark = rect;
    dark.max.x = rect.min.x + middle;
    let corners = egui::CornerRadius {
        nw: 4,
        sw: 4,
        ne: 0,
        se: 0,
    };
    painter.rect_filled(dark, corners, egui::Color32::from_gray(0x50));
    for (x, text) in [(dark.min.x, first), (dark.max.x, second)] {
        let y = rect.center().y - text.size().y / 2.0;
        painter.galley(egui::pos2(x + SPACE, y), text, white);
    }
    if response.has_focus() {
        let stroke = ui.visuals().selection.stroke;
        painter.rect_stroke(rect, 4.0, stroke, egui::StrokeKind::Outside);
    }
    let response = response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(page);
    if response.clicked() {
        ui.ctx().open_url(egui::OpenUrl::new_tab(page));
    }
}

const NOT_SAVED: &str = "The file was not saved";

fn not_saved(target: &Path, error: &std::io::Error) -> String {
    format!(
        "{error}\n\n{} is as it was, and your changes are still here.",
        target.display()
    )
}

fn status(ui: &mut Ui, table: &Table, notice: Option<&str>, size: u64, path: &Path) {
    let index = &table.index;
    let rows = grouped(index.rows());
    if let Some(error) = index.error().or_else(|| table.error.clone()) {
        ui.colored_label(ui.visuals().error_fg_color, error);
    } else if index.done() {
        ui.label(format!("{rows} rows"));
        if index.cut_off() {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                "The file ends before this element does.",
            );
        }
    } else {
        ui.ctx().request_repaint_after(Duration::from_millis(100));
        let bar = egui::ProgressBar::new(index.progress())
            .show_percentage()
            .desired_width(160.0);
        ui.add(bar);
        ui.label(format!("{rows} rows so far"));
    }
    if let Some(notice) = notice {
        ui.separator();
        ui.colored_label(ui.visuals().warn_fg_color, notice);
    }
    ui.separator();
    ui.label(file_size(size));
    ui.separator();
    ui.add(egui::Label::new(path.display().to_string()).truncate());
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let reading = self.path_search.is_some() || self.validating.is_some();
        let working = self.job.is_some() || self.checking.is_some() || reading;
        let busy = working || self.update.installing();
        if ctx.input(|i| i.viewport().close_requested()) && !self.leaving {
            let unsaved = self.document.as_ref().is_some_and(Document::unsaved);
            if busy || unsaved || self.compare.unsaved() {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            }
            if !busy && (unsaved || self.compare.unsaved()) {
                self.leave(&ctx, Leave::Exit);
            }
        }
        if self.view == View::Compare && ctx.input_mut(|i| i.consume_shortcut(&SAVE)) {
            self.compare.save();
        }
        if self.dialog.is_none() && !busy {
            self.shortcuts(&ctx);
        }
        // In the table, the keys are not also for a button that Tab went to.
        let in_table = self.view == View::Table
            && self.dialog.is_none()
            && !busy
            && !egui::Popup::is_any_open(&ctx)
            && !ctx.text_edit_focused();
        let not_typing = |d: &Document| !d.levels[d.current].grid.is_editing();
        if in_table && self.document.as_ref().is_some_and(not_typing) {
            ctx.memory_mut(|m| m.stop_text_input());
        }
        self.set_title(&ctx);
        let fill = ui.visuals().panel_fill;
        Panel::top("menus")
            .frame(Frame::NONE.fill(fill))
            .show(ui, |ui| self.menus(ui));
        // Keys belong to a dialog or a text field before the tables.
        let popup = egui::Popup::is_any_open(&ctx);
        let keys = self.dialog.is_none() && !busy && !popup && !ctx.text_edit_focused();
        egui::CentralPanel::no_frame()
            .frame(Frame::NONE.fill(fill))
            .show(ui, |ui| match self.view {
                View::Table => self.table(ui, keys),
                View::Compare => {
                    Frame::NONE
                        .inner_margin(8)
                        .show(ui, |ui| self.compare.show(ui, keys, self.backup));
                }
            });
        self.after_compare(&ctx);
        self.dialogs(&ctx);
        self.saving(&ctx);
        self.checking(&ctx);
        self.reading(&ctx);
        self.update_settings();
        chrome::edges(&ctx);
    }
}
