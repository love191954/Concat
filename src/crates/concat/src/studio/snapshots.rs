// SPDX-License-Identifier: AGPL-3.0-or-later
//! Local draft snapshots: a copy of the document kept beside the project,
//! put down before batch edits and brought back with one key.

use super::*;
use std::path::{Path, PathBuf};

/// How many snapshots a project keeps. Older ones are dropped as new ones
/// land, so the folder never grows without bound.
const KEEP: usize = 24;

fn snapshot_key(path: &Path) -> Option<(u64, u32)> {
    if path.extension()? != "concat" {
        return None;
    }
    let name = path.file_stem()?.to_str()?.strip_prefix("snapshot-")?;
    let (stamp, index) = name.split_once('-').unwrap_or((name, "0"));
    if stamp.len() != 13
        || !stamp
            .bytes()
            .chain(index.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return None;
    }
    Some((stamp.parse().ok()?, index.parse().ok()?))
}

fn snapshot_files(folder: &Path) -> Vec<PathBuf> {
    let mut files: Vec<_> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let entry = entry.ok()?;
            if !entry.file_type().ok()?.is_file() {
                return None;
            }
            let path = entry.path();
            Some((snapshot_key(&path)?, path))
        })
        .collect();
    files.sort_by_key(|pair| pair.0);
    files.into_iter().map(|pair| pair.1).collect()
}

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
        if let Err(error) = std::fs::create_dir_all(&folder) {
            if announce {
                self.notify(&tf("studio.couldNotSave", &[&error.to_string()]), true);
            }
            return None;
        }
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
        let mut files = snapshot_files(folder);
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
        let mut files = snapshot_files(&folder);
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
        self.flush_commit();
        if self.save_snapshot(false).is_none() {
            self.notify("无法备份当前草稿，已取消恢复", true);
            return;
        }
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
#[cfg(test)]
mod snapshot_tests {
    use super::*;
    #[test]
    fn ignores_unrelated_files() {
        for name in [
            "project.concat",
            "snapshot-old.concat",
            "snapshot-1234567890123-.concat",
            "snapshot-1234567890123.zip",
            "snapshot-1234567890123-2a.concat",
        ] {
            assert_eq!(snapshot_key(Path::new(name)), None);
        }
    }
    #[test]
    fn numeric_order() {
        let key = |name: &str| snapshot_key(Path::new(name)).unwrap();
        assert!(key("snapshot-1234567890123-10.concat") > key("snapshot-1234567890123-9.concat"));
        assert!(key("snapshot-1234567890124.concat") > key("snapshot-1234567890123-10.concat"));
    }
}
