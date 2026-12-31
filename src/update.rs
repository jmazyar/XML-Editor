//! Looks for a newer build, and puts it in place of the running app. It goes
//! online only when the user asks for it.
//!
//! The release has a small file with the number of its build, and the checksum
//! of every download. The system's own `curl` fetches them, so the app needs no
//! network code. Archives are unpacked with `tar`, or `ditto` on macOS.

use eframe::egui;
use egui::Ui;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;
use std::{env, fs, io, thread};
use xml_core::task::Task;

const REPOSITORY: &str = env!("CARGO_PKG_REPOSITORY");
/// Next to the app: the download, and on Windows the old app until the next start.
const WORK: &str = ".updating";
const OLD: &str = ".before-update";

/// The number of this build. Builds that are not from a release have none.
fn this_build() -> Option<u64> {
    option_env!("XML_EDITOR_BUILD_NUMBER")?.parse().ok()
}

/// The download for this system.
const FILE: &str = if cfg!(all(windows, target_arch = "aarch64")) {
    "xml-editor-windows-arm64.exe"
} else if cfg!(windows) {
    "xml-editor-windows-x64.exe"
} else if cfg!(target_os = "macos") {
    "xml-editor-macos-universal.zip"
} else if cfg!(target_arch = "aarch64") {
    "xml-editor-linux-arm64.tar.gz"
} else {
    "xml-editor-linux-x64.tar.gz"
};

/// The newest release.
#[derive(Debug, PartialEq)]
pub struct Release {
    build: u64,
    date: String,
    /// The checksum of the download for this system, if it has one.
    checksum: Option<String>,
}

impl Release {
    /// Reads `build.txt`: the lines `build 7` and `date 2026-01-31`, and one with
    /// the checksum and the name of every file.
    fn parse(text: &str, file: &str) -> Option<Self> {
        let (mut build, mut date, mut checksum) = (None, None, None);
        for (first, rest) in text.lines().filter_map(|line| line.split_once(' ')) {
            let rest = rest.trim().trim_start_matches('*');
            match first {
                "build" => build = rest.parse().ok(),
                "date" => date = Some(rest.to_owned()),
                _ if first.len() == 64 && rest == file => {
                    checksum = Some(first.to_ascii_lowercase());
                }
                _ => {}
            }
        }
        Some(Self {
            build: build?,
            date: date?,
            checksum,
        })
    }
}

fn address(file: &str) -> String {
    format!("{REPOSITORY}/releases/latest/download/{file}")
}

/// `curl` with the options that all downloads need.
fn curl() -> Command {
    // On Windows only the system's own: another program of that name may be in
    // the folder of the app, such as the one for downloads.
    #[cfg(windows)]
    let mut command = {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let system = env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        let mut command = Command::new(Path::new(&system).join("System32").join("curl.exe"));
        command.creation_flags(CREATE_NO_WINDOW);
        command
    };
    #[cfg(not(windows))]
    let mut command = Command::new("curl");
    command
        .args(["--fail", "--silent", "--location", "--proto", "=https"])
        .args(["--connect-timeout", "20", "--user-agent", "xml-editor"])
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    command
}

fn no_curl(_: io::Error) -> io::Error {
    io::Error::other("The program curl is needed for this, and was not found on this system.")
}

/// What it means when `curl` ended with an error.
fn failed(code: Option<i32>) -> io::Error {
    io::Error::other(match code {
        // The server answered, but not with the file.
        Some(22) => "GitHub does not have this file at the moment. Try again later.",
        _ => "The download did not work. Check the internet connection.",
    })
}

fn newest() -> io::Result<Release> {
    let output = curl()
        .args(["--max-time", "30", &address("build.txt")])
        .output()
        .map_err(no_curl)?;
    if !output.status.success() {
        return Err(failed(output.status.code()));
    }
    Release::parse(&String::from_utf8_lossy(&output.stdout), FILE)
        .ok_or_else(|| io::Error::other("GitHub sent an unexpected answer. Try again later."))
}

/// The program, or on macOS the folder that the app is.
pub fn installed() -> io::Result<PathBuf> {
    let program = env::current_exe()?;
    if !cfg!(target_os = "macos") {
        return Ok(program);
    }
    program
        .ancestors()
        .find(|path| path.extension().is_some_and(|e| e == "app"))
        .map(Path::to_owned)
        .ok_or_else(|| io::Error::other("The app to replace was not found."))
}

/// The path with `mark` after its name.
fn beside(path: &Path, mark: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(mark);
    name.into()
}

fn remove(path: &Path) -> io::Result<()> {
    if path.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

/// Downloads the release and puts it in place of the app at `app`. `going` is
/// false when the user stops it.
fn install(app: &Path, checksum: &str, going: &mut dyn FnMut(u64) -> bool) -> io::Result<()> {
    let work = beside(app, WORK);
    let _ = remove(&work);
    fs::create_dir(&work).map_err(|_| not_writable())?;
    let result = download(&work, checksum, going)
        .and_then(|()| unpack(&work))
        .and_then(|new| {
            if going(0) {
                swap(&new, app)
            } else {
                Err(stopped())
            }
        });
    let _ = remove(&work);
    result
}

fn not_writable() -> io::Error {
    io::Error::other("The app can't be replaced, because its folder is not writable.")
}

fn stopped() -> io::Error {
    io::ErrorKind::Interrupted.into()
}

fn download(work: &Path, checksum: &str, going: &mut dyn FnMut(u64) -> bool) -> io::Result<()> {
    let file = work.join(FILE);
    let mut child = curl()
        .args(["--max-time", "1800", "--output"])
        .arg(&file)
        .arg(address(FILE))
        .stdout(Stdio::null())
        .spawn()
        .map_err(no_curl)?;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if !going(0) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(stopped());
        }
        thread::sleep(Duration::from_millis(100));
    };
    if !status.success() {
        return Err(failed(status.code()));
    }
    if checksum_of(&fs::read(&file)?) != checksum {
        return Err(io::Error::other(
            "The download is not complete, or the release was just replaced. Check for updates again.",
        ));
    }
    Ok(())
}

fn checksum_of(bytes: &[u8]) -> String {
    let sum = Sha256::digest(bytes);
    sum.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Returns the new app.
fn unpack(work: &Path) -> io::Result<PathBuf> {
    let (mut command, app) = if cfg!(windows) {
        return Ok(work.join(FILE));
    } else if cfg!(target_os = "macos") {
        let mut command = Command::new("/usr/bin/ditto");
        command.args(["-x", "-k", FILE, "."]);
        (command, work.join("XML Editor.app"))
    } else {
        let mut command = Command::new("tar");
        command.args(["-xzf", FILE]);
        (command, work.join("xml-editor"))
    };
    let unpacked = command.current_dir(work).status();
    if unpacked.is_ok_and(|status| status.success()) && app.exists() {
        Ok(app)
    } else {
        Err(io::Error::other("The download could not be unpacked."))
    }
}

/// Puts `new` in place of `app`. A running program can be renamed on every
/// system, but not overwritten on Windows.
fn swap(new: &Path, app: &Path) -> io::Result<()> {
    let old = beside(app, OLD);
    let _ = remove(&old);
    fs::rename(app, &old).map_err(|_| not_writable())?;
    if fs::rename(new, app).is_err() {
        let _ = fs::rename(&old, app);
        return Err(not_writable());
    }
    // Windows keeps the file of a running program. See `clean_up`.
    let _ = remove(&old);
    Ok(())
}

/// Removes what an update left behind.
pub fn clean_up() {
    let Ok(app) = installed() else {
        return;
    };
    let left = [beside(&app, OLD), beside(&app, WORK)];
    if !left.iter().any(|path| path.exists()) {
        return;
    }
    thread::spawn(move || {
        // The old app may need a moment to end.
        for _ in 0..40 {
            for path in left.iter().filter(|path| path.exists()) {
                let _ = remove(path);
            }
            if !left.iter().any(|path| path.exists()) {
                return;
            }
            thread::sleep(Duration::from_millis(250));
        }
    });
}

/// Starts the new app, with the file that was open. The caller ends this one.
pub fn restart(app: &Path, file: Option<&Path>) -> io::Result<()> {
    let mut command = if cfg!(target_os = "macos") {
        let mut command = Command::new("/usr/bin/open");
        command.arg("-n").arg(app).arg("--args");
        command
    } else {
        Command::new(app)
    };
    if let Some(file) = file {
        command.arg(std::path::absolute(file)?);
    }
    command.spawn().map(drop)
}

/// How far looking for an update is.
#[derive(Default)]
pub enum Update {
    #[default]
    NotChecked,
    Checking(Task<Release>),
    UpToDate,
    Found(Release),
    Installing(Task<PathBuf>),
    /// The new app is at this path.
    Installed(PathBuf),
    Failed(String),
}

impl Update {
    pub fn installing(&self) -> bool {
        matches!(self, Self::Installing(_))
    }

    fn check() -> Self {
        match Task::start(1, |_| newest()) {
            Ok(task) => Self::Checking(task),
            Err(error) => Self::Failed(error.to_string()),
        }
    }

    fn install(checksum: String) -> Self {
        let task = Task::start(1, move |going| {
            let app = installed()?;
            install(&app, &checksum, going)?;
            Ok(app)
        });
        match task {
            Ok(task) => Self::Installing(task),
            Err(error) => Self::Failed(error.to_string()),
        }
    }

    /// Goes on when work in the background has ended.
    fn poll(&mut self) {
        let next = match self {
            Self::Checking(task) => task.take().map(|result| match result {
                Ok(release) if Some(release.build) > this_build() => Self::Found(release),
                Ok(_) => Self::UpToDate,
                Err(error) => Self::Failed(error.to_string()),
            }),
            Self::Installing(task) => task.take().map(|result| match result {
                Ok(app) => Self::Installed(app),
                Err(error) => Self::Failed(error.to_string()),
            }),
            _ => None,
        };
        if let Some(next) = next {
            *self = next;
        }
    }

    /// Returns the new app when it should be started.
    pub fn show(&mut self, ui: &mut Ui) -> Option<PathBuf> {
        self.poll();
        let mut next = None;
        let mut start = None;
        match self {
            Self::NotChecked | Self::UpToDate | Self::Failed(_) => {
                let button = egui::Button::new("Check for updates");
                let button = ui
                    .add_enabled(this_build().is_some(), button)
                    .on_hover_text("Asks GitHub for the newest build")
                    .on_disabled_hover_text("Only for builds from the releases page");
                if button.clicked() {
                    next = Some(Self::check());
                }
                match self {
                    Self::UpToDate => {
                        ui.label("This is the newest build.");
                    }
                    Self::Failed(error) => {
                        ui.colored_label(ui.visuals().error_fg_color, error.as_str());
                        ui.hyperlink_to("Open the download page", page());
                    }
                    _ => {}
                }
            }
            Self::Checking(_) => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Checking for updates…");
                });
            }
            Self::Found(release) => {
                ui.strong(format!("There is a newer build from {}.", release.date));
                if let Some(checksum) = &release.checksum {
                    if ui.button("Update").clicked() {
                        next = Some(Self::install(checksum.clone()));
                    }
                } else {
                    ui.label("It has no download for this system.");
                }
                ui.hyperlink_to("Open the download page", page());
            }
            Self::Installing(_) => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Downloading the new build…");
                    if ui.button("Stop").clicked() {
                        next = Some(Self::NotChecked);
                    }
                });
            }
            Self::Installed(app) => {
                ui.strong("The new build is in place.");
                if ui.button("Restart now").clicked() {
                    start = Some(app.clone());
                }
            }
        }
        if let Some(next) = next {
            *self = next;
            ui.ctx().request_repaint();
        }
        start
    }
}

fn page() -> String {
    format!("{REPOSITORY}/releases/latest")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_release() {
        let sum = "AB".repeat(32);
        let text = format!("build 12\ndate 2026-12-30\n{sum}  app.exe\n{sum} *other.zip\n");
        let release = Release::parse(&text, "app.exe").unwrap();
        assert_eq!((release.build, release.date.as_str()), (12, "2026-12-30"));
        assert_eq!(release.checksum, Some("ab".repeat(32)));
        assert!(Release::parse(&text, "other.zip").unwrap().checksum.is_some());
        assert_eq!(Release::parse(&text, "app").unwrap().checksum, None);
        assert_eq!(Release::parse("<html>Not found</html>", "app.exe"), None);
    }

    #[test]
    fn knows_checksums() {
        let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(checksum_of(b"abc"), abc);
    }

    #[test]
    fn replaces_the_app() {
        let folder = env::temp_dir().join(format!("xml-editor-update-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let (app, new) = (folder.join("app"), folder.join("new"));
        fs::write(&app, "old").unwrap();
        fs::write(&new, "new").unwrap();
        swap(&new, &app).unwrap();
        assert_eq!(fs::read_to_string(&app).unwrap(), "new");
        assert!(!new.exists() && !beside(&app, OLD).exists());
        // Without a new one, the app stays.
        assert!(swap(&new, &app).is_err());
        assert_eq!(fs::read_to_string(&app).unwrap(), "new");
        fs::remove_dir_all(&folder).unwrap();
    }
}
