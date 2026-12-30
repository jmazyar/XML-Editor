//! The windows that ask what a tool should do.

use crate::field;
use eframe::egui;
use egui::{Context, Ui};
use std::path::PathBuf;
use xml_core::find::Matcher;
use xml_core::tools::{Test, Tool, check_name};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Find,
    Replace,
    Sort,
    Filter,
    Unique,
    Rename,
    Fill,
    Remove,
    Split,
    Join,
    Csv,
    Json,
}

impl Kind {
    pub fn title(self) -> &'static str {
        match self {
            Self::Find => "Find",
            Self::Replace => "Replace",
            Self::Sort => "Sort rows",
            Self::Filter => "Keep or remove rows",
            Self::Unique => "Remove duplicates",
            Self::Rename => "Rename a column or the rows",
            Self::Fill => "Add or fill a column",
            Self::Remove => "Remove a column",
            Self::Split => "Split into files",
            Self::Join => "Add rows of other files",
            Self::Csv => "Export as CSV",
            Self::Json => "Export as JSON",
        }
    }

    /// Whether the new file is one to go on with.
    pub fn opens(self) -> bool {
        !matches!(self, Self::Split | Self::Csv | Self::Json)
    }

    pub fn result(self, count: &str) -> String {
        match self {
            Self::Find => String::new(),
            Self::Replace => format!("{count} places replaced."),
            Self::Sort => format!("{count} rows sorted."),
            Self::Filter | Self::Unique => format!("{count} rows removed."),
            Self::Rename | Self::Fill | Self::Remove => format!("{count} rows changed."),
            Self::Split => format!("{count} files written."),
            Self::Join => format!("{count} rows added."),
            Self::Csv | Self::Json => format!("{count} rows exported."),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Condition {
    Contains,
    Equals,
    Above,
    Below,
    Filled,
}

impl Condition {
    fn name(self) -> &'static str {
        match self {
            Self::Contains => "contains",
            Self::Equals => "is equal to",
            Self::Above => "is more than",
            Self::Below => "is less than",
            Self::Filled => "is not empty",
        }
    }
}

/// What to find, for finding the next one later.
#[derive(Clone)]
pub struct Wanted {
    pub text: String,
    pub case: bool,
    pub whole: bool,
}

impl Wanted {
    pub fn matcher(&self) -> Matcher {
        Matcher::new(&self.text, self.case, self.whole)
    }
}

pub enum Answer {
    None,
    Cancel,
    Find(Wanted),
    Run(Tool),
}

pub struct Form {
    pub kind: Kind,
    /// None for all columns, or for the rows themselves.
    column: Option<String>,
    find: Wanted,
    /// The new text or name.
    new: String,
    condition: Condition,
    /// Remove the rows, sort them downwards, or replace values that exist.
    flag: bool,
    rows: u64,
    separator: char,
    files: Vec<PathBuf>,
    error: Option<String>,
    focused: bool,
}

/// Lets the user choose one of the columns that were seen so far.
fn choose(ui: &mut Ui, column: &mut Option<String>, columns: &[String], none: Option<&str>) {
    let shown = column.as_deref().or(none).unwrap_or("Choose…").to_owned();
    egui::ComboBox::from_id_salt("column")
        .width(220.0)
        .selected_text(shown)
        .show_ui(ui, |ui| {
            if let Some(none) = none {
                ui.selectable_value(column, None, none);
            }
            for name in columns {
                ui.selectable_value(column, Some(name.clone()), name.as_str());
            }
        });
}

impl Form {
    /// `column` is the selected one.
    pub fn new(kind: Kind, column: Option<String>, last: Option<&Wanted>) -> Self {
        let find = last.cloned().unwrap_or(Wanted {
            text: String::new(),
            case: false,
            whole: false,
        });
        Self {
            kind,
            // These work on everything, unless a column is chosen.
            column: column.filter(|_| !matches!(kind, Kind::Replace | Kind::Unique)),
            find: if matches!(kind, Kind::Find | Kind::Replace) {
                find
            } else {
                Wanted {
                    text: String::new(),
                    case: false,
                    whole: false,
                }
            },
            new: String::new(),
            condition: Condition::Contains,
            flag: false,
            rows: 100_000,
            separator: ',',
            files: Vec::new(),
            error: None,
            focused: false,
        }
    }

    /// Whether the new file has every change, also those that were not saved.
    fn note(&self) -> Option<&'static str> {
        (self.kind != Kind::Find)
            .then_some("The result is written to a new file, with the changes you did not save yet.")
    }

    pub fn show(&mut self, ctx: &Context, columns: &[String]) -> Answer {
        let shown = egui::Modal::new(egui::Id::unique("tool")).show(ctx, |ui| {
            ui.set_width(400.0);
            ui.heading(self.kind.title());
            ui.add_space(8.0);
            self.fields(ui, columns);
            if let Some(error) = &self.error {
                ui.add_space(6.0);
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
            if let Some(note) = self.note() {
                ui.add_space(8.0);
                ui.weak(note);
            }
            ui.add_space(8.0);
            let word = if self.kind == Kind::Find {
                "Find"
            } else {
                "Continue…"
            };
            ui.horizontal(|ui| (ui.button(word).clicked(), ui.button("Cancel").clicked()))
                .inner
        });
        let (ok, cancel) = shown.inner;
        if cancel || shown.should_close() {
            return Answer::Cancel;
        }
        if ok || ctx.input(|i| i.key_pressed(egui::Key::Enter)) && self.kind == Kind::Find {
            match self.answer() {
                Ok(answer) => return answer,
                Err(error) => self.error = Some(error.to_owned()),
            }
        }
        Answer::None
    }

    /// A text field. The first one gets the keyboard.
    fn field(ui: &mut Ui, text: &mut String, hint: &str, focused: &mut bool) {
        let edit = egui::TextEdit::singleline(text)
            .hint_text(hint.to_owned())
            .desired_width(f32::INFINITY);
        let edit = field::show(ui, edit);
        if !std::mem::replace(focused, true) {
            edit.request_focus();
        }
    }

    fn fields(&mut self, ui: &mut Ui, columns: &[String]) {
        match self.kind {
            Kind::Find | Kind::Replace => {
                Self::field(ui, &mut self.find.text, "Text to find", &mut self.focused);
                if self.kind == Kind::Replace {
                    ui.add_space(4.0);
                    Self::field(ui, &mut self.new, "New text, or nothing", &mut self.focused);
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label("In");
                        choose(ui, &mut self.column, columns, Some("All columns"));
                    });
                }
                ui.add_space(4.0);
                ui.checkbox(&mut self.find.case, "Match capital letters");
                ui.checkbox(&mut self.find.whole, "Whole values only");
                if self.kind == Kind::Find {
                    ui.weak(
                        "Looks at the rows of this table, and everything in them, as last saved. \
                         F3 finds the next one.",
                    );
                }
            }
            Kind::Sort => {
                ui.horizontal(|ui| {
                    ui.label("By");
                    choose(ui, &mut self.column, columns, None);
                });
                ui.radio_value(&mut self.flag, false, "From low to high, A to Z");
                ui.radio_value(&mut self.flag, true, "From high to low, Z to A");
                ui.weak("Needs free disk space of up to twice the size of the file.");
            }
            Kind::Filter => {
                ui.radio_value(&mut self.flag, false, "Keep only the rows where");
                ui.radio_value(&mut self.flag, true, "Remove the rows where");
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    choose(ui, &mut self.column, columns, Some("Any column"));
                    egui::ComboBox::from_id_salt("condition")
                        .selected_text(self.condition.name())
                        .show_ui(ui, |ui| {
                            for condition in [
                                Condition::Contains,
                                Condition::Equals,
                                Condition::Above,
                                Condition::Below,
                                Condition::Filled,
                            ] {
                                let name = condition.name();
                                ui.selectable_value(&mut self.condition, condition, name);
                            }
                        });
                });
                if self.condition != Condition::Filled {
                    ui.add_space(4.0);
                    Self::field(ui, &mut self.find.text, "Text or number", &mut self.focused);
                }
                if matches!(self.condition, Condition::Contains | Condition::Equals) {
                    ui.checkbox(&mut self.find.case, "Match capital letters");
                }
            }
            Kind::Unique => {
                ui.horizontal(|ui| {
                    ui.label("Rows are the same if they agree in");
                    choose(ui, &mut self.column, columns, Some("Everything"));
                });
                ui.weak("The first one stays. Rows without a value in the column stay too.");
            }
            Kind::Rename => {
                choose(ui, &mut self.column, columns, Some("The rows themselves"));
                ui.add_space(4.0);
                Self::field(ui, &mut self.new, "New name, without @", &mut self.focused);
            }
            Kind::Fill => {
                let mut name = self.column.take().unwrap_or_default();
                let hint = "Column, such as name or @name";
                Self::field(ui, &mut name, hint, &mut self.focused);
                self.column = Some(name);
                ui.add_space(4.0);
                Self::field(ui, &mut self.new, "Value", &mut self.focused);
                ui.add_space(4.0);
                ui.checkbox(&mut self.flag, "Also replace values that are there already");
            }
            Kind::Remove => choose(ui, &mut self.column, columns, None),
            Kind::Split => {
                ui.horizontal(|ui| {
                    ui.label("Rows in each file");
                    ui.add(egui::DragValue::new(&mut self.rows).range(1..=u64::MAX));
                });
                ui.weak("The files are numbered. Each has the elements around the table too.");
            }
            Kind::Join => {
                ui.weak("The rows of their main tables are added after the last row of this one.");
                for file in &self.files {
                    ui.label(file.display().to_string());
                }
                if ui.button("Choose files…").clicked()
                    && let Some(files) = rfd::FileDialog::new().pick_files()
                {
                    self.files = files;
                }
            }
            Kind::Csv => {
                ui.horizontal(|ui| {
                    ui.label("Between the values");
                    ui.radio_value(&mut self.separator, ',', "Comma");
                    ui.radio_value(&mut self.separator, ';', "Semicolon");
                    ui.radio_value(&mut self.separator, '\t', "Tab");
                });
                ui.weak("All values inside of a nested element go into one column.");
            }
            Kind::Json => {
                ui.weak("Writes a list with an object for every row of this table.");
            }
        }
    }

    fn answer(&self) -> Result<Answer, &'static str> {
        let column = || {
            let column = self.column.clone().filter(|c| !c.is_empty());
            column.ok_or("Choose a column first.")
        };
        let name = || {
            let name = self.new.trim().trim_start_matches('@');
            check_name(name).map(|()| name.to_owned())
        };
        if matches!(self.kind, Kind::Find | Kind::Replace) && self.find.text.is_empty() {
            return Err("Enter the text to find.");
        }
        let tool = match self.kind {
            Kind::Find => return Ok(Answer::Find(self.find.clone())),
            Kind::Replace => Tool::Replace {
                find: self.find.matcher(),
                with: self.new.clone(),
                column: self.column.clone(),
            },
            Kind::Sort => Tool::Sort {
                column: column()?,
                descending: self.flag,
            },
            Kind::Filter => {
                let number = || {
                    let number = self.find.text.trim().parse::<f64>();
                    number.map_err(|_| "Enter a number, such as 12.5.")
                };
                let whole = self.condition == Condition::Equals;
                Tool::Filter {
                    column: self.column.clone(),
                    test: match self.condition {
                        Condition::Contains | Condition::Equals => {
                            if self.find.text.is_empty() {
                                return Err("Enter a text to compare with.");
                            }
                            Test::Matches(Matcher::new(&self.find.text, self.find.case, whole))
                        }
                        Condition::Above => Test::Above(number()?),
                        Condition::Below => Test::Below(number()?),
                        Condition::Filled => Test::Filled,
                    },
                    keep: !self.flag,
                }
            }
            Kind::Unique => Tool::Unique {
                column: self.column.clone(),
            },
            Kind::Rename if self.column.as_deref() == Some("#text") => {
                return Err("The text of a row has no name.");
            }
            Kind::Rename => Tool::Rename {
                column: self.column.clone(),
                name: name()?,
            },
            Kind::Fill => {
                let column = column()?.trim().to_owned();
                let names = column.strip_prefix('@').unwrap_or(&column).split("/@");
                for name in names.filter(|_| column != "#text") {
                    check_name(name)?;
                }
                Tool::Fill {
                    column,
                    text: self.new.clone(),
                    overwrite: self.flag,
                }
            }
            Kind::Remove => Tool::Remove { column: column()? },
            Kind::Split => Tool::Split { rows: self.rows },
            Kind::Join if self.files.is_empty() => return Err("Choose the files first."),
            Kind::Join => Tool::Join {
                files: self.files.clone(),
            },
            Kind::Csv => Tool::Csv {
                separator: self.separator,
            },
            Kind::Json => Tool::Json,
        };
        Ok(Answer::Run(tool))
    }
}
