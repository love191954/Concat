// SPDX-License-Identifier: AGPL-3.0-or-later
//! Local draft snapshots: a copy of the document kept beside the project,
//! put down before batch edits and brought back with one key.

use super::*;
use std::path::{Path, PathBuf};

/// How many snapshots a project keeps. Older ones are dropped as new ones
/// land, so the folder never grows without bound.
const KEEP: usize = 24;

impl Studio {
    /// The project's snapshot folder, when a project is open.
    fn snapshot_folder(&self) -> Option<PathBuf> {
        self.session
            .as_ref()
            .map(|session| Path::new(session.path()).join("snapshots"))
    }

    /// Writes the document as it stands into the project's `snapshots`
    /// folder and prunes old copies. `announce` shows a toast for the
    /// person's own press; batch edits leave it false.
    pub fn save_snapshot(&mut self, announce: bool) -> Option<PathBuf> {
        let folder = self.snapshot_folder()?;
        std::fs::create_dir_all(&folder).ok()?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or_default();
        let mut file = folder.join(format!("snapshot-{now:013}.concat"));
        let mut n = 1u32;
        while file.exists() {
            file = folder.join(format!("snapshot-{now:013}-{n}.concat"));
            n += 1;
        }
        let document = self.session.as_ref()?.document();
        match concat_doc::save::save_document(&file, &document) {
            Ok(_) => {
                self.prune_snapshots(&folder);
                if announce {
                    self.notify(&t("studio.snapshotSaved"), false);
                }
                Some(file)
            }
            Err(error) => {
                log::warn!("snapshot: saving failed: {error}");
                if announce {
                    let why = error.to_string();
                    self.notify(&tf("studio.couldNotSave", &[&why]), true);
                }
                None
            }
        }
    }

    fn prune_snapshots(&self, folder: &Path) {
        let Ok(read) = std::fs::read_dir(folder) else {
            return;
        };
        let mut files: Vec<PathBuf> = read
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| {
                path.extension().is_some_and(|ext| ext == "concat")
                    && path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with("snapshot-"))
            })
            .collect();
        files.sort();
        if files.len() > KEEP {
            for old in files.drain(..files.len() - KEEP) {
                let _ = std::fs::remove_file(old);
            }
        }
    }

    /// Puts the newest local snapshot back as the document, one undo step
    /// out of reach: the snapshot is already the state that was kept.
    pub fn restore_latest_snapshot(&mut self) {
        let Some(folder) = self.snapshot_folder() else {
            return;
        };
        let Ok(read) = std::fs::read_dir(&folder) else {
            self.notify(&t("studio.noSnapshot"), true);
            return;
        };
        let mut files: Vec<PathBuf> = read
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| path.extension().is_some_and(|ext| ext == "concat"))
            .collect();
        files.sort();
        let Some(file) = files.pop() else {
            self.notify(&t("studio.noSnapshot"), true);
            return;
        };
        let opened = match concat_doc::save::open(&file) {
            Ok(opened) => opened,
            Err(error) => {
                let why = error.to_string();
                self.notify(&tf("studio.snapshotFailed", &[&why]), true);
                return;
            }
        };
        let Some(session) = self.session.as_mut() else {
            return;
        };
        session.restore_document(opened.document);
        self.echo = None;
        self.selection.clear();
        self.refresh_document();
        self.after_change();
        self.notify(&t("studio.snapshotRestored"), false);
    }
}