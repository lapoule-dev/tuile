// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The menu on an iPhone: a button in the safe area's top right corner, and
//! the system's own menu (`UIMenu`) opening from it, each section of the
//! shared table a submenu.
//!
//! The button is a view over the globe's. A finger on it is the button's: a
//! control does not pass its touches to the view under it, and an open menu
//! takes every touch until it closes, so nothing of it reaches the globe.

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::rc::Rc;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::NSObject;
use objc2::{msg_send, MainThreadMarker};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSArray, NSString};
use objc2_ui_kit::{
    UIAction, UIButton, UIButtonType, UIColor, UIControlState, UIMenu, UIMenuElement,
    UIMenuElementAttributes, UIMenuElementState, UIMenuOptions, UIView,
};

use super::handheld::{Line, Section, Shell, Table};
use super::State;
use crate::embed::{ImageryChoice, TilesetChoice};

/// The button's side, points: the smallest target the system advises.
const SIDE: f64 = 44.0;
/// From the safe area's edges, points: the page's.
const MARGIN: f64 = 12.0;

/// The table the actions read, and the button once the window has a view.
pub(crate) struct Installed {
    table: Rc<RefCell<Table>>,
    button: Option<Retained<UIButton>>,
}

impl Installed {
    /// The menu's table. The button is made on the first turn the window has
    /// a view to lay it over: there is none yet when the loop begins.
    pub(crate) fn install(
        layers: &'static [ImageryChoice],
        tilesets: &[TilesetChoice],
        surveys: &[crate::embed::SurveyChoice],
    ) -> Option<Self> {
        let table = Table::new(layers, tilesets, surveys, Shell::HERE);
        Some(Self {
            table: Rc::new(RefCell::new(table)),
            button: None,
        })
    }

    /// Makes the menu say `now`, and keeps the button in its corner. Cheap to
    /// call every turn: the menu is made again only when a mark moved, and
    /// the button moves only when the safe area does.
    pub(crate) fn show(&mut self, now: State) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let Some(view) = crate::desktop::view_of_the_window(mtm) else {
            return;
        };
        let button = self
            .button
            .get_or_insert_with(|| button_over(&view, mtm))
            .clone();
        let sections = self.table.borrow_mut().changed(now);
        if let Some(sections) = sections {
            button.setMenu(Some(&menu(&sections, &self.table, mtm)));
        }
        place(&button, &view);
    }
}

impl Drop for Installed {
    fn drop(&mut self) {
        if let Some(button) = self.button.take() {
            button.removeFromSuperview();
        }
    }
}

/// The button, laid over `view`: a finger's touch opens its menu.
fn button_over(view: &UIView, mtm: MainThreadMarker) -> Retained<UIButton> {
    let button = UIButton::buttonWithType(UIButtonType::System, mtm);
    button.setTitle_forState(Some(&NSString::from_str("☰")), UIControlState::Normal);
    button.setTitleColor_forState(
        Some(&UIColor::colorWithWhite_alpha(0.91, 1.0)),
        UIControlState::Normal,
    );
    // Dark enough to be read over snow, as the controls below it.
    button.setBackgroundColor(Some(&UIColor::colorWithWhite_alpha(0.16, 0.78)));
    button.setShowsMenuAsPrimaryAction(true);
    // SAFETY: property writes of the types the properties hold, on the main
    // thread: the name a screen reader says, and the layer's corner radius
    // and depth. The depth keeps the button over the drawable, whose layer is
    // put back on top of the view's when the surface is made again.
    unsafe {
        let name = NSString::from_str("Menu");
        let _: () = msg_send![&*button, setAccessibilityLabel: &*name];
        let layer: Retained<NSObject> = msg_send![&*button, layer];
        let _: () = msg_send![&*layer, setCornerRadius: SIDE / 2.0];
        let _: () = msg_send![&*layer, setZPosition: 1.0f64];
    }
    view.addSubview(&button);
    button
}

/// Top right of the safe area.
fn place(button: &UIButton, view: &UIView) {
    let bounds = view.bounds();
    let insets = view.safeAreaInsets();
    let frame = CGRect::new(
        CGPoint::new(
            bounds.size.width - insets.right - MARGIN - SIDE,
            insets.top + MARGIN,
        ),
        CGSize::new(SIDE, SIDE),
    );
    if button.frame() != frame {
        button.setFrame(frame);
    }
}

/// The whole menu, a submenu for each section.
fn menu(
    sections: &[Section],
    table: &Rc<RefCell<Table>>,
    mtm: MainThreadMarker,
) -> Retained<UIMenu> {
    let submenus = sections
        .iter()
        .map(|section| {
            let groups = section
                .lines
                .split(|line| *line == Line::Separator)
                .map(|lines| group(lines, table, mtm));
            element(titled(
                section.title,
                UIMenuOptions::empty(),
                groups.collect(),
                mtm,
            ))
        })
        .collect();
    titled("", UIMenuOptions::empty(), submenus, mtm)
}

/// The lines between two separators: a menu shown in place, which is how
/// the system draws a separator.
fn group(
    lines: &[Line],
    table: &Rc<RefCell<Table>>,
    mtm: MainThreadMarker,
) -> Retained<UIMenuElement> {
    let actions = lines.iter().filter_map(|line| action(line, table, mtm));
    element(titled(
        "",
        UIMenuOptions::DisplayInline,
        actions.collect(),
        mtm,
    ))
}

fn titled(
    title: &str,
    options: UIMenuOptions,
    children: Vec<Retained<UIMenuElement>>,
    mtm: MainThreadMarker,
) -> Retained<UIMenu> {
    UIMenu::menuWithTitle_image_identifier_options_children(
        &NSString::from_str(title),
        None,
        None,
        options,
        &NSArray::from_retained_slice(&children),
        mtm,
    )
}

/// A menu, as a line of another.
fn element(menu: Retained<UIMenu>) -> Retained<UIMenuElement> {
    Retained::into_super(menu)
}

/// One line: an action with its check mark, or a note nobody can choose.
fn action(
    line: &Line,
    table: &Rc<RefCell<Table>>,
    mtm: MainThreadMarker,
) -> Option<Retained<UIMenuElement>> {
    let (title, id, checked) = match line {
        Line::Item { title, id, checked } => (title, Some(*id), *checked),
        Line::Note { title } => (title, None, None),
        Line::Separator => return None,
    };
    let table = Rc::clone(table);
    let chosen = RcBlock::new(move |_action: std::ptr::NonNull<UIAction>| {
        if let Some(id) = id {
            table.borrow().choose(id);
        }
    });
    // SAFETY: the block takes the action the system hands it, uses nothing of
    // it, and is copied by the action, which keeps it as long as it lives.
    let action = unsafe {
        UIAction::actionWithTitle_image_identifier_handler(
            &NSString::from_str(title),
            None,
            None,
            RcBlock::as_ptr(&chosen),
            mtm,
        )
    };
    if checked == Some(true) {
        action.setState(UIMenuElementState::On);
    }
    if id.is_none() {
        action.setAttributes(UIMenuElementAttributes::Disabled);
    }
    Some(Retained::into_super(action))
}
