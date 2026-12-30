// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

//! Importing a saved Concat draft's timeline as an independent timeline.
//!
//! The host only finds and reads the source file and picks which of its
//! timelines was asked for; the copy itself is
//! [`concat_doc::commands::capture_timeline`] and the
//! [`Command::ImportTimeline`](concat_doc::commands::Command::ImportTimeline)
//! edit. The source is opened read-only: a waiting `.new` save is read
//! where it is, never adopted or rewritten, so the draft being imported
//! keeps every byte it had.

use std::path::{Path, PathBuf};

use concat_doc::commands::{TimelineImport, capture_timeline};
use concat_doc::model::SequenceId;

/// The document file a source argument names: a project folder's
/// `project.concat`, or a document file passed directly.
pub fn resolve_document(source: &str) -> Result<PathBuf, String> {
    let given = Path::new(source);
    if !given.exists() {
        return Err(format!("The draft to import is not there: {source}"));
    }
    let file = if given.is_dir() {
        given.join("project.concat")
    } else {
        given.to_path_buf()
    };
    let readable = file.is_file() || concat_doc::save::pending(&file).is_some();
    if !readable {
        return Err(format!(
            "{} has no Concat draft to import (project.concat is missing).",
            given.display()
        ));
    }
    Ok(file)
}

/// Reads `source` without writing to it and captures the timeline to
/// import. `timeline` selects a timeline id in the source; `None` takes
/// the source's showing timeline. `name` renames the copy; `None` keeps
/// the source timeline's name.
pub fn read(
    source: &str,
    timeline: Option<&str>,
    name: Option<&str>,
) -> Result<TimelineImport, String> {
    let file = resolve_document(source)?;
    let reading = concat_doc::save::pending(&file).unwrap_or_else(|| file.clone());
    let bytes = std::fs::read(&reading)
        .map_err(|error| format!("Could not read {} for import: {error}", reading.display()))?;
    let opened = concat_doc::file::read(&bytes)
        .map_err(|refused| format!("Could not read the draft to import: {refused}"))?;
    let document = &opened.document;
    let sequence = match timeline.map(str::trim).filter(|id| !id.is_empty()) {
        Some(text) => {
            let id: SequenceId = text
                .parse()
                .map_err(|_| format!("{text:?} is not a timeline id."))?;
            if document.sequences.get(id).is_none() {
                return Err(format!("The draft to import has no timeline {text}."));
            }
            id
        }
        None => document
            .view
            .showing
            .ok_or_else(|| "The draft to import has no timeline showing.".to_owned())?,
    };
    capture_timeline(document, sequence, name.map(str::to_owned))
}

fn same_existing(a: &Path, b: &Path) -> bool {
    let (Ok(a), Ok(b)) = (a.canonicalize(), b.canonicalize()) else {
        return false;
    };
    a.to_string_lossy()
        .eq_ignore_ascii_case(&b.to_string_lossy())
}

/// Reads a draft for importing into the open project at `destination`,
/// refusing the project's own document so a draft cannot be imported into
/// itself.
pub fn read_for(
    destination: &str,
    source: &str,
    timeline: Option<&str>,
    name: Option<&str>,
) -> Result<TimelineImport, String> {
    let file = resolve_document(source)?;
    let own = crate::session::document_path(Path::new(destination));
    if same_existing(&own, &file) {
        return Err(
            "That is the project's own draft; choose a different project to import from."
                .to_owned(),
        );
    }
    read(source, timeline, name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use concat_doc::commands::{Command, made};
    use concat_doc::model::{ItemId, Media, MediaId, MediaKind, Model};

    #[test]
    fn a_missing_source_or_a_non_project_is_refused() {
        let scratch = tempfile::tempdir().expect("scratch");
        let folder = scratch.path().join("not-a-project");
        std::fs::create_dir_all(&folder).unwrap();
        let error = read(&folder.to_string_lossy(), None, None).expect_err("no document");
        assert!(error.contains("project.concat"), "{error}");
        let error = read_for(
            &folder.to_string_lossy(),
            &folder.to_string_lossy(),
            None,
            None,
        )
        .expect_err("missing document");
        assert!(error.contains("project.concat"), "{error}");
    }

    #[test]
    fn a_project_cannot_import_its_own_draft() {
        let scratch = tempfile::tempdir().expect("scratch");
        let project = scratch.path().join("Cut");
        std::fs::create_dir_all(&project).unwrap();
        let document = concat_doc::Document::<Model>::new();
        concat_doc::save::save_document(&project.join("project.concat"), &document).unwrap();
        let error = read_for(
            &project.to_string_lossy(),
            &project.to_string_lossy(),
            None,
            None,
        )
        .expect_err("its own draft");
        assert!(error.contains("own draft"), "{error}");
    }

    #[test]
    fn reading_for_import_does_not_adopt_or_change_the_source() {
        let scratch = tempfile::tempdir().expect("scratch");
        let source = scratch.path().join("Source");
        let dest = scratch.path().join("Dest");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::create_dir_all(&dest).unwrap();
        let mut document = concat_doc::Document::<Model>::new();
        let (after, applied) = made(&document, &Command::AddTimeline).unwrap();
        document = after;
        let sequence = applied
            .created
            .expect("a timeline")
            .typed::<SequenceId>()
            .unwrap();
        let media = Media {
            path: "/missing/same-name.mp4".into(),
            name: "same-name.mp4".into(),
            kind: MediaKind::Video,
            ..Media::default()
        };
        let (after, applied) = made(&document, &Command::AddMedia { media }).unwrap();
        document = after;
        let media_id = applied.created.expect("a file").typed::<MediaId>().unwrap();
        let lane = document
            .lanes
            .index()
            .of(sequence)
            .next()
            .expect("a lane")
            .0;
        let (after, _) = made(
            &document,
            &Command::AddClip {
                media: media_id,
                lane,
                start: concat_doc::Tick::ZERO,
                ripple: false,
            },
        )
        .unwrap();
        document = after;
        let file = source.join("project.concat");
        concat_doc::save::save_document(&file, &document).unwrap();
        let before = std::fs::read(&file).unwrap();
        let imported = read_for(
            &dest.to_string_lossy(),
            &source.to_string_lossy(),
            None,
            None,
        )
        .expect("reads");
        assert_eq!(imported.items.len(), 1);
        assert_eq!(std::fs::read(&file).unwrap(), before);
        assert!(concat_doc::save::pending(&file).is_none());
    }

    #[test]
    fn a_waiting_new_save_is_read_where_it_is_and_never_adopted_or_rewritten() {
        use concat_doc::commands::Command;
        use concat_doc::model::{Model, SequenceId};
        let scratch = tempfile::tempdir().expect("scratch");
        let source = scratch.path().join("Source");
        let dest = scratch.path().join("Dest");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::create_dir_all(&dest).unwrap();
        let mut document = concat_doc::Document::<Model>::new();
        let (after, applied) = made(&document, &Command::AddTimeline).unwrap();
        document = after;
        let sequence = applied
            .created
            .expect("a timeline")
            .typed::<SequenceId>()
            .unwrap();
        let file = source.join("project.concat");
        concat_doc::save::save_document(&file, &document).unwrap();
        let main_before = std::fs::read(&file).unwrap();
        let (newer, _) = made(
            &document,
            &Command::RenameTimeline {
                sequence,
                name: "Waiting save".into(),
            },
        )
        .unwrap();
        let waiting = concat_doc::save::companion(&file, ".new");
        let waiting_bytes = concat_doc::file::write(&newer).into_bytes();
        std::fs::write(&waiting, &waiting_bytes).unwrap();

        let imported = read_for(
            &dest.to_string_lossy(),
            &source.to_string_lossy(),
            None,
            None,
        )
        .expect("reads the waiting save");
        assert_eq!(imported.name, "Waiting save");
        assert_eq!(
            std::fs::read(&file).unwrap(),
            main_before,
            "the main file is untouched"
        );
        assert_eq!(
            std::fs::read(&waiting).unwrap(),
            waiting_bytes,
            "the waiting save is not adopted"
        );
    }

    #[test]
    fn after_a_newer_save_import_reads_it_without_touching_the_source() {
        use concat_doc::commands::{Command, made};
        use concat_doc::model::{Model, SequenceId};
        let scratch = tempfile::tempdir().expect("scratch");
        let source = scratch.path().join("Source");
        let dest = scratch.path().join("Dest");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::create_dir_all(&dest).unwrap();
        let empty = concat_doc::Document::<Model>::new();
        let (original, applied) = made(&empty, &Command::AddTimeline).unwrap();
        let sequence = applied
            .created
            .expect("a timeline")
            .typed::<SequenceId>()
            .unwrap();
        let (waiting_doc, _) = made(
            &original,
            &Command::RenameTimeline {
                sequence,
                name: "Waiting save".into(),
            },
        )
        .unwrap();
        let (newer, _) = made(
            &waiting_doc,
            &Command::RenameTimeline {
                sequence,
                name: "Later save".into(),
            },
        )
        .unwrap();
        let file = source.join("project.concat");
        concat_doc::save::save_document(&file, &original).unwrap();
        let waiting = concat_doc::save::companion(&file, ".new");
        std::fs::write(&waiting, concat_doc::file::write(&waiting_doc).into_bytes()).unwrap();

        concat_doc::save::save_document(&file, &newer).expect("the later save supersedes waiting");
        assert!(
            concat_doc::save::pending(&file).is_none(),
            "the waiting save was retired"
        );
        let main_before = std::fs::read(&file).unwrap();
        let imported = read_for(
            &dest.to_string_lossy(),
            &source.to_string_lossy(),
            None,
            None,
        )
        .expect("reads the latest save");
        assert_eq!(imported.name, "Later save");
        assert_eq!(
            std::fs::read(&file).unwrap(),
            main_before,
            "import does not change the source"
        );
        assert!(!waiting.exists());
    }

    #[test]
    fn a_nested_draft_is_refused_rather_than_imported_half_working() {
        use concat_doc::model::{Content, Item, LaneId, Nest, OrderKey, Sequence, TimeMap};
        use concat_doc::{Document, Origin, TickLen};
        let scratch = tempfile::tempdir().expect("scratch");
        let source = scratch.path().join("Nested");
        std::fs::create_dir_all(&source).unwrap();
        let doc = Document::<Model>::new();
        let mut draft = doc.begin("Nested", Origin(0));
        let outer: SequenceId = draft.mint().unwrap();
        let inner: SequenceId = draft.mint().unwrap();
        let lane: LaneId = draft.mint().unwrap();
        draft
            .sequences
            .insert(
                outer,
                Sequence::new("Outer", concat_doc::model::Frame::hd()),
            )
            .unwrap();
        draft
            .sequences
            .insert(
                inner,
                Sequence::new("Inner", concat_doc::model::Frame::hd()),
            )
            .unwrap();
        draft
            .lanes
            .insert(
                lane,
                concat_doc::model::Lane::new(outer, OrderKey::middle()),
            )
            .unwrap();
        draft.view.showing = Some(outer);
        draft.view.tabs = vec![outer, inner];
        let item: ItemId = draft.mint().unwrap();
        draft
            .items
            .insert(
                item,
                Item::new(
                    lane,
                    concat_doc::Tick::ZERO,
                    TickLen::new(concat_doc::TICKS_PER_SECOND).unwrap(),
                    Content::Nest(Nest {
                        sequence: inner,
                        time: TimeMap::default(),
                    }),
                ),
            )
            .unwrap();
        let document = draft.commit().expect("valid nest").into_document();
        concat_doc::save::save_document(&source.join("project.concat"), &document).unwrap();
        let error = read(&source.to_string_lossy(), None, None).expect_err("nested refused");
        assert!(error.contains("nested"), "{error}");
    }
}
