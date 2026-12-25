//! The editor's context menu on GTK.
//!
//! Scintilla's own is switched off (`SCI_USEPOPUP`). A right click in one of
//! the host's two views, or the menu key, asks for this one ([`connect`]),
//! which `codepp_shell` builds for all three backends
//! ([`codepp_shell::editor_menu()`]).
//!
//! The menu waits for an idle: the click may have to bring its view to the
//! front first, and delivering that runs plugin code, which is not to happen
//! inside GTK's handling of the event. An entry does nothing once another
//! view or buffer has come to the front, since the commands go to that one.

use std::cell::RefCell;

use codepp_editor::EditorHandle;
use codepp_shell::{editor_menu, EditorMenuItem, HostCommand, Pane};
use gtk::glib;
use gtk::prelude::*;

use crate::state::with_state;

/// What asked for the menu: the view, the point of the screen, and the event.
type Request = (Pane, (i32, i32), Option<gtk::gdk::Event>);

thread_local! {
    /// The request waiting for [`show`]. A second one before that replaces
    /// it.
    static PENDING: RefCell<Option<Request>> = const { RefCell::new(None) };
}

/// Show the menu for a right click in `view`, `pane`'s editor, and for the
/// menu key there.
pub(crate) fn connect(view: &gtk::Widget, editor: EditorHandle, pane: Pane) {
    editor.send(
        codepp_scintilla_sys::SCI_USEPOPUP,
        codepp_scintilla_sys::SC_POPUP_NEVER as usize,
        0,
    );
    // After Scintilla's own handler, which gives the view the keyboard and
    // moves the caret to a click outside the selection; and before it, for a
    // click that is to leave both alone, which Scintilla then never hears of.
    for after_scintilla in [false, true] {
        view.connect_local("button-press-event", after_scintilla, move |values| {
            crate::at_callback_boundary("editor_menu:press", Some(false.to_value()), || {
                let view = values.first()?.get::<gtk::Widget>().ok()?;
                let event = values.get(1)?.get::<gtk::gdk::Event>().ok()?;
                let press = event.downcast_ref::<gtk::gdk::EventButton>()?;
                // Not a press on a scroll bar, which is a window of its own.
                if press.button() != RIGHT_BUTTON || press.window() != view.window() {
                    return Some(false.to_value());
                }
                if !after_scintilla {
                    let (x, _) = press.position();
                    if !editor.right_click_keeps_selection(crate::tab_menu::clamp_px(x)) {
                        return Some(false.to_value());
                    }
                    view.grab_focus();
                }
                let (x, y) = press.root();
                let at = (crate::tab_menu::clamp_px(x), crate::tab_menu::clamp_px(y));
                request((pane, at, Some(event.clone())));
                Some(true.to_value())
            })
        });
    }
    // Of the keys Scintilla has no use for. It keeps them from GTK's own
    // handler, which would send the `popup-menu` signal.
    view.connect_local("key-press-event", true, move |values| {
        crate::at_callback_boundary("editor_menu:key", Some(false.to_value()), || {
            let view = values.first()?.get::<gtk::Widget>().ok()?;
            let event = values.get(1)?.get::<gtk::gdk::Event>().ok()?;
            let press = event.downcast_ref::<gtk::gdk::EventKey>()?;
            if !asks_for_menu(press.keyval(), press.state()) {
                return Some(false.to_value());
            }
            let (_, left, top) = view.window()?.origin();
            let (x, y) = editor.point_below_caret();
            request((pane, (left + x, top + y), Some(event.clone())));
            Some(true.to_value())
        })
    });
}

/// Whether a key asks for a context menu: the menu key, or Shift+F10.
fn asks_for_menu(key: gtk::gdk::keys::Key, state: gtk::gdk::ModifierType) -> bool {
    use gtk::gdk::keys::constants as keys;
    let held = state & gtk::accelerator_get_default_mod_mask();
    (key == keys::Menu && held.is_empty())
        || (key == keys::F10 && held == gtk::gdk::ModifierType::SHIFT_MASK)
}

/// GTK's number for the right mouse button.
const RIGHT_BUTTON: u32 = 3;

/// Whether no menu is to come up now: a quit is asked for, a prompt is up, or
/// a document is telling of itself.
fn refused() -> bool {
    crate::quit_requested() || crate::drains_are_held()
}

/// Have [`show`] answer `asked` once GTK is done with the event.
fn request(asked: Request) {
    if refused() || PENDING.replace(Some(asked)).is_some() {
        return;
    }
    glib::idle_add_local_full(glib::Priority::HIGH, || {
        crate::at_callback_boundary("editor_menu:show", glib::ControlFlow::Break, || {
            if let Some((pane, at, event)) = PENDING.take() {
                show(pane, at, event.as_ref());
            }
            glib::ControlFlow::Break
        })
    });
}

/// Bring `pane` to the front, if it is not there, and pop up its menu.
fn show(pane: Pane, at: (i32, i32), event: Option<&gtk::gdk::Event>) {
    if refused() {
        return;
    }
    let front = || with_state(|st| st.shell.front_pane());
    if front() != Some(pane) && crate::panes::go_to_pane(pane) {
        crate::drain_shell();
    }
    let built = with_state(|st| {
        let tab = st
            .shell
            .active()
            .filter(|_| st.shell.front_pane() == pane)?;
        let items = editor_menu(st.editor().can_do(), st.shell.colour_scheme());
        Some((tab.id, items, st.window.clone()))
    });
    let Some(Some((id, items, window))) = built else {
        return;
    };
    let popup = build_menu(&items, pane, id);
    crate::tab_menu::pop_up(&popup, &window, at, event);
}

/// A menu holding `items`, whose entries act on `pane` while it shows the
/// buffer `id` and is in front.
fn build_menu(items: &[EditorMenuItem], pane: Pane, id: i32) -> gtk::Menu {
    let menu = gtk::Menu::new();
    for item in items {
        let entry = match item {
            EditorMenuItem::Separator => gtk::SeparatorMenuItem::new().upcast(),
            EditorMenuItem::Command {
                label,
                command,
                enabled,
                swatch,
            } => {
                let entry = match swatch {
                    Some(rgb) => crate::tab_menu::swatch_item(label, *rgb),
                    None => gtk::MenuItem::with_label(label),
                };
                entry.set_sensitive(*enabled);
                let command = command.clone();
                entry.connect_activate(move |_| {
                    crate::at_callback_boundary("editor_menu:item:activate", (), || {
                        run(pane, id, &command);
                    });
                });
                entry
            }
            EditorMenuItem::Submenu {
                label,
                enabled,
                items,
            } => {
                let entry = gtk::MenuItem::with_label(label);
                entry.set_submenu(Some(&build_menu(items, pane, id)));
                entry.set_sensitive(*enabled);
                entry
            }
        };
        menu.append(&entry);
    }
    menu
}

/// Carry out `command`, if `pane` with the buffer `id` is still in front.
fn run(pane: Pane, id: i32, command: &HostCommand) {
    if crate::is_in_front(pane, id) {
        crate::command::carry_out(command);
    } else {
        tracing::debug!(id, "the buffer left the front while its menu was up");
    }
}

#[cfg(test)]
pub(crate) mod display_tests {
    use codepp_core::colour::ColourScheme;
    use codepp_editor::occurrences::CanDo;

    use super::*;

    /// The words, whether it can be chosen and whether it has a square, of
    /// each entry.
    fn entries(menu: &gtk::Menu) -> Vec<(String, bool, bool)> {
        let entries = menu.children().into_iter();
        let entries = entries.filter_map(|child| child.downcast::<gtk::MenuItem>().ok());
        entries
            .map(|entry| {
                let row = entry.child().and_then(|c| c.downcast::<gtk::Box>().ok());
                let label = row.as_ref().map_or_else(
                    || entry.label().map(Into::into),
                    |row| {
                        let last = row.children().pop();
                        let label = last.and_then(|w| w.downcast::<gtk::Label>().ok());
                        label.map(|l| l.text().to_string())
                    },
                );
                (
                    label.unwrap_or_default(),
                    entry.is_sensitive(),
                    row.is_some(),
                )
            })
            .collect()
    }

    /// The shell's menu, entry by entry, with a square for each style.
    pub(crate) fn the_menu_is_the_shells() {
        let can = CanDo {
            copy: true,
            style_one_token: true,
            ..CanDo::default()
        };
        let menu = build_menu(&editor_menu(can, ColourScheme::Light), Pane::Main, 1);
        let top = entries(&menu);
        assert_eq!(top.len(), 13);
        assert_eq!(top[0], ("Undo".to_owned(), false, false));
        assert_eq!(top[4], ("Copy".to_owned(), true, false));
        let below = |place: usize| {
            let entry = menu.children()[place].clone();
            let entry = entry.downcast::<gtk::MenuItem>().unwrap();
            let submenu = entry.submenu().unwrap().downcast::<gtk::Menu>().unwrap();
            entries(&submenu)
        };
        assert!(!top[10].1 && top[11].1 && top[12].1);
        assert_eq!(below(11)[4], ("Using 5th Style".to_owned(), true, true));
        let clear = below(12);
        assert_eq!(clear[0], ("Clear 1st Style".to_owned(), true, true));
        assert_eq!(clear[5], ("Clear all Styles".to_owned(), true, false));
        // SAFETY: made above, and in nothing else.
        unsafe { menu.destroy() };
    }
}

#[cfg(test)]
mod guards {
    use crate::source_scan::{code_only, fn_body, strip_test_modules};

    fn body(text: &str, name: &str) -> String {
        let source = strip_test_modules(&code_only(text));
        fn_body(&source, name).split_whitespace().collect()
    }

    /// Both views have this menu in place of Scintilla's, a click only asks
    /// for it, and it is for the view that was clicked.
    #[test]
    fn a_click_asks_for_the_menu_of_its_view() {
        let this = include_str!("editor_menu.rs");
        let wire = body(include_str!("lib.rs"), "connect_view");
        assert!(wire.contains("editor_menu::connect(sci_widget,editor,pane);"));
        let connect = body(this, "connect");
        assert!(connect.contains("SCI_USEPOPUP,codepp_scintilla_sys::SC_POPUP_NEVERasusize"));
        assert!(
            !connect.contains("show("),
            "a handler shows the menu itself"
        );

        // A click that leaves the selection alone is taken before Scintilla.
        for part in [
            "forafter_scintillain[false,true]{view.connect_local(",
            ",after_scintilla,move|values|{",
            "if!after_scintilla{let(x,_)=press.position();\
             if!editor.right_click_keeps_selection(crate::tab_menu::clamp_px(x)){\
             returnSome(false.to_value());}view.grab_focus();}",
        ] {
            assert!(connect.contains(part), "`{part}` is gone");
        }

        let show = body(this, "show");
        let order = [
            "ifrefused(){return;}",
            "crate::panes::go_to_pane(pane)",
            "crate::drain_shell();",
            ".filter(|_|st.shell.front_pane()==pane)?",
            "build_menu(&items,pane,id)",
        ];
        let places = order.map(|part| show.find(part).unwrap_or_else(|| panic!("no {part}")));
        assert!(places.is_sorted(), "{places:?}");
        assert!(body(this, "run").contains("ifcrate::is_in_front(pane,id){crate::command::"));
    }
}
