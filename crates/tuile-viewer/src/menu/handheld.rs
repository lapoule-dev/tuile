// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The menu on a phone and in a terminal: the desktop's menu bar and the
//! page's, from the same table ([`super::layout`]) — opened from a button in
//! the safe area's top right corner and drawn by the system's own menus, or
//! by a key, as text (`tuile-terminal`, through `crate::offscreen`).
//!
//! What is here is what they share: which entries a shell leaves
//! out ([`left_out`]), the lines each section shows and their check marks
//! ([`Table`]), and what a chosen line does — the same [`Ask`], read against
//! the state as last published, on the same queue as everything else. The
//! button and the menu itself are the system's: `UIButton` and `UIMenu` in
//! `crate::desktop`, a button and dialogs in the activity on Android.

use super::{layout, Ask, Entry, State};
use crate::embed::{ImageryChoice, TilesetChoice};
use crate::steer::Command;

/// The shells the menu is drawn on by this module.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) enum Shell {
    Ios,
    Android,
    Terminal,
}

impl Shell {
    /// The one this build is for.
    #[cfg(any(all(target_os = "ios", feature = "application"), target_os = "android"))]
    pub(crate) const HERE: Self = if cfg!(target_os = "android") {
        Self::Android
    } else {
        Self::Ios
    };
}

/// Why `shell`'s menu leaves `ask` out, or `None`: it is in the menu.
///
/// One rule: **an entry is left out when the system it would act through is
/// not there**, so that choosing it could only fail. Everything else of the
/// table is there, whatever it is called; a new entry is there by
/// default, and leaving one out takes a line here and one in the test.
pub(crate) fn left_out(ask: &Ask, shell: Shell) -> Option<&'static str> {
    /// The application's own directory on Android is closed to the person
    /// and to every other application.
    const NO_FILE: &str = "the file would land where nobody can open it";
    match (shell, ask) {
        (Shell::Ios, _) => None,
        (Shell::Android, Ask::Do(Command::Here)) => {
            Some("the viewer has no location service on this system")
        }
        (Shell::Android, Ask::Do(Command::Snapshot) | Ask::ToggleRecording) => Some(NO_FILE),
        (Shell::Android, _) => None,
        (Shell::Terminal, Ask::Do(Command::Here)) => {
            Some("the machine drawing is not where the person is")
        }
        (
            Shell::Terminal,
            Ask::ToggleBudgetWindowCumulative
            | Ask::ToggleBudgetWindowIssues
            | Ask::ToggleBudgetWindowReservoir
            | Ask::Do(Command::BudgetWindow(_)),
        ) => Some("a view of the budget's drawn window; a terminal has its figures as text"),
        (Shell::Terminal, _) => None,
    }
}

/// One line of a section, as the system's menu shows it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Line {
    Item {
        title: String,
        /// What to hand back to [`Table::choose`].
        id: usize,
        /// `None` for an action, which has no check mark.
        checked: Option<bool>,
    },
    /// Between two groups; never first, last or doubled.
    Separator,
    /// Greyed: it cannot be chosen.
    Note { title: String },
}

/// One of the menu's sections, by its title.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Section {
    pub title: &'static str,
    pub lines: Vec<Line>,
}

/// The menu of a phone: the shared table without what the phone leaves out,
/// and the state its check marks last showed.
pub(crate) struct Table {
    sections: Vec<(&'static str, Vec<Entry>)>,
    layers: usize,
    shown: Option<State>,
}

impl Table {
    pub(crate) fn new(
        layers: &[ImageryChoice],
        tilesets: &[TilesetChoice],
        surveys: &[crate::embed::SurveyChoice],
        shell: Shell,
    ) -> Self {
        let sections = layout(layers, tilesets, surveys)
            .into_iter()
            .map(|(title, entries)| (title, kept(entries, shell)))
            .filter(|(_, entries)| !entries.is_empty())
            .collect();
        Self {
            sections,
            layers: layers.len(),
            shown: None,
        }
    }

    /// The menu to show in `now` when it is not the one shown already: a
    /// check mark moved, wherever the change came from.
    #[cfg_attr(feature = "offscreen", allow(dead_code))]
    pub(crate) fn changed(&mut self, now: State) -> Option<Vec<Section>> {
        let now = now.marked();
        if self.shown == Some(now) {
            return None;
        }
        self.shown = Some(now);
        Some(self.sections(&now))
    }

    pub(crate) fn sections(&self, now: &State) -> Vec<Section> {
        let mut id = 0;
        self.sections
            .iter()
            .map(|(title, entries)| Section {
                title,
                lines: entries
                    .iter()
                    .map(|entry| {
                        let line = line(entry, id, now);
                        id += 1;
                        line
                    })
                    .collect(),
            })
            .collect()
    }

    /// What the line `id` asks for, in `now`; `None` when it asks nothing.
    pub(crate) fn command(&self, id: usize, now: &State) -> Option<Command> {
        let mut entries = self.sections.iter().flat_map(|(_, entries)| entries);
        match entries.nth(id)? {
            Entry::Item { ask, .. } => Some(ask.command(now)),
            Entry::Separator | Entry::Note { .. } => None,
        }
    }

    /// The person chose the line `id`: its command, against the state as last
    /// published, on the queue the loop drains.
    #[cfg_attr(any(test, feature = "offscreen"), allow(dead_code))]
    pub(crate) fn choose(&self, id: usize) {
        let now = crate::snapshot::current()
            .map(|snapshot| State::of(&snapshot, self.layers))
            .unwrap_or_default();
        if let Some(command) = self.command(id, &now) {
            crate::desktop::queue(crate::steer::Request::Do(command));
        }
    }
}

/// `entries` without what `shell` leaves out, nor the separators that leaves
/// with nothing to separate.
fn kept(entries: Vec<Entry>, shell: Shell) -> Vec<Entry> {
    let mut kept: Vec<Entry> = Vec::with_capacity(entries.len());
    for entry in entries {
        let drop = match &entry {
            Entry::Item { ask, .. } => left_out(ask, shell).is_some(),
            Entry::Separator => matches!(kept.last(), None | Some(Entry::Separator)),
            Entry::Note { .. } => false,
        };
        if !drop {
            kept.push(entry);
        }
    }
    if kept.last() == Some(&Entry::Separator) {
        kept.pop();
    }
    kept
}

fn line(entry: &Entry, id: usize, now: &State) -> Line {
    match entry {
        Entry::Item { title, ask, .. } => Line::Item {
            title: title.clone(),
            id,
            checked: ask.checked(now),
        },
        Entry::Separator => Line::Separator,
        Entry::Note { title } => Line::Note {
            title: title.clone(),
        },
    }
}

/// The menu as the text the Android activity reads, a line each: `#title` a
/// section, `-` a separator, `!title` a note, and an item `a<id>` (an
/// action), `0<id>` or `1<id>` (off, on), a tab, and its title.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn as_text(sections: &[Section]) -> String {
    // A name comes from the host: a line of its own would be a line of ours.
    let plain = |title: &str| title.replace(['\n', '\r', '\t'], " ");
    let mut out = String::new();
    for section in sections {
        out.push_str(&format!("#{}\n", section.title));
        for line in &section.lines {
            let line = match line {
                Line::Separator => "-".to_owned(),
                Line::Note { title } => format!("!{}", plain(title)),
                Line::Item { title, id, checked } => {
                    let mark = match checked {
                        None => 'a',
                        Some(false) => '0',
                        Some(true) => '1',
                    };
                    format!("{mark}{id}\t{}", plain(title))
                }
            };
            out.push_str(&line);
            out.push('\n');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHELLS: [Shell; 3] = [Shell::Ios, Shell::Android, Shell::Terminal];

    fn layers() -> Vec<ImageryChoice> {
        let mut dead = ImageryChoice::new("dead", "Dead", 2, "");
        dead.note = Some("no longer\nserved".to_owned());
        vec![ImageryChoice::new("one", "One", 1, ""), dead]
    }

    fn tilesets() -> Vec<TilesetChoice> {
        vec![
            TilesetChoice::new("Mesh", 7),
            TilesetChoice::new("Trees", 8),
        ]
    }

    fn items(sections: &[Section]) -> Vec<(String, usize, Option<bool>)> {
        let lines = sections.iter().flat_map(|section| &section.lines);
        lines
            .filter_map(|line| match line {
                Line::Item { title, id, checked } => Some((title.clone(), *id, *checked)),
                Line::Separator | Line::Note { .. } => None,
            })
            .collect()
    }

    /// **Every entry of the shared table is on every phone, or is one of the
    /// exceptions stated here**, each with its reason in [`left_out`].
    #[test]
    fn every_entry_is_on_every_phone_or_is_a_stated_exception() {
        let stated = [
            (Shell::Android, "Centre on Current Location"),
            (Shell::Android, "Record Session"),
            (Shell::Android, "Save Snapshot"),
            (Shell::Terminal, "Budget Window: Cumulative"),
            (Shell::Terminal, "Budget Window: Levels With an Issue"),
            (Shell::Terminal, "Budget Window: Preload Reservoir"),
            (Shell::Terminal, "Budget Window: Sum From Now"),
            (Shell::Terminal, "Centre on Current Location"),
        ];
        for shell in SHELLS {
            let menu = Table::new(&layers(), &tilesets(), &[], shell).sections(&State::default());
            let shown: Vec<String> = items(&menu).into_iter().map(|(title, ..)| title).collect();
            let mut missing: Vec<String> = Vec::new();
            for (_, entries) in layout(&layers(), &tilesets(), &[]) {
                for entry in entries {
                    if let Entry::Item { title, ask, .. } = entry {
                        let reason = left_out(&ask, shell);
                        assert_eq!(
                            reason.is_none(),
                            shown.contains(&title),
                            "{shell:?}: {title}"
                        );
                        assert!(reason.is_none_or(|why| !why.is_empty()));
                        if reason.is_some() {
                            missing.push(title);
                        }
                    }
                }
            }
            missing.sort();
            let expected = stated.iter().filter(|(on, _)| *on == shell);
            let expected: Vec<&str> = expected.map(|(_, title)| *title).collect();
            assert_eq!(missing, expected, "{shell:?}");
        }
    }

    /// A line chosen is the command its title says: no line answers for its
    /// neighbour, on the phone that leaves some out as on the other.
    #[test]
    fn a_line_chosen_does_what_the_table_says_of_its_title() {
        let now = State {
            layers: 2,
            ..State::default()
        };
        for shell in SHELLS {
            let table = Table::new(&layers(), &tilesets(), &[], shell);
            for (title, id, _) in items(&table.sections(&now)) {
                let asked = layout(&layers(), &tilesets(), &[])
                    .into_iter()
                    .flat_map(|(_, entries)| entries)
                    .find_map(|entry| match entry {
                        Entry::Item { title: t, ask, .. } if t == title => Some(ask),
                        _ => None,
                    })
                    .expect("the table's title");
                assert_eq!(
                    table.command(id, &now),
                    Some(asked.command(&now)),
                    "{title}"
                );
            }
            assert_eq!(table.command(usize::MAX, &now), None);
        }
    }

    /// The marks follow the published state, whatever changed it, and the
    /// system's menu is made again only when one moved: never for the clock.
    #[test]
    fn the_check_marks_follow_the_state_and_nothing_else() {
        let mut table = Table::new(&layers(), &tilesets(), &[], Shell::Ios);
        let mark = |menu: &[Section], name: &str| {
            let found = items(menu).into_iter().find(|(title, ..)| title == name);
            found.expect("the item").2
        };
        let dark = State::default();
        let first = table.changed(dark).expect("the first menu");
        assert_eq!(mark(&first, "Lighting"), Some(false));
        assert_eq!(mark(&first, "Trees"), Some(false));
        assert_eq!(mark(&first, "North Up"), None);
        let mut later = dark;
        later.clock.instant += 10.0;
        assert_eq!(table.changed(later), None);
        let lit = State {
            lit: true,
            tilesets: 0b10,
            ..later
        };
        let menu = table.changed(lit).expect("a mark moved");
        assert_eq!(mark(&menu, "Lighting"), Some(true));
        assert_eq!(mark(&menu, "Trees"), Some(true));
        assert_eq!(mark(&menu, "Mesh"), Some(false));
        assert_eq!(table.changed(lit), None);
    }

    /// A layer that cannot be drawn is a greyed line, and no section starts,
    /// ends or stutters on a separator.
    #[test]
    fn notes_are_greyed_and_separators_separate() {
        for shell in SHELLS {
            let menu = Table::new(&layers(), &tilesets(), &[], shell).sections(&State::default());
            assert!(menu
                .iter()
                .flat_map(|section| &section.lines)
                .any(|line| matches!(line, Line::Note { title } if title.starts_with("Dead — "))));
            for Section { title, lines } in &menu {
                assert_ne!(lines.first(), Some(&Line::Separator), "{title}");
                assert_ne!(lines.last(), Some(&Line::Separator), "{title}");
                let doubled = [Line::Separator, Line::Separator];
                assert!(!lines.windows(2).any(|pair| pair == doubled), "{title}");
            }
        }
    }

    /// What the activity is sent: one line for each, whatever a name holds.
    #[test]
    fn the_text_for_the_activity_is_a_line_each() {
        let sections = [Section {
            title: "View",
            lines: vec![
                Line::Item {
                    title: "Next".into(),
                    id: 0,
                    checked: None,
                },
                Line::Separator,
                Line::Item {
                    title: "A\tname\nof two".into(),
                    id: 2,
                    checked: Some(true),
                },
                Line::Note {
                    title: "Dead".into(),
                },
            ],
        }];
        assert_eq!(
            as_text(&sections),
            "#View\na0\tNext\n-\n12\tA name of two\n!Dead\n"
        );
    }
}
