// SPDX-License-Identifier: AGPL-3.0-or-later
//! The font picker's four views. Coverage is measured without fallback fonts.
use super::*;
use std::cell::Cell;

#[derive(Default)]
pub struct FontIndex {
    pub tab: i32,
    // Keep arrow navigation stable while each pick updates usage statistics.
    common_order: Option<Vec<(String, u32)>>,
    system: Option<HashSet<String>>,
    own: HashSet<String>,
    files: Cell<Option<u64>>,
    pending: Cell<bool>,
    pub revision: u64,
}

fn covers_han(fonts: &concat_text::Fonts, family: &str) -> bool {
    fonts.missing(family, 400, "中文天地人山水日").len() <= 2
}

pub(crate) fn system_catalogue() -> (Vec<String>, HashSet<String>) {
    let fonts = concat_text::Fonts::new();
    let families = fonts.families();
    let han = families
        .iter()
        .filter(|f| covers_han(&fonts, f))
        .map(|f| f.to_ascii_lowercase())
        .collect();
    (families, han)
}

fn rank(history: &mut Vec<(String, u32)>, family: &str) {
    let count = history
        .iter()
        .position(|(f, _)| f.eq_ignore_ascii_case(family))
        .map_or(1, |i| history.remove(i).1.saturating_add(1));
    history.insert(0, (family.to_string(), count));
    history.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
}

fn toggle(stars: &mut Vec<String>, family: &str) {
    if let Some(i) = stars.iter().position(|f| f.eq_ignore_ascii_case(family)) {
        stars.remove(i);
    } else {
        stars.insert(0, family.to_string());
    }
}

impl FontIndex {
    pub fn refresh_order(&mut self, prefs: &Preferences) {
        self.common_order = (self.tab == 2).then(|| prefs.font_frequency.clone());
        self.revision += 1;
    }

    fn rows(&self, families: &[String], prefs: &Preferences, query: &str) -> Vec<FontChoice> {
        let query = query.trim().to_lowercase();
        let mut found = Vec::new();
        for family in families {
            if !query.is_empty() && !family.to_lowercase().contains(&query) {
                continue;
            }
            let key = family.to_ascii_lowercase();
            let chinese =
                self.system.as_ref().is_some_and(|s| s.contains(&key)) || self.own.contains(&key);
            let star = prefs
                .font_stars
                .iter()
                .position(|f| f.eq_ignore_ascii_case(family));
            let order = match self.tab {
                0 if chinese => 0,
                1 if !chinese => 0,
                2 => match self
                    .common_order
                    .as_ref()
                    .unwrap_or(&prefs.font_frequency)
                    .iter()
                    .position(|(f, _)| f.eq_ignore_ascii_case(family))
                {
                    Some(i) => i,
                    None => continue,
                },
                3 => match star {
                    Some(i) => i,
                    None => continue,
                },
                _ => continue,
            };
            found.push((
                order,
                FontChoice {
                    family: family.as_str().into(),
                    starred: star.is_some(),
                },
            ));
        }
        found.sort_by_key(|(i, _)| *i);
        found.into_iter().map(|(_, r)| r).collect()
    }
}

impl Studio {
    pub fn accept_system_fonts(&mut self, (families, han): (Vec<String>, HashSet<String>)) {
        self.font_index.system = Some(han);
        self.font_index.revision += 1;
        self.system_fonts_known(families);
    }

    pub(super) fn update_font_files(&self, key: u64) {
        let index = &self.font_index;
        if index.files.replace(Some(key)) == Some(key) {
            return;
        }
        let files: HashSet<_> = self
            .installed_fonts
            .iter()
            .map(|(_, p)| p.clone())
            .chain(self.doc().fonts.iter().map(|f| f.path.clone()))
            .collect();
        index.pending.set(!files.is_empty());
        if files.is_empty() {
            return;
        }
        crate::host::spawn(
            move || {
                let mut fonts = concat_text::Fonts::bundled();
                for path in files {
                    fonts.add_file(std::path::Path::new(&path));
                }
                fonts
                    .families()
                    .into_iter()
                    .filter(|f| covers_han(&fonts, f))
                    .map(|f| f.to_ascii_lowercase())
                    .collect::<HashSet<_>>()
            },
            move |s, _, _, han| {
                if s.font_index.files.get() == Some(key) {
                    s.font_index.pending.set(false);
                    s.font_index.own = han;
                    s.font_index.revision += 1;
                }
            },
        );
    }

    pub(super) fn publish_font_picker(&self, app: &App, models: &Models, families: &[String]) {
        let ui = app.global::<FontSearch>();
        ui.set_category(self.font_index.tab);
        ui.set_loading(self.font_index.system.is_none() || self.font_index.pending.get());
        ui.set_filtering(!self.font_query.trim().is_empty());
        sync(
            &models.font_matches,
            self.font_index
                .rows(families, &self.prefs, &self.font_query),
        );
    }

    pub fn refresh_font_order(&mut self) {
        self.font_index.refresh_order(&self.prefs);
    }

    pub fn font_preference(&mut self, family: &str, star: bool) {
        if family.trim().is_empty() {
            return;
        }
        let before = self.prefs.clone();
        if star {
            toggle(&mut self.prefs.font_stars, family)
        } else {
            rank(&mut self.prefs.font_frequency, family)
        }
        if !self.prefs.save_checked(&self.host.dirs) {
            self.prefs = before;
            self.notify("字体偏好保存失败，请检查设置目录是否可写", true);
            return;
        }
        self.font_index.revision += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn four_categories_search_and_saves() {
        let mut prefs: Preferences = serde_json::from_str("{}").unwrap();
        let families = ["Microsoft YaHei", "Arial", "ไทย"].map(str::to_owned);
        let mut index = FontIndex {
            system: Some(HashSet::from(["microsoft yahei".to_owned()])),
            ..Default::default()
        };
        assert_eq!(
            index.rows(&families, &prefs, "YAHEI")[0].family.as_str(),
            "Microsoft YaHei"
        );
        index.tab = 1;
        assert_eq!(index.rows(&families, &prefs, "").len(), 2);
        index.tab = 2;
        assert!(index.rows(&families, &prefs, "").is_empty());
        for name in ["Arial", "arial", "Microsoft YaHei"] {
            rank(&mut prefs.font_frequency, name);
        }
        toggle(&mut prefs.font_stars, "Arial");
        let prefs_json = serde_json::to_string(&prefs).unwrap();
        let mut prefs: Preferences = serde_json::from_str(&prefs_json).unwrap();
        let rows = index.rows(&families, &prefs, "");
        assert_eq!(rows.len(), 2);
        assert!(rows[0].starred);
        assert_eq!(rows[0].family.as_str(), "Arial");
        index.tab = 3;
        assert_eq!(index.rows(&families, &prefs, "").len(), 1);
        toggle(&mut prefs.font_stars, "ARIAL");
        assert!(index.rows(&families, &prefs, "").is_empty());
        assert_eq!(prefs.font_frequency[0].1, 2);
    }
    #[test]
    fn browsing_common_fonts_keeps_order_until_reopened() {
        let mut prefs: Preferences = serde_json::from_str("{}").unwrap();
        let families = ["Arial", "SimSun"].map(str::to_owned);
        let mut index = FontIndex {
            tab: 2,
            ..Default::default()
        };
        rank(&mut prefs.font_frequency, "Arial");
        rank(&mut prefs.font_frequency, "SimSun");
        index.refresh_order(&prefs);
        rank(&mut prefs.font_frequency, "Arial");
        assert_eq!(
            index.rows(&families, &prefs, "")[0].family.as_str(),
            "SimSun"
        );
        index.refresh_order(&prefs);
        assert_eq!(
            index.rows(&families, &prefs, "")[0].family.as_str(),
            "Arial"
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_font_coverage() {
        let (families, han) = system_catalogue();
        println!("families {} han {}", families.len(), han.len());
        for family in ["Microsoft YaHei", "SimSun", "Arial", "Segoe UI"] {
            if families.iter().any(|f| f == family) {
                let chinese = han.contains(&family.to_ascii_lowercase());
                println!("{family} {chinese}");
                assert_eq!(chinese, matches!(family, "Microsoft YaHei" | "SimSun"));
            }
        }
    }
}
