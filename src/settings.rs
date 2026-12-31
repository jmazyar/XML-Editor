//! The settings in a file next to the app, if the user wants that. Otherwise
//! the app writes nothing. Names of files are never in it.

use crate::colors::Colors;
use crate::update::installed;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::{fmt, fs};

pub const FILE: &str = "xml-editor.ini";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    pub colors: Colors,
    /// Keep the old file when saving.
    pub backup: bool,
    /// Show the elements inside of rows in place.
    pub nested: bool,
    /// Ignore spaces when comparing.
    pub ignore_space: bool,
}

impl Settings {
    /// What is unknown, such as from another build, is left out.
    fn parse(text: &str) -> Self {
        let mut settings = Self::default();
        for (name, value) in text.lines().filter_map(|line| line.split_once('=')) {
            let value = value.trim();
            let yes = value == "yes";
            match name.trim() {
                "colors" => settings.colors = Colors::from_key(value).unwrap_or_default(),
                "keep-old-file" => settings.backup = yes,
                "open-nested" => settings.nested = yes,
                "ignore-spaces" => settings.ignore_space = yes,
                _ => {}
            }
        }
        settings
    }
}

impl fmt::Display for Settings {
    fn fmt(&self, out: &mut fmt::Formatter) -> fmt::Result {
        let word = |yes| if yes { "yes" } else { "no" };
        writeln!(out, "; The settings of XML Editor. It also works without this file.")?;
        writeln!(out, "colors = {}", self.colors.key())?;
        writeln!(out, "keep-old-file = {}", word(self.backup))?;
        writeln!(out, "open-nested = {}", word(self.nested))?;
        writeln!(out, "ignore-spaces = {}", word(self.ignore_space))
    }
}

/// Where the file is, or would be. On macOS it is next to the `.app`.
pub fn path() -> io::Result<PathBuf> {
    let app = installed()?;
    Ok(app.parent().unwrap_or(Path::new(".")).join(FILE))
}

/// The settings in the file at `path`, or None if there is none.
pub fn load(path: &Path) -> io::Result<Option<Settings>> {
    match fs::read(path) {
        Ok(text) => Ok(Some(Settings::parse(&String::from_utf8_lossy(&text)))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Writes a new file completely before it replaces the old one.
pub fn save(path: &Path, settings: &Settings) -> io::Result<()> {
    let new = path.with_extension("ini.new");
    let written = fs::File::create(&new).and_then(|mut file| {
        file.write_all(settings.to_string().as_bytes())?;
        file.sync_all()
    });
    let result = written.and_then(|()| fs::rename(&new, path));
    if result.is_err() {
        let _ = fs::remove_file(&new);
    }
    result
}

pub fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_and_loads() {
        let name = format!("xml-editor-settings-{}.ini", std::process::id());
        let path = std::env::temp_dir().join(name);
        assert_eq!(load(&path).unwrap(), None);
        for colors in Colors::ALL {
            let settings = Settings {
                colors,
                backup: true,
                nested: false,
                ignore_space: true,
            };
            save(&path, &settings).unwrap();
            assert_eq!(load(&path).unwrap(), Some(settings));
        }
        remove(&path).unwrap();
        remove(&path).unwrap();
        assert_eq!(load(&path).unwrap(), None);
    }

    #[test]
    fn leaves_out_what_is_unknown() {
        let text = "; x\r\ncolors = purple\r\nopen-nested=yes\r\nnew = 1\r\n???";
        let expect = Settings {
            nested: true,
            ..Settings::default()
        };
        assert_eq!(Settings::parse(text), expect);
    }
}
