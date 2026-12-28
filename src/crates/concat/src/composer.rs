// SPDX-License-Identifier: AGPL-3.0-or-later
//! Composer packs are data only. Documents retain ordinary native motion, never pack IDs.
use crate::doc_view;
use concat_core::motion::{Cycle, Looping, Motion, Move, Moving};
use concat_doc::model;
use serde::Deserialize;
use std::{path::Path, sync::OnceLock};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Recipe {
    name: String,
    enter: (String, f64),
    exit: (String, f64),
    cycle: Option<(String, f64, f64)>,
}
pub(crate) struct Combo {
    pub name: String,
    pub motion: Motion,
}
/// A monitor-only audition. Neither the document nor its flattened cache is edited.
pub(crate) struct Trial {
    pub id: String,
    pub index: usize,
    pub began: std::time::Instant,
    pub time: f32,
    pub motion: Option<Motion>,
    /// A monitor-only flattened timeline for previewing a transition or a
    /// spring without editing the document.
    pub scratch_clips: Option<std::sync::Arc<Vec<concat_export::ExportClip>>>,
    /// The span to loop over for a scratch preview, in timeline seconds.
    pub span: Option<(f32, f32)>,
}

type Clips = std::sync::Arc<Vec<concat_export::ExportClip>>;

pub(crate) struct TrialCache {
    original: Clips,
    id: String,
    preset: usize,
    rendered: Clips,
}

impl TrialCache {
    pub(crate) fn frame(cache: &mut Option<Self>, original: Clips, trial: &Trial) -> Clips {
        if let Some(old) = cache.as_ref()
            && old.preset == trial.index
            && old.id == trial.id
            && std::sync::Arc::ptr_eq(&old.original, &original)
        {
            return old.rendered.clone();
        }
        let mut changed = original.as_ref().clone();
        for clip in &mut changed {
            if clip.item_id.as_deref() == Some(trial.id.as_str())
                && let Some(motion) = &trial.motion
            {
                clip.motion = Some(*motion);
            }
        }
        let rendered = std::sync::Arc::new(changed);
        *cache = Some(Self {
            original,
            id: trial.id.clone(),
            preset: trial.index,
            rendered: rendered.clone(),
        });
        rendered
    }
}

pub(crate) fn trial_time(start: f64, duration: f64, elapsed: f64) -> f32 {
    // On long takes show both ends rather than making the editor wait for the exit.
    let span = duration.clamp(0.001, 6.0);
    let t = elapsed.rem_euclid(span);
    let local = if t < 3.0 { t } else { duration - span + t };
    (start + local) as f32
}

static BANK: OnceLock<Vec<Combo>> = OnceLock::new();
fn parse_limit(data: &str, limit: usize) -> Option<Vec<Combo>> {
    let recipes: Vec<Recipe> = serde_json::from_str(data.trim_start_matches('\u{feff}')).ok()?;
    if !(1..=limit).contains(&recipes.len()) {
        return None;
    }
    let moving = |(name, t): (String, f64)| {
        if !(0.05..=5.).contains(&t) {
            return None;
        }
        Some(Moving {
            kind: Move::parse(&name)?,
            seconds: t,
        })
    };
    let mut bank = Vec::<Combo>::new();
    for r in recipes {
        let name = r.name.trim().to_owned();
        if name.is_empty()
            || name.chars().count() > 24
            || name.chars().any(char::is_control)
            || bank.iter().any(|c| c.name == name)
        {
            return None;
        }
        let cycle = match r.cycle {
            Some((kind, seconds, amount))
                if (0.05..=10.).contains(&seconds) && (0.0..=2.).contains(&amount) =>
            {
                Some(Looping {
                    kind: Cycle::parse(&kind)?,
                    seconds,
                    amount,
                })
            }
            Some(_) => return None,
            None => None,
        };
        bank.push(Combo {
            name,
            motion: Motion {
                enter: Some(moving(r.enter)?),
                exit: Some(moving(r.exit)?),
                cycle,
            },
        });
    }
    Some(bank)
}
fn parse(data: &str) -> Option<Vec<Combo>> {
    parse_limit(data, 64)
}
const BUILTINS: usize = 128;
fn builtin() -> Vec<Combo> {
    parse_limit(include_str!("composer.json"), BUILTINS).expect("checked bundled recipes")
}
pub(crate) fn load(config: &Path, safe: bool) -> bool {
    let mut bank = builtin();
    let path = config.join("composer.json");
    let mut valid = true;
    if !safe && path.exists() {
        let extra = std::fs::metadata(&path)
            .ok()
            .filter(|m| m.is_file() && m.len() <= 65536)
            .and_then(|_| std::fs::read_to_string(path).ok())
            .and_then(|s| parse(&s));
        match extra {
            Some(rows) if !rows.iter().any(|r| bank.iter().any(|c| c.name == r.name)) => {
                bank.extend(rows)
            }
            _ => valid = false,
        }
    }
    let _ = BANK.set(bank);
    valid
}
pub(crate) fn bank() -> &'static [Combo] {
    BANK.get_or_init(builtin)
}
impl Combo {
    pub fn fit(&self, duration: f64) -> Motion {
        let mut m = self.motion;
        let sum = m.enter.map_or(0., |a| a.seconds) + m.exit.map_or(0., |a| a.seconds);
        let factor = (duration * 0.85 / sum).min(1.);
        for a in [&mut m.enter, &mut m.exit].into_iter().flatten() {
            a.seconds *= factor;
        }
        m
    }
    fn native(&self, duration: f64) -> model::Motion {
        let m = self.fit(duration);
        let step = |a: Moving| model::Move {
            name: a.kind.name().into(),
            len: doc_view::len(a.seconds),
        };
        model::Motion {
            enter: m.enter.map(step),
            exit: m.exit.map(step),
            repeat: m.cycle.map(|c| model::Loop {
                name: c.kind.name().into(),
                lap: doc_view::len(c.seconds),
                amount: c.amount,
            }),
        }
    }
}
pub(crate) fn apply(target: &mut model::Motion, idx: i32, duration: f64) {
    if idx == -1 {
        *target = Default::default()
    } else if let Some(c) = bank().get(idx as usize) {
        *target = c.native(duration)
    }
}
pub(crate) fn current(m: &model::Motion, duration: f64) -> i32 {
    if m == &model::Motion::default() {
        return -1;
    }
    let Some(enter) = &m.enter else { return -2 };
    let Some(exit) = &m.exit else { return -2 };
    bank()
        .iter()
        .position(|c| {
            c.motion.enter.is_some_and(|a| a.kind.name() == enter.name)
                && c.motion.exit.is_some_and(|a| a.kind.name() == exit.name)
                && c.native(duration) == *m
        })
        .map_or(-2, |i| i as i32)
}
fn category(kind: Move) -> i32 {
    match kind {
        Move::SlideLeft | Move::SlideRight | Move::SlideUp | Move::SlideDown => 1,
        Move::ZoomIn | Move::ZoomOut => 2,
        Move::Pop
        | Move::Squash
        | Move::Drop
        | Move::Rise
        | Move::SpringSoft
        | Move::SpringBounce
        | Move::SpringTight
        | Move::SpringSlide => 3,
        Move::Spin | Move::Flip | Move::Swing => 4,
        Move::Fade => 5,
    }
}
pub fn matches(group: i32, query: &str, starred: impl Fn(usize) -> bool) -> Vec<i32> {
    let q = query.trim().to_lowercase();
    bank()
        .iter()
        .enumerate()
        .filter_map(|(i, c)| {
            let m = c.motion;
            let enter = m.enter?;
            let exit = m.exit?;
            let cycle = m.cycle.map(|a| a.kind.name()).unwrap_or("");
            let show = match group {
                0 => true,
                6 => m.cycle.is_some(),
                7 => starred(i),
                8 => i >= BUILTINS,
                9 => {
                    enter.kind.name().starts_with("spring-")
                        || exit.kind.name().starts_with("spring-")
                }
                10 => matches!(
                    cycle,
                    "dolly"
                        | "pan"
                        | "tilt"
                        | "handheld"
                        | "orbit"
                        | "inertia"
                        | "parallax-near"
                        | "parallax-far"
                ),
                g => category(enter.kind) == g,
            };
            (show
                && (q.is_empty()
                    || c.name.to_lowercase().contains(&q)
                    || enter.kind.name().contains(&q)
                    || exit.kind.name().contains(&q)
                    || cycle.contains(&q)))
            .then_some(i as i32)
        })
        .collect()
}
pub fn toggle(stars: &mut Vec<String>, index: i32) {
    if let Some(c) = bank().get(index as usize) {
        if let Some(pos) = stars.iter().position(|n| *n == c.name) {
            stars.remove(pos);
        } else {
            stars.push(c.name.clone())
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn trial_only_changes_selected_render_layers_and_reuses_frames() {
        use std::sync::Arc;
        let clip = |name: &str| {
            let mut c = concat_export::ExportClip::blank(concat_export::ClipKind::Video, 0., 4., 0);
            c.item_id = Some(name.to_string());
            c
        };
        let original = Arc::new(vec![clip("a"), clip("b"), clip("a")]);
        let mut trial = Trial {
            id: "a".into(),
            index: 0,
            began: std::time::Instant::now(),
            time: 0.,
            motion: Some(bank()[0].fit(4.)),
            scratch_clips: None,
            span: None,
        };
        let mut cache = None;
        let first = TrialCache::frame(&mut cache, original.clone(), &trial);
        assert!(original.iter().all(|c| c.motion.is_none()));
        assert!(first[0].motion.is_some() && first[2].motion.is_some());
        assert_eq!(first[1], original[1]);
        let next = TrialCache::frame(&mut cache, original.clone(), &trial);
        assert!(Arc::ptr_eq(&first, &next));
        trial.id = "b".into();
        let switched = TrialCache::frame(&mut cache, original.clone(), &trial);
        assert!(switched[0].motion.is_none() && switched[1].motion.is_some());
        let new_doc = Arc::new(vec![clip("b")]);
        assert_eq!(TrialCache::frame(&mut cache, new_doc, &trial).len(), 1);
    }

    #[test]
    fn audition_loops_inside_clip_and_samples_the_exit() {
        assert_eq!(trial_time(10., 2., 2.5), 10.5);
        assert_eq!(trial_time(10., 60., 2.), 12.);
        assert_eq!(trial_time(10., 60., 3.), 67.);
        assert_eq!(trial_time(10., 60., 6.), 10.);
    }

    #[test]
    fn round_trip_and_clear() {
        for (i, c) in bank().iter().enumerate() {
            let mut m = model::Motion::default();
            apply(&mut m, i as i32, 3.);
            assert_eq!(current(&m, 3.), i as i32);
            assert_eq!(m, c.native(3.));
            apply(&mut m, -1, 3.);
            assert_eq!(current(&m, 3.), -1);
        }
    }
    #[test]
    fn short_clip_and_custom_edits() {
        let m = bank()[0].fit(0.1);
        assert!(m.enter.unwrap().seconds + m.exit.unwrap().seconds < 0.1);
        let mut custom = bank()[0].native(2.);
        custom.exit = None;
        assert_eq!(current(&custom, 2.), -2);
    }
    #[test]
    fn catalogue_filters_keep_original_indices() {
        assert_eq!(builtin().len(), BUILTINS);
        let find = |g, q| matches(g, q, |i| i == 99);
        assert_eq!(find(7, ""), vec![99]);
        assert_eq!(find(1, "左滑淡退"), vec![12]);
        assert_eq!(find(6, " FLICKER "), vec![96]);
        assert!(find(8, "").is_empty());
        assert_eq!((1..=5).map(|g| find(g, "").len()).sum::<usize>(), BUILTINS);
        assert_eq!(find(9, "").len(), 13);
        assert_eq!(find(10, "").len(), 16);
        assert_eq!(find(10, "HANDHELD"), vec![119, 120, 121]);
        let mut stars = vec![];
        toggle(&mut stars, 99);
        assert_eq!(stars, vec!["持续旋转"]);
        toggle(&mut stars, 99);
        assert!(stars.is_empty());
        assert!(parse(include_str!("composer.json")).is_none());
    }
    #[test]
    fn rejects_invalid_packs() {
        let data = r#"[{"name":"测试","enter":["fade",0.3],"exit":["pop",0.5]}]"#;
        assert!(parse(data).is_some());
        for bad in [
            "[]",
            "invalid",
            &data.replace("fade", "unknown"),
            &data.replace("0.3", "-1"),
        ] {
            assert!(parse(bad).is_none())
        }
    }
}
