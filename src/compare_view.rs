//! Compares two files: a list of the differences, and the selected one with
//! both files side by side. Differences can be taken over from one file to the
//! other, or edited.

use crate::field;
use crate::scroll::{BAR, Scroll, file_size, grouped, row_after_keys};
use eframe::egui;
use egui::text::{LayoutJob, TextFormat};
use egui::{Align2, Color32, FontId, Key, Rect, Sense, Ui, pos2};
use std::path::{Path, PathBuf};
use xml_core::compare::{Comparison, Difference, Excerpt, Options, Split, align, excerpt};
use xml_core::merge::{Merge, New};
use xml_core::save::{Saving, Stamp};

const ROW: f32 = 20.0;
/// The longest part of a line that is shown.
const SHOWN: usize = 600;
/// How many letters are kept before the first one that differs.
const LEAD: usize = 24;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Same,
    Changed,
    Removed,
    Added,
}

fn kind_of(difference: &Difference) -> Kind {
    match (difference.left.len, difference.right.len) {
        (0, _) => Kind::Added,
        (_, 0) => Kind::Removed,
        _ => Kind::Changed,
    }
}

struct Line {
    kind: Kind,
    /// The line number and the text, in each file.
    sides: [Option<(u64, String)>; 2],
}

struct Detail {
    number: usize,
    lines: Vec<Line>,
    cut: bool,
    scroll: Scroll,
}

/// One side of a difference that is being edited.
struct Editing {
    side: usize,
    number: usize,
    difference: Difference,
    text: String,
    /// The line break of the file, and whether the text ends with one.
    line_break: &'static str,
    ends: bool,
}

/// The longest text that can be edited here.
const EDITED: u64 = 1024 * 1024;

#[derive(Default)]
pub struct CompareView {
    /// Paths as typed or chosen.
    pub paths: [String; 2],
    /// The files behind `paths`. A name that is not valid Unicode, as on old
    /// drives, can't be read back from its text.
    chosen: [PathBuf; 2],
    pub options: Options,
    comparison: Option<Comparison>,
    /// What `comparison` compares, whatever was typed since.
    compared: [PathBuf; 2],
    compared_with: Options,
    error: Option<String>,
    list: Scroll,
    selected: usize,
    detail: Option<Result<Detail, String>>,
    merge: Merge,
    /// Of both files when the comparison began.
    stamps: Option<[Stamp; 2]>,
    editing: Option<Editing>,
    saving: Vec<Saving>,
    /// Files that were saved, for others who show them.
    pub saved: Vec<PathBuf>,
    /// A file and a position in it to show as a table.
    pub show_in_table: Option<(PathBuf, u64)>,
    pub notice: Option<String>,
}

fn path_of(text: &str, chosen: &Path) -> PathBuf {
    if chosen.display().to_string() == text {
        return chosen.to_owned();
    }
    // Windows puts quotation marks around a copied path.
    PathBuf::from(text.trim().trim_matches('"'))
}

impl CompareView {
    pub fn set_path(&mut self, side: usize, path: &Path) {
        self.paths[side] = path.display().to_string();
        self.chosen[side] = path.to_owned();
    }

    pub fn start(&mut self) {
        self.comparison = None;
        self.error = None;
        self.notice = None;
        self.detail = None;
        self.editing = None;
        self.merge.clear();
        self.list = Scroll::default();
        self.selected = 0;
        self.compared = [0, 1].map(|n| path_of(&self.paths[n], &self.chosen[n]));
        self.compared_with = self.options;
        for path in &self.compared {
            if !path.is_file() {
                self.error = Some(format!("{} is not a file.", path.display()));
                return;
            }
        }
        let [left, right] = &self.compared;
        let result = Stamp::of(left).and_then(|l| Ok([l, Stamp::of(right)?]));
        let result = result.and_then(|stamps| {
            let comparison = Comparison::start(left, right, self.options)?;
            Ok((stamps, comparison))
        });
        match result {
            Ok((stamps, comparison)) => {
                self.stamps = Some(stamps);
                self.comparison = Some(comparison);
            }
            Err(error) => self.error = Some(error.to_string()),
        }
    }

    /// Whether there are changes that would be lost.
    pub fn unsaved(&self) -> bool {
        !self.merge.is_empty() || self.editing.is_some() || !self.saving.is_empty()
    }

    /// Reads one side of a difference for editing it.
    fn edit(&mut self, side: usize) {
        let Some(comparison) = &self.comparison else {
            return;
        };
        let Some(difference) = comparison.get(self.selected) else {
            return;
        };
        let span = [difference.left, difference.right][side];
        let bytes = match self.merge.get(side, self.selected) {
            Some(New::Text(text)) => Ok(text.clone()),
            Some(New::Other) => {
                let span = [difference.right, difference.left][side];
                read(&self.compared[1 - side], span.offset, span.len)
            }
            None => read(&self.compared[side], span.offset, span.len),
        };
        // The line breaks of the file, from the difference or what is before it.
        let near = read(
            &self.compared[side],
            span.offset.saturating_sub(4096),
            4096 + span.len.min(4096),
        );
        let text = bytes.and_then(|bytes| {
            String::from_utf8(bytes)
                .map_err(|_| "Only UTF-8 text can be edited here. You can still take over the other side.".to_owned())
        });
        match text {
            Ok(text) => {
                let near = near.unwrap_or_default();
                let line_break = if near.windows(2).any(|w| w == b"\r\n") {
                    "\r\n"
                } else {
                    "\n"
                };
                let text = text.replace("\r\n", "\n");
                self.notice = None;
                self.editing = Some(Editing {
                    side,
                    number: self.selected,
                    difference,
                    ends: comparison.split == Split::Lines
                        && (text.is_empty() || text.ends_with('\n')),
                    text: text.strip_suffix('\n').unwrap_or(&text).to_owned(),
                    line_break,
                });
            }
            Err(error) => self.notice = Some(error),
        }
    }

    fn show_editor(&mut self, ui: &Ui) {
        let Some(editing) = &mut self.editing else {
            return;
        };
        let side = ["left", "right"][editing.side];
        let shown = egui::Modal::new(egui::Id::unique("edit difference")).show(ui.ctx(), |ui| {
            ui.set_width(720.0);
            ui.heading(format!("Edit the {side} file"));
            ui.add_space(6.0);
            egui::ScrollArea::vertical().max_height(420.0).show(ui, |ui| {
                let edit = egui::TextEdit::multiline(&mut editing.text)
                    .font(FontId::monospace(12.5))
                    .desired_width(f32::INFINITY)
                    .desired_rows(16);
                field::show(ui, edit);
            });
            ui.weak("Empty text removes these lines.");
            ui.add_space(6.0);
            ui.horizontal(|ui| (ui.button("OK").clicked(), ui.button("Cancel").clicked()))
                .inner
        });
        let (ok, cancel) = shown.inner;
        if ok && let Some(mut editing) = self.editing.take() {
            if editing.ends && !editing.text.is_empty() {
                editing.text.push('\n');
            }
            let text = editing.text.replace('\n', editing.line_break);
            let new = New::Text(text.into_bytes());
            self.merge
                .set(editing.side, editing.number, editing.difference, new);
        } else if cancel {
            self.editing = None;
        }
    }

    /// The buttons that change the selected difference, or all of them.
    fn changes(&mut self, ui: &mut Ui) {
        let Some(comparison) = &self.comparison else {
            return;
        };
        let Some(difference) = comparison.get(self.selected) else {
            return;
        };
        let complete = comparison.took().is_some() && comparison.error().is_none();
        let all_listed = complete && comparison.count() == comparison.listed() as u64;
        let mut edit = None;
        ui.horizontal_wrapped(|ui| {
            let spans = [difference.left, difference.right];
            for (side, name) in [(1, "Copy left to right"), (0, "Copy right to left")] {
                if ui.button(name).clicked() {
                    self.merge.set(side, self.selected, difference, New::Other);
                }
            }
            for (side, name) in [(0, "Edit left…"), (1, "Edit right…")] {
                let button = egui::Button::new(name);
                let short = spans[side].len <= EDITED;
                if ui.add_enabled(short, button).clicked() {
                    edit = Some(side);
                }
            }
            let changed = (0..2).any(|side| self.merge.get(side, self.selected).is_some());
            if ui.add_enabled(changed, egui::Button::new("Undo")).clicked() {
                self.merge.undo(self.selected);
            }
            ui.separator();
            for (side, name) in [(0, "Left in table"), (1, "Right in table")] {
                if ui.button(name).clicked() {
                    let path = self.compared[side].clone();
                    self.show_in_table = Some((path, spans[side].offset));
                }
            }
            ui.separator();
            for (side, name) in [(1, "Copy all left to right"), (0, "Copy all right to left")] {
                if ui.add_enabled(all_listed, egui::Button::new(name)).clicked() {
                    self.merge.clear();
                    for number in 0..comparison.listed() {
                        if let Some(difference) = comparison.get(number) {
                            self.merge.set(side, number, difference, New::Other);
                        }
                    }
                }
            }
        });
        if let Some(side) = edit {
            self.edit(side);
        }
    }

    /// How many changes there are, with the buttons to save them.
    fn show_unsaved(&mut self, ui: &mut Ui, backup: bool) {
        if self.merge.is_empty() {
            return;
        }
        ui.horizontal(|ui| {
            let [left, right] = [0, 1].map(|side| grouped(self.merge.count(side) as u64));
            let text = format!("Not saved: {left} changes to the left file, {right} to the right file.");
            ui.colored_label(ui.visuals().warn_fg_color, text);
            if ui.button("Save").clicked() {
                self.save();
            }
            if ui.button("Discard").clicked() {
                self.merge.clear();
            }
            if backup {
                ui.weak("The old files are kept as .bak.");
            }
        });
    }

    pub fn save(&mut self) {
        let Some(stamps) = self.stamps else {
            return;
        };
        // A difference that is being edited would be at another place then.
        if self.merge.is_empty() || !self.saving.is_empty() || self.editing.is_some() {
            return;
        }
        let paths = [self.compared[0].as_path(), self.compared[1].as_path()];
        match self.merge.save(paths, stamps) {
            Ok(saving) => self.saving = saving,
            Err(error) => self.notice = Some(format!("Nothing was saved. {error}")),
        }
    }

    /// Shows how far saving is, and ends it.
    fn show_saving(&mut self, ui: &Ui, backup: bool) {
        if self.saving.is_empty() {
            return;
        }
        if !self.saving.iter().all(Saving::written) {
            let shown = egui::Modal::new(egui::Id::unique("saving both")).show(ui.ctx(), |ui| {
                ui.set_width(300.0);
                ui.heading("Saving…");
                ui.add_space(6.0);
                for saving in &self.saving {
                    ui.add(egui::ProgressBar::new(saving.progress()).show_percentage());
                }
                ui.weak("The old files stay as they are until the new ones are complete.");
                ui.add_space(6.0);
                ui.button("Stop").clicked()
            });
            if shown.inner {
                self.saving.clear();
            }
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(50));
            return;
        }
        let mut saved = 0;
        let mut failed = None;
        for saving in std::mem::take(&mut self.saving) {
            match saving.finish(backup) {
                Ok(()) => saved += 1,
                Err(error) => {
                    failed = Some(error);
                    break;
                }
            }
        }
        if saved > 0 {
            self.saved = self.compared.to_vec();
            // The differences are at other places now.
            for (n, path) in self.compared.clone().iter().enumerate() {
                self.set_path(n, path);
            }
            self.start();
        }
        self.notice = failed.map(|error| match saved {
            0 => format!("Nothing was saved, and your changes are still here. {error}"),
            _ => format!("The left file was saved, but the right one was not. {error}"),
        });
    }

    pub fn show(&mut self, ui: &mut Ui, keys: bool, backup: bool) {
        self.show_saving(ui, backup);
        self.show_editor(ui);
        let keys = keys && self.editing.is_none() && self.saving.is_empty();
        self.choose(ui);
        ui.add_space(4.0);
        if let Some(error) = &self.error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        if let Some(notice) = &self.notice {
            ui.colored_label(ui.visuals().warn_fg_color, notice);
        }
        self.show_unsaved(ui, backup);
        let Some(comparison) = &self.comparison else {
            ui.weak("Choose two files, or drop them on this window. Text files of any kind and size work.");
            return;
        };
        if let Some(error) = comparison.error() {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        let count = comparison.count();
        let listed = comparison.listed();
        match comparison.took() {
            None => {
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(100));
                ui.horizontal(|ui| {
                    let bar = egui::ProgressBar::new(comparison.progress())
                        .show_percentage()
                        .desired_width(240.0);
                    ui.add(bar);
                    ui.label(format!("{} differences so far", grouped(count)));
                });
            }
            Some(took) => {
                let what = match count {
                    0 if comparison.error().is_some() => "Stopped".into(),
                    0 if self.compared_with.ignore_space => "No differences, except in spaces".into(),
                    0 => "The files are the same".into(),
                    1 => "1 difference".into(),
                    n => format!("{} differences", grouped(n)),
                };
                let size = file_size(comparison.size);
                ui.label(format!("{what}. Read {size} in {:.1} s.", took.as_secs_f64()));
            }
        }
        if count > listed as u64 {
            ui.weak(format!("The first {} are listed.", grouped(listed as u64)));
        }
        if listed == 0 {
            return;
        }
        let before = self.selected;
        if keys {
            // F8 and Shift+F8 go to the next and the previous one.
            let (steps, back) = ui.input(|i| (i.num_presses(Key::F8), i.modifiers.shift));
            if back {
                self.selected = self.selected.saturating_sub(steps);
            } else {
                self.selected = (self.selected + steps).min(listed - 1);
            }
        }
        if self.saving.is_empty() {
            self.changes(ui);
        }
        let height = (ui.available_height() * 0.32).max(4.0 * ROW);
        self.list(ui, height, listed, keys);
        ui.add_space(6.0);
        if self.selected != before || self.detail_is_old() {
            self.read_detail();
        }
        self.show_detail(ui);
    }

    fn choose(&mut self, ui: &mut Ui) {
        for (n, name) in ["Left", "Right"].into_iter().enumerate() {
            ui.horizontal(|ui| {
                ui.add_sized([40.0, 20.0], egui::Label::new(name));
                if ui.button("Browse…").clicked()
                    && let Some(path) = rfd::FileDialog::new().pick_file()
                {
                    self.set_path(n, &path);
                }
                let edit = egui::TextEdit::singleline(&mut self.paths[n])
                    .hint_text("Path of a file")
                    .desired_width(f32::INFINITY);
                field::show(ui, edit);
            });
        }
        ui.horizontal(|ui| {
            // Changes have to be saved or discarded first.
            let ready = self.paths.iter().all(|p| !p.trim().is_empty()) && !self.unsaved();
            let compare = egui::Button::new("Compare");
            if ui.add_enabled(ready, compare).clicked() {
                self.start();
            }
            let running = self.comparison.as_ref().is_some_and(|c| c.took().is_none());
            if running && !self.unsaved() && ui.button("Stop").clicked() {
                self.comparison = None;
            }
            if ui.button("Swap").clicked() {
                self.paths.swap(0, 1);
                self.chosen.swap(0, 1);
            }
            ui.checkbox(
                &mut self.options.ignore_space,
                "Ignore spaces at line ends and starts, and line break types",
            );
        });
    }

    fn list(&mut self, ui: &mut Ui, height: f32, listed: usize, keys: bool) {
        let Some(comparison) = &self.comparison else {
            return;
        };
        let size = egui::vec2(ui.available_width(), height);
        let (all, _) = ui.allocate_exact_size(size, Sense::hover());
        let body = Rect::from_min_max(all.min, pos2(all.right() - BAR, all.bottom()));
        let in_view = f64::from(body.height() / ROW);
        let id = ui.scope_id().with("differences");
        let response = ui.interact(body, id, Sense::click());
        self.list.wheel(ui, &response, ROW);
        let rows = listed as u64;
        let mut selected = self.selected as u64;
        if keys {
            selected = row_after_keys(ui, selected, rows, in_view);
        }
        if let Some(at) = response.interact_pointer_pos()
            && response.clicked()
        {
            let row = (self.list.top + f64::from((at.y - body.top()) / ROW)) as u64;
            selected = row.min(rows - 1);
        }
        let shown = self.detail.as_ref().and_then(|d| d.as_ref().ok());
        if selected as usize != self.selected || shown.is_some_and(|d| d.number != self.selected) {
            self.selected = selected as usize;
            self.list.show_row(selected, in_view);
        }
        self.list.limit(rows, in_view);
        let visuals = ui.visuals();
        let painter = ui.painter_at(body);
        painter.rect_filled(body, 0.0, visuals.extreme_bg_color);
        let first = self.list.top as u64;
        for row in first..(first + in_view.ceil() as u64 + 1).min(rows) {
            let Some(difference) = comparison.get(row as usize) else {
                break;
            };
            let y = body.top() + ((row as f64 - self.list.top) * f64::from(ROW)) as f32;
            let across = Rect::from_min_max(pos2(body.left(), y), pos2(body.right(), y + ROW));
            if row == selected {
                painter.rect_filled(across, 0.0, visuals.selection.bg_fill.gamma_multiply(0.5));
            }
            let kind = kind_of(&difference);
            let (word, color) = match kind {
                Kind::Added => ("Added", ADDED),
                Kind::Removed => ("Removed", REMOVED),
                Kind::Changed | Kind::Same => ("Changed", CHANGED),
            };
            let lines = |span: xml_core::compare::Span| match span.lines {
                0 => format!("before line {}", grouped(span.line + 1)),
                1 => format!("line {}", grouped(span.line + 1)),
                n => format!(
                    "lines {} to {}",
                    grouped(span.line + 1),
                    grouped(span.line + n)
                ),
            };
            let cells = [
                (8.0, grouped(row + 1), visuals.weak_text_color()),
                (90.0, word.to_owned(), color),
                (170.0, lines(difference.left), visuals.text_color()),
                (420.0, lines(difference.right), visuals.text_color()),
                (670.0, self.state(row as usize), CHANGED),
            ];
            for (x, text, color) in cells {
                let at = pos2(body.left() + x, y + ROW / 2.0);
                let font = FontId::proportional(13.0);
                painter.text(at, Align2::LEFT_CENTER, text, font, color);
            }
        }
        let track = Rect::from_min_max(pos2(body.right(), all.top()), all.max);
        ui.push_id("differences", |ui| {
            self.list.bar(ui, track, rows, in_view);
        });
    }

    /// What will change at a difference, in words.
    fn state(&self, number: usize) -> String {
        let words = |side: usize, copied: &str, edited: &str| {
            self.merge.get(side, number).map(|new| match new {
                New::Other => copied.to_owned(),
                New::Text(_) => edited.to_owned(),
            })
        };
        words(0, "right copied to left", "left edited")
            .or_else(|| words(1, "left copied to right", "right edited"))
            .unwrap_or_default()
    }

    fn detail_is_old(&self) -> bool {
        match &self.detail {
            Some(Ok(detail)) => detail.number != self.selected,
            Some(Err(_)) => false,
            None => true,
        }
    }

    fn read_detail(&mut self) {
        let Some(comparison) = &self.comparison else {
            return;
        };
        let Some(difference) = comparison.get(self.selected) else {
            return;
        };
        let read = |n: usize, span| excerpt(&self.compared[n], span, comparison.split);
        let texts = read(0, difference.left).and_then(|l| Ok((l, read(1, difference.right)?)));
        self.detail = Some(match texts {
            Ok((left, right)) => Ok(Detail {
                number: self.selected,
                cut: left.cut || right.cut,
                lines: self.lines(&difference, left, right),
                scroll: Scroll::default(),
            }),
            Err(error) => Err(error.to_string()),
        });
    }

    fn lines(&self, difference: &Difference, left: Excerpt, right: Excerpt) -> Vec<Line> {
        let (a, b) = (difference.left, difference.right);
        let from = |line: u64, before: &[String]| line.saturating_sub(before.len() as u64);
        let mut lines = beside(
            (from(a.line, &left.before), left.before),
            (from(b.line, &right.before), right.before),
            true,
        );
        let ignore = self.compared_with.ignore_space;
        let same = |i: usize, j: usize| {
            let (x, y) = (&left.lines[i], &right.lines[j]);
            x == y || (ignore && x.trim() == y.trim())
        };
        for (i, j) in align(left.lines.len(), right.lines.len(), same) {
            let kind = match (i, j) {
                (Some(i), Some(j)) if same(i, j) => Kind::Same,
                (Some(_), Some(_)) => Kind::Changed,
                (Some(_), None) => Kind::Removed,
                (None, _) => Kind::Added,
            };
            lines.push(Line {
                kind,
                sides: [
                    i.map(|i| (a.line + i as u64, left.lines[i].clone())),
                    j.map(|j| (b.line + j as u64, right.lines[j].clone())),
                ],
            });
        }
        // What follows has no place beside a difference that is shown in part.
        if !left.cut && !right.cut {
            lines.extend(beside(
                (a.line + a.lines, left.after),
                (b.line + b.lines, right.after),
                false,
            ));
        }
        lines
    }

    fn show_detail(&mut self, ui: &mut Ui) {
        let detail = match &mut self.detail {
            Some(Ok(detail)) => detail,
            Some(Err(error)) => {
                ui.colored_label(ui.visuals().error_fg_color, error.as_str());
                return;
            }
            None => return,
        };
        if detail.cut {
            ui.weak("This difference is long. Its first 128 KB are shown.");
        }
        let all = ui.available_rect_before_wrap();
        let body = Rect::from_min_max(all.min, pos2(all.right() - BAR, all.bottom()));
        if body.height() < ROW || body.width() < 100.0 {
            return;
        }
        let in_view = f64::from(body.height() / ROW);
        let rows = detail.lines.len() as u64;
        let id = ui.scope_id().with("detail");
        let response = ui.interact(body, id, Sense::hover());
        detail.scroll.wheel(ui, &response, ROW);
        detail.scroll.limit(rows, in_view);
        let visuals = ui.visuals();
        ui.painter()
            .rect_filled(body, 0.0, visuals.extreme_bg_color);
        let middle = body.center().x;
        let halves = [
            Rect::from_min_max(body.min, pos2(middle - 2.0, body.bottom())),
            Rect::from_min_max(pos2(middle + 2.0, body.top()), body.max),
        ];
        let last = detail.lines.iter().flat_map(|l| l.sides.iter().flatten());
        let last = last.map(|(n, _)| *n).max().unwrap_or(0);
        let gutter = grouped(last + 1).len() as f32 * 7.5 + 12.0;
        let font = FontId::monospace(12.5);
        let first = detail.scroll.top as u64;
        for row in first..(first + in_view.ceil() as u64 + 1).min(rows) {
            let line = &detail.lines[row as usize];
            let y = body.top() + ((row as f64 - detail.scroll.top) * f64::from(ROW)) as f32;
            let [left, right] = &line.sides;
            let text = |side: &Option<(u64, String)>| -> String {
                side.as_ref().map_or(String::new(), |(_, t)| t.clone())
            };
            let (left, right) = (text(left), text(right));
            // The part between what both share at the start and at the end.
            let (start, end) = if line.kind == Kind::Changed {
                shared(&left, &right)
            } else {
                (0, 0)
            };
            for (n, text) in [left, right].into_iter().enumerate() {
                let half = halves[n];
                let painter = ui.painter_at(half);
                let across = Rect::from_min_max(pos2(half.left(), y), pos2(half.right(), y + ROW));
                let Some((number, _)) = &line.sides[n] else {
                    painter.rect_filled(across, 0.0, visuals.faint_bg_color);
                    continue;
                };
                let color = match line.kind {
                    Kind::Same => Color32::TRANSPARENT,
                    Kind::Changed => CHANGED,
                    Kind::Removed => REMOVED,
                    Kind::Added => ADDED,
                };
                painter.rect_filled(across, 0.0, color.gamma_multiply(0.15));
                painter.text(
                    pos2(half.left() + gutter - 6.0, y + ROW / 2.0),
                    Align2::RIGHT_CENTER,
                    grouped(number + 1),
                    FontId::proportional(12.0),
                    visuals.weak_text_color(),
                );
                let mut job = LayoutJob {
                    break_on_newline: false,
                    ..Default::default()
                };
                let plain = TextFormat::simple(font.clone(), visuals.text_color());
                let mut marked = plain.clone();
                marked.background = color.gamma_multiply(0.45);
                let letters: Vec<char> = text.chars().collect();
                let (from, to) = (start, letters.len() - end);
                // A long line starts close to what differs in it.
                let skip = if from > 60 { from - LEAD } else { 0 };
                let part = |a: usize, b: usize| -> String {
                    let most = skip + SHOWN;
                    let (a, b) = (a.clamp(skip, most), b.clamp(skip, most));
                    let part = letters.get(a..b.min(letters.len())).unwrap_or_default();
                    part.iter().collect::<String>().replace('\t', "    ")
                };
                if line.kind == Kind::Changed {
                    if skip > 0 {
                        job.append("…", 0.0, plain.clone());
                    }
                    job.append(&part(skip, from), 0.0, plain.clone());
                    job.append(&part(from, to), 0.0, marked);
                    job.append(&part(to, letters.len()), 0.0, plain);
                } else {
                    job.append(&part(0, letters.len()), 0.0, plain);
                }
                let galley = painter.layout_job(job);
                let at = pos2(half.left() + gutter, y + (ROW - galley.size().y) / 2.0);
                painter.galley(at, galley, visuals.text_color());
            }
        }
        let track = Rect::from_min_max(pos2(body.right(), all.top()), all.max);
        ui.push_id("detail", |ui| {
            detail.scroll.bar(ui, track, rows, in_view);
        });
    }
}

/// A part of a file, unless it is too long to be edited.
fn read(path: &std::path::Path, offset: u64, len: u64) -> Result<Vec<u8>, String> {
    use std::io::{Read, Seek, SeekFrom};
    if len > EDITED {
        return Err("This difference is too long to be edited here.".into());
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|mut file| {
            file.seek(SeekFrom::Start(offset))?;
            file.take(len).read_to_end(&mut bytes)
        })
        .map_err(|error| error.to_string())?;
    Ok(bytes)
}

/// Lines around a difference, with the number of the first one in each file.
/// `at_end` puts the last ones beside each other instead of the first ones.
fn beside(left: (u64, Vec<String>), right: (u64, Vec<String>), at_end: bool) -> Vec<Line> {
    let len = left.1.len().max(right.1.len());
    let side = |(from, texts): &(u64, Vec<String>), n: usize| {
        let n = if at_end {
            (n + texts.len()).checked_sub(len)?
        } else {
            n
        };
        Some((from + n as u64, texts.get(n)?.clone()))
    };
    let line = |n| Line {
        kind: Kind::Same,
        sides: [side(&left, n), side(&right, n)],
    };
    (0..len).map(line).collect()
}

pub const ADDED: Color32 = Color32::from_rgb(46, 160, 67);
pub const REMOVED: Color32 = Color32::from_rgb(218, 70, 60);
pub const CHANGED: Color32 = Color32::from_rgb(210, 140, 20);

/// How many letters `a` and `b` share at the start, and then at the end.
fn shared(a: &str, b: &str) -> (usize, usize) {
    let start = a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count();
    let left = a.chars().count().min(b.chars().count()) - start;
    let end = a.chars().rev().zip(b.chars().rev());
    let end = end.take(left).take_while(|(x, y)| x == y).count();
    (start, end)
}

#[cfg(test)]
mod tests {
    #[test]
    fn shared_letters() {
        assert_eq!(super::shared("<a>1</a>", "<a>23</a>"), (3, 4));
        assert_eq!(super::shared("aa", "aaa"), (2, 0));
        assert_eq!(super::shared("", "x"), (0, 0));
    }
}
