//! The window: the menu bar, the open file with its tables, and the compare
//! view.

use crate::chrome;
use crate::compare_view::CompareView;
use crate::grid::{Command, Grid, Setting};
use crate::scroll::grouped;
use eframe::egui;
use egui::{Context, Frame, Id, Key, KeyboardShortcut, Modifiers, Panel, ThemePreference, Ui};
use std::path::{Path, PathBuf};
use std::time::Duration;
use xml_core::edits::Edits;
use xml_core::rows::{Encoding, Place, Table, start_of};
use xml_core::save::{Saving, Stamp};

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
const GO_TO: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::G);
const COMPARE: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::D);
const RELOAD: KeyboardShortcut = KeyboardShortcut::new(Modifiers::NONE, Key::F5);
const UP: KeyboardShortcut = KeyboardShortcut::new(Modifiers::ALT, Key::ArrowUp);

/// An element that is, or was, shown as a table.
struct Level {
    place: Place,
    table: Option<Table>,
    grid: Grid,
}

impl Level {
    fn new(place: Place) -> Self {
        Self {
            place,
            table: None,
            grid: Grid::default(),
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
        self.stamp = stamp;
        self.path = path;
        Ok(())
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
    CloseFile,
    Reload,
    Open(PathBuf),
    /// Shows the row at a position of the file.
    ShowIn(PathBuf, u64),
}

/// A file that is being written.
struct Job {
    saving: Saving,
    target: PathBuf,
    then: Option<Leave>,
}

enum Dialog {
    /// There are changes that were not saved.
    Unsaved(Leave),
    Error(String),
    /// With the text typed so far.
    GoTo(String),
    About,
}

pub struct App {
    icon: egui::TextureHandle,
    view: View,
    document: Option<Document>,
    error: Option<String>,
    compare: CompareView,
    dialog: Option<Dialog>,
    theme: ThemePreference,
    /// What the task bar shows.
    title: String,
    job: Option<Job>,
    /// Keep the old file when saving.
    backup: bool,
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
        Self {
            icon: ctx.load_texture("icon", image, egui::TextureOptions::LINEAR),
            view: View::Table,
            document: None,
            error: None,
            compare: CompareView::default(),
            dialog: None,
            theme: ThemePreference::System,
            title: String::new(),
            job: None,
            backup: false,
            leaving: false,
        }
    }

    pub fn open(&mut self, path: &Path) {
        self.view = View::Table;
        self.error = None;
        // First, so that work on the last file ends.
        self.document = None;
        match Document::open(path) {
            Ok(document) => self.document = Some(document),
            Err(error) => self.error = Some(format!("{}: {error}", path.display())),
        }
    }

    pub fn compare(&mut self, left: &Path, right: &Path) {
        self.view = View::Compare;
        self.compare.paths = [left, right].map(|p| p.display().to_string());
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
            Leave::Exit if self.compare.unsaved() => {
                self.view = View::Compare;
                self.compare.notice =
                    Some("Save or discard the changes to the compared files first.".into());
            }
            Leave::Exit => {
                self.leaving = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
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
                    saving,
                    target,
                    then,
                });
            }
            Err(error) => self.dialog = Some(Dialog::Error(not_saved(&target, &error))),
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
            Err(error) => self.dialog = Some(Dialog::Error(not_saved(&job.target, &error))),
        }
        ctx.request_repaint();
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
            self.compare.paths[0] = document.path.display().to_string();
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
                self.compare.paths[side] = file.display().to_string();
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
                    .on_hover_text("When saving, until the app is closed");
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
            });
            ui.menu_button("View", |ui| {
                if ui
                    .selectable_label(self.view == View::Table, "Table")
                    .clicked()
                {
                    self.view = View::Table;
                    ui.close();
                }
                if ui
                    .selectable_label(self.view == View::Compare, "Compare")
                    .clicked()
                {
                    self.show_compare();
                    ui.close();
                }
                ui.separator();
                for (theme, name) in [
                    (ThemePreference::System, "Theme of the system"),
                    (ThemePreference::Light, "Light theme"),
                    (ThemePreference::Dark, "Dark theme"),
                ] {
                    if ui.selectable_label(self.theme == theme, name).clicked() {
                        self.theme = theme;
                        ui.ctx().set_theme(theme);
                        ui.close();
                    }
                }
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
            });
            ui.menu_button("Help", |ui| {
                if ui.button("About").clicked() {
                    self.dialog = Some(Dialog::About);
                    ui.close();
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
            ui.vertical_centered(|ui| {
                ui.add_space(ui.available_height() * 0.35);
                if let Some(error) = &self.error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                    ui.add_space(8.0);
                }
                ui.heading("Open an XML file of any size");
                ui.weak("Drop a file here, or two files to compare them.");
                ui.add_space(8.0);
                if ui.button("Open…").clicked() {
                    let ctx = ui.ctx().clone();
                    self.choose_file(&ctx);
                }
            });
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
        let (size, path) = (document.stamp.len, &document.path);
        let notice = level.grid.notice.as_deref();
        Panel::bottom("status").show(ui, |ui| {
            ui.horizontal(|ui| status(ui, table, notice, size, path));
        });
        let setting = Setting {
            table,
            edits: &mut document.edits,
            offset: level.place.offset,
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
            Some(Dialog::Error(text)) => {
                let shown = egui::Modal::new(Id::unique("error")).show(ctx, |ui| {
                    ui.set_width(380.0);
                    ui.heading("The file was not saved");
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
                    let edit = ui.add(egui::TextEdit::singleline(text).hint_text("Row number"));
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
                        level.grid.selected.0 = row;
                        // With some rows above it. The table keeps this in range.
                        level.grid.scroll.top = row.saturating_sub(5) as f64;
                    }
                }
                shown.inner || shown.should_close()
            }
            Some(Dialog::About) => {
                let shown = egui::Modal::new(Id::unique("about")).show(ctx, |ui| {
                    ui.set_width(320.0);
                    ui.heading("XML Editor");
                    let version = match env!("CARGO_PKG_VERSION") {
                        "0.0.0" => "Development build",
                        version => version,
                    };
                    ui.weak(version);
                    ui.add_space(6.0);
                    ui.label("Opens and compares very large files. Created by Javad Mazyar.");
                    ui.hyperlink("https://github.com/jmazyar/XML-Editor");
                    ui.add_space(6.0);
                    ui.button("Close").clicked()
                });
                shown.inner || shown.should_close()
            }
        };
        if close {
            self.dialog = None;
        }
        match then {
            Some((true, leave)) => self.save(None, Some(leave)),
            Some((false, leave)) => self.leave_now(ctx, leave),
            None => {}
        }
    }
}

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
    ui.label(match size {
        0..1_000_000 => format!("{:.1} KB", size as f64 / 1e3),
        1_000_000..1_000_000_000 => format!("{:.1} MB", size as f64 / 1e6),
        _ => format!("{:.2} GB", size as f64 / 1e9),
    });
    ui.separator();
    ui.add(egui::Label::new(path.display().to_string()).truncate());
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let busy = self.job.is_some();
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
        self.set_title(&ctx);
        let fill = ui.visuals().panel_fill;
        Panel::top("menus")
            .frame(Frame::NONE.fill(fill))
            .show(ui, |ui| self.menus(ui));
        // Keys belong to a dialog or a text field before the tables.
        let keys = self.dialog.is_none() && !busy && !ctx.text_edit_focused();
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
        chrome::edges(&ctx);
    }
}
