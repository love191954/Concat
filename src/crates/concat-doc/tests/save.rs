// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

//! A save, cut at every step: by an error the save sees, and by the
//! process dying there. Whatever happens, the project's file is the whole
//! old save or the whole new one, and a project saved so opens as the
//! document before the save or the document after it.

mod fixture;

use std::collections::BTreeMap;
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::time::Duration;

use concat_doc::model::Model;
use concat_doc::save::{self, Disk, PathPresence, SaveError, SaveStep, Saved, companion};
use concat_doc::{Document, file};
use fixture::*;

const OLD: &[u8] = b"{\"old\":true}";
const NEW: &[u8] = b"{\"new\":true,\"longer\":\"than the old one\"}";

/// How the fake disk fails a step.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Cut {
    /// The step returns an error.
    Error,
    /// The process dies inside the step, after doing half of it.
    Crash,
}

/// A disk in memory that fails one chosen step.
#[derive(Default)]
struct FakeDisk {
    files: BTreeMap<PathBuf, Vec<u8>>,
    cut: Option<(SaveStep, Cut)>,
    /// Renames over the project's file refused as held, before one passes.
    refuse_replace: u32,
    /// The next rename onto a waiting `.new` name fails outright.
    fail_waiting_replace: bool,
    /// A path whose removal fails with a non-transient error.
    fail_remove: Option<PathBuf>,
    /// A path whose read fails with a non-transient error.
    fail_read: Option<PathBuf>,
    /// A path whose metadata probe reports an unreadable state.
    unknown_probe: Option<PathBuf>,
    /// Bytes the disk gives back in place of the ones written.
    corrupt_reads: bool,
    waited: Duration,
}

impl FakeDisk {
    fn with(path: &Path, bytes: &[u8]) -> FakeDisk {
        let mut disk = FakeDisk::default();
        disk.files.insert(path.to_owned(), bytes.to_vec());
        disk
    }

    fn at(&mut self, step: SaveStep, half: impl FnOnce(&mut Self)) -> io::Result<()> {
        match self.cut {
            Some((cut, Cut::Error)) if cut == step => Err(io::Error::other("cut here")),
            Some((cut, Cut::Crash)) if cut == step => {
                half(self);
                panic!("the process died at {step:?}");
            }
            _ => Ok(()),
        }
    }
}

impl Disk for FakeDisk {
    fn write_new(&mut self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        assert!(!self.files.contains_key(path), "written over {path:?}");
        // Dying mid-write leaves half the bytes.
        self.at(SaveStep::Write, |disk| {
            disk.files
                .insert(path.to_owned(), bytes[..bytes.len() / 2].to_vec());
        })?;
        self.files.insert(path.to_owned(), bytes.to_vec());
        Ok(())
    }

    fn flush(&mut self, _: &Path) -> io::Result<()> {
        self.at(SaveStep::Flush, |_| {})
    }

    fn read(&mut self, path: &Path) -> io::Result<Vec<u8>> {
        self.at(SaveStep::ReadBack, |_| {})?;
        if self.fail_read.as_deref() == Some(path) {
            return Err(io::Error::other("controlled read failure"));
        }
        let mut bytes = self
            .files
            .get(path)
            .cloned()
            .ok_or(io::ErrorKind::NotFound)?;
        if self.corrupt_reads {
            bytes[0] ^= 1;
        }
        Ok(bytes)
    }

    fn copy(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        let bytes = self
            .files
            .get(from)
            .cloned()
            .ok_or(io::ErrorKind::NotFound)?;
        self.at(SaveStep::KeepPrevious, |disk| {
            disk.files
                .insert(companion(to, ".copying"), bytes[..1].to_vec());
        })?;
        self.files.insert(to.to_owned(), bytes);
        Ok(())
    }

    fn rename(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        if to.to_string_lossy().ends_with(".new") {
            if self.fail_waiting_replace {
                return Err(io::Error::other("cannot replace waiting save"));
            }
        } else {
            self.at(SaveStep::Replace, |_| {})?;
            if self.refuse_replace > 0 {
                self.refuse_replace -= 1;
                return Err(io::ErrorKind::PermissionDenied.into());
            }
        }
        let bytes = self.files.remove(from).ok_or(io::ErrorKind::NotFound)?;
        self.files.insert(to.to_owned(), bytes);
        Ok(())
    }

    fn flush_folder(&mut self, _: &Path) -> io::Result<()> {
        self.at(SaveStep::FlushFolder, |_| {})
    }

    fn remove(&mut self, path: &Path) -> io::Result<()> {
        if self.fail_remove.as_deref() == Some(path) {
            return Err(io::Error::other("cannot remove"));
        }
        match self.files.remove(path) {
            Some(_) => Ok(()),
            None => Err(io::ErrorKind::NotFound.into()),
        }
    }

    fn exists(&mut self, path: &Path) -> bool {
        self.files.contains_key(path)
    }

    fn probe(&mut self, path: &Path) -> PathPresence {
        if self.unknown_probe.as_deref() == Some(path) {
            PathPresence::Unknown
        } else if self.files.contains_key(path) {
            PathPresence::Present
        } else {
            PathPresence::Absent
        }
    }

    fn wait(&mut self, how_long: Duration) {
        self.waited += how_long;
    }
}

fn project() -> PathBuf {
    PathBuf::from("/projects/film/concat.json")
}

#[test]
fn a_first_save_writes_the_file_and_keeps_no_previous() {
    let mut disk = FakeDisk::default();
    let saved = save::save_on(&mut disk, &project(), NEW).expect("saved");
    assert_eq!(
        saved,
        Saved {
            kept_previous: false,
            refusals: 0
        }
    );
    assert_eq!(disk.files.get(&project()).map(Vec::as_slice), Some(NEW));
    assert_eq!(
        disk.files.len(),
        1,
        "nothing beside it: {:?}",
        disk.files.keys()
    );
}

#[test]
fn a_save_keeps_the_one_before_it() {
    let mut disk = FakeDisk::with(&project(), OLD);
    let saved = save::save_on(&mut disk, &project(), NEW).expect("saved");
    assert!(saved.kept_previous);
    assert_eq!(disk.files[&project()], NEW);
    assert_eq!(disk.files[&companion(&project(), ".prev")], OLD);
    assert_eq!(disk.files.len(), 2, "{:?}", disk.files.keys());
}

#[test]
fn a_step_that_fails_leaves_the_old_save_whole() {
    for step in SaveStep::ALL {
        let mut disk = FakeDisk::with(&project(), OLD);
        disk.cut = Some((step, Cut::Error));
        let result = save::save_on(&mut disk, &project(), NEW);
        let file = &disk.files[&project()];
        match step {
            // The new save is in place; only its lasting is not assured.
            SaveStep::FlushFolder => {
                assert!(
                    matches!(result, Err(SaveError::FolderNotFlushed(_))),
                    "{step:?}"
                );
                assert_eq!(file, NEW, "{step:?}");
            }
            // The new save is whole and checked: it waits for the next open.
            SaveStep::KeepPrevious | SaveStep::Replace => {
                assert!(
                    matches!(result, Err(SaveError::Held { .. })),
                    "{step:?}: {result:?}"
                );
                assert_eq!(file, OLD, "{step:?}");
                assert_eq!(disk.files[&companion(&project(), ".new")], NEW, "{step:?}");
            }
            _ => {
                assert!(
                    matches!(result, Err(SaveError::Failed { step: s, .. }) if s == step),
                    "{step:?}"
                );
                assert_eq!(file, OLD, "{step:?}");
                assert_eq!(disk.files.len(), 1, "{step:?} left {:?}", disk.files.keys());
            }
        }
    }
}

#[test]
fn a_process_that_dies_at_any_step_leaves_one_whole_save() {
    for step in SaveStep::ALL {
        let mut disk = FakeDisk::with(&project(), OLD);
        disk.cut = Some((step, Cut::Crash));
        let died = catch_unwind(AssertUnwindSafe(|| {
            save::save_on(&mut disk, &project(), NEW)
        }));
        assert!(died.is_err(), "{step:?} was cut");
        let file = disk.files[&project()].as_slice();
        assert!(file == OLD || file == NEW, "{step:?} left {file:?}");
        // A half-made copy of the previous is never taken for it.
        if let Some(previous) = disk.files.get(&companion(&project(), ".prev")) {
            assert_eq!(previous, OLD, "{step:?}");
        }
        // The next save of the same process clears what this one left.
        disk.cut = None;
        save::save_on(&mut disk, &project(), NEW).expect("the next save lands");
        assert_eq!(disk.files[&project()], NEW, "{step:?}");
    }
}

#[test]
fn a_disk_that_gives_back_other_bytes_is_caught_before_the_old_save_is_touched() {
    let mut disk = FakeDisk::with(&project(), OLD);
    disk.corrupt_reads = true;
    let result = save::save_on(&mut disk, &project(), NEW);
    assert!(
        matches!(result, Err(SaveError::ReadBackDiffers)),
        "{result:?}"
    );
    assert_eq!(disk.files[&project()], OLD);
    assert_eq!(disk.files.len(), 1, "{:?}", disk.files.keys());
}

#[test]
fn a_file_held_for_a_moment_is_replaced_once_let_go() {
    let mut disk = FakeDisk::with(&project(), OLD);
    disk.refuse_replace = 3;
    let saved = save::save_on(&mut disk, &project(), NEW).expect("saved");
    assert_eq!(saved.refusals, 3);
    assert_eq!(disk.files[&project()], NEW);
}

#[test]
fn a_file_held_too_long_leaves_the_save_waiting_and_the_next_open_adopts_it() {
    let mut disk = FakeDisk::with(&project(), OLD);
    disk.refuse_replace = u32::MAX;
    // The fake's waits take no time, so the patience is spent in tries:
    // the real clock still bounds it.
    let started = std::time::Instant::now();
    let result = save::save_on(&mut disk, &project(), NEW);
    assert!(started.elapsed() < save::PATIENCE + Duration::from_secs(1));
    let Err(SaveError::Held { waiting, .. }) = result else {
        panic!("held: {result:?}");
    };
    assert_eq!(waiting, companion(&project(), ".new"));
    assert_eq!(disk.files[&project()], OLD);
    assert_eq!(disk.files[&waiting], NEW);

    disk.refuse_replace = 0;
    let adopted = save::adopt_on(&mut disk, &project()).expect("adopted");
    assert!(adopted.kept_previous);
    assert_eq!(disk.files[&project()], NEW);
    assert_eq!(disk.files[&companion(&project(), ".prev")], OLD);
    assert!(!disk.files.contains_key(&waiting));
}

#[test]
fn a_later_save_replaces_an_earlier_waiting_save() {
    let (a, b, c) = three_versions();
    let waiting = companion(&project(), ".new");
    let previous = companion(&project(), ".prev");
    let mut disk = FakeDisk::with(&project(), file::write(&a).as_bytes());
    disk.files
        .insert(waiting.clone(), file::write(&b).into_bytes());

    save::save_document_on(&mut disk, &project(), &c).expect("saved C over waiting B");

    assert_eq!(disk.files[&project()], file::write(&c).into_bytes());
    assert_eq!(disk.files[&previous], file::write(&a).into_bytes());
    assert!(
        !disk.files.contains_key(&waiting),
        "stale waiting save remains"
    );
    assert_eq!(disk.files.len(), 2, "{:?}", disk.files.keys());
}

#[test]
fn a_save_that_cannot_replace_the_earlier_waiting_save_changes_nothing() {
    let (a, b, c) = three_versions();
    let waiting = companion(&project(), ".new");
    let mut disk = FakeDisk::with(&project(), file::write(&a).as_bytes());
    disk.files
        .insert(waiting.clone(), file::write(&b).into_bytes());
    disk.fail_waiting_replace = true;

    let error = save::save_document_on(&mut disk, &project(), &c)
        .expect_err("the earlier waiting save could not be replaced");
    assert!(
        matches!(
            error,
            SaveError::Failed {
                step: SaveStep::Replace,
                ..
            }
        ),
        "{error:?}"
    );
    assert!(
        error.to_string().contains("earlier waiting save"),
        "{error}"
    );
    assert_eq!(disk.files[&project()], file::write(&a).into_bytes());
    assert_eq!(disk.files[&waiting], file::write(&b).into_bytes());
    assert_eq!(
        disk.files.len(),
        2,
        "no temporary remains: {:?}",
        disk.files.keys()
    );

    disk.fail_waiting_replace = false;
    save::save_document_on(&mut disk, &project(), &c).expect("retry saves C");
    assert_eq!(disk.files[&project()], file::write(&c).into_bytes());
    assert!(!disk.files.contains_key(&waiting));
    assert_eq!(
        disk.files[&companion(&project(), ".prev")],
        file::write(&a).into_bytes()
    );
}

#[test]
fn a_failure_after_replacing_the_waiting_save_keeps_the_newer_save_waiting() {
    for step in [SaveStep::KeepPrevious, SaveStep::Replace] {
        let (a, b, c) = three_versions();
        let waiting = companion(&project(), ".new");
        let mut disk = FakeDisk::with(&project(), file::write(&a).as_bytes());
        disk.files
            .insert(waiting.clone(), file::write(&b).into_bytes());
        disk.cut = Some((step, Cut::Error));

        let result = save::save_document_on(&mut disk, &project(), &c);
        assert!(
            matches!(result, Err(SaveError::Held { .. })),
            "{step:?}: {result:?}"
        );
        assert_eq!(
            disk.files[&project()],
            file::write(&a).into_bytes(),
            "{step:?}: main stays A"
        );
        assert_eq!(
            disk.files[&waiting],
            file::write(&c).into_bytes(),
            "{step:?}: C supersedes B in .new"
        );

        disk.cut = None;
        let opened = save::open_on(&mut disk, &project()).expect("opens C");
        assert!(
            same(&opened.document, &c),
            "{step:?}: reopened wrong version"
        );
        assert!(!disk.files.contains_key(&waiting), "{step:?}");
        assert_eq!(disk.files[&project()], file::write(&c).into_bytes());
        assert_eq!(
            disk.files[&companion(&project(), ".prev")],
            file::write(&a).into_bytes()
        );
    }
}

#[test]
fn a_crash_never_reopens_the_old_waiting_save_after_a_newer_one_took_its_place() {
    for step in SaveStep::ALL {
        let (a, b, c) = three_versions();
        let waiting = companion(&project(), ".new");
        let mut disk = FakeDisk::with(&project(), file::write(&a).as_bytes());
        disk.files
            .insert(waiting.clone(), file::write(&b).into_bytes());
        disk.cut = Some((step, Cut::Crash));
        let died = catch_unwind(AssertUnwindSafe(|| {
            save::save_document_on(&mut disk, &project(), &c)
        }));
        assert!(died.is_err(), "{step:?} was cut");
        disk.cut = None;

        let opened =
            save::open_on(&mut disk, &project()).unwrap_or_else(|why| panic!("{step:?}: {why}"));
        let expected = if matches!(step, SaveStep::Write | SaveStep::Flush | SaveStep::ReadBack) {
            &b
        } else {
            &c
        };
        assert!(
            same(&opened.document, expected),
            "{step:?}: opened the wrong whole version"
        );
        assert!(!disk.files.contains_key(&waiting), "{step:?}");
        assert_eq!(
            disk.files[&project()],
            file::write(expected).into_bytes(),
            "{step:?}"
        );
    }
}

#[test]
fn retiring_a_waiting_save_leaves_the_project_file_and_previous_alone() {
    let waiting = companion(&project(), ".new");
    let previous = companion(&project(), ".prev");
    let mut disk = FakeDisk::with(&project(), OLD);
    disk.files.insert(waiting.clone(), NEW.to_vec());

    save::retire_pending_on(&mut disk, &project()).expect("retired");
    assert_eq!(disk.files[&project()], OLD);
    assert!(!disk.files.contains_key(&waiting));
    assert!(!disk.files.contains_key(&previous));
    assert_eq!(disk.files.len(), 1);

    save::retire_pending_on(&mut disk, &project()).expect("a missing waiting save is fine");

    disk.files.insert(waiting.clone(), NEW.to_vec());
    disk.fail_remove = Some(waiting.clone());
    let error = save::retire_pending_on(&mut disk, &project())
        .expect_err("a waiting save that cannot be retired is reported");
    assert!(matches!(error, SaveError::Failed { .. }), "{error:?}");
    assert!(error.to_string().contains("waiting save"), "{error}");
    assert_eq!(disk.files[&project()], OLD);
    assert_eq!(
        disk.files[&waiting], NEW,
        "the earlier waiting save is kept"
    );

    disk.fail_remove = None;
    save::retire_pending_on(&mut disk, &project()).expect("retry retires it");
    assert!(!disk.files.contains_key(&waiting));
    assert_eq!(disk.files.len(), 1);
}

/// Three distinct whole documents for waiting-save tests.
fn three_versions() -> (Document<Model>, Document<Model>, Document<Model>) {
    use concat_doc::commands::{Command, made};
    use concat_doc::model::SequenceId;

    let empty = Document::<Model>::new();
    let (a, applied) = made(&empty, &Command::AddTimeline).expect("timeline");
    let sequence = applied
        .created
        .expect("a timeline")
        .typed::<SequenceId>()
        .expect("timeline id");
    let (b, _) = made(
        &a,
        &Command::RenameTimeline {
            sequence,
            name: "Version B".into(),
        },
    )
    .expect("B");
    let (c, _) = made(
        &b,
        &Command::RenameTimeline {
            sequence,
            name: "Version C".into(),
        },
    )
    .expect("C");
    (a, b, c)
}

#[test]
fn on_the_real_disk_two_saves_leave_the_file_and_its_previous() {
    let folder = tempfile::tempdir().expect("a folder");
    let path = folder.path().join("concat.json");
    save::save(&path, OLD).expect("first");
    let saved = save::save(&path, NEW).expect("second");
    assert!(saved.kept_previous);
    assert_eq!(std::fs::read(&path).expect("read"), NEW);
    assert_eq!(std::fs::read(companion(&path, ".prev")).expect("read"), OLD);
    assert!(save::pending(&path).is_none());
    let mut names: Vec<String> = std::fs::read_dir(folder.path())
        .expect("list")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    assert_eq!(names, ["concat.json", "concat.json.prev"]);
}

#[test]
fn a_synthetic_project_file_and_prev_reopen_with_edit_media_timeline_and_duration() {
    let (before, after) = before_and_after();
    let folder = tempfile::tempdir().expect("a folder");
    let path = folder.path().join("project.concat");
    let first =
        save::save(&path, file::write(&before).as_bytes()).expect("the first document save");
    assert!(!first.kept_previous);
    let second =
        save::save(&path, file::write(&after).as_bytes()).expect("the second document save");
    assert!(second.kept_previous);

    let current = save::open(&path).expect("the current project opens");
    assert!(same(&current.document, &after));
    assert!(current.notes.is_empty());
    let previous = save::open(&companion(&path, ".prev")).expect("the kept previous opens");
    assert!(same(&previous.document, &before));
    assert!(previous.notes.is_empty());

    fn extent(doc: &Document<Model>) -> (usize, f64) {
        let end = doc
            .items
            .iter()
            .filter_map(|(_, item)| item.end())
            .map(concat_doc::Tick::get)
            .max()
            .unwrap_or(0);
        (
            doc.items.len(),
            end as f64 / concat_doc::TICKS_PER_SECOND as f64,
        )
    }

    for (label, doc, items, duration) in [
        ("current", &current.document, 2, 4.0),
        ("previous", &previous.document, 1, 2.0),
    ] {
        assert_eq!(doc.media.len(), 3, "{label}: media");
        assert_eq!(doc.sequences.len(), 1, "{label}: timeline");
        let (count, seconds) = extent(doc);
        assert_eq!(count, items, "{label}: clips");
        assert!((seconds - duration).abs() < 1e-9, "{label}: {seconds}");
    }
}

/// A project, and the same project after an edit.
fn before_and_after() -> (Document<Model>, Document<Model>) {
    let mut fx = fixture();
    place(&mut fx.doc, cut(fx.low, 0.0, 2.0, fx.video));
    let before = fx.doc.clone();
    place(&mut fx.doc, cut(fx.high, 1.0, 3.0, fx.song));
    (before, fx.doc)
}

fn same(opened: &Document<Model>, doc: &Document<Model>) -> bool {
    opened.tables() == doc.tables() && opened.mint() == doc.mint()
}

#[test]
fn a_project_saved_through_any_failure_opens_as_it_was_before_or_after() {
    let (before, after) = before_and_after();
    for step in SaveStep::ALL {
        for cut in [Cut::Error, Cut::Crash] {
            let old = file::write(&before);
            let mut disk = FakeDisk::with(&project(), old.as_bytes());
            disk.cut = Some((step, cut));
            let saved = catch_unwind(AssertUnwindSafe(|| {
                save::save_document_on(&mut disk, &project(), &after)
            }));
            disk.cut = None;
            let opened = save::open_on(&mut disk, &project())
                .unwrap_or_else(|why| panic!("{step:?} {cut:?}: {why}"));
            let doc = &opened.document;
            assert!(
                same(doc, &before) || same(doc, &after),
                "{step:?} {cut:?} opened neither"
            );
            // A save left waiting is the newer, and the open puts it in place.
            if let Ok(Err(SaveError::Held { .. })) = saved {
                assert!(same(doc, &after), "{step:?} {cut:?}");
                assert_eq!(opened.notes.len(), 1, "{:?}", opened.notes);
                assert!(!disk.files.contains_key(&companion(&project(), ".new")));
                assert_eq!(disk.files[&project()], file::write(&after).into_bytes());
                assert_eq!(
                    disk.files[&companion(&project(), ".prev")],
                    old.clone().into_bytes()
                );
            } else {
                assert_eq!(opened.notes, [], "{step:?} {cut:?}");
            }
            // The save after it lands, whatever the one before left.
            save::save_document_on(&mut disk, &project(), &after).expect("the next save");
            let reopened = save::open_on(&mut disk, &project()).expect("opens");
            assert!(same(&reopened.document, &after), "{step:?} {cut:?}");
        }
    }
}

#[test]
fn a_waiting_save_that_does_not_open_is_left_where_it_is_and_said() {
    let (before, _) = before_and_after();
    let mut disk = FakeDisk::with(&project(), file::write(&before).as_bytes());
    let waiting = companion(&project(), ".new");
    disk.files
        .insert(waiting.clone(), b"{\"concat-project\":1,".to_vec());
    let opened = save::open_on(&mut disk, &project()).expect("opens");
    assert!(same(&opened.document, &before));
    assert_eq!(opened.notes.len(), 1);
    assert!(
        opened.notes[0].what.contains("does not open"),
        "{}",
        opened.notes[0]
    );
    assert!(disk.files.contains_key(&waiting));
    let guard = opened
        .unopened_waiting
        .expect("the failed recovery is guarded");
    assert!(guard.is_blocking());
}

#[test]
fn a_controlled_read_failure_still_protects_the_recovery_file_once_readable() {
    let (a, b, c) = three_versions();
    let waiting = companion(&project(), ".new");
    let previous = companion(&project(), ".prev");
    let moved = PathBuf::from("/projects/film/recovery-moved.bin");
    let mut disk = FakeDisk::with(&project(), file::write(&a).as_bytes());
    disk.files
        .insert(waiting.clone(), file::write(&b).into_bytes());
    disk.fail_read = Some(waiting.clone());

    // The open fails to read a perfectly readable waiting save; no lock or
    // sharing violation exists to accidentally protect it later.
    let opened = save::open_on(&mut disk, &project()).expect("opens A");
    assert!(same(&opened.document, &a));
    assert_eq!(opened.notes.len(), 1);
    assert!(
        opened.notes[0].what.contains("could not be read"),
        "{}",
        opened.notes[0]
    );
    let guard = opened.unopened_waiting.expect("the failed read is guarded");
    assert!(guard.is_blocking());
    disk.fail_read = None;
    assert_eq!(disk.files[&waiting], file::write(&b).into_bytes());

    // Even though the waiting bytes now read and parse as a valid project,
    // neither an edited save nor retiring it for unchanged bytes may touch it.
    let error = save::save_document_guarded_on(&mut disk, &project(), &c, Some(&guard))
        .expect_err("the unopened recovery blocks an edited save");
    assert!(
        matches!(
            error,
            SaveError::UnopenedWaiting { waiting: ref w } if w == &waiting
        ),
        "{error:?}"
    );
    assert!(error.to_string().contains("recovery file"), "{error}");
    assert!(guard.is_blocking());
    let error = save::retire_pending_guarded_on(&mut disk, &project(), Some(&guard))
        .expect_err("the unopened recovery blocks an unchanged save");
    assert!(
        matches!(error, SaveError::UnopenedWaiting { .. }),
        "{error:?}"
    );
    assert_eq!(disk.files[&project()], file::write(&a).into_bytes());
    assert_eq!(disk.files[&waiting], file::write(&b).into_bytes());
    assert!(!disk.files.contains_key(&previous));
    assert_eq!(disk.files.len(), 2, "{:?}", disk.files.keys());

    // Only after the person moves the recovery file aside does the same
    // capture save, leaving the moved recovery bytes intact.
    let recovered = disk.files.remove(&waiting).expect("waiting");
    disk.files.insert(moved.clone(), recovered.clone());
    save::save_document_guarded_on(&mut disk, &project(), &c, Some(&guard))
        .expect("the retry saves after the recovery is moved");
    assert!(!guard.is_blocking());
    assert_eq!(disk.files[&project()], file::write(&c).into_bytes());
    assert_eq!(disk.files[&previous], file::write(&a).into_bytes());
    assert_eq!(disk.files[&moved], recovered);
    assert!(!disk.files.contains_key(&waiting));
}

/// A fake disk can tell a present waiting save from a missing one, but a
/// metadata error leaves the answer unknown. Neither an unknown probe nor
/// a path that is still occupied may clear a recovery guard: both the
/// edited-save and unchanged-retire paths must wait until the path is
/// definitely absent.
#[test]
fn an_unknown_or_occupied_waiting_path_keeps_the_recovery_guard_until_absent() {
    for retire in [false, true] {
        let (a, b, c) = three_versions();
        let waiting = companion(&project(), ".new");
        let previous = companion(&project(), ".prev");
        let moved = PathBuf::from("/projects/film/recovery-moved.bin");
        let mut disk = FakeDisk::with(&project(), file::write(&a).as_bytes());
        disk.files
            .insert(waiting.clone(), file::write(&b).into_bytes());
        disk.fail_read = Some(waiting.clone());
        let opened = save::open_on(&mut disk, &project()).expect("opens A");
        let guard = opened
            .unopened_waiting
            .expect("the unreadable file is guarded");
        disk.fail_read = None;
        let before = disk.files.clone();

        let check = |disk: &mut FakeDisk, guard: &save::UnopenedWaiting| {
            if retire {
                save::retire_pending_guarded_on(disk, &project(), Some(guard))
            } else {
                save::save_document_guarded_on(disk, &project(), &c, Some(guard)).map(|_| ())
            }
        };

        // The path exists, but its state cannot be established: this is
        // unknown, not missing, and must keep blocking both paths.
        disk.unknown_probe = Some(waiting.clone());
        assert_eq!(disk.probe(&waiting), PathPresence::Unknown);
        let error = check(&mut disk, &guard).expect_err("an unknown probe must block");
        assert!(
            matches!(
                error,
                SaveError::UnopenedWaiting { waiting: ref w } if w == &waiting
            ),
            "retire={retire}: {error:?}"
        );
        assert!(guard.is_blocking(), "retire={retire}");
        assert_eq!(disk.files, before, "retire={retire}: files changed");

        // Metadata succeeds and the waiting path is occupied: present is
        // also not absent, even if the bytes now parse as a valid project.
        disk.unknown_probe = None;
        assert_eq!(disk.probe(&waiting), PathPresence::Present);
        let error = check(&mut disk, &guard).expect_err("a present file must block");
        assert!(
            matches!(error, SaveError::UnopenedWaiting { .. }),
            "retire={retire}: {error:?}"
        );
        assert!(guard.is_blocking(), "retire={retire}");
        assert_eq!(disk.files, before, "retire={retire}: files changed");

        // Only a definite absence (here the fake's path really removed,
        // with its bytes moved aside) releases the guard and lets retry
        // continue.
        let recovered = disk.files.remove(&waiting).expect("waiting");
        disk.files.insert(moved.clone(), recovered.clone());
        assert_eq!(disk.probe(&waiting), PathPresence::Absent);
        check(&mut disk, &guard).unwrap_or_else(|error| panic!("retire={retire}: {error}"));
        assert!(!guard.is_blocking(), "retire={retire}");
        assert_eq!(disk.files[&moved], recovered, "retire={retire}");
        assert!(!disk.files.contains_key(&waiting), "retire={retire}");
        if retire {
            assert_eq!(disk.files[&project()], file::write(&a).into_bytes());
            assert!(!disk.files.contains_key(&previous));
        } else {
            assert_eq!(disk.files[&project()], file::write(&c).into_bytes());
            assert_eq!(disk.files[&previous], file::write(&a).into_bytes());
        }
        assert_eq!(
            disk.files.len(),
            if retire { 2 } else { 3 },
            "retire={retire}"
        );
    }
}

#[test]
fn on_the_real_disk_a_document_saves_and_opens() {
    let (before, after) = before_and_after();
    let folder = tempfile::tempdir().expect("a folder");
    let path = folder.path().join("film.concat");
    save::save_document(&path, &before).expect("first");
    save::save_document(&path, &after).expect("second");
    let opened = save::open(&path).expect("opens");
    assert!(same(&opened.document, &after));
    let previous = std::fs::read(companion(&path, ".prev")).expect("the save before");
    let previous = file::read(&previous).expect("opens");
    assert!(same(&previous.document, &before));
    assert!(matches!(
        save::open(&folder.path().join("none.concat")),
        Err(save::OpenError::Unread(_))
    ));
}
