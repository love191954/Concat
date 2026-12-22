// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors

//! The missing media dialog: what a project cannot find, and one folder
//! to look for it in.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use concat_doc::commands::Command;
use concat_doc::model::{MediaId, MediaKind, Model};
use slint::VecModel;

use crate::i18n::{t, tf};
use crate::platform;
use crate::studio::Studio;
use crate::ui::{MissingMediaItem, RelinkData};

/// A file of the bin that is not where the project says it is: its id as
/// the panels hold it, what the bin calls it, and the path it had.
#[derive(Clone, Debug, PartialEq)]
pub struct MissingMedia {
    pub id: String,
    pub name: String,
    pub path: String,
}

/// Every file of the bin whose path names nothing on disk, in the bin's
/// order. A template's slot, which has no path of its own, is not missing.
/// Relative paths are resolved against the project folder first, as the
/// rest of the editor reads them.
pub fn missing_media(doc: &Model, project_root: Option<&Path>) -> Vec<MissingMedia> {
    crate::doc_view::bin(doc)
        .filter(|(_, media)| {
            !media.placeholder
                && !media.path.is_empty()
                && !resolve_media_path(&media.path, project_root).is_file()
        })
        .map(|(id, media)| MissingMedia {
            id: id.to_string(),
            name: media.name.clone(),
            path: media.path.clone(),
        })
        .collect()
}

fn resolve_media_path(path: &str, project_root: Option<&Path>) -> PathBuf {
    let path = Path::new(path);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        project_root
            .map(|root| root.join(path))
            .unwrap_or_else(|| path.to_path_buf())
    }
}

/// Everything that can happen to the relink dialog.
#[derive(Clone, Debug)]
pub enum RelinkMsg {
    /// A project opened with files it cannot find.
    Show(Vec<MissingMedia>),
    /// The window came back to the front: what the project cannot find
    /// now, which may have changed while it was away.
    Recheck(Vec<MissingMedia>),
    /// Pick a folder and look for every missing file inside it.
    RelinkAll,
    /// The folder the picker answered with: look inside it.
    RelinkIn(PathBuf),
    /// Pick one missing file by hand.
    Locate(String),
    /// The file the picker answered with for that one: it, whatever it
    /// is called now, and its folder searched for the rest.
    Located(String, PathBuf),
    /// Take one missing file out of the project, with the clips that use
    /// it, so it is never asked after again. One undo brings both back.
    Remove(String),
    Dismiss,
}

/// The relink dialog's state.
#[derive(Default)]
pub struct RelinkPane {
    pub open: bool,
    pub items: Vec<MissingMedia>,
    /// The media whose dialog the user closed: no dialog mentions them
    /// again until they come back and go missing anew.
    dismissed: HashSet<String>,
}

impl RelinkPane {
    /// Applies one message. The studio is the rest of the window; while
    /// this runs the studio's copy of the pane is a blank it must not read.
    pub fn update(&mut self, msg: RelinkMsg, studio: &mut Studio) {
        match msg {
            RelinkMsg::Show(items) => self.show(items),
            // A return to the front: forget media that is back (losing it
            // again will be news), keep the silence the user asked for on
            // the rest, and open on whatever missing is new to them.
            RelinkMsg::Recheck(missing) => self.recheck(missing),
            // The picker runs with the studio unborrowed and answers as a
            // message of its own; see `host::after_dialog`.
            RelinkMsg::RelinkAll => {
                let title = t("relink.selectFolderContainingMedia");
                crate::host::after_dialog(
                    move || platform::pick_folder(&title, ""),
                    |studio, _, _, folder| {
                        studio.handle(crate::panes::Msg::Relink(RelinkMsg::RelinkIn(folder)));
                    },
                );
            }
            RelinkMsg::RelinkIn(folder) => self.relink_in(studio, folder),
            RelinkMsg::Locate(id) => {
                let Some(item) = self.items.iter().find(|item| item.id == id) else {
                    return;
                };
                let title = tf("relink.locateFile", &[&item.name]);
                crate::host::pick_files_then(title, None, move |studio, _, _, paths| {
                    if let Some(path) = paths.into_iter().next() {
                        studio.handle(crate::panes::Msg::Relink(RelinkMsg::Located(id, path)));
                    }
                });
            }
            RelinkMsg::Located(id, path) => self.located(studio, &id, path),
            RelinkMsg::Remove(id) => self.remove(studio, &id),
            RelinkMsg::Dismiss => self.dismiss(),
        }
    }

    /// Removes one missing file from the project, and every clip of it on
    /// every timeline, as `RemoveMedia` does; the dialog closes once
    /// nothing is left on it.
    fn remove(&mut self, studio: &mut Studio, id: &str) {
        let Some(name) = self
            .items
            .iter()
            .find(|item| item.id == id)
            .map(|item| item.name.clone())
        else {
            return;
        };
        if studio.session.is_none() {
            return;
        }
        let Some(media) = crate::doc_view::parse::<MediaId>(id) else {
            return;
        };
        studio.apply(Command::RemoveMedia { media });
        self.items.retain(|item| item.id != id);
        self.dismissed.remove(id);
        if self.items.is_empty() {
            self.open = false;
        }
        studio.notify(&crate::i18n::tf("relink.removed", &[&name]), false);
        studio.request_media_art();
        studio.request_preview();
    }

    /// Opens the dialog on a project's missing files, as opening a project
    /// does. A dismissal is about the project it was made in, so one from
    /// an earlier project is forgotten here.
    fn show(&mut self, items: Vec<MissingMedia>) {
        self.open = true;
        self.items = items;
        self.dismissed.clear();
    }

    /// Applies a check made while the project is open - on a return to the
    /// front - to the dialog: media that is back is forgotten, dismissed
    /// media stays quiet, and the rest is the dialog's list.
    fn recheck(&mut self, missing: Vec<MissingMedia>) {
        let still: HashSet<&str> = missing.iter().map(|item| item.id.as_str()).collect();
        self.dismissed.retain(|id| still.contains(id.as_str()));
        self.items = missing
            .into_iter()
            .filter(|item| !self.dismissed.contains(&item.id))
            .collect();
        self.open = !self.items.is_empty();
    }

    /// Closes the dialog, and keeps it closed for what it was listing
    /// until those files are back and go missing again.
    fn dismiss(&mut self) {
        self.dismissed
            .extend(self.items.iter().map(|item| item.id.clone()));
        self.open = false;
    }

    /// Relinks missing media by searching `folder` (recursively) for files
    /// whose basename matches: each missing item first tries its original
    /// path relative to the project, then a unique basename. A basename
    /// that names more than one file is never guessed at: those items stay
    /// missing and the dialog says which ones need locating by hand.
    /// Successful relinks go through the editor as `UpdateMediaPath`, so
    /// undo covers the whole batch.
    fn relink_in(&mut self, studio: &mut Studio, folder: PathBuf) {
        let total = self.items.len();
        if total == 0 {
            self.open = false;
            return;
        }
        let project_root = studio
            .session
            .as_ref()
            .map(|session| PathBuf::from(session.path()));
        let index = index_folder(&folder, true);
        let outcome = self.matches(&index, None, project_root.as_deref(), &folder);
        let found = outcome.commands.len();
        let ambiguous = outcome.ambiguous;
        self.apply(studio, outcome.commands);
        if !ambiguous.is_empty() {
            let listed = shorten_list(&ambiguous);
            studio.notify(
                &tf(
                    "relink.ambiguous",
                    &[&found, &ambiguous.len(), &listed],
                ),
                true,
            );
        } else if found == 0 {
            let shown = shorten(&folder.to_string_lossy());
            studio.notify(&tf("relink.notInFolder", &[&shown]), false);
        } else {
            studio.notify(&tf("relink.found", &[&found, &total]), false);
        }
    }

    /// One file picked by hand for `id`, whatever it is called now. Missing
    /// files are usually missing together - a folder moved, a drive
    /// renamed - so the folder it was found in is looked in, at its own
    /// level, for the rest, as the folder search would. The same
    /// ambiguity rule applies to those remaining items.
    fn located(&mut self, studio: &mut Studio, id: &str, path: PathBuf) {
        if !self.items.iter().any(|item| item.id == id) {
            return;
        }
        let total = self.items.len();
        let Some(media) = crate::doc_view::parse::<MediaId>(id) else {
            return;
        };
        let project_root = studio
            .session
            .as_ref()
            .map(|session| PathBuf::from(session.path()));
        let mut commands = vec![Command::UpdateMediaPath {
            media,
            path: path.to_string_lossy().to_string(),
        }];
        let mut ambiguous = Vec::new();
        if let Some(folder) = path.parent() {
            let outcome = self.matches(
                &index_folder(folder, false),
                Some(id),
                project_root.as_deref(),
                folder,
            );
            commands.extend(outcome.commands);
            ambiguous = outcome.ambiguous;
        }
        let found = commands.len();
        self.apply(studio, commands);
        if !ambiguous.is_empty() {
            let listed = shorten_list(&ambiguous);
            studio.notify(
                &tf(
                    "relink.ambiguous",
                    &[&found, &ambiguous.len(), &listed],
                ),
                true,
            );
        } else if found > 1 {
            studio.notify(&tf("relink.found", &[&found, &total]), false);
        }
    }

    /// An `UpdateMediaPath` for every missing file but `skip` that resolves
    /// unambiguously inside `folder`, plus the names of those that could
    /// not be resolved because their basename appears more than once.
    fn matches(
        &self,
        index: &HashMap<String, Vec<PathBuf>>,
        skip: Option<&str>,
        project_root: Option<&Path>,
        folder: &Path,
    ) -> MatchOutcome {
        let mut outcome = MatchOutcome::default();
        for item in self
            .items
            .iter()
            .filter(|item| Some(item.id.as_str()) != skip)
        {
            match resolve_candidate(item, index, project_root, folder) {
                Resolution::Found(found) => {
                    if let Some(media) = crate::doc_view::parse(&item.id) {
                        outcome.commands.push(Command::UpdateMediaPath {
                            media,
                            path: found.to_string_lossy().to_string(),
                        });
                    }
                }
                Resolution::Ambiguous => outcome.ambiguous.push(item.path.clone()),
                Resolution::NotFound => {}
            }
        }
        outcome
    }

    /// Applies relinks as one undo, then shows what is still missing: often
    /// nothing, and the dialog closes. A dismissal only outlives its file
    /// while that file is missing - one relinked here and lost again is
    /// news.
    fn apply(&mut self, studio: &mut Studio, commands: Vec<Command>) {
        if studio.session.is_none() {
            return;
        }
        if !commands.is_empty() {
            studio.apply(Command::Batch { commands });
        }
        let project_root = studio
            .session
            .as_ref()
            .map(|session| PathBuf::from(session.path()));
        let remaining = missing_media(studio.committed(), project_root.as_deref());
        let still: HashSet<&str> = remaining.iter().map(|item| item.id.as_str()).collect();
        self.dismissed.retain(|id| still.contains(id.as_str()));
        self.open = !remaining.is_empty();
        self.items = remaining;
        studio.request_media_art();
        studio.request_preview();
    }

    /// The dialog as Slint shows it.
    pub fn data(&self, studio: &Studio) -> RelinkData {
        // How many clips each missing file is in, across every timeline:
        // what its Remove takes with it.
        let doc = studio.committed();
        let clips_of = |id: &str| -> i32 {
            crate::doc_view::parse::<MediaId>(id)
                .map_or(0, |media| doc.items.index().using_media(media).count()) as i32
        };
        let kind_of = |id: &str| -> i32 {
            let kind = crate::doc_view::parse::<MediaId>(id)
                .and_then(|media| crate::doc_view::media(doc, media))
                .map(|media| &media.kind);
            match kind {
                Some(MediaKind::Audio) => 1,
                Some(MediaKind::Image) => 2,
                _ => 0,
            }
        };
        RelinkData {
            open: self.open,
            items: slint::ModelRc::new(VecModel::from(
                self.items
                    .iter()
                    .map(|item| MissingMediaItem {
                        id: item.id.clone().into(),
                        name: item.name.clone().into(),
                        folder: Path::new(&item.path)
                            .parent()
                            .map(|folder| shorten(&folder.to_string_lossy()))
                            .unwrap_or_default()
                            .into(),
                        kind: kind_of(&item.id),
                        clips: clips_of(&item.id),
                    })
                    .collect::<Vec<_>>(),
            )),
        }
    }
}

/// Every file under `folder` grouped by name, the one nearest the top
/// first when a name occurs more than once. `deep` goes into the folders
/// inside it; a folder found from one picked file is only looked at
/// itself, since it may be the home folder.
fn index_folder(folder: &Path, deep: bool) -> HashMap<String, Vec<PathBuf>> {
    let mut index: HashMap<String, Vec<PathBuf>> = HashMap::new();
    let mut queue = std::collections::VecDeque::from([folder.to_path_buf()]);
    while let Some(dir) = queue.pop_front() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.filter_map(|e| e.ok()) {
            let path = entry.path();
            if path.is_dir() {
                if deep {
                    queue.push_back(path);
                }
            } else if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                index.entry(name.to_owned()).or_default().push(path);
            }
        }
    }
    index
}

#[derive(Default)]
struct MatchOutcome {
    commands: Vec<Command>,
    ambiguous: Vec<String>,
}

enum Resolution {
    Found(PathBuf),
    Ambiguous,
    NotFound,
}

/// How one missing file is found under `folder`.
///
/// 1. The original path relative to the project, joined onto `folder`.
/// 2. The same relative path as a suffix of a basename match - so a
///    project folder picked one level too high still finds the right
///    `cinetic/<key>/...` file.
/// 3. A single basename match, when no relative suffix narrows it.
///
/// Two basename matches with no unique relative suffix are ambiguous and
/// are left for the person to locate by hand; they are never guessed.
fn resolve_candidate(
    item: &MissingMedia,
    index: &HashMap<String, Vec<PathBuf>>,
    project_root: Option<&Path>,
    folder: &Path,
) -> Resolution {
    let original = Path::new(&item.path);
    let relative = project_relative(original, project_root);
    if original.is_relative() && folder.join(original).is_file() {
        return Resolution::Found(folder.join(original));
    }
    if let Some(relative) = &relative {
        let direct = folder.join(relative);
        if direct.is_file() {
            return Resolution::Found(direct);
        }
    }
    let Some(name) = original.file_name().and_then(|name| name.to_str()) else {
        return Resolution::NotFound;
    };
    let Some(candidates) = index.get(name) else {
        return Resolution::NotFound;
    };
    if candidates.is_empty() {
        return Resolution::NotFound;
    }
    if let Some(relative) = &relative {
        let matching: Vec<PathBuf> = candidates
            .iter()
            .filter(|candidate| path_ends_with(candidate, relative))
            .cloned()
            .collect();
        if matching.len() == 1 {
            return Resolution::Found(matching[0].clone());
        }
        if matching.len() > 1 {
            return Resolution::Ambiguous;
        }
    }
    if candidates.len() == 1 {
        Resolution::Found(candidates[0].clone())
    } else {
        Resolution::Ambiguous
    }
}

/// The part of a saved media path below the project folder. A path is
/// either already relative, already inside the open project, or from the
/// same project before it moved: in the last case the current project
/// folder's name is found inside the old absolute path. None of these
/// guesses are trusted alone - the result only ranks real files found in
/// the chosen folder, and duplicates still stop for a person to choose.
fn project_relative(path: &Path, project_root: Option<&Path>) -> Option<PathBuf> {
    if path.is_relative() {
        return Some(path.to_path_buf());
    }
    let root = project_root?;
    if let Ok(rest) = path.strip_prefix(root)
        && !rest.as_os_str().is_empty()
    {
        return Some(rest.to_path_buf());
    }
    let root_name = root.file_name()?;
    let components: Vec<_> = path.components().collect();
    let at = components
        .iter()
        .rposition(|component| component.as_os_str() == root_name)?;
    if at + 1 >= components.len() {
        return None;
    }
    let mut relative = PathBuf::new();
    for component in &components[at + 1..] {
        relative.push(component.as_os_str());
    }
    Some(relative)
}

/// Whether `path` ends with every component of `suffix`, ignoring case on
/// Windows. Both sides are compared component-wise so `a/b.mp4` does not
/// match `xab/b.mp4`.
fn path_ends_with(path: &Path, suffix: &Path) -> bool {
    let path: Vec<String> = path
        .components()
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect();
    let suffix: Vec<String> = suffix
        .components()
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect();
    if suffix.is_empty() || suffix.len() > path.len() {
        return false;
    }
    path[path.len() - suffix.len()..]
        .iter()
        .zip(&suffix)
        .all(|(a, b)| {
            if cfg!(windows) {
                a.eq_ignore_ascii_case(b)
            } else {
                a == b
            }
        })
}

fn shorten_list(names: &[String]) -> String {
    const SHOWN: usize = 4;
    let mut text = names
        .iter()
        .take(SHOWN)
        .map(|name| shorten(name))
        .collect::<Vec<_>>()
        .join("、");
    if names.len() > SHOWN {
        text.push_str(&format!(" 等 {}", names.len()));
    }
    text
}

/// A path as a row shows it: the home folder as ~.
fn shorten(path: &str) -> String {
    let Some(home) = std::env::home_dir() else {
        return path.to_owned();
    };
    let home = home.to_string_lossy();
    match path.strip_prefix(home.as_ref()) {
        Some(rest) if rest.is_empty() || rest.starts_with(std::path::MAIN_SEPARATOR) => {
            format!("~{rest}")
        }
        _ => path.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn missing(id: &str, path: &str) -> MissingMedia {
        MissingMedia {
            id: id.to_owned(),
            name: format!("{id}.mp4"),
            path: path.to_owned(),
        }
    }

    /// A file not on disk is missing; one on disk, and a template's slot,
    /// are not.
    #[test]
    fn missing_media_is_the_bin_without_its_files() {
        let mut bench = crate::doc_view::bench::Bench::new();
        let gone = bench.add_media("gone.mp4", MediaKind::Video, 2.0);
        let here = bench.add_media("here.mp4", MediaKind::Video, 2.0);
        let folder =
            std::env::temp_dir().join(format!("concat-relink-test-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let on_disk = folder.join("here.mp4");
        std::fs::write(&on_disk, b"x").unwrap();
        bench.apply(&Command::UpdateMediaPath {
            media: here,
            path: on_disk.to_string_lossy().into_owned(),
        });
        let missing = missing_media(bench.doc(), None);
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].id, gone.to_string());
        assert_eq!(missing[0].name, "gone.mp4");
        bench.apply(&Command::SetMediaPlaceholder {
            media: gone,
            placeholder: true,
        });
        assert!(missing_media(bench.doc(), None).is_empty());
        let _ = std::fs::remove_dir_all(&folder);
    }

    fn test_scratch(name: &str) -> PathBuf {
        let folder =
            std::env::temp_dir().join(format!("concat-relink-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    fn write_file(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"x").unwrap();
    }

    /// A relative media path is resolved against the project folder, not
    /// the process working directory.
    #[test]
    fn relative_media_paths_resolve_inside_the_project() {
        let root = test_scratch("relative");
        let project = root.join("Project");
        let media = project.join("cinetic").join("v1-blue").join("cinetic-v1-blue.mp4");
        write_file(&media);
        let mut bench = crate::doc_view::bench::Bench::new();
        let id = bench.add_media("cinetic-v1-blue.mp4", MediaKind::Video, 2.0);
        bench.apply(&Command::UpdateMediaPath {
            media: id,
            path: "cinetic/v1-blue/cinetic-v1-blue.mp4".to_owned(),
        });
        assert!(missing_media(bench.doc(), Some(&project)).is_empty());
        assert_eq!(missing_media(bench.doc(), None).len(), 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Two animations that used to be called render.mp4 recover their own
    /// files by project-relative path even when the project folder moved
    /// to a new drive.
    #[test]
    fn moved_cinetic_renders_recover_by_relative_path_not_first_basename() {
        let root = test_scratch("cinetic");
        let old_project = root.join("Old").join("Project");
        let new_project = root.join("New").join("Project");
        let blue_rel = Path::new("cinetic")
            .join("v1-blue")
            .join("render.mp4");
        let coral_rel = Path::new("cinetic")
            .join("v1-coral")
            .join("render.mp4");
        let blue = new_project.join(&blue_rel);
        let coral = new_project.join(&coral_rel);
        write_file(&blue);
        write_file(&coral);
        let index = index_folder(&root.join("New"), true);
        let blue_item = missing("m1", &old_project.join(&blue_rel).to_string_lossy());
        let coral_item = missing("m2", &old_project.join(&coral_rel).to_string_lossy());
        let folder = root.join("New");
        let Resolution::Found(found_blue) =
            resolve_candidate(&blue_item, &index, Some(&new_project), &folder)
        else {
            panic!("blue did not resolve");
        };
        let Resolution::Found(found_coral) =
            resolve_candidate(&coral_item, &index, Some(&new_project), &folder)
        else {
            panic!("coral did not resolve");
        };
        assert_eq!(found_blue, blue);
        assert_eq!(found_coral, coral);
        assert_ne!(found_blue, found_coral);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A basename that exists twice with no unique project-relative suffix
    /// is ambiguous: no command is chosen, so nothing is silently swapped.
    #[test]
    fn duplicate_basenames_without_unique_suffix_are_ambiguous() {
        let root = test_scratch("ambiguous");
        let old_project = root.join("Old").join("Project");
        let new_folder = root.join("New");
        write_file(&new_folder.join("angle-a").join("clip.mp4"));
        write_file(&new_folder.join("angle-b").join("clip.mp4"));
        let index = index_folder(&new_folder, true);
        let item = missing(
            "m1",
            &old_project.join("camera").join("clip.mp4").to_string_lossy(),
        );
        assert!(matches!(
            resolve_candidate(&item, &index, None, &new_folder),
            Resolution::Ambiguous
        ));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_recheck_opens_the_dialog_on_what_is_missing() {
        let mut pane = RelinkPane::default();
        pane.recheck(vec![missing("m1", "/gone/a.mp4")]);
        assert!(pane.open);
        assert_eq!(pane.items.len(), 1);
        assert_eq!(pane.items[0].id, "m1");
    }

    #[test]
    fn a_dismissed_file_stays_quiet_while_it_is_missing() {
        let mut pane = RelinkPane::default();
        pane.recheck(vec![missing("m1", "/gone/a.mp4")]);
        pane.dismiss();
        assert!(!pane.open, "dismissing closes the dialog");

        pane.recheck(vec![missing("m1", "/gone/a.mp4")]);
        assert!(!pane.open, "and the same missing file does not reopen it");
        assert!(pane.items.is_empty());
    }

    #[test]
    fn a_file_that_comes_back_and_goes_missing_again_is_news() {
        let mut pane = RelinkPane::default();
        pane.recheck(vec![missing("m1", "/gone/a.mp4")]);
        pane.dismiss();
        // Back on disk: the check finds nothing and forgets the dismissal.
        pane.recheck(Vec::new());
        assert!(!pane.open);
        // Gone a second time: the dialog should be back.
        pane.recheck(vec![missing("m1", "/gone/a.mp4")]);
        assert!(pane.open);
        assert_eq!(pane.items.len(), 1);
    }

    #[test]
    fn a_new_missing_file_opens_the_dialog_beside_a_dismissed_one() {
        let mut pane = RelinkPane::default();
        pane.recheck(vec![missing("m1", "/gone/a.mp4")]);
        pane.dismiss();
        pane.recheck(vec![
            missing("m1", "/gone/a.mp4"),
            missing("m2", "/gone/b.mp4"),
        ]);
        assert!(pane.open);
        assert_eq!(pane.items.len(), 1);
        assert_eq!(pane.items[0].id, "m2", "only the news is listed");
    }

    #[test]
    fn a_recheck_that_finds_nothing_closes_the_dialog() {
        let mut pane = RelinkPane::default();
        pane.recheck(vec![missing("m1", "/gone/a.mp4")]);
        pane.recheck(Vec::new());
        assert!(!pane.open);
        assert!(pane.items.is_empty());
    }

    #[test]
    fn opening_a_project_forgets_an_earlier_projects_dismissals() {
        let mut pane = RelinkPane::default();
        pane.recheck(vec![missing("m1", "/gone/a.mp4")]);
        pane.dismiss();
        // Another project opens with the same id missing: Show is the
        // project-open path, and it starts the dialog afresh.
        pane.show(vec![missing("m1", "/gone/a.mp4")]);
        assert!(pane.open);
        assert_eq!(pane.items.len(), 1);
    }
}
