// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The viewers' shared menu in a panel: first its sections, then the lines
//! of the one opened, each marked while what it switches is on.
//!
//! Nothing is listed here. The sections, the lines and their marks are the
//! application's (`OffscreenViewer::menu`), so an entry added to the shared
//! table is in the terminal too. Everything is reached with the arrows,
//! Enter and Esc, or with a digit: a telephone's keyboard has those, and a
//! line fits its 40 columns.

use tuile_viewer::offscreen::MenuSection;

/// Where in the menu the panel is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Level {
    Sections,
    /// The lines of the section of this index.
    Lines(usize),
}

/// What a line of the panel asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Picked {
    /// Opens the section of this index.
    Open(usize),
    /// Does the entry of this id (`OffscreenViewer::choose`).
    Choose(usize),
    /// Nothing: the line only says something, or there is none.
    Nothing,
}

/// What the line `index` of the panel asks for.
pub(crate) fn picked(menu: &[MenuSection], level: Level, index: usize) -> Picked {
    match level {
        Level::Sections if index < menu.len() => Picked::Open(index),
        Level::Sections => Picked::Nothing,
        Level::Lines(section) => menu
            .get(section)
            .and_then(|section| section.lines.get(index)?.id)
            .map_or(Picked::Nothing, Picked::Choose),
    }
}

/// The panel's title: what it lists and the keys.
pub(crate) fn title(menu: &[MenuSection], level: Level) -> String {
    match level {
        Level::Sections => "options · Enter open, Esc out".to_owned(),
        Level::Lines(section) => {
            let name = menu.get(section).map_or("", |section| section.title);
            format!("{name} · Enter set, Esc back")
        }
    }
}

/// The panel's lines, as the picker takes them.
pub(crate) fn items(menu: &[MenuSection], level: Level) -> Vec<(String, String)> {
    let plain = |title: &str| (title.to_owned(), String::new());
    match level {
        Level::Sections => menu.iter().map(|section| plain(section.title)).collect(),
        Level::Lines(section) => menu.get(section).map_or_else(Vec::new, |section| {
            section
                .lines
                .iter()
                .map(|line| plain(&line.title))
                .collect()
        }),
    }
}

/// The lines marked: those whose switch is on.
pub(crate) fn marked(menu: &[MenuSection], level: Level) -> Vec<usize> {
    let Level::Lines(section) = level else {
        return Vec::new();
    };
    let lines = menu.get(section).map_or(&[][..], |section| &section.lines);
    (0..lines.len())
        .filter(|&n| lines[n].checked == Some(true))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chrome::{picker_lines, Picker};
    use tuile_viewer::offscreen::{default_menu, ImageryChoice, TilesetChoice};

    fn menu() -> Vec<MenuSection> {
        let mut dead = ImageryChoice::new("dead", "Dead", 2, "");
        dead.note = Some("not served".to_owned());
        let layers = [ImageryChoice::new("one", "One", 1, ""), dead];
        default_menu(&layers, &[TilesetChoice::new("Mesh", 7)], &[])
    }

    fn drawn(menu: &[MenuSection], level: Level, cursor: usize, rows: u16) -> Vec<(String, bool)> {
        let picker = Picker {
            title: &title(menu, level),
            items: &items(menu, level),
            marked: &marked(menu, level),
            cursor,
            numbered: true,
        };
        picker_lines(&picker, 40, rows)
    }

    /// **Forty columns are enough**: at every place of the menu, with the
    /// panel scrolled or not, no title of the shared table is cut, nor the
    /// keys that lead out.
    #[test]
    fn every_line_is_whole_in_forty_columns() {
        let menu = menu();
        let levels = (0..menu.len()).map(Level::Lines).chain([Level::Sections]);
        for level in levels {
            let names = items(&menu, level);
            for (n, (name, _)) in names.iter().enumerate() {
                let lines = drawn(&menu, level, n, 5);
                let hot = lines.iter().find(|(_, hot)| *hot).expect("the cursor");
                assert!(hot.0.ends_with(name.as_str()), "{name}: {hot:?}");
                assert!(lines[0].0.contains("Esc"), "{lines:?}");
                assert!(!lines[0].0.contains('(') || lines[0].0.ends_with(')'));
            }
        }
    }

    /// A switch that is on is marked on its line and nowhere else, and a
    /// line that only says something asks for nothing.
    #[test]
    fn marks_are_the_switches_and_notes_do_nothing() {
        let mut menu = menu();
        let level = Level::Lines(0);
        assert_eq!(menu[0].title, "View");
        assert_eq!(menu[0].lines[0].title, "Lighting");
        assert!(!marked(&menu, level).contains(&0), "off by default");
        menu[0].lines[0].checked = Some(true);
        assert!(marked(&menu, level).contains(&0));
        assert!(drawn(&menu, level, 1, 5)[1].0.starts_with("* 1 Lighting"));
        let imagery = menu.iter().position(|s| s.title == "Imagery").expect("one");
        let note = menu[imagery].lines.iter().position(|l| l.id.is_none());
        let note = note.expect("the layer that is not served");
        assert_eq!(picked(&menu, Level::Lines(imagery), note), Picked::Nothing);
        assert_eq!(picked(&menu, Level::Sections, 99), Picked::Nothing);
    }
}
