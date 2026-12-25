//! The user's input to the host's own windows, held back while a plugin
//! runs a main loop inside a notification of Scintilla's document.
//!
//! Such a notification is raised with the document at work, and bringing
//! another tab to the front takes the document off the view, or frees it
//! (`codepp_plugin_host::sci_relay::document_is_notifying`). A plugin that
//! loops in there, to wait on a window of its own say, still has the
//! host's tabs, menus and panels on screen. Their signals are many, so the
//! events are stopped before GTK turns them into any: GDK hands every
//! event to one function, which is GTK's own here, behind one question.
//!
//! Only what can set something off is held, and only for a widget of the
//! host's: the plugin's window, and its panel docked in the host's, stay
//! usable, since the loop may be waiting for them. A drag over the host's
//! windows is refused rather than left unanswered, since the program it
//! comes from waits for an answer.

use codepp_plugin_host::sci_relay::document_is_notifying;
use gtk::gdk;
use gtk::glib::translate::{from_glib_borrow, Borrowed};
use gtk::prelude::*;

/// Have GDK hand its events to [`dispatch`]. After `gtk::init`, which
/// gives them to `gtk_main_do_event`.
pub(crate) fn install() {
    // SAFETY: GTK is initialised and this is its thread; the handler has
    // the signature GDK calls it with and needs no data.
    unsafe { gdk::ffi::gdk_event_handler_set(Some(dispatch), std::ptr::null_mut(), None) };
}

/// What becomes of an event.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Verdict {
    /// GTK's, as always.
    Pass,
    /// Nobody's.
    Hold,
    /// A key for the widget with the focus, in a plugin's docked panel,
    /// and not for the window around it, whose accelerators are the host's
    /// commands.
    ToFocus,
}

/// Hand `event` on to GTK, unless it is held back.
unsafe extern "C" fn dispatch(event: *mut gdk::ffi::GdkEvent, _data: gtk::glib::ffi::gpointer) {
    let verdict = if document_is_notifying() {
        crate::at_callback_boundary("input_gate", Verdict::Pass, || {
            // SAFETY: GDK's event, live for the call.
            unsafe { judge(event) }
        })
    } else {
        Verdict::Pass
    };
    // SAFETY: `event` is live for the call. The first is what GDK would
    // have called with it. The second is a key event for a window, per
    // `judge`.
    unsafe {
        match verdict {
            Verdict::Pass => gtk::ffi::gtk_main_do_event(event),
            Verdict::ToFocus => {
                gtk::ffi::gtk_window_propagate_key_event(
                    gtk::ffi::gtk_get_event_widget(event).cast(),
                    event.cast(),
                );
            }
            Verdict::Hold => refuse_drag(event),
        }
    }
}

/// Answer a drag that is held back: not here.
///
/// # Safety
///
/// `event` points at a live GDK event.
unsafe fn refuse_drag(event: *mut gdk::ffi::GdkEvent) {
    let drag = event.cast::<gdk::ffi::GdkEventDND>();
    // SAFETY: the type says which of GDK's structures it is; the context
    // is the event's own.
    unsafe {
        match (*event).type_ {
            gdk::ffi::GDK_DRAG_MOTION => {
                gdk::ffi::gdk_drag_status((*drag).context, 0, (*drag).time);
            }
            gdk::ffi::GDK_DROP_START => {
                gdk::ffi::gdk_drop_finish((*drag).context, gtk::glib::ffi::GFALSE, (*drag).time);
            }
            _ => {}
        }
    }
}

/// What to do with `event` inside a notification of the document's.
///
/// # Safety
///
/// `event` points at a live GDK event.
unsafe fn judge(event: *mut gdk::ffi::GdkEvent) -> Verdict {
    // SAFETY: every event begins with its type.
    let kind = unsafe { (*event).type_ };
    if !is_input(kind) {
        return Verdict::Pass;
    }
    // SAFETY: a lookup; the widget is the event's window's, or null.
    let widget = unsafe { gtk::ffi::gtk_get_event_widget(event) };
    if widget.is_null() {
        return Verdict::Pass;
    }
    // SAFETY: a live widget, borrowed for the question.
    let widget: Borrowed<gtk::Widget> = unsafe { from_glib_borrow(widget) };
    if !is_the_hosts(&widget) {
        return Verdict::Pass;
    }
    // A key comes to the window, whichever widget has the focus.
    if matches!(kind, gdk::ffi::GDK_KEY_PRESS | gdk::ffi::GDK_KEY_RELEASE) {
        if let Some(window) = widget.downcast_ref::<gtk::Window>() {
            // SAFETY: a live window; what it returns is its own, or null.
            let focus = unsafe { gtk::ffi::gtk_window_get_focus(window.as_ptr()) };
            if !focus.is_null() {
                // SAFETY: as above.
                let focus: Borrowed<gtk::Widget> = unsafe { from_glib_borrow(focus) };
                if !is_the_hosts(&focus) {
                    return Verdict::ToFocus;
                }
            }
        }
    }
    Verdict::Hold
}

/// Whether `widget` is one of the host's own: in one of its windows and
/// not in a plugin's docked panel, or in a menu opened from such a widget.
/// One the dock cannot be asked about, from inside its own work, counts as
/// the host's.
fn is_the_hosts(widget: &gtk::Widget) -> bool {
    /// Submenus nest; a menu bar's deepest is two down.
    const DEEPEST: usize = 8;
    if crate::dock::is_host_widget(widget) != Some(false) {
        return true;
    }
    // A menu is a window of its own, attached to what it was opened from.
    let mut menu = menu_around(widget);
    for _ in 0..DEEPEST {
        let Some(from) = menu.and_then(|m| m.attach_widget()) else {
            return false;
        };
        if crate::dock::is_host_widget(&from) != Some(false) {
            return true;
        }
        menu = menu_around(&from);
    }
    false
}

/// The menu `widget` is, or is in.
fn menu_around(widget: &gtk::Widget) -> Option<gtk::Menu> {
    if let Some(menu) = widget.downcast_ref::<gtk::Menu>() {
        return Some(menu.clone());
    }
    widget
        .ancestor(gtk::Menu::static_type())
        .and_then(|m| m.downcast().ok())
}

/// Whether an event of this type can set something off. The wheel and a
/// drag over the tab strip count: either may turn its pages.
fn is_input(kind: gdk::ffi::GdkEventType) -> bool {
    matches!(
        kind,
        gdk::ffi::GDK_BUTTON_PRESS
            | gdk::ffi::GDK_DOUBLE_BUTTON_PRESS
            | gdk::ffi::GDK_TRIPLE_BUTTON_PRESS
            | gdk::ffi::GDK_BUTTON_RELEASE
            | gdk::ffi::GDK_SCROLL
            | gdk::ffi::GDK_KEY_PRESS
            | gdk::ffi::GDK_KEY_RELEASE
            | gdk::ffi::GDK_TOUCH_BEGIN
            | gdk::ffi::GDK_TOUCH_END
            | gdk::ffi::GDK_DRAG_MOTION
            | gdk::ffi::GDK_DROP_START
    )
}

#[cfg(test)]
mod tests {
    use crate::source_scan::{code_only, fn_body, strip_test_modules};

    fn squash(s: &str) -> String {
        s.split_whitespace().collect()
    }

    /// What may turn the tab strip's pages counts as input, and what only
    /// draws or follows the pointer does not.
    #[test]
    fn the_wheel_and_a_drag_are_input_too() {
        use gtk::gdk::ffi;
        for kind in [ffi::GDK_SCROLL, ffi::GDK_DRAG_MOTION, ffi::GDK_DROP_START] {
            assert!(super::is_input(kind), "{kind}");
        }
        for kind in [ffi::GDK_EXPOSE, ffi::GDK_MOTION_NOTIFY, ffi::GDK_DRAG_LEAVE] {
            assert!(!super::is_input(kind), "{kind}");
        }
    }

    /// A drag that is held is answered, and a held event of any other kind
    /// is not taken for one. No test makes a drag's event.
    #[test]
    fn a_held_drag_is_refused() {
        let code = strip_test_modules(&code_only(include_str!("input_gate.rs")));
        assert!(squash(&fn_body(&code, "dispatch")).contains("Verdict::Hold=>refuse_drag(event),"));
        let refuse = squash(&fn_body(&code, "refuse_drag"));
        let over = refuse
            .find("gdk::ffi::GDK_DRAG_MOTION=>{gdk::ffi::gdk_drag_status((*drag).context,0,")
            .expect("a drag over the window is not refused");
        let drop = refuse
            .find("gdk::ffi::GDK_DROP_START=>{gdk::ffi::gdk_drop_finish(")
            .expect("a drop's source is left waiting");
        assert!(over < drop && refuse[drop..].contains("_=>{}"), "{refuse}");
    }

    /// The gate is in place before anything is on screen, and what is not
    /// an event is held back too: the drain, which comes later, and the
    /// autosave (`autosave_guard`).
    #[test]
    fn nothing_can_switch_the_document_inside_its_notification() {
        let lib = strip_test_modules(&code_only(include_str!("lib.rs")));
        let run = squash(&fn_body(&lib, "run"));
        let started = run.find("init_gtk()?;").expect("GTK is started");
        assert!(started < run.find("Shell::new(").expect("the shell"));
        let init = squash(&fn_body(&lib, "init_gtk"));
        assert!(
            init.ends_with("})?;input_gate::install();Ok(())}"),
            "{init}"
        );
        let drain = squash(&fn_body(&lib, "drain_shell"));
        assert!(
            drain.starts_with(
                "{ifDrainFreeze::active(){return;}\
                 ifdocument_is_notifying(){drain_later();return;}"
            ),
            "{drain}"
        );
    }
}

#[cfg(test)]
pub(crate) mod display_tests {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    use codepp_plugin_host::ffi::SCNotification;
    use codepp_plugin_host::sci_relay::{self, SCN_CHARADDED, SCN_SAVEPOINTLEFT};
    use gtk::gdk;
    use gtk::glib::translate::ToGlibPtr;
    use gtk::prelude::*;

    use crate::dock::departure_tests::{finish, install_bare_dock, open, pump, rig_window};

    thread_local! {
        /// What the stand-in plugin does when it is told of something.
        static IN_HANDLER: RefCell<Option<Box<dyn Fn()>>> = const { RefCell::new(None) };
    }

    unsafe extern "C" fn handler(_n: *const SCNotification) {
        IN_HANDLER.with(|f| {
            if let Some(f) = &*f.borrow() {
                f();
            }
        });
    }

    /// ibus's `IBUS_IGNORED_MASK`: a key it has had already. Without it
    /// ibus, where the session runs it, takes the key before GTK's widgets
    /// see it and puts it back into the event queue only later.
    const SEEN_BY_INPUT_METHOD: u32 = 1 << 25;

    /// Have GDK's handler given an event of `kind` for `widget`'s window.
    fn event(widget: &gtk::Widget, kind: gdk::ffi::GdkEventType) {
        let window = widget.window().expect("a realized widget");
        let seat = window.display().default_seat().expect("a seat");
        let (pointer, keyboard) = (seat.pointer().unwrap(), seat.keyboard().unwrap());
        // SAFETY: an event GDK allocates, zeroed but for its type, with a
        // reference of its own to the window, which freeing it drops. A
        // key release is a `GdkEventKey`.
        unsafe {
            let event = gdk::ffi::gdk_event_new(kind);
            (*event.cast::<gdk::ffi::GdkEventAny>()).window = window.to_glib_full();
            let device = if kind == gdk::ffi::GDK_KEY_RELEASE {
                (*event.cast::<gdk::ffi::GdkEventKey>()).state = SEEN_BY_INPUT_METHOD;
                &keyboard
            } else {
                &pointer
            };
            gdk::ffi::gdk_event_set_device(event, device.to_glib_none().0);
            super::dispatch(event, std::ptr::null_mut());
            gdk::ffi::gdk_event_free(event);
        }
    }

    /// A menu opened from `host`, as far as having windows goes.
    fn menu_of(host: &gtk::Window) -> gtk::Menu {
        let menu = gtk::Menu::new();
        let item = gtk::MenuItem::with_label("probe");
        menu.append(&item);
        menu.set_attach_widget(Some(host));
        item.show();
        menu.realize();
        menu
    }

    /// Inside a notification of the document's, what the mouse does to a
    /// widget of the host's, a menu opened from its window included, goes
    /// nowhere, while what it does to a plugin's docked panel or its own
    /// window arrives; inside one of the view's, and outside any, all of
    /// it arrives. A key for the host's window goes to the panel's widget
    /// alone when that has the focus, and nowhere otherwise.
    pub(crate) fn input_waits_out_the_documents_notification() {
        install_bare_dock();
        let host = rig_window();
        host.show_all();
        let panel = gtk::EventBox::new();
        panel.set_size_request(40, 40);
        panel.set_can_focus(true);
        panel.show();
        let panel: gtk::Widget = panel.upcast();
        open(&panel, "input_gate.so", "Input gate");
        let theirs = gtk::Window::new(gtk::WindowType::Toplevel);
        theirs.show_all();
        let menu = menu_of(&host);
        pump();

        let heard: Rc<RefCell<Vec<&'static str>>> = Rc::default();
        let listen = |widget: &gtk::Widget, name: &'static str| {
            let heard = Rc::clone(&heard);
            widget.connect_event(move |_, event| {
                if matches!(
                    event.event_type(),
                    gdk::EventType::ButtonRelease | gdk::EventType::KeyRelease
                ) {
                    heard.borrow_mut().push(name);
                }
                gtk::glib::Propagation::Stop
            })
        };
        let widgets: [(gtk::Widget, &'static str); 4] = [
            (host.clone().upcast(), "host"),
            (menu.clone().upcast(), "menu"),
            (panel.clone(), "panel"),
            (theirs.clone().upcast(), "theirs"),
        ];
        let ids: Vec<_> = widgets.iter().map(|(w, name)| listen(w, name)).collect();
        // A button's release: a key would go to the window around the
        // panel, and a press sets grabs going.
        let all = {
            let widgets = widgets.clone();
            let heard = Rc::clone(&heard);
            Rc::new(move || {
                heard.borrow_mut().clear();
                for (widget, _) in &widgets {
                    event(widget, gdk::ffi::GDK_BUTTON_RELEASE);
                }
                heard.borrow().clone()
            })
        };
        assert_eq!(all(), ["host", "menu", "panel", "theirs"], "outside any");

        sci_relay::add_test_targets(&[handler]);
        let inside: Rc<RefCell<Vec<&'static str>>> = Rc::default();
        let told = Rc::new(Cell::new(0));
        IN_HANDLER.with(|f| {
            let (all, inside, told) = (Rc::clone(&all), Rc::clone(&inside), Rc::clone(&told));
            *f.borrow_mut() = Some(Box::new(move || {
                told.set(told.get() + 1);
                *inside.borrow_mut() = all();
            }));
        });
        let raise = |code: u32| {
            let mut n = SCNotification::default();
            n.nmhdr.code = code;
            // SAFETY: a whole notification, live for the call.
            unsafe { sci_relay::relay(&raw const n, None, true) };
            inside.take()
        };
        assert_eq!(raise(SCN_SAVEPOINTLEFT), ["panel", "theirs"]);
        assert_eq!(raise(SCN_CHARADDED), ["host", "menu", "panel", "theirs"]);
        assert_eq!(told.get(), 2);

        // A key comes to the window around the panel.
        let key = {
            let heard = Rc::clone(&heard);
            let host: gtk::Widget = host.clone().upcast();
            move || {
                heard.borrow_mut().clear();
                event(&host, gdk::ffi::GDK_KEY_RELEASE);
                heard.borrow().clone()
            }
        };
        IN_HANDLER.with(|f| {
            let inside = Rc::clone(&inside);
            *f.borrow_mut() = Some(Box::new(move || *inside.borrow_mut() = key()));
        });
        gtk::prelude::GtkWindowExt::set_focus(&host, Some(&panel));
        assert_eq!(raise(SCN_SAVEPOINTLEFT), ["panel"]);
        assert_eq!(raise(SCN_CHARADDED), ["host"]);
        let own = host.child().expect("the dock in the rig's window");
        own.set_can_focus(true);
        let listening = listen(&own, "own");
        gtk::prelude::GtkWindowExt::set_focus(&host, Some(&own));
        assert_eq!(raise(SCN_SAVEPOINTLEFT), [""; 0], "the host's own widget");
        own.disconnect(listening);
        gtk::prelude::GtkWindowExt::set_focus(&host, None::<&gtk::Widget>);
        assert_eq!(raise(SCN_SAVEPOINTLEFT), [""; 0]);
        IN_HANDLER.with(RefCell::take);

        for ((widget, _), id) in widgets.iter().zip(ids) {
            widget.disconnect(id);
        }
        finish(&panel);
        // SAFETY: this scenario's own window.
        unsafe {
            theirs.destroy();
            menu.destroy();
        }
        host.hide();
        pump();
    }
}
