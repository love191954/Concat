// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors

//! Professional trim tools: roll, slip, slide and rate stretch. Each step
//! is one ordinary document command, so it is undoable and works equally
//! from the keyboard, the clip menu and Copilot.

use super::*;

impl Studio {
    /// One frame of the active timeline, in timeline ticks.
    fn trim_frame(&self) -> TickDur {
        let rate = doc_view::rate(self.doc()).max(1.0);
        doc_view::dur(1.0 / rate)
    }

    /// Run one trim action on `focus` (or the selected clip): `roll-back`,
    /// `roll-forward`, `slip-back`, `slip-forward`, `slide-back`,
    /// `slide-forward`, `stretch-shorter`, `stretch-longer`.
    pub(crate) fn trim_step(&mut self, action: &str, focus: Option<ItemId>) {
        let Some(id) = focus.or_else(|| doc_view::parse::<ItemId>(&self.sole_selection()?)) else {
            self.notify("请先选中一个片段再使用专业修剪", true);
            return;
        };
        let Some(item) = doc_view::item(self.doc(), id).cloned() else {
            return;
        };
        if self.lane_locked(item.lane) {
            self.notify("轨道已锁定，无法修剪", true);
            return;
        }
        let frame = self.trim_frame();
        match action {
            "roll-back" => self.roll_selected(id, -frame),
            "roll-forward" => self.roll_selected(id, frame),
            "slip-back" => {
                let _ = self.apply(Command::SlipClip {
                    item: id,
                    delta: -frame,
                });
            }
            "slip-forward" => {
                let _ = self.apply(Command::SlipClip {
                    item: id,
                    delta: frame,
                });
            }
            "slide-back" => {
                let _ = self.apply(Command::SlideClip {
                    item: id,
                    delta: -frame,
                });
            }
            "slide-forward" => {
                let _ = self.apply(Command::SlideClip {
                    item: id,
                    delta: frame,
                });
            }
            "stretch-shorter" => {
                let _ = self.apply(Command::RateStretch {
                    item: id,
                    delta: -frame,
                    ripple: true,
                });
            }
            "stretch-longer" => {
                let _ = self.apply(Command::RateStretch {
                    item: id,
                    delta: frame,
                    ripple: true,
                });
            }
            _ => {}
        }
    }

    /// Roll the cut touching this clip: the tail cut when something follows
    /// it, otherwise the head cut with what comes before it.
    fn roll_selected(&mut self, id: ItemId, delta: TickDur) {
        let Some(item) = doc_view::item(self.doc(), id).cloned() else {
            return;
        };
        let end = item.start + item.len;
        let next = doc_view::on_lane(self.doc(), item.lane)
            .find(|(other, it)| *other != id && it.start == end)
            .map(|(other, _)| other);
        if let Some(right) = next {
            self.apply(Command::RollEdit {
                left: id,
                right: Some(right),
                delta,
            });
            return;
        }
        let prev = doc_view::on_lane(self.doc(), item.lane)
            .find(|(other, it)| *other != id && it.start + it.len == item.start)
            .map(|(other, _)| other);
        if let Some(left) = prev {
            self.apply(Command::RollEdit {
                left,
                right: Some(id),
                delta,
            });
            return;
        }
        self.notify("滚动编辑需要片段与相邻片段紧贴的剪接点", true);
    }

    /// Whether the clip has a neighbouring clip touching either end, so the
    /// menu can offer roll editing only where it has an effect.
    pub(crate) fn has_touching_neighbour(&self, id: ItemId) -> bool {
        let Some(item) = doc_view::item(self.doc(), id) else {
            return false;
        };
        let start = item.start;
        let end = start + item.len;
        doc_view::on_lane(self.doc(), item.lane)
            .any(|(other, it)| other != id && (it.start == end || it.start + it.len == start))
    }
}
