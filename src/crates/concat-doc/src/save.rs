// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

//! Putting a document's file on the disk so that no moment of the save can
//! leave the person without one.
//!
//! A project file is written whole, never edited in place, in this order:
//!
//! 1. **Written** to a file of its own beside the project's, so the rename
//!    at the end stays on one disk.
//! 2. **Flushed to the device**, not only to the system's cache: on Apple
//!    systems `F_FULLFSYNC`, since a plain `fsync` there stops at the
//!    drive's own cache; elsewhere the system's full flush
//!    (`FlushFileBuffers` on Windows).
//! 3. **Read back and compared** with what was meant: a disk that took the
//!    bytes and returns others is found before the old save is touched.
//! 4. **The save before it kept** as `<name>.prev`, so the project's own
//!    file is whole throughout: a second name for the same file where the
//!    disk has them, which copies nothing and needs no flush of its own
//!    (a flushed copy otherwise). Measured on an Apple M5 for a 1.8 MB
//!    project, the name takes 0.4 to 1 ms and the copy with its flush 2.4
//!    to 13.7 ms; on a spinning disk a flush is worse still.
//! 5. **Swapped in** with one rename, which a reader sees as all old or
//!    all new. When an earlier save is waiting at `<name>.new`, the checked
//!    save first replaces that waiting file in one rename (this newer
//!    checked save supersedes it), then replaces the project's file with
//!    it. A rename refused because another program holds the file - an
//!    antivirus, a sync client - is tried again for about two seconds; then
//!    the checked file is left as `<name>.new`, the save says so, and
//!    [`pending`] finds it at the next open.
//! 6. **The folder flushed**, where the system allows it, so the rename
//!    itself survives a power cut.
//!
//! A save whose bytes already are the project's file does not rewrite it;
//! [`retire_pending`] then removes any earlier waiting save those bytes
//! supersede, failing rather than reporting success while an older waiting
//! save would still open in its place.
//!
//! [`Disk`] is the seam the crash tests cut at: each step can be made to
//! fail, and every failure leaves the project's file as the whole old save
//! or the whole new one.
//!
//! # A document
//!
//! [`save_document`] writes a [`Document`] as its file (see [`file`](mod@crate::file)) and
//! saves it so. A document is a snapshot that costs one pointer to hold,
//! so the save is handed a copy and runs where it likes - another thread
//! included - while edits go on against the current one: a save never
//! holds an edit up. [`open`] is the other end: it reads the project's
//! file, after putting in place a save that was left waiting.

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::document::Document;
use crate::file::{self, Note, Refused};
use crate::model::Model;

/// How long a replace refused by another program is tried again.
pub const PATIENCE: Duration = Duration::from_secs(2);

/// How long between those tries.
const RETRY_EVERY: Duration = Duration::from_millis(100);

/// The steps of a save, in order: what a failed save names, and what the
/// crash tests fail one at a time.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SaveStep {
    /// Writing the new file beside the project's.
    Write,
    /// Flushing it to the device.
    Flush,
    /// Reading it back.
    ReadBack,
    /// Copying the save before it to `.prev`.
    KeepPrevious,
    /// Renaming the new file over the project's.
    Replace,
    /// Flushing the folder, so the rename lasts.
    FlushFolder,
}

impl SaveStep {
    /// Every step, in the order a save takes them.
    pub const ALL: [SaveStep; 6] = [
        SaveStep::Write,
        SaveStep::Flush,
        SaveStep::ReadBack,
        SaveStep::KeepPrevious,
        SaveStep::Replace,
        SaveStep::FlushFolder,
    ];

    fn says(self) -> &'static str {
        match self {
            SaveStep::Write => "writing the new file",
            SaveStep::Flush => "flushing it to the disk",
            SaveStep::ReadBack => "reading it back",
            SaveStep::KeepPrevious => "keeping the save before it",
            SaveStep::Replace => "putting it in place",
            SaveStep::FlushFolder => "flushing the folder",
        }
    }
}

/// Why a save did not land. In every case the project's file is as it was
/// before the save began, except [`SaveError::FolderNotFlushed`], where the
/// new save is in place and only its lasting through a power cut is not
/// assured.
#[derive(Debug)]
pub enum SaveError {
    /// A step failed; nothing of this save is in place.
    Failed {
        /// The step.
        step: SaveStep,
        /// What the system said.
        error: io::Error,
    },
    /// The disk gave back other bytes than were written.
    ReadBackDiffers,
    /// Another program held the project's file past [`PATIENCE`]. The new
    /// save is whole, checked and waiting at `waiting`; [`pending`] finds it
    /// at the next open.
    Held {
        /// Where the checked save is.
        waiting: PathBuf,
        /// The last refusal.
        error: io::Error,
    },
    /// The save is in place, but the folder could not be flushed.
    FolderNotFlushed(io::Error),
    /// A recovery file was waiting beside the project when it opened and could
    /// not be opened. It is still there, untouched, and must be moved aside
    /// before another save may supersede it.
    UnopenedWaiting {
        /// Where the unopened recovery file waits.
        waiting: PathBuf,
    },
}

impl fmt::Display for SaveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SaveError::Failed { step, error } => {
                write!(f, "the save stopped at {}: {error}", step.says())
            }
            SaveError::ReadBackDiffers => {
                f.write_str("the disk gave back other bytes than were written")
            }
            SaveError::Held { waiting, error } => write!(
                f,
                "another program holds the project's file ({error}); the save waits at {}",
                waiting.display()
            ),
            SaveError::FolderNotFlushed(error) => {
                write!(
                    f,
                    "the save is in place, but the folder could not be flushed: {error}"
                )
            }
            SaveError::UnopenedWaiting { waiting } => write!(
                f,
                "a recovery file at {} could not be opened when the project loaded and is still there, untouched; move or rename it before saving again",
                waiting.display()
            ),
        }
    }
}

impl std::error::Error for SaveError {}

/// What a save that landed did.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Saved {
    /// The save before it was kept as `.prev`; false for a first save.
    pub kept_previous: bool,
    /// How many times the replace was refused before it went through.
    pub refusals: u32,
}

/// A waiting save that was present when a project opened but could not be
/// opened, kept byte for byte until the person moves it aside.
///
/// The guard travels with the opened project, not with the file format: the
/// byte store never parses a project, and a later save cannot mistake a file
/// that was unreadable at open for an obsolete earlier save even if it has
/// become readable since.
#[derive(Clone, Debug)]
pub struct UnopenedWaiting {
    waiting: PathBuf,
    blocking: Arc<AtomicBool>,
}

impl UnopenedWaiting {
    fn new(waiting: PathBuf) -> Self {
        Self {
            waiting,
            blocking: Arc::new(AtomicBool::new(true)),
        }
    }

    /// Whether this conflict still stops saves.
    pub fn is_blocking(&self) -> bool {
        self.blocking.load(Ordering::Acquire)
    }
}

/// A file that was opened, with the state of any waiting save found beside
/// it.
#[derive(Debug)]
pub struct Opened {
    /// The document: it keeps every rule.
    pub document: Document<Model>,
    /// What was set aside or put right, and why, for the person to read.
    pub notes: Vec<Note>,
    /// The waiting save that was found but could not be opened, if any.
    pub unopened_waiting: Option<UnopenedWaiting>,
}

/// The project's file's companions: `<name>.prev`, `<name>.new`, and the
/// file a save is written to before it is swapped in.
pub fn companion(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    path.with_file_name(name)
}

/// A save left waiting by [`SaveError::Held`], when there is one: the next
/// open reads it, and when it reads, [`adopt`]s it.
pub fn pending(path: &Path) -> Option<PathBuf> {
    let waiting = companion(path, ".new");
    waiting.is_file().then_some(waiting)
}

/// Puts a waiting save ([`pending`]) in place of the project's file, the
/// project's own kept as `.prev`, as a save would.
pub fn adopt(path: &Path) -> Result<Saved, SaveError> {
    adopt_on(&mut RealDisk, path)
}

/// Retires a waiting save once `path` has been checked to hold the document
/// that supersedes it.
///
/// An explicit save of bytes already in the project's file does not rewrite
/// it, but it still supersedes an earlier waiting save: leaving that `.new`
/// would make the next open choose the older waiting version. A missing
/// waiting file is fine. One held by another program is retried for about
/// [`PATIENCE`]; if it still cannot be removed the save fails rather than
/// reporting success while the next open would choose the stale version.
pub fn retire_pending(path: &Path) -> Result<(), SaveError> {
    retire_pending_on(&mut RealDisk, path)
}

/// [`retire_pending`] on `disk`, refusing while an unopened recovery file
/// from the open still blocks this project.
pub fn retire_pending_guarded(
    path: &Path,
    unopened_waiting: Option<&UnopenedWaiting>,
) -> Result<(), SaveError> {
    retire_pending_guarded_on(&mut RealDisk, path, unopened_waiting)
}

/// [`retire_pending_guarded`] on `disk`.
pub fn retire_pending_guarded_on(
    disk: &mut dyn Disk,
    path: &Path,
    unopened_waiting: Option<&UnopenedWaiting>,
) -> Result<(), SaveError> {
    check_unopened_waiting(disk, path, unopened_waiting)?;
    retire_pending_on(disk, path)
}

/// [`retire_pending`] on `disk`.
pub fn retire_pending_on(disk: &mut dyn Disk, path: &Path) -> Result<(), SaveError> {
    let waiting = companion(path, ".new");
    let began = Instant::now();
    loop {
        match disk.remove(&waiting) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) if held_by_another(&error) && began.elapsed() < PATIENCE => {
                disk.wait(RETRY_EVERY);
            }
            Err(error) => {
                return Err(SaveError::Failed {
                    step: SaveStep::Replace,
                    error: io::Error::new(
                        error.kind(),
                        format!(
                            "could not retire the superseded waiting save at {}: {error}",
                            waiting.display()
                        ),
                    ),
                });
            }
        }
    }
}

/// Saves `bytes` as the file at `path`, in the steps the module describes.
pub fn save(path: &Path, bytes: &[u8]) -> Result<Saved, SaveError> {
    save_on(&mut RealDisk, path, bytes)
}

/// Saves a document as the file at `path`: written from the snapshot
/// given, then saved in the steps the module describes.
pub fn save_document(path: &Path, document: &Document<Model>) -> Result<Saved, SaveError> {
    save_document_on(&mut RealDisk, path, document)
}

/// [`save_document`] on `disk`.
pub fn save_document_on(
    disk: &mut dyn Disk,
    path: &Path,
    document: &Document<Model>,
) -> Result<Saved, SaveError> {
    save_document_guarded_on(disk, path, document, None)
}

/// Saves a document as the file at `path`, refusing while an unopened
/// recovery file from the open still blocks this project.
pub fn save_document_guarded(
    path: &Path,
    document: &Document<Model>,
    unopened_waiting: Option<&UnopenedWaiting>,
) -> Result<Saved, SaveError> {
    save_document_guarded_on(&mut RealDisk, path, document, unopened_waiting)
}

/// [`save_document_guarded`] on `disk`.
pub fn save_document_guarded_on(
    disk: &mut dyn Disk,
    path: &Path,
    document: &Document<Model>,
    unopened_waiting: Option<&UnopenedWaiting>,
) -> Result<Saved, SaveError> {
    check_unopened_waiting(disk, path, unopened_waiting)?;
    save_on(disk, path, file::write(document).as_bytes())
}

/// Refuses to save over, retire or otherwise touch a waiting file that could
/// not be opened when the project loaded. Once the person has moved that
/// file aside, the guard is cleared and later saves proceed normally.
fn check_unopened_waiting(
    disk: &mut dyn Disk,
    path: &Path,
    unopened_waiting: Option<&UnopenedWaiting>,
) -> Result<(), SaveError> {
    let Some(guard) = unopened_waiting else {
        return Ok(());
    };
    if !guard.is_blocking() {
        return Ok(());
    }
    let waiting = companion(path, ".new");
    if guard.waiting != waiting {
        return Err(SaveError::Failed {
            step: SaveStep::Write,
            error: io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "the unopened recovery file {} does not belong to {}",
                    guard.waiting.display(),
                    path.display()
                ),
            ),
        });
    }
    match disk.probe(&waiting) {
        PathPresence::Absent => {
            guard.blocking.store(false, Ordering::Release);
            Ok(())
        }
        // A path that is still there -- including a directory or a link
        // occupying the name -- and a path whose state could not be read
        // both keep the recovery conflict blocking. Releasing it on an
        // unknown answer would let a later save overwrite the unopened file
        // once it became readable again.
        PathPresence::Present | PathPresence::Unknown => {
            Err(SaveError::UnopenedWaiting { waiting })
        }
    }
}

/// Why a project could not be opened.
#[derive(Debug)]
pub enum OpenError {
    /// The file could not be read from the disk.
    Unread(io::Error),
    /// It was read, and is no project this build opens.
    Refused(Refused),
}

impl fmt::Display for OpenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OpenError::Unread(error) => write!(f, "the project's file could not be read: {error}"),
            OpenError::Refused(refused) => refused.fmt(f),
        }
    }
}

impl std::error::Error for OpenError {}

/// Opens the project at `path`.
///
/// A save left waiting beside it ([`SaveError::Held`]) is the newer, and
/// is opened in its place: put where the project's file is, the
/// project's own kept as `.prev`, if the disk lets it be; opened from
/// where it waits otherwise. Either way a note says so. A waiting save
/// that does not open is left where it is, and said.
pub fn open(path: &Path) -> Result<Opened, OpenError> {
    open_on(&mut RealDisk, path)
}

/// [`open`] on `disk`.
pub fn open_on(disk: &mut dyn Disk, path: &Path) -> Result<Opened, OpenError> {
    let waiting = companion(path, ".new");
    let mut said = Vec::new();
    let mut unopened_waiting = None;
    if disk.exists(&waiting) {
        match disk.read(&waiting).map(|bytes| file::read(&bytes)) {
            Ok(Ok(mut opened)) => {
                let what = match adopt_on(disk, path) {
                    Ok(_) => "the last save had been left waiting beside the project; it is \
                              now the project's file"
                        .to_owned(),
                    Err(error) => format!(
                        "the last save is waiting beside the project and is opened from \
                         there; it could not be put in place ({error})"
                    ),
                };
                opened.notes.insert(
                    0,
                    Note {
                        place: String::new(),
                        what,
                    },
                );
                return Ok(Opened {
                    document: opened.document,
                    notes: opened.notes,
                    unopened_waiting: None,
                });
            }
            Ok(Err(refused)) => {
                unopened_waiting = Some(UnopenedWaiting::new(waiting.clone()));
                said.push(Note {
                    place: String::new(),
                    what: format!(
                        "a save waiting beside the project at {} does not open ({refused}); it is \
                         left as it is",
                        waiting.display()
                    ),
                });
            }
            Err(error) => {
                unopened_waiting = Some(UnopenedWaiting::new(waiting.clone()));
                said.push(Note {
                    place: String::new(),
                    what: format!(
                        "a save waiting beside the project at {} could not be read ({error}); it \
                         is left as it is",
                        waiting.display()
                    ),
                });
            }
        }
    }
    let bytes = disk.read(path).map_err(OpenError::Unread)?;
    let mut opened = file::read(&bytes).map_err(OpenError::Refused)?;
    said.append(&mut opened.notes);
    Ok(Opened {
        document: opened.document,
        notes: said,
        unopened_waiting,
    })
}

/// What checking `path` on a [`Disk`] established.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathPresence {
    /// Something occupies the name: a file, directory, link, or other entry.
    Present,
    /// The disk definitely reports that nothing is at the name.
    Absent,
    /// The state of the name could not be established (for example a
    /// metadata error or missing permission).
    Unknown,
}

/// The file operations a save is made of: the real disk, or a test's that
/// fails a chosen step.
pub trait Disk {
    /// Makes `path` (which does not exist) holding `bytes`.
    fn write_new(&mut self, path: &Path, bytes: &[u8]) -> io::Result<()>;
    /// Flushes the file at `path` to the device.
    fn flush(&mut self, path: &Path) -> io::Result<()>;
    /// The whole file at `path`.
    fn read(&mut self, path: &Path) -> io::Result<Vec<u8>>;
    /// Whether the file at `path` holds `bytes` and nothing else.
    fn holds(&mut self, path: &Path, bytes: &[u8]) -> io::Result<bool> {
        Ok(self.read(path)? == bytes)
    }
    /// Keeps the file at `from` as `to` as well, replacing `to`: lasting
    /// once the folder is flushed, and whole whatever happens to `from`
    /// after.
    fn copy(&mut self, from: &Path, to: &Path) -> io::Result<()>;
    /// Renames `from` over `to` in one step.
    fn rename(&mut self, from: &Path, to: &Path) -> io::Result<()>;
    /// Flushes the folder at `path`, so renames in it last.
    fn flush_folder(&mut self, path: &Path) -> io::Result<()>;
    /// Removes the file at `path`; a file already gone is not an error.
    fn remove(&mut self, path: &Path) -> io::Result<()>;
    /// Whether a file is at `path`.
    fn exists(&mut self, path: &Path) -> bool;
    /// Whether something is at `path`, or that could not be established.
    /// Callers that must not release a conflict on an error use this rather
    /// than [`Disk::exists`], which cannot tell a missing path from one it
    /// could not inspect.
    fn probe(&mut self, path: &Path) -> PathPresence {
        if self.exists(path) {
            PathPresence::Present
        } else {
            PathPresence::Absent
        }
    }
    /// Waits before a refused replace is tried again.
    fn wait(&mut self, how_long: Duration);
}

/// [`save`] on `disk`.
pub fn save_on(disk: &mut dyn Disk, path: &Path, bytes: &[u8]) -> Result<Saved, SaveError> {
    let saving = companion(path, &format!(".saving-{}", std::process::id()));
    let failed = |step| move |error| SaveError::Failed { step, error };
    // A file a crashed save of this process left is no save of anyone's.
    let _ = disk.remove(&saving);
    if let Err(error) = disk.write_new(&saving, bytes) {
        let _ = disk.remove(&saving);
        return Err(failed(SaveStep::Write)(error));
    }
    let checked = disk
        .flush(&saving)
        .map_err(failed(SaveStep::Flush))
        .and_then(|()| {
            disk.holds(&saving, bytes)
                .map_err(failed(SaveStep::ReadBack))
        })
        .and_then(|same| {
            if same {
                Ok(())
            } else {
                Err(SaveError::ReadBackDiffers)
            }
        });
    if let Err(error) = checked {
        let _ = disk.remove(&saving);
        return Err(error);
    }
    swap_in(disk, &saving, path)
}

/// [`adopt`] on `disk`.
pub fn adopt_on(disk: &mut dyn Disk, path: &Path) -> Result<Saved, SaveError> {
    swap_in(disk, &companion(path, ".new"), path)
}

/// Steps 4 to 6: if an earlier waiting save is there, the checked save takes
/// its name (atomically superseding it); the save before is kept as `.prev`,
/// `ready` renamed over `path`, the folder flushed.
fn swap_in(disk: &mut dyn Disk, ready: &Path, path: &Path) -> Result<Saved, SaveError> {
    let waiting = companion(path, ".new");
    let mut refusals = 0;
    let ready = if ready == waiting {
        waiting.clone()
    } else if disk.exists(&waiting) {
        // Taking the waiting name first makes this checked save supersede
        // the earlier waiting save in one rename. If the process stops from
        // here on, the next open sees this newer checked save, never an old
        // `.new` that a later save has already replaced.
        if let Err(error) = rename_with_patience(disk, ready, &waiting, &mut refusals) {
            let _ = disk.remove(ready);
            return Err(SaveError::Failed {
                step: SaveStep::Replace,
                error: io::Error::new(
                    error.kind(),
                    format!(
                        "could not replace the earlier waiting save at {}: {error}",
                        waiting.display()
                    ),
                ),
            });
        }
        waiting
    } else {
        ready.to_path_buf()
    };
    let kept_previous = disk.exists(path);
    if kept_previous && let Err(error) = disk.copy(path, &companion(path, ".prev")) {
        // The project's file is untouched; a save it could not back up
        // waits as `.new` rather than replace it unbacked.
        return Err(hold(disk, &ready, path, SaveStep::KeepPrevious, error));
    }
    if let Err(error) = rename_with_patience(disk, &ready, path, &mut refusals) {
        return Err(hold(disk, &ready, path, SaveStep::Replace, error));
    }
    if let Some(folder) = path.parent() {
        disk.flush_folder(folder)
            .map_err(SaveError::FolderNotFlushed)?;
    }
    Ok(Saved {
        kept_previous,
        refusals,
    })
}

/// Renames `from` over `to`, trying again while another program holds `to`
/// for about [`PATIENCE`]. Each refusal is added to `refusals`.
fn rename_with_patience(
    disk: &mut dyn Disk,
    from: &Path,
    to: &Path,
    refusals: &mut u32,
) -> io::Result<()> {
    let began = Instant::now();
    loop {
        match disk.rename(from, to) {
            Ok(()) => return Ok(()),
            Err(error) if held_by_another(&error) && began.elapsed() < PATIENCE => {
                *refusals += 1;
                disk.wait(RETRY_EVERY);
            }
            Err(error) => return Err(error),
        }
    }
}

/// A save that could not be put in place: kept as `.new`, checked and
/// whole, for the next open.
fn hold(
    disk: &mut dyn Disk,
    ready: &Path,
    path: &Path,
    step: SaveStep,
    error: io::Error,
) -> SaveError {
    let waiting = companion(path, ".new");
    if ready == waiting {
        return SaveError::Held { waiting, error };
    }
    match disk.rename(ready, &waiting) {
        Ok(()) => SaveError::Held { waiting, error },
        Err(_) => {
            let _ = disk.remove(ready);
            SaveError::Failed { step, error }
        }
    }
}

/// A refusal that passes: another program has the file open. Windows says
/// so as a sharing violation (32), a lock violation (33) or access denied
/// (5) while the other handle lives.
fn held_by_another(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::PermissionDenied
        || cfg!(windows) && matches!(error.raw_os_error(), Some(32 | 33))
}

/// The disk itself.
struct RealDisk;

impl Disk for RealDisk {
    fn write_new(&mut self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
        file.write_all(bytes)?;
        file.flush()
    }

    fn flush(&mut self, path: &Path) -> io::Result<()> {
        flush_file(&OpenOptions::new().write(true).open(path)?)
    }

    fn read(&mut self, path: &Path) -> io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        File::open(path)?.read_to_end(&mut bytes)?;
        Ok(bytes)
    }

    /// A piece at a time, so the file is never held twice in memory.
    fn holds(&mut self, path: &Path, mut bytes: &[u8]) -> io::Result<bool> {
        let mut file = File::open(path)?;
        let mut piece = vec![0; 1 << 16];
        loop {
            let read = file.read(&mut piece)?;
            if read == 0 {
                return Ok(bytes.is_empty());
            }
            match bytes.split_at_checked(read) {
                Some((head, rest)) if head == &piece[..read] => bytes = rest,
                _ => return Ok(false),
            }
        }
    }

    /// A second name for the same file, where the disk has them: no byte
    /// is copied and no second flush is made, and replacing `from` later
    /// leaves `to` as it is. A disk without them (FAT, some shares) gets
    /// a flushed copy.
    fn copy(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        let linking = companion(to, ".linking");
        let _ = fs::remove_file(&linking);
        if fs::hard_link(from, &linking).is_ok() {
            match fs::rename(&linking, to) {
                Ok(()) => return Ok(()),
                Err(_) => {
                    let _ = fs::remove_file(&linking);
                }
            }
        }
        let copying = companion(to, ".copying");
        let _ = fs::remove_file(&copying);
        fs::copy(from, &copying)?;
        flush_file(&OpenOptions::new().write(true).open(&copying)?)?;
        fs::rename(&copying, to)
    }

    fn rename(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        fs::rename(from, to)
    }

    fn flush_folder(&mut self, path: &Path) -> io::Result<()> {
        // A folder cannot be opened as a file on Windows; its renames are
        // made lasting by the file system's own journal there.
        if cfg!(windows) {
            return Ok(());
        }
        File::open(path)?.sync_all()
    }

    fn remove(&mut self, path: &Path) -> io::Result<()> {
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }

    fn exists(&mut self, path: &Path) -> bool {
        path.is_file()
    }

    fn probe(&mut self, path: &Path) -> PathPresence {
        match fs::symlink_metadata(path) {
            Ok(_) => PathPresence::Present,
            Err(error) if error.kind() == io::ErrorKind::NotFound => PathPresence::Absent,
            Err(_) => PathPresence::Unknown,
        }
    }

    fn wait(&mut self, how_long: Duration) {
        std::thread::sleep(how_long);
    }
}

/// Flushes `file` to the device: through the drive's own cache on macOS,
/// where `fsync` stops short of it.
fn flush_file(file: &File) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        // A disk that has no such flush - a network share, a FAT stick -
        // gets the system's own.
        rustix::fs::fcntl_fullfsync(file).or_else(|_| file.sync_all())
    }
    #[cfg(not(target_os = "macos"))]
    {
        file.sync_all()
    }
}
