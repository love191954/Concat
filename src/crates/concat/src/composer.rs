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
static BANK: OnceLock<Vec<Combo>> = OnceLock::new();
fn parse(data: &str) -> Option<Vec<Combo>> {
    let recipes: Vec<Recipe> = serde_json::from_str(data.trim_start_matches('\u{feff}')).ok()?;
    if !(1..=64).contains(&recipes.len()) {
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
fn builtin() -> Vec<Combo> {
    parse(include_str!("composer.json")).expect("checked bundled recipes")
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
    bank()
        .iter()
        .position(|c| c.native(duration) == *m)
        .map_or(-2, |i| i as i32)
}
#[cfg(test)]
mod tests {
    use super::*;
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
