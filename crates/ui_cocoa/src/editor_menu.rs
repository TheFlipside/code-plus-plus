//! The editor's context menu on macOS.
//!
//! Scintilla's content view asks its `ScintillaView` for a menu before it
//! makes one of its own, so each of the host's two views is given one
//! ([`install`]), empty until it is about to open. AppKit then asks the shared
//! menu delegate to fill it, and [`rebuild`] puts in what `codepp_shell`
//! builds for all three backends ([`codepp_shell::editor_menu()`]).
//!
//! An entry's action arrives from inside the menu's own run loop, so it only
//! records the choice ([`choose`]); the command runs once the main run loop is
//! back in its default mode, and only if the view and buffer the menu was for
//! are still in front, since the commands go to that one.

use std::cell::RefCell;

use codepp_editor::EditorHandle;
use codepp_shell::{editor_menu, EditorMenuItem, HostCommand, Pane};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{msg_send, sel};
use objc2_app_kit::{NSApplication, NSEventType, NSMenu, NSMenuItem, NSView};
use objc2_foundation::{MainThreadMarker, NSPoint, NSString};

use crate::menu::Actions;
use crate::state::with_state;

/// What the menu now open, or opened last, is for.
struct Open {
    pane: Pane,
    /// The buffer that view shows.
    tab: i32,
    /// The commands of its entries, which carry their places here as tags.
    commands: Vec<HostCommand>,
}

thread_local! {
    static OPEN: RefCell<Option<Open>> = const { RefCell::new(None) };
    /// The command chosen, until [`run_chosen`] runs it.
    static CHOSEN: RefCell<Option<(Pane, i32, HostCommand)>> = const { RefCell::new(None) };
}

/// The title of `pane`'s menu, which nobody sees: the shared delegate tells
/// menus apart by theirs.
fn title(pane: Pane) -> &'static str {
    match pane {
        Pane::Main => "Code++ main editor",
        Pane::Second => "Code++ second editor",
    }
}

/// The view whose menu `menu` is.
pub(crate) fn pane_of(menu: &NSMenu) -> Option<Pane> {
    let name = menu.title().to_string();
    Pane::BOTH.into_iter().find(|&pane| title(pane) == name)
}

/// Give `view`, `pane`'s editor, its menu in place of Scintilla's.
pub(crate) fn install(
    view: &NSView,
    editor: EditorHandle,
    pane: Pane,
    actions: &Actions,
    mtm: MainThreadMarker,
) {
    let never = codepp_scintilla_sys::SC_POPUP_NEVER as usize;
    editor.send(codepp_scintilla_sys::SCI_USEPOPUP, never, 0);
    let menu = NSMenu::new(mtm);
    menu.setTitle(&NSString::from_str(title(pane)));
    // Not the system's services and the like beside these entries.
    menu.setAllowsContextMenuPlugIns(false);
    menu.setAutoenablesItems(false);
    // The delegate is held weakly; the window state owns `actions` for the
    // life of the process.
    menu.setDelegate(Some(ProtocolObject::from_ref(actions)));
    // SAFETY: a view and a menu of the main thread's.
    unsafe { view.setMenu(Some(&menu)) };
}

/// Fill `menu`, `pane`'s, as it is about to open, bringing that view to the
/// front. It stays empty, and does not open, where the host may not act.
pub(crate) fn rebuild(menu: &NSMenu, pane: Pane, actions: &Actions) {
    menu.removeAllItems();
    OPEN.take();
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    if !crate::state::state_is_free() || crate::drains_are_held() {
        return;
    }
    let front = with_state(|st| st.shell.front_pane());
    if front != Some(pane) && crate::panes::go_to_pane(pane) {
        // The plugins hear of it once the menu has closed.
        crate::command::later(0.0, crate::deliver_queued);
    }
    if let Some((editor, at)) = with_state(|st| click(st, pane)).flatten() {
        // A click here is in the text: the margins are a view of their own.
        if !codepp_editor::editing::options().right_click_keeps_selection {
            // With no borrow held: it notifies.
            editor.caret_to_right_click(at.0, at.1);
        }
    }
    let built = with_state(|st| {
        let tab = st
            .shell
            .active()
            .filter(|_| st.shell.front_pane() == pane)?;
        let items = editor_menu(st.editor().can_do(), st.shell.colour_scheme());
        Some((tab.id, items))
    });
    let Some(Some((tab, items))) = built else {
        return;
    };
    let mut commands = Vec::new();
    fill(menu, &items, &mut commands, actions, mtm);
    OPEN.set(Some(Open {
        pane,
        tab,
        commands,
    }));
}

/// The click that opens the menu, where `caret_to_right_click` takes it for
/// `pane`'s editor, or `None` where none did or it is outside the text, on the
/// line numbers say. Scintilla leaves the caret where it is for such a click
/// here, and the commands are for the text that was clicked.
fn click(st: &crate::state::CocoaUiState, pane: Pane) -> Option<(EditorHandle, (i32, i32))> {
    let mtm = MainThreadMarker::new()?;
    let event = NSApplication::sharedApplication(mtm).currentEvent()?;
    let kind = event.r#type();
    if kind != NSEventType::RightMouseDown && kind != NSEventType::LeftMouseDown {
        return None;
    }
    let (view, editor, _) = st.sci_view_of(pane)?;
    // SAFETY: a `ScintillaView`, whose `-content` returns its content view.
    let content: Option<Retained<NSView>> = unsafe { msg_send![view, content] };
    let content = content?;
    let at = text_point(&content, editor, event.locationInWindow())?;
    Some((editor, at))
}

/// `at`, in its window, as `SCI_POSITIONFROMPOINT` takes it for the view
/// around `content`, or `None` outside the text it shows.
#[allow(clippy::cast_possible_truncation)] // saturates, and is on the screen
fn text_point(content: &NSView, editor: EditorHandle, at: NSPoint) -> Option<(i32, i32)> {
    // As Scintilla's own `ConvertPoint`.
    let at = content.convertPoint_fromView(at, None);
    // SAFETY: a plain getter; the clip view around the content.
    let clip = unsafe { content.superview() }?;
    let shown = clip.bounds();
    let (x, y) = (at.x - shown.origin.x, at.y - shown.origin.y);
    let inside = (0.0..shown.size.width).contains(&x) && (0.0..shown.size.height).contains(&y);
    // The margins are a view of their own here, but the message counts them.
    let count = editor.send(codepp_scintilla_sys::SCI_GETMARGINS, 0, 0);
    let width = |margin| editor.send(codepp_scintilla_sys::SCI_GETMARGINWIDTHN, margin, 0);
    let margins: isize = (0..count as usize).map(width).sum();
    inside.then_some(((x as i32).saturating_add(margins as i32), y as i32))
}

/// Append `items` to `menu`, and their commands to `commands`.
fn fill(
    menu: &NSMenu,
    items: &[EditorMenuItem],
    commands: &mut Vec<HostCommand>,
    actions: &Actions,
    mtm: MainThreadMarker,
) {
    for item in items {
        match item {
            EditorMenuItem::Separator => menu.addItem(&NSMenuItem::separatorItem(mtm)),
            EditorMenuItem::Command {
                label,
                command,
                enabled,
                swatch,
            } => {
                let entry = named(label, *enabled, mtm);
                entry.setTag(isize::try_from(commands.len()).unwrap_or(isize::MAX));
                commands.push(command.clone());
                // SAFETY: `Actions` implements the action, and outlives the
                // item, which holds its target weakly.
                unsafe {
                    entry.setAction(Some(sel!(codeppEditorMenuCommand:)));
                    entry.setTarget(Some(actions));
                }
                if let Some(rgb) = swatch {
                    crate::tab_menu::set_swatch(&entry, *rgb);
                }
                menu.addItem(&entry);
            }
            EditorMenuItem::Submenu {
                label,
                enabled,
                items,
            } => {
                let entry = named(label, *enabled, mtm);
                let sub = NSMenu::new(mtm);
                sub.setAutoenablesItems(false);
                fill(&sub, items, commands, actions, mtm);
                entry.setSubmenu(Some(&sub));
                menu.addItem(&entry);
            }
        }
    }
}

/// An entry with the words `label`.
fn named(label: &str, enabled: bool, mtm: MainThreadMarker) -> Retained<NSMenuItem> {
    let entry = NSMenuItem::new(mtm);
    entry.setTitle(&NSString::from_str(label));
    entry.setEnabled(enabled);
    entry
}

/// The entry with `tag` was chosen: run its command once the menu is gone.
pub(crate) fn choose(tag: isize) {
    let chosen = OPEN.with_borrow(|open| {
        let open = open.as_ref()?;
        let command = open.commands.get(usize::try_from(tag).ok()?)?;
        Some((open.pane, open.tab, command.clone()))
    });
    if chosen.is_some() {
        CHOSEN.set(chosen);
        crate::command::later(0.0, run_chosen);
    }
}

/// Run the command chosen, if what the menu was for is still in front.
fn run_chosen() {
    let Some((pane, tab, command)) = CHOSEN.take() else {
        return;
    };
    if crate::quitting() || !crate::is_in_front(pane, tab) {
        tracing::debug!(tab, "the buffer left the front while its menu was up");
        return;
    }
    crate::command::carry_out(&command);
}

/// The part of the smoke binary's run that is about this menu.
#[cfg(debug_assertions)]
pub(crate) mod smoke {
    use codepp_editor::EditorHandle;
    use codepp_scintilla_sys as sci;
    use objc2::rc::Retained;
    use objc2::runtime::NSObjectProtocol as _;
    use objc2::{msg_send, sel};
    use objc2_app_kit::{NSMenuItem, NSView};
    use objc2_foundation::{MainThreadMarker, NSPoint, NSRect, NSSize};

    /// See `smoke_support::a_right_click_finds_its_word`.
    ///
    /// # Safety
    ///
    /// On the main thread, with `ptr` a live `ScintillaView*` that is never
    /// released.
    pub(crate) unsafe fn a_right_click_finds_its_word(ptr: *mut std::ffi::c_void) {
        let mtm = MainThreadMarker::new().expect("the smoke binary owns the main thread");
        // SAFETY: the caller's promise.
        let editor = unsafe { EditorHandle::from_cocoa_view(ptr) }.expect("a direct-call pair");
        // SAFETY: as above; a `ScintillaView` is an `NSView`.
        let view = unsafe { Retained::retain(ptr.cast::<NSView>()) }.expect("a view");
        let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(400.0, 200.0));
        view.setFrame(frame);
        editor.send(sci::SCI_SETMARGINWIDTHN, 0, 40);
        editor.send(sci::SCI_SETMARGINWIDTHN, 1, 10);
        editor.send(sci::SCI_SETTEXT, 0, c"alpha beta gamma".as_ptr() as isize);
        // SAFETY: as in `click`.
        let content: Retained<NSView> = unsafe { msg_send![&*view, content] };

        // The middle of "gamma", as `drawRect:` has it.
        let x = editor.send(sci::SCI_POINTXFROMPOSITION, 0, 13) - 50;
        let x = f64::from(i32::try_from(x).expect("a point in the view"));
        let at = content.convertPoint_toView(NSPoint::new(x + 1.0, 3.0), None);
        let (x, y) = super::text_point(&content, editor, at).expect("a click in the text");
        editor.caret_to_right_click(x, y);
        assert_eq!(editor.send(sci::SCI_GETCURRENTPOS, 0, 0), 13);

        // macOS 27 usually hides an entry's image unless asked to show it.
        let entry = NSMenuItem::new(mtm);
        crate::tab_menu::set_swatch(&entry, 0x0080_FFFF);
        assert!(entry.image().is_some());
        if entry.respondsToSelector(sel!(preferredImageVisibility)) {
            // SAFETY: a getter of an `NSInteger`, which the entry has.
            let shown: isize = unsafe { msg_send![&*entry, preferredImageVisibility] };
            assert_eq!(shown, 1, "the color square is hidden");
        }
    }
}
