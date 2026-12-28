// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

//! The workspace's arrangement: a tree of splits and views, walked flat
//! for Slint, which has no recursion.

use crate::ui::{DockDivider, DockFold, DockSide, PaneKind, SeatBox};

pub const SEAT_MIN_W: f32 = 240.0;
pub const SEAT_MIN_H: f32 = 140.0;
/// The floor that holds where the one above cannot: enough of a seat left to
/// find its corner button with, which is the only way back from a layout that
/// has been squeezed too far.
pub const SEAT_MIN_GRAB: f32 = 64.0;
/// The gutter between the halves of a split, and the margin round the lot.
pub const SEAT_GAP: f32 = 8.0;
/// The width of a folded pane's restore strip (or its height when it folds
/// to the top or bottom). Wide enough for the pane's glyph and an arrow,
/// narrow enough to give the room back to whatever is still open.
pub const FOLD_SIZE: f32 = 32.0;

pub enum Dock {
    /// One view, filling its box.
    Leaf(PaneKind),
    /// Two nodes and the gutter between them. `columns` means side by side,
    /// which is a vertical gutter dragged left and right; `ratio` is the share
    /// of the usable extent — the box less the gutter — that the first takes.
    Split {
        columns: bool,
        ratio: f32,
        first: Box<Dock>,
        second: Box<Dock>,
    },
}

impl Dock {
    pub fn leaf(kind: PaneKind) -> Box<Dock> {
        Box::new(Dock::Leaf(kind))
    }

    /// The node a path names, following each step into the first branch or the
    /// second. A path that runs past a leaf stops there, which cannot happen
    /// for a path this module produced.
    pub fn at(&self, path: &[bool]) -> &Dock {
        let Some((step, rest)) = path.split_first() else {
            return self;
        };
        match self {
            Dock::Split { first, second, .. } => {
                if *step {
                    second.at(rest)
                } else {
                    first.at(rest)
                }
            }
            leaf => leaf,
        }
    }

    pub fn at_mut(&mut self, path: &[bool]) -> &mut Dock {
        let Some((step, rest)) = path.split_first() else {
            return self;
        };
        match self {
            Dock::Split { first, second, .. } => {
                if *step {
                    second.at_mut(rest)
                } else {
                    first.at_mut(rest)
                }
            }
            leaf => leaf,
        }
    }

    /// The path to the nth leaf, counted in the same walk `lay_out` uses — so
    /// the number a seat carries and the number a drop reports are the same
    /// number. Paths rather than indices for the editing below, because an
    /// index is invalidated by a change elsewhere in the tree and a path is
    /// only invalidated by a change on its own way down.
    pub fn leaf_path(&self, index: usize) -> Option<Vec<bool>> {
        fn walk(node: &Dock, want: usize, seen: &mut usize, path: &mut Vec<bool>) -> bool {
            match node {
                Dock::Leaf(_) => {
                    if *seen == want {
                        return true;
                    }
                    *seen += 1;
                    false
                }
                Dock::Split { first, second, .. } => {
                    path.push(false);
                    if walk(first, want, seen, path) {
                        return true;
                    }
                    path.pop();
                    path.push(true);
                    if walk(second, want, seen, path) {
                        return true;
                    }
                    path.pop();
                    false
                }
            }
        }
        let (mut seen, mut path) = (0, Vec::new());
        walk(self, index, &mut seen, &mut path).then_some(path)
    }

    /// The same for the nth split — parent before children, which is the order
    /// `lay_out` numbers the gutters in.
    pub fn split_path(&self, index: usize) -> Option<Vec<bool>> {
        fn walk(node: &Dock, want: usize, seen: &mut usize, path: &mut Vec<bool>) -> bool {
            let Dock::Split { first, second, .. } = node else {
                return false;
            };
            if *seen == want {
                return true;
            }
            *seen += 1;
            path.push(false);
            if walk(first, want, seen, path) {
                return true;
            }
            path.pop();
            path.push(true);
            if walk(second, want, seen, path) {
                return true;
            }
            path.pop();
            false
        }
        let (mut seen, mut path) = (0, Vec::new());
        walk(self, index, &mut seen, &mut path).then_some(path)
    }

    /// Whether two arrangements have the same views in the same tree with
    /// the same split directions and (near-)equal ratios. Used to highlight
    /// which built-in preset the current dock still matches.
    pub fn matches_shape(&self, other: &Dock) -> bool {
        match (self, other) {
            (Dock::Leaf(a), Dock::Leaf(b)) => a == b,
            (
                Dock::Split {
                    columns: c1,
                    ratio: r1,
                    first: f1,
                    second: s1,
                },
                Dock::Split {
                    columns: c2,
                    ratio: r2,
                    first: f2,
                    second: s2,
                },
            ) => {
                c1 == c2 && (r1 - r2).abs() < 0.002 && f1.matches_shape(f2) && s1.matches_shape(s2)
            }
            _ => false,
        }
    }

    /// Whether a view of this kind is anywhere in the tree.
    pub fn contains(&self, kind: PaneKind) -> bool {
        match self {
            Dock::Leaf(held) => *held == kind,
            Dock::Split { first, second, .. } => first.contains(kind) || second.contains(kind),
        }
    }

    /// Where the first view of this kind is, as a path from the root.
    pub fn path_of(&self, kind: PaneKind) -> Option<Vec<bool>> {
        match self {
            Dock::Leaf(held) => (*held == kind).then(Vec::new),
            Dock::Split { first, second, .. } => {
                let (step, mut path) = match first.path_of(kind) {
                    Some(path) => (false, path),
                    None => (true, second.path_of(kind)?),
                };
                path.insert(0, step);
                Some(path)
            }
        }
    }

    pub fn kind_at(&self, index: usize) -> Option<PaneKind> {
        match self.at(&self.leaf_path(index)?) {
            Dock::Leaf(kind) => Some(*kind),
            _ => None,
        }
    }

    /// The first view in this subtree, counted in the same order as
    /// `leaf_path`. A divider belongs to the view on its far side when it
    /// folds: the first child's first leaf for a fold toward the leading
    /// edge, the second child's first leaf for the trailing one.
    pub fn first_leaf(&self) -> Option<PaneKind> {
        match self {
            Dock::Leaf(kind) => Some(*kind),
            Dock::Split { first, .. } => first.first_leaf(),
        }
    }

    /// The view a double-click on the split at `path` folds: the first view
    /// of its second half. None for a path that is not a split.
    pub fn fold_target(&self, path: &[bool]) -> Option<PaneKind> {
        match self.at(path) {
            Dock::Split { second, .. } => second.first_leaf(),
            _ => None,
        }
    }

    /// Turn one leaf into a split, with a new view on the named side of it.
    /// Half and half: the seat being split is the only thing that knows how
    /// much room there is, and half of it is the answer that needs no rule.
    pub fn split_leaf(&mut self, path: &[bool], kind: PaneKind, side: DockSide) {
        let node = self.at_mut(path);
        let existing = Box::new(std::mem::replace(node, Dock::Leaf(kind)));
        let (columns, first, second) = match side {
            DockSide::Left => (true, Dock::leaf(kind), existing),
            DockSide::Right => (true, existing, Dock::leaf(kind)),
            DockSide::Top => (false, Dock::leaf(kind), existing),
            _ => (false, existing, Dock::leaf(kind)),
        };
        *node = Dock::Split {
            columns,
            ratio: 0.5,
            first,
            second,
        };
    }

    /// Take a leaf out, and let its sibling take the space — the split it was
    /// half of stops existing. A path with nothing above it is the whole tree,
    /// which cannot be removed: a window with no seats has nowhere to put
    /// anything back.
    pub fn remove_leaf(&mut self, path: &[bool]) {
        let Some((last, above)) = path.split_last() else {
            return;
        };
        let parent = self.at_mut(above);
        let survivor = match parent {
            Dock::Split { first, second, .. } => {
                let keep = if *last { first } else { second };
                std::mem::replace(keep.as_mut(), Dock::Leaf(PaneKind::Media))
            }
            _ => return,
        };
        *parent = survivor;
    }
}

/// The tree walked flat: a box per view, a box per gutter.
#[derive(Default)]
pub struct DockLayout {
    pub seats: Vec<SeatBox>,
    pub dividers: Vec<DockDivider>,
    /// A restore strip for each folded pane, placed on the edge facing the
    /// room it gave up.
    pub folds: Vec<DockFold>,
    /// The usable extent of each split — its box less the gutter — in the same
    /// order as `dividers`. A divider drag is a delta in pixels and a ratio is
    /// a fraction, and this is what converts between them.
    pub extents: Vec<f32>,
}

/// One view with the whole box to itself, edge to edge: no gutters, since
/// there is nothing to stand apart from. What the full-screen preview shows
/// in place of the arrangement, which it leaves alone. Nothing for a box
/// with no size yet.
pub fn alone(kind: PaneKind, width: f32, height: f32) -> DockLayout {
    let mut out = DockLayout::default();
    if width > 0.0 && height > 0.0 {
        out.seats.push(SeatBox {
            index: 0,
            kind,
            x: 0.0,
            y: 0.0,
            width,
            height,
        });
    }
    out
}

/// Whether a direct leaf of a split is folded. Only a leaf can fold; a
/// subtree in the list is a caller mistake and is ignored rather than
/// silently removing several panes at once.
fn leaf_folded(node: &Dock, folded: &[PaneKind]) -> bool {
    matches!(node, Dock::Leaf(kind) if folded.contains(kind))
}

pub fn lay_out(
    node: &Dock,
    (x, y, w, h): (f32, f32, f32, f32),
    folded: &[PaneKind],
    out: &mut DockLayout,
) {
    match node {
        Dock::Leaf(kind) => {
            // A folded leaf is placed by its parent split, which also gives
            // its room to the sibling. Reaching it here means a root that is
            // only a folded leaf, which the workspace never builds.
            if folded.contains(kind) {
                return;
            }
            out.seats.push(SeatBox {
                index: out.seats.len() as i32,
                kind: *kind,
                x,
                y,
                width: w.max(0.0),
                height: h.max(0.0),
            });
        }
        Dock::Split {
            columns,
            ratio,
            first,
            second,
        } => {
            // The slot is taken before the children are walked, so a gutter's
            // number is its split's position in a parent-first walk — which is
            // what `split_path` counts and what a drag reports back. A split
            // with a folded side still takes its slot, marked hidden, so the
            // numbers of the splits below it never shift when a pane folds.
            let index = out.dividers.len();
            out.dividers.push(DockDivider::default());
            out.extents.push(0.0);

            let along = if *columns { w } else { h };
            let usable = (along - SEAT_GAP).max(0.0);
            out.extents[index] = usable;
            let first_folded = leaf_folded(first, folded);
            let second_folded = leaf_folded(second, folded);

            let place = |first_rect: (f32, f32, f32, f32),
                         second_rect: (f32, f32, f32, f32),
                         out: &mut DockLayout| {
                if first_folded && second_folded {
                    return;
                }
                if first_folded {
                    if let Dock::Leaf(kind) = first.as_ref() {
                        let (fx, fy, fw, fh) = first_rect;
                        out.folds.push(DockFold {
                            kind: *kind,
                            columns: *columns,
                            first: true,
                            x: fx,
                            y: fy,
                            width: fw,
                            height: fh,
                        });
                    }
                    lay_out(second, second_rect, folded, out);
                } else if second_folded {
                    lay_out(first, first_rect, folded, out);
                    if let Dock::Leaf(kind) = second.as_ref() {
                        let (fx, fy, fw, fh) = second_rect;
                        out.folds.push(DockFold {
                            kind: *kind,
                            columns: *columns,
                            first: false,
                            x: fx,
                            y: fy,
                            width: fw,
                            height: fh,
                        });
                    }
                } else {
                    lay_out(first, first_rect, folded, out);
                    lay_out(second, second_rect, folded, out);
                }
            };

            if first_folded && second_folded {
                let each = ((usable - SEAT_GAP).max(0.0) / 2.0).min(FOLD_SIZE);
                let (a, b) = if *columns {
                    (
                        (x, y, each, h.max(0.0)),
                        (x + each + SEAT_GAP, y, each, h.max(0.0)),
                    )
                } else {
                    (
                        (x, y, w.max(0.0), each),
                        (x, y + each + SEAT_GAP, w.max(0.0), each),
                    )
                };
                for (leading, node, rect) in [(true, first, a), (false, second, b)] {
                    if let Dock::Leaf(kind) = node.as_ref() {
                        let (fx, fy, fw, fh) = rect;
                        out.folds.push(DockFold {
                            kind: *kind,
                            columns: *columns,
                            first: leading,
                            x: fx,
                            y: fy,
                            width: fw,
                            height: fh,
                        });
                    }
                }
                return;
            }

            if first_folded || second_folded {
                let fold = FOLD_SIZE.min(usable);
                let rest = (usable - fold).max(0.0);
                out.dividers[index] = DockDivider {
                    index: index as i32,
                    shown: false,
                    columns: *columns,
                    ..DockDivider::default()
                };
                if *columns {
                    if first_folded {
                        place((x, y, fold, h), (x + fold + SEAT_GAP, y, rest, h), out);
                    } else {
                        place((x, y, rest, h), (x + rest + SEAT_GAP, y, fold, h), out);
                    }
                } else if first_folded {
                    place((x, y, w, fold), (x, y + fold + SEAT_GAP, w, rest), out);
                } else {
                    place((x, y, w, rest), (x, y + rest + SEAT_GAP, w, fold), out);
                }
                return;
            }

            let head = (usable * ratio).clamp(0.0, usable);
            out.dividers[index] = if *columns {
                DockDivider {
                    index: index as i32,
                    shown: true,
                    columns: true,
                    x: x + head,
                    y,
                    width: SEAT_GAP,
                    height: h.max(0.0),
                }
            } else {
                DockDivider {
                    index: index as i32,
                    shown: true,
                    columns: false,
                    x,
                    y: y + head,
                    width: w.max(0.0),
                    height: SEAT_GAP,
                }
            };

            if *columns {
                lay_out(first, (x, y, head, h), folded, out);
                lay_out(
                    second,
                    (x + head + SEAT_GAP, y, usable - head, h),
                    folded,
                    out,
                );
            } else {
                lay_out(first, (x, y, w, head), folded, out);
                lay_out(
                    second,
                    (x, y + head + SEAT_GAP, w, usable - head),
                    folded,
                    out,
                );
            }
        }
    }
}

/// The arrangement the editor opens with, following the operation path
/// people know from Jianying/CapCut: the library, monitor and inspector
/// across the top, and the timeline under all three at the full width.
///
/// The top row gives the inspector about a quarter of the width, the
/// library a little under a third of what is left, and the monitor the
/// larger middle share. The timeline takes the lower 0.4 of the height.
pub fn default_dock() -> Dock {
    Dock::Split {
        columns: false,
        ratio: 0.6,
        first: Box::new(Dock::Split {
            columns: true,
            ratio: 0.76,
            first: Box::new(Dock::Split {
                columns: true,
                ratio: 0.3,
                first: Dock::leaf(PaneKind::Media),
                second: Dock::leaf(PaneKind::Preview),
            }),
            second: Dock::leaf(PaneKind::Inspector),
        }),
        second: Dock::leaf(PaneKind::Timeline),
    }
}

/// Built-in workspace arrangements, inspired by Jianying's layout
/// presets: one key switches the whole dock to suit the kind of video
/// being cut instead of dragging four dividers by hand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayoutPreset {
    /// The classic editing desk: library, monitor and inspector above a
    /// full-width timeline.
    Default,
    /// Vertical short video: the monitor takes a tall full-height column
    /// on the left, with library, inspector and timeline beside it.
    Vertical,
    /// Widescreen 16:9: the monitor gets a wide centre column, the
    /// library and inspector sit slim on either side, timeline below.
    Wide,
    /// Editing and captions: the library folds to its strip so monitor,
    /// inspector and a taller timeline get the room.
    Focus,
}

impl LayoutPreset {
    pub const ALL: [LayoutPreset; 4] = [
        LayoutPreset::Default,
        LayoutPreset::Vertical,
        LayoutPreset::Wide,
        LayoutPreset::Focus,
    ];

    /// Stable id shared with the shortcut action and the View menu.
    pub fn id(self) -> &'static str {
        match self {
            LayoutPreset::Default => "layout-default",
            LayoutPreset::Vertical => "layout-vertical",
            LayoutPreset::Wide => "layout-wide",
            LayoutPreset::Focus => "layout-focus",
        }
    }

    /// Where the wide dock puts its four views.
    pub fn wide_dock(self) -> Dock {
        let split = |columns: bool, ratio: f32, first: Dock, second: Dock| Dock::Split {
            columns,
            ratio,
            first: Box::new(first),
            second: Box::new(second),
        };
        let leaf = Dock::Leaf;
        match self {
            LayoutPreset::Default => default_dock(),
            // Monitor on the left for its full height - a 9:16 picture
            // uses that shape far better than a wide top row does.
            LayoutPreset::Vertical => split(
                true,
                0.34,
                leaf(PaneKind::Preview),
                split(
                    false,
                    0.55,
                    split(true, 0.38, leaf(PaneKind::Media), leaf(PaneKind::Inspector)),
                    leaf(PaneKind::Timeline),
                ),
            ),
            // A wide monitor in the middle, with slim library and
            // inspector columns beside it.
            LayoutPreset::Wide => split(
                false,
                0.62,
                split(
                    true,
                    0.18,
                    leaf(PaneKind::Media),
                    split(
                        true,
                        0.72,
                        leaf(PaneKind::Preview),
                        leaf(PaneKind::Inspector),
                    ),
                ),
                leaf(PaneKind::Timeline),
            ),
            // Same wide desk, but the library folds away and the timeline
            // takes more of the height for caption and cut work.
            LayoutPreset::Focus => split(
                false,
                0.46,
                split(
                    true,
                    0.15,
                    leaf(PaneKind::Media),
                    split(
                        true,
                        0.72,
                        leaf(PaneKind::Preview),
                        leaf(PaneKind::Inspector),
                    ),
                ),
                leaf(PaneKind::Timeline),
            ),
        }
    }

    /// The narrow window only has room for monitor over timeline; the
    /// preset adjusts their split so the same shortcut still means
    /// something there.
    pub fn compact_dock(self) -> Dock {
        let ratio = match self {
            LayoutPreset::Default => 0.5,
            LayoutPreset::Vertical => 0.62,
            LayoutPreset::Wide => 0.52,
            LayoutPreset::Focus => 0.42,
        };
        Dock::Split {
            columns: false,
            ratio,
            first: Dock::leaf(PaneKind::Preview),
            second: Dock::leaf(PaneKind::Timeline),
        }
    }

    /// Views folded to their restore strips when this preset is applied.
    /// Only the wide Focus layout hides the library; compact layouts have
    /// no library seat to fold.
    pub fn folded_wide(self) -> Vec<PaneKind> {
        match self {
            LayoutPreset::Focus => vec![PaneKind::Media],
            _ => Vec::new(),
        }
    }
}

/// A dock as the settings file keeps it between runs: the same tree, with
/// each view by name, so a view renamed or added later fails one layout
/// and never the whole file.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SavedDock {
    Pane(String),
    Split {
        columns: bool,
        ratio: f32,
        first: Box<SavedDock>,
        second: Box<SavedDock>,
    },
}

/// Deeper than any arrangement a person builds by hand; a file claiming
/// more is not one Concat wrote.
const SAVED_DEPTH: usize = 24;

fn pane_name(kind: PaneKind) -> &'static str {
    match kind {
        PaneKind::Media => "media",
        PaneKind::Preview => "preview",
        PaneKind::Inspector => "inspector",
        PaneKind::Timeline => "timeline",
        PaneKind::Keyframes => "keyframes",
        PaneKind::Composer => "composer",
        PaneKind::Speech => "speech",
    }
}

fn pane_of(name: &str) -> Option<PaneKind> {
    Some(match name {
        "media" => PaneKind::Media,
        "preview" => PaneKind::Preview,
        "inspector" => PaneKind::Inspector,
        "timeline" => PaneKind::Timeline,
        "keyframes" => PaneKind::Keyframes,
        "composer" => PaneKind::Composer,
        "speech" => PaneKind::Speech,
        _ => return None,
    })
}

/// The folded panes as the settings file keeps them: stable names, in
/// view order and without repeats, so a hand-edited file cannot fold the
/// same view twice or smuggle in a name this build does not know.
pub fn folded_names(folded: &[PaneKind]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for kind in folded {
        let name = pane_name(*kind).to_owned();
        if !out.contains(&name) {
            out.push(name);
        }
    }
    out
}

/// The reverse: unknown names are dropped and repeats collapse, so an old
/// or damaged settings file still opens.
pub fn folded_kinds(names: &[String]) -> Vec<PaneKind> {
    let mut out: Vec<PaneKind> = Vec::new();
    for name in names {
        if let Some(kind) = pane_of(name)
            && !out.contains(&kind)
        {
            out.push(kind);
        }
    }
    out
}

impl Dock {
    pub fn to_saved(&self) -> SavedDock {
        match self {
            Dock::Leaf(kind) => SavedDock::Pane(pane_name(*kind).to_owned()),
            Dock::Split {
                columns,
                ratio,
                first,
                second,
            } => SavedDock::Split {
                columns: *columns,
                ratio: *ratio,
                first: Box::new(first.to_saved()),
                second: Box::new(second.to_saved()),
            },
        }
    }

    /// The dock a saved one describes, or None when any of it does not read:
    /// a view this build does not know, a ratio that is not a number, a tree
    /// deeper than a hand could make. A ratio is pulled back inside the
    /// gutter's reach, so a seat cannot come back squeezed to nothing.
    pub fn from_saved(saved: &SavedDock) -> Option<Dock> {
        fn build(saved: &SavedDock, depth: usize) -> Option<Dock> {
            if depth > SAVED_DEPTH {
                return None;
            }
            Some(match saved {
                SavedDock::Pane(name) => Dock::Leaf(pane_of(name)?),
                SavedDock::Split {
                    columns,
                    ratio,
                    first,
                    second,
                } => {
                    if !ratio.is_finite() {
                        return None;
                    }
                    Dock::Split {
                        columns: *columns,
                        ratio: ratio.clamp(0.05, 0.95),
                        first: Box::new(build(first, depth + 1)?),
                        second: Box::new(build(second, depth + 1)?),
                    }
                }
            })
        }
        build(saved, 0)
    }
}

/// The top edge of a row, measured down the stack from the first lane.
/// The dock a narrow window shows: the monitor over the timeline, and
/// nothing beside either. The library and the inspector are a switch away
/// on each seat - see `PaneSwitcher` - which on a phone is how they are
/// reached in every editor: one at a time, in the space the picture had.
pub fn compact_dock() -> Dock {
    Dock::Split {
        columns: false,
        ratio: 0.5,
        first: Dock::leaf(PaneKind::Preview),
        second: Dock::leaf(PaneKind::Timeline),
    }
}

pub fn row_top(heights: &[f32], row: i32) -> f32 {
    heights.iter().take(row.max(0) as usize).sum()
}

/// The row a point down the stack falls in, clamped to the stack.
pub fn row_at(heights: &[f32], y: f32) -> i32 {
    let mut top = 0.0;
    for (row, height) in heights.iter().enumerate() {
        top += height;
        if y < top {
            return row as i32;
        }
    }
    (heights.len() as i32 - 1).max(0)
}

/// The row whose top edge is nearest a point down the stack.
///
/// What a *move* wants, and not the same question as `row_at`: dragging a clip
/// halfway into the lane below should put it there, which is the rounding the
/// old `delta / lane-height` did for free back when every lane was one height.
pub fn nearest_row(heights: &[f32], y: f32) -> i32 {
    let (mut top, mut best, mut best_distance) = (0.0_f32, 0_i32, f32::MAX);
    for (row, height) in heights.iter().enumerate() {
        let distance = (top - y).abs();
        if distance < best_distance {
            best_distance = distance;
            best = row as i32;
        }
        top += height;
    }
    best
}

#[cfg(test)]
mod saved_tests {
    use super::*;

    #[test]
    fn composer_docks_independently_and_survives_reopen() {
        let mut dock = default_dock();
        let path = dock.path_of(PaneKind::Inspector).unwrap();
        dock.split_leaf(&path, PaneKind::Composer, DockSide::Right);
        let restored = Dock::from_saved(&dock.to_saved()).unwrap();
        assert!(restored.contains(PaneKind::Inspector));
        assert!(restored.contains(PaneKind::Composer));
    }

    #[test]
    fn a_dock_comes_back_as_it_was_saved() {
        let saved = default_dock().to_saved();
        let json = serde_json::to_string(&saved).unwrap();
        let read: SavedDock = serde_json::from_str(&json).unwrap();
        assert_eq!(Dock::from_saved(&read).unwrap().to_saved(), saved);
    }

    #[test]
    fn a_view_is_found_by_its_kind_and_taken_out_by_that_path() {
        let mut dock = default_dock();
        let path = dock.path_of(PaneKind::Inspector).unwrap();
        assert!(matches!(dock.at(&path), Dock::Leaf(PaneKind::Inspector)));
        let timeline = dock.path_of(PaneKind::Timeline).unwrap();
        dock.split_leaf(&timeline, PaneKind::Speech, DockSide::Right);
        let speech = dock.path_of(PaneKind::Speech).unwrap();
        assert!(matches!(dock.at(&speech), Dock::Leaf(PaneKind::Speech)));
        dock.remove_leaf(&speech);
        assert!(!dock.contains(PaneKind::Speech));
        assert!(dock.path_of(PaneKind::Speech).is_none());
        assert_eq!(dock.to_saved(), default_dock().to_saved());
    }

    /// The full-screen preview's layout: its one view over the whole box,
    /// no gutter to drag, and nothing at all before the box has a size.
    #[test]
    fn a_view_alone_has_the_whole_box() {
        let layout = alone(PaneKind::Preview, 1920.0, 1080.0);
        assert_eq!(layout.seats.len(), 1);
        let seat = &layout.seats[0];
        assert!(seat.kind == PaneKind::Preview);
        assert_eq!(
            (seat.index, seat.x, seat.y, seat.width, seat.height),
            (0, 0.0, 0.0, 1920.0, 1080.0)
        );
        assert!(layout.dividers.is_empty() && layout.extents.is_empty());
        assert!(layout.folds.is_empty());
        assert!(alone(PaneKind::Preview, 0.0, 1080.0).seats.is_empty());
    }

    #[test]
    fn the_default_dock_follows_the_editing_path_and_fits_both_sizes() {
        // Top row: library, monitor, inspector; timeline below all three.
        let dock = default_dock();
        let mut layout = DockLayout::default();
        lay_out(&dock, (0.0, 0.0, 1920.0, 1040.0), &[], &mut layout);
        let placed: Vec<(PaneKind, f32, f32, f32, f32)> = layout
            .seats
            .iter()
            .map(|seat| (seat.kind, seat.x, seat.y, seat.width, seat.height))
            .collect();
        let of = |kind| placed.iter().find(|row| row.0 == kind).copied().unwrap();
        let (_, media_x, media_y, media_w, media_h) = of(PaneKind::Media);
        let (_, preview_x, preview_y, preview_w, preview_h) = of(PaneKind::Preview);
        let (_, inspector_x, inspector_y, inspector_w, inspector_h) = of(PaneKind::Inspector);
        let (_, timeline_x, timeline_y, timeline_w, timeline_h) = of(PaneKind::Timeline);
        assert_eq!(media_y, preview_y);
        assert_eq!(media_y, inspector_y);
        assert_eq!(timeline_y, media_y + preview_h + SEAT_GAP);
        assert!(media_x < preview_x && preview_x < inspector_x);
        assert!(media_w >= SEAT_MIN_W && preview_w >= SEAT_MIN_W && inspector_w >= SEAT_MIN_W);
        assert!(timeline_y > media_y + preview_h);
        assert!(timeline_x == media_x && timeline_w > preview_w + inspector_w);
        assert!(timeline_w >= SEAT_MIN_W && timeline_h >= SEAT_MIN_H);
        assert!(media_h > 200.0 && inspector_h == media_h);
        // Same arrangement at 4K: proportions hold and every pane is larger.
        let mut big = DockLayout::default();
        lay_out(&dock, (0.0, 0.0, 3840.0, 2120.0), &[], &mut big);
        let preview_big = big
            .seats
            .iter()
            .find(|seat| seat.kind == PaneKind::Preview)
            .unwrap();
        assert!(preview_big.width > preview_w * 1.9);
        assert!(preview_big.height > preview_h * 1.9);
        for seat in &big.seats {
            assert!(seat.x >= 0.0 && seat.y >= 0.0);
            assert!(seat.x + seat.width <= 3840.01 && seat.y + seat.height <= 2120.01);
        }
    }

    #[test]
    fn a_folded_pane_gives_its_room_away_and_keeps_a_restore_strip() {
        let dock = default_dock();
        let mut layout = DockLayout::default();
        lay_out(
            &dock,
            (0.0, 0.0, 1920.0, 1040.0),
            &[PaneKind::Inspector],
            &mut layout,
        );
        assert!(
            layout
                .seats
                .iter()
                .all(|seat| seat.kind != PaneKind::Inspector)
        );
        let fold = layout
            .folds
            .iter()
            .find(|fold| fold.kind == PaneKind::Inspector)
            .expect("a restore strip");
        assert!(fold.columns && !fold.first);
        assert!((fold.width - FOLD_SIZE).abs() < 0.01);
        let preview = layout
            .seats
            .iter()
            .find(|seat| seat.kind == PaneKind::Preview)
            .unwrap();
        let without = {
            let mut plain = DockLayout::default();
            lay_out(&dock, (0.0, 0.0, 1920.0, 1040.0), &[], &mut plain);
            plain
                .seats
                .iter()
                .find(|seat| seat.kind == PaneKind::Preview)
                .unwrap()
                .width
        };
        assert!(preview.width > without + 100.0);
        assert!(layout.dividers.iter().any(|divider| !divider.shown));

        // Timeline folds to a strip along the bottom and the top row grows.
        let mut bottom = DockLayout::default();
        lay_out(
            &dock,
            (0.0, 0.0, 1920.0, 1040.0),
            &[PaneKind::Timeline],
            &mut bottom,
        );
        assert!(
            bottom
                .seats
                .iter()
                .all(|seat| seat.kind != PaneKind::Timeline)
        );
        let fold = bottom
            .folds
            .iter()
            .find(|fold| fold.kind == PaneKind::Timeline)
            .unwrap();
        assert!(!fold.columns && !fold.first);
        assert!((fold.height - FOLD_SIZE).abs() < 0.01);
        assert!(fold.y + fold.height <= 1040.01);
    }

    #[test]
    fn a_dock_keeps_its_ratios_and_folds_through_a_snapshot() {
        let dock = default_dock();
        let saved = dock.to_saved();
        let json = serde_json::to_string(&saved).unwrap();
        let read: SavedDock = serde_json::from_str(&json).unwrap();
        let restored = Dock::from_saved(&read).unwrap();
        assert_eq!(restored.to_saved(), saved);
        let path = restored.split_path(0).unwrap();
        assert_eq!(restored.fold_target(&path), Some(PaneKind::Timeline));
    }

    #[test]
    fn a_saved_dock_that_does_not_read_is_none() {
        let unknown = SavedDock::Split {
            columns: true,
            ratio: 0.5,
            first: Box::new(SavedDock::Pane("media".into())),
            second: Box::new(SavedDock::Pane("mixer".into())),
        };
        assert!(Dock::from_saved(&unknown).is_none());
        let nan = SavedDock::Split {
            columns: true,
            ratio: f32::NAN,
            first: Box::new(SavedDock::Pane("media".into())),
            second: Box::new(SavedDock::Pane("preview".into())),
        };
        assert!(Dock::from_saved(&nan).is_none());
    }

    #[test]
    fn a_squeezed_ratio_is_pulled_back() {
        let squeezed = SavedDock::Split {
            columns: false,
            ratio: 0.0,
            first: Box::new(SavedDock::Pane("preview".into())),
            second: Box::new(SavedDock::Pane("timeline".into())),
        };
        let Some(Dock::Split { ratio, .. }) = Dock::from_saved(&squeezed) else {
            panic!("a split reads as a split");
        };
        assert!(ratio >= 0.05);
    }

    #[test]
    fn workspace_presets_keep_every_view_and_fold_only_the_library_in_focus() {
        for preset in LayoutPreset::ALL {
            let wide = preset.wide_dock();
            for kind in [
                PaneKind::Media,
                PaneKind::Preview,
                PaneKind::Inspector,
                PaneKind::Timeline,
            ] {
                assert!(wide.contains(kind), "{preset:?} wide is missing {kind:?}");
            }
            let compact = preset.compact_dock();
            assert!(compact.contains(PaneKind::Preview));
            assert!(compact.contains(PaneKind::Timeline));
            assert_eq!(
                preset.folded_wide() == vec![PaneKind::Media],
                preset == LayoutPreset::Focus
            );
        }
    }

    #[test]
    fn workspace_presets_match_themselves_but_not_a_dragged_ratio() {
        for preset in LayoutPreset::ALL {
            let dock = preset.wide_dock();
            assert!(dock.matches_shape(&preset.wide_dock()));
            let mut dragged = preset.wide_dock();
            if let Dock::Split { ratio, .. } = &mut dragged {
                *ratio += 0.05;
            }
            assert!(!dragged.matches_shape(&preset.wide_dock()));
        }
    }
}
