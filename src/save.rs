//! Writes a changed file without putting the old one at risk.
//!
//! The new file is written whole, beside the old one, and forced to the disk.
//! Only then does it take the old one's place, in one step. If anything fails
//! before that, the old file is as it was.

use crate::ahead::Ahead;
use crate::edits::Edits;
use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

/// What tells whether another program changed a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    pub len: u64,
    modified: Option<SystemTime>,
}

impl Stamp {
    pub fn of(path: &Path) -> io::Result<Self> {
        let data = std::fs::metadata(path)?;
        Ok(Self {
            len: data.len(),
            modified: data.modified().ok(),
        })
    }

    pub(crate) fn check(self, path: &Path) -> io::Result<()> {
        if Self::of(path)? == self {
            return Ok(());
        }
        Err(io::Error::other(
            "Another program changed the file since it was opened. Save under another name to keep both.",
        ))
    }
}

#[derive(Default)]
struct Shared {
    done: AtomicU64,
    cancel: AtomicBool,
    result: Mutex<Option<io::Result<()>>>,
}

/// A file that is being written in the background. Dropping it before
/// [`Self::finish`] stops the work and removes what was written.
pub struct Saving {
    shared: Arc<Shared>,
    source: PathBuf,
    stamp: Stamp,
    target: PathBuf,
    temporary: Temporary,
    worker: Option<std::thread::JoinHandle<()>>,
}

/// Removes the file when dropped, unless it was moved to its place.
pub(crate) struct Temporary(pub PathBuf);

impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

pub(crate) fn beside(target: &Path, ending: &str) -> PathBuf {
    let mut name = target.file_name().unwrap_or_default().to_owned();
    name.push(ending);
    target.with_file_name(name)
}

impl Saving {
    /// Writes `source` with its changes. `stamp` is of when it was opened.
    /// `target` may be the same file.
    pub fn start(source: &Path, stamp: Stamp, edits: Edits, target: &Path) -> io::Result<Self> {
        let from = source.to_owned();
        Self::start_with(source, stamp, target, move |out, progress| {
            let mut file = File::open(from)?;
            edits.write(&mut file, 0, stamp.len, out, progress)
        })
    }

    /// The same, with `content` writing the new file. It is given the function
    /// for its progress in `source`, which returns false to stop it, and
    /// returns how much it wrote.
    pub(crate) fn start_with(
        source: &Path,
        stamp: Stamp,
        target: &Path,
        content: impl FnOnce(&mut dyn Write, &mut dyn FnMut(u64) -> bool) -> io::Result<u64>
        + Send
        + 'static,
    ) -> io::Result<Self> {
        stamp.check(source)?;
        // Through a link, so that the file it leads to is replaced, not the link.
        let target = target.canonicalize().unwrap_or_else(|_| target.to_owned());
        if std::fs::metadata(&target).is_ok_and(|d| d.permissions().readonly()) {
            return Err(io::Error::other("The file is read-only."));
        }
        let path = beside(&target, &format!(".{}.tmp", std::process::id()));
        let out = OpenOptions::new().write(true).create_new(true).open(&path)?;
        let temporary = Temporary(path);
        let shared = Arc::new(Shared::default());
        let (work, old) = (Arc::clone(&shared), target.clone());
        let worker = std::thread::Builder::new()
            .name("save".into())
            .spawn(move || {
                let result = write(content, out, &old, &work);
                *work.result.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
            })?;
        Ok(Self {
            shared,
            source: source.to_owned(),
            stamp,
            target,
            temporary,
            worker: Some(worker),
        })
    }

    pub fn progress(&self) -> f32 {
        let done = self.shared.done.load(Ordering::Relaxed);
        (done as f64 / self.stamp.len.max(1) as f64) as f32
    }

    /// Whether [`Self::finish`] can be called.
    pub fn written(&self) -> bool {
        self.worker.as_ref().is_none_or(|w| w.is_finished())
    }

    /// Puts the new file in its place. It should not be open any more, because
    /// Windows may refuse to replace it then. `backup` keeps the old one, with `.bak` after its name.
    pub fn finish(mut self, backup: bool) -> io::Result<()> {
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        let result = self.shared.result.lock();
        let result = result.unwrap_or_else(|e| e.into_inner()).take();
        result.unwrap_or_else(|| Err(io::Error::other("Saving ended by itself.")))?;
        // It took a while to write. Do not undo what others did meanwhile.
        self.stamp.check(&self.source)?;
        if backup && self.target.exists() {
            keep(&self.target, &beside(&self.target, ".bak"))?;
        }
        // A virus scanner, or a reader that is about to end, may hold a file.
        let mut tries = 0;
        while let Err(error) = std::fs::rename(&self.temporary.0, &self.target) {
            tries += 1;
            if tries == 20 {
                return Err(error);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        // The new name has to reach the disk as well.
        #[cfg(unix)]
        if let Some(folder) = self.target.parent()
            && let Ok(folder) = File::open(folder)
        {
            let _ = folder.sync_all();
        }
        Ok(())
    }
}

/// Keeps a file under a second name. The first one stays, so that there is a
/// whole file under it at any time.
fn keep(file: &Path, copy: &Path) -> io::Result<()> {
    match std::fs::remove_file(copy) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    // Takes no time and no room. Some file systems, as on USB drives, lack it.
    if std::fs::hard_link(file, copy).is_ok() {
        return Ok(());
    }
    std::fs::copy(file, copy).map(|_| ())
}

impl Drop for Saving {
    fn drop(&mut self) {
        self.shared.cancel.store(true, Ordering::Relaxed);
        // The file has to be closed before `temporary` can remove it.
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn write(
    content: impl FnOnce(&mut dyn Write, &mut dyn FnMut(u64) -> bool) -> io::Result<u64>,
    out: File,
    old: &Path,
    shared: &Shared,
) -> io::Result<()> {
    let mut out = BufWriter::with_capacity(1024 * 1024, out);
    let written = content(&mut out, &mut |done| {
        shared.done.store(done, Ordering::Relaxed);
        !shared.cancel.load(Ordering::Relaxed)
    })?;
    out.flush()?;
    let out = out.into_inner().map_err(|e| e.into_error())?;
    if let Ok(data) = std::fs::metadata(old) {
        // Some file systems have no permissions to set.
        let _ = out.set_permissions(data.permissions());
    }
    out.sync_all()?;
    if out.metadata()?.len() != written {
        return Err(io::Error::other("The new file has the wrong size."));
    }
    Ok(())
}

/// Larger parts are read on a thread of their own.
const AHEAD: u64 = 8 * 1024 * 1024;

/// Copies a part of a file. `progress` gets the position in it, and stops the
/// work by returning false. Returns how much was copied.
pub(crate) fn copy(
    file: &mut File,
    range: Range<u64>,
    out: &mut dyn Write,
    progress: &mut dyn FnMut(u64) -> bool,
) -> io::Result<u64> {
    let len = range.end - range.start;
    let mut at = range.start;
    file.seek(SeekFrom::Start(at))?;
    // Not `Interrupted`, which means to try again.
    let stopped = || io::Error::other("Stopped.");
    if len > AHEAD {
        let mut file = Ahead::new(file.try_clone()?, len)?;
        while at < range.end {
            let piece = file.block()?;
            if piece.is_empty() {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            out.write_all(piece)?;
            at += piece.len() as u64;
            if !progress(at) {
                return Err(stopped());
            }
        }
        return Ok(len);
    }
    let mut piece = vec![0; len.min(1024 * 1024) as usize];
    while at < range.end {
        let len = (range.end - at).min(piece.len() as u64) as usize;
        file.read_exact(&mut piece[..len])?;
        out.write_all(&piece[..len])?;
        at += len as u64;
        if !progress(at) {
            return Err(stopped());
        }
    }
    Ok(len)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rows::{Encoding, parse};

    /// A folder that is removed when the test ends.
    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let name = format!("xml-editor-save-{}-{name}", std::process::id());
            let path = std::env::temp_dir().join(name);
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn names(&self) -> Vec<String> {
            let files = std::fs::read_dir(&self.0).unwrap();
            let names = files.map(|f| f.unwrap().file_name().into_string().unwrap());
            let mut names: Vec<_> = names.collect();
            names.sort();
            names
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const OLD: &str = "<t><r a=\"1\"/><r a=\"2\"/></t>";
    const NEW: &str = "<t><r a=\"x\"/><r a=\"2\"/></t>";

    fn edits() -> Edits {
        let row = &parse(Encoding::Utf8, 3, &OLD.as_bytes()[3..])[0];
        let mut edits = Edits::default();
        edits
            .set_value(Encoding::Utf8, row, row.cells.first(), "@a", "x")
            .unwrap();
        edits
    }

    #[test]
    fn replaces_the_file() {
        let folder = Folder::new("replace");
        let path = folder.0.join("a.xml");
        std::fs::write(&path, OLD).unwrap();
        let stamp = Stamp::of(&path).unwrap();
        let saving = Saving::start(&path, stamp, edits(), &path).unwrap();
        saving.finish(true).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), NEW);
        let backup = folder.0.join("a.xml.bak");
        assert_eq!(std::fs::read_to_string(backup).unwrap(), OLD);
        assert_eq!(folder.names(), ["a.xml", "a.xml.bak"]);
    }

    #[test]
    fn saves_under_another_name() {
        let folder = Folder::new("another");
        let (path, other) = (folder.0.join("a.xml"), folder.0.join("b.xml"));
        std::fs::write(&path, OLD).unwrap();
        let stamp = Stamp::of(&path).unwrap();
        let saving = Saving::start(&path, stamp, edits(), &other).unwrap();
        saving.finish(false).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), OLD);
        assert_eq!(std::fs::read_to_string(&other).unwrap(), NEW);
        assert_eq!(folder.names(), ["a.xml", "b.xml"]);
    }

    #[test]
    fn keeps_what_others_wrote() {
        let folder = Folder::new("others");
        let path = folder.0.join("a.xml");
        std::fs::write(&path, OLD).unwrap();
        let stamp = Stamp::of(&path).unwrap();
        let saving = Saving::start(&path, stamp, edits(), &path).unwrap();
        while !saving.written() {
            std::thread::sleep(Duration::from_millis(1));
        }
        std::fs::write(&path, "<other/>").unwrap();
        assert!(saving.finish(false).is_err());
        assert!(Saving::start(&path, stamp, edits(), &path).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "<other/>");
        assert_eq!(folder.names(), ["a.xml"]);
    }

    #[test]
    fn stopping_leaves_nothing() {
        let folder = Folder::new("stop");
        let path = folder.0.join("a.xml");
        std::fs::write(&path, OLD).unwrap();
        let stamp = Stamp::of(&path).unwrap();
        drop(Saving::start(&path, stamp, edits(), &path).unwrap());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), OLD);
        assert_eq!(folder.names(), ["a.xml"]);
    }
}
