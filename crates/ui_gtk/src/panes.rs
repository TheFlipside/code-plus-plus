//! The two editor views on screen, on GTK.
//!
//! The shell knows which tab is in which view and which view is in front
//! (`codepp_shell::panes`). This module is the widgets: each view is a
//! column of its own, a tab strip over a Scintilla, and the two columns are
//! the children of a `GtkPaned`, which gives the one shown alone the whole
//! width. The second column is made with its view
//! (`crate::plugin::ensure_second_view`), so a session that never uses it
//! makes none of it.

use codepp_core::session::WHOLE_SPLIT;
use codepp_editor::EditorHandle;
use codepp_shell::{Pane, Shell};
use gtk::glib;
use gtk::prelude::*;

use crate::state::{state_is_free, with_state, GtkUi, GtkUiState};
use crate::tabs::TabStrip;

/// The narrowest the splitter makes a view.
const MIN_VIEW_PX: i32 = 60;
/// How far two shares of the width, out of [`WHOLE_SPLIT`], may lie apart
/// and be one place of the splitter: a few pixels.
const SAME_SPLIT: u32 = 50;

/// The editor cell's two columns.
pub struct Columns {
    /// The splitter. The columns are its children for good: a view is
    /// hidden with its column, never taken out.
    pub paned: gtk::Paned,
    /// The main view's column.
    pub main: gtk::Box,
    /// The second view's, once it is made.
    pub second: Option<gtk::Box>,
    /// The splitter has been put where the session had it, or in the
    /// middle, once. From then on it stays where the user leaves it.
    centred: bool,
    /// The view the keyboard was last given to with the front.
    focused: Pane,
}

impl Columns {
    /// The main view's column alone: `strip` over `sci_widget`.
    pub fn new(strip: &TabStrip, sci_widget: &gtk::Widget) -> Self {
        let paned = gtk::Paned::new(gtk::Orientation::Horizontal);
        let main = column(strip, sci_widget);
        // Both columns take their share of a resize, and neither gets
        // narrower than it asks for.
        paned.pack1(&main, true, false);
        Self {
            paned,
            main,
            second: None,
            centred: false,
            focused: Pane::Main,
        }
    }

    /// `pane`'s column.
    fn of(&self, pane: Pane) -> Option<&gtk::Box> {
        match pane {
            Pane::Main => Some(&self.main),
            Pane::Second => self.second.as_ref(),
        }
    }
}

/// The second view's column, `strip` over `widget`, as `paned`'s other
/// child: hidden until it has a tab, whatever is shown around it.
pub(crate) fn second_column(
    paned: &gtk::Paned,
    strip: &TabStrip,
    widget: &gtk::Widget,
) -> gtk::Box {
    let second = column(strip, widget);
    second.show_all();
    second.hide();
    second.set_no_show_all(true);
    paned.pack2(&second, true, false);
    second
}

/// `strip` over `sci`, in a box.
fn column(strip: &TabStrip, sci: &gtk::Widget) -> gtk::Box {
    let column = gtk::Box::new(gtk::Orientation::Vertical, 0);
    column.set_size_request(MIN_VIEW_PX, -1);
    column.pack_start(&strip.notebook, false, false, 0);
    column.pack_start(sci, true, true, 0);
    column
}

impl GtkUiState {
    /// The editor of the view in front, the one every command acts on.
    pub fn editor(&self) -> EditorHandle {
        self.view(self.shell.front_pane())
            .unwrap_or(self.main_editor)
    }

    /// The other view than `pane`'s, if both are shown.
    pub(crate) fn shown_beside(&self, pane: Pane) -> Option<EditorHandle> {
        self.shell
            .both_panes_shown()
            .then(|| self.view(pane.other()))
            .flatten()
    }

    /// `pane`'s editor, or `None` for a second view not made yet.
    pub fn view(&self, pane: Pane) -> Option<EditorHandle> {
        match pane {
            Pane::Main => Some(self.main_editor),
            Pane::Second => self.second_view.as_ref().map(|view| view.editor),
        }
    }

    /// `pane`'s Scintilla widget, or `None` for a second view not made yet.
    pub fn view_widget(&self, pane: Pane) -> Option<&gtk::Widget> {
        match pane {
            Pane::Main => Some(&self.sci_widget),
            Pane::Second => self.second_view.as_ref().map(|view| &view.second_widget),
        }
    }

    /// The widget of the view in front.
    pub fn editor_widget(&self) -> gtk::Widget {
        self.view_widget(self.shell.front_pane())
            .unwrap_or(&self.sci_widget)
            .clone()
    }

    /// `pane`'s tab strip, or `None` for a second view not made yet.
    pub fn strip(&self, pane: Pane) -> Option<&TabStrip> {
        match pane {
            Pane::Main => Some(&self.tabs),
            Pane::Second => self.second_view.as_ref().map(|view| &view.tabs),
        }
    }

    /// The tab at `place` in `pane`'s strip, as an index of `Shell::tabs`.
    pub fn tab_at(&self, pane: Pane, place: usize) -> Option<usize> {
        self.shell.strip(pane).get(place).copied()
    }
}

/// The splitter's place, of a cell `width` wide, for the main view's `share`
/// of it out of [`WHOLE_SPLIT`]; and the share for a place.
fn position_for(share: u32, width: i32) -> i32 {
    let at = i64::from(width) * i64::from(share) / i64::from(WHOLE_SPLIT);
    i32::try_from(at).unwrap_or(width)
}

fn share_for(position: i32, width: i32) -> u32 {
    let share = i64::from(position) * i64::from(WHOLE_SPLIT) / i64::from(width.max(1));
    u32::try_from(share).unwrap_or_default().min(WHOLE_SPLIT)
}

/// Tell the shell where the splitter is, for the session: before each save,
/// and before a view is hidden. Only once it has left the middle, or the
/// place the session had it in, which a resize of the window rounds.
pub(crate) fn sync_to_shell() {
    with_state(|st| {
        let paned = &st.columns.paned;
        let width = paned.allocated_width();
        let both = Pane::BOTH
            .into_iter()
            .all(|pane| st.columns.of(pane).is_some_and(gtk::Box::get_visible));
        if !st.columns.centred || !both || width <= 1 {
            return;
        }
        let share = share_for(paned.position(), width);
        let known = st.shell.view_split().unwrap_or(WHOLE_SPLIT / 2);
        if share.abs_diff(known) > SAME_SPLIT {
            st.shell.set_view_split(share);
        }
    });
}

/// Show the views the shell has tabs in, and give the keyboard to the one
/// in front, if the front has moved and the other view or a tab strip had
/// it. Cheap while neither changed, so it is called after anything that may
/// have moved a tab or the front.
///
/// Called with no borrow of the state held: hiding a widget and moving the
/// focus run signal handlers on the spot.
pub(crate) fn sync_views() {
    sync_to_shell();
    let Some((wanted, centre, front, refocus)) = with_state(|st| {
        let shown = |pane| st.shell.pane_is_shown(pane);
        let wanted: Vec<(gtk::Box, bool)> = Pane::BOTH
            .into_iter()
            .filter_map(|pane| Some((st.columns.of(pane)?.clone(), shown(pane))))
            .filter(|(column, show)| column.get_visible() != *show)
            .collect();
        let centre = (st.shell.both_panes_shown() && !st.columns.centred).then(|| {
            let share = st.shell.view_split().unwrap_or(WHOLE_SPLIT / 2);
            (st.columns.paned.clone(), share)
        });
        let front = st.shell.front_pane();
        let refocus = front != st.columns.focused;
        st.columns.focused = front;
        // Not out of a dialog, or a plugin's widget in this window.
        let focus = st.window.focused_widget();
        let was_here = focus.is_none_or(|focus| {
            Pane::BOTH.into_iter().any(|pane| {
                st.view_widget(pane) == Some(&focus)
                    || st
                        .strip(pane)
                        .is_some_and(|s| s.notebook == focus || focus.is_ancestor(&s.notebook))
            })
        });
        (wanted, centre, st.editor_widget(), refocus && was_here)
    }) else {
        return;
    };
    // The one to show first, so the window is never without an editor.
    for (column, show) in wanted.iter().filter(|(_, show)| *show) {
        column.set_visible(*show);
    }
    for (column, show) in wanted.iter().filter(|(_, show)| !*show) {
        column.set_visible(*show);
    }
    if let Some((paned, share)) = centre {
        // Half each unless the session says otherwise, as in Notepad++, but
        // for the splitter's few pixels.
        let width = paned.allocated_width();
        if width > 1 {
            paned.set_position(position_for(share, width));
            with_state(|st| st.columns.centred = true);
            repaint_window();
        }
    }
    if !wanted.is_empty() {
        crate::menu::refresh_focus_other();
    }
    if refocus {
        front.grab_focus();
    }
}

/// Draw the main window again, once what is due has been drawn. Where the
/// pointer is over the splitter as the window of a session with both views
/// comes up, GTK leaves the menu bar and the toolbar undrawn until something
/// draws all of the window (measured, GTK 3.24.52 under X11).
fn repaint_window() {
    glib::idle_add_local_full(glib::Priority::LOW, || {
        crate::at_callback_boundary("panes:repaint_window", glib::ControlFlow::Break, || {
            with_state(|st| st.window.queue_draw());
            glib::ControlFlow::Break
        })
    });
}

/// Give the keyboard to the view in front.
pub(crate) fn focus_front() {
    if let Some(front) = with_state(|st| st.editor_widget()) {
        front.grab_focus();
    }
}

/// `pane`'s editor has taken the keyboard (`SCN_FOCUSIN`). If its tab is not
/// the one in front, that view comes to the front, as in Notepad++: at once
/// where the host may act, and otherwise from an idle.
pub(crate) fn view_focused(pane: Pane) {
    if !state_is_free() || crate::drains_are_held() {
        // Any of the two may hold it up: the state is borrowed by what moved
        // the focus, or a plugin runs a loop of its own.
        glib::idle_add_local_once(move || {
            crate::at_callback_boundary("panes:view_focused", (), || {
                if !crate::drains_are_held() && has_focus(pane) {
                    go_to_focused(pane);
                }
            });
        });
        return;
    }
    go_to_focused(pane);
}

/// Whether the main window gives its keys to `pane`'s editor.
fn has_focus(pane: Pane) -> bool {
    with_state(|st| {
        let focus = st.window.focused_widget();
        focus.is_some() && focus.as_ref() == st.view_widget(pane)
    })
    .unwrap_or(false)
}

/// Go to `pane`, which the user has clicked into. Delivered once GTK is done
/// with the click.
fn go_to_focused(pane: Pane) {
    if go_to_pane(pane) {
        crate::deliver_after_signal();
    }
}

/// Bring `pane` to the front, with the tab it shows. Returns whether the
/// front moved. Delivers nothing: the caller does, once it is done.
pub(crate) fn go_to_pane(pane: Pane) -> bool {
    crate::capture_active_dirty();
    let moved = with_state(|st| {
        let (shell, mut ui) = st.split();
        shell.go_to_pane(&mut ui, pane)
    })
    .unwrap_or(false);
    if moved {
        crate::after_front_moved();
    }
    moved
}

/// `pane`'s tab `id` was pressed, which it shows already: go to that view.
/// The strip itself tells nobody, since its page does not change. From an
/// idle, because going there builds the strip's labels anew, the pressed
/// one among them.
pub(crate) fn tab_pressed(pane: Pane, id: i32) {
    glib::idle_add_local_full(glib::Priority::HIGH, move || {
        crate::at_callback_boundary("panes:tab_pressed", glib::ControlFlow::Break, || {
            if crate::drains_are_held() {
                return glib::ControlFlow::Break;
            }
            let shows_it = with_state(|st| {
                let front = st.shell.front_of(pane);
                front.is_some_and(|idx| st.shell.tabs[idx].id == id)
            });
            if shows_it == Some(true) && go_to_pane(pane) {
                crate::deliver_queued();
            }
            glib::ControlFlow::Break
        })
    });
}

/// View → Focus on Another View.
pub(crate) fn focus_other_view() {
    let other = with_state(|st| st.shell.other_pane_to_focus()).flatten();
    if other.is_some_and(go_to_pane) {
        crate::drain_shell();
    }
}

/// Move the tab in front to the other view (`Shell::move_to_other_pane`),
/// making that view first if need be, and tell the plugins.
pub(crate) fn move_to_other_view() {
    put_in_other_view(Shell::can_move_to_other_pane, |shell, ui| {
        shell.move_to_other_pane(ui)
    });
}

/// Show the tab in front in the other view too
/// (`Shell::clone_to_other_pane`), making that view first if need be, and
/// tell the plugins.
pub(crate) fn clone_to_other_view() {
    put_in_other_view(Shell::can_clone_to_other_pane, |shell, ui| {
        shell.clone_to_other_pane(ui)
    });
}

/// Leave the tab in front in this view alone, before it is closed for good.
pub(crate) fn leave_one_view() {
    let _plumbing = codepp_editor::HostPlumbing::enter();
    with_state(|st| {
        let (shell, mut ui) = st.split();
        if let Some(idx) = shell.active_tab {
            shell.leave_one_view(&mut ui, idx);
        }
    });
    // The close that follows may not happen: the strips show what is.
    crate::refresh_tab_chrome();
}

/// `put` the tab in front in the other view, if it `can` go there.
fn put_in_other_view(can: fn(&Shell) -> bool, put: fn(&mut Shell, &mut GtkUi) -> bool) {
    // Not from inside a notification of a document's own: this takes
    // documents on and off the views.
    if codepp_plugin_host::sci_relay::document_is_notifying() {
        return;
    }
    crate::capture_active_dirty();
    let can = with_state(|st| can(&st.shell)).unwrap_or(false);
    if !can || crate::plugin::ensure_second_view().is_null() {
        return;
    }
    // The host's own work: no plugin hears of what the documents going on
    // and off the views notify.
    let plumbing = codepp_editor::HostPlumbing::enter();
    let moved = with_state(|st| {
        let (shell, mut ui) = st.split();
        put(shell, &mut ui)
    })
    .unwrap_or(false);
    drop(plumbing);
    if moved {
        crate::after_front_moved();
        crate::drain_shell();
    }
}

#[cfg(test)]
mod tests {
    use super::{position_for, share_for, SAME_SPLIT, WHOLE_SPLIT};

    /// The place a session had the splitter in is the place it comes back
    /// to, at another width too, and reads as the same one.
    #[test]
    fn a_place_of_the_splitter_survives_its_share() {
        for width in [200, 1_021, 3_840] {
            for at in [0, 1, width / 3, width / 2, width - 1, width] {
                let share = share_for(at, width);
                assert!(share <= WHOLE_SPLIT);
                assert!(
                    (position_for(share, width) - at).abs() <= 1,
                    "{at} of {width}"
                );
                let wider = position_for(share, width * 2);
                assert!(share_for(wider, width * 2).abs_diff(share) <= SAME_SPLIT);
            }
        }
        assert_eq!(share_for(-4, 100), 0);
        assert_eq!(share_for(400, 100), WHOLE_SPLIT);
    }
}

#[cfg(test)]
mod source_guards {
    use crate::source_scan::code_only;

    /// The code of `fn name` of this module, strings and white space gone.
    fn body(name: &str) -> String {
        body_in(include_str!("panes.rs"), name)
    }

    fn body_in(src: &str, name: &str) -> String {
        let src = src.replace("\r\n", "\n");
        let from = src.find(&format!("fn {name}(")).expect("the function");
        let end = src[from..].find("\n}\n").expect("its end") + from;
        code_only(&src[from..end])
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect()
    }

    /// Check that `steps` are in `code`, in that order.
    fn in_order(code: &str, steps: &[&str]) {
        let mut from = 0;
        for step in steps {
            let at = code[from..].find(step);
            from += at.unwrap_or_else(|| panic!("`{step}` is gone or out of order")) + step.len();
        }
    }

    /// A session comes back with both views: each tab in its place before
    /// the file named at the start is opened, the second view made for what
    /// is in it or given up, and both bound. Load Session makes it for a
    /// file in it, and keeps the binding from the plugins.
    #[test]
    fn sessions_put_both_views_back() {
        let lib = include_str!("lib.rs");
        in_order(
            &body_in(lib, "restore_session"),
            &[
                "shell.restore_entry(&mutui,entry);",
                "st.shell.arrange_restored();",
                "st.shell.pane_is_shown(Pane::Second)",
                "ifsecond&&plugin::ensure_second_view().is_null(){\
                 with_state(|st|st.shell.leave_second_view());}",
                "shell.bind_both_views(&mutui);",
                "ifletSome(path)=initial_path{",
            ],
        );
        in_order(
            &body_in(lib, "run"),
            &[
                "menu::apply_saved_view_settings();",
                "window.show_all();",
                "panes::sync_views();",
                "plugin::restore_panel_plugins();",
                "panes::focus_front();",
            ],
        );
        in_order(
            &body_in(include_str!("menu.rs"), "on_load_session"),
            &[
                "ifdoc.uses_second_view(){crate::plugin::ensure_second_view();}",
                "crate::capture_active_dirty();",
                "shell.load_npp_session(&mutui,doc,pristine,codepp_shell::NetworkPaths::Refused)",
                "rebind_active_view();",
            ],
        );
        assert!(body_in(lib, "capture_ui_state_to_shell").contains("panes::sync_to_shell();"));
        assert!(
            body("sync_to_shell")
                .contains("ifshare.abs_diff(known)>SAME_SPLIT{st.shell.set_view_split(share);}"),
            "a splitter nobody moved is recorded, or drifts"
        );
    }

    /// What no display test can see without a plugin, a dialog or a nested
    /// loop: a move refused inside a document's own notification and kept
    /// from the plugins, the front moved only where the host may act, the
    /// keyboard left to a dialog, and plugins told in the end.
    #[test]
    fn the_views_follow_the_shell() {
        in_order(
            &body("sync_views"),
            &[
                "sync_to_shell();",
                "column.set_visible(",
                "st.columns.centred=true);repaint_window();",
            ],
        );
        in_order(
            &body("put_in_other_view"),
            &[
                "ifcodepp_plugin_host::sci_relay::document_is_notifying(){return;}",
                "crate::capture_active_dirty();",
                "can(&st.shell)",
                "if!can||crate::plugin::ensure_second_view().is_null(){return;}",
                "letplumbing=codepp_editor::HostPlumbing::enter();",
                "put(shell,&mutui)",
                "drop(plumbing);",
                "ifmoved{crate::after_front_moved();crate::drain_shell();}",
            ],
        );
        for (name, calls) in [
            (
                "move_to_other_view",
                "Shell::can_move_to_other_pane,|shell,ui|{shell.move_to_other_pane(ui)}",
            ),
            (
                "clone_to_other_view",
                "Shell::can_clone_to_other_pane,|shell,ui|{shell.clone_to_other_pane(ui)}",
            ),
        ] {
            assert!(body(name).contains(calls), "{name}");
        }
        // A tab in both strips is told apart by the strip pressed, and is
        // dragged in it; what closes it for good takes it out of both.
        assert!(body("tab_pressed").contains("ifshows_it==Some(true)&&go_to_pane(pane){"));
        let (tabs, lib) = (include_str!("tabs.rs"), include_str!("lib.rs"));
        let (menu, plugin) = (include_str!("tab_menu.rs"), include_str!("plugin.rs"));
        for (src, what) in [
            (tabs, "crate::panes::tab_pressed(pane,id);"),
            (
                lib,
                "with_state(|st|st.shell.move_in_strip(pane,from,numasusize))",
            ),
            (lib, "pane,&st.shell.strip_tabs(pane),"),
            (
                menu,
                "C::CloneToOtherView=>crate::panes::clone_to_other_view(),",
            ),
            (
                menu,
                "crate::panes::leave_one_view();crate::close_active_tab();",
            ),
            (plugin, "letneeds_rebind=shell.front()!=pre_front&&"),
        ] {
            let squashed: String = src.split_whitespace().collect();
            assert!(squashed.contains(what), "`{what}` is gone");
        }
        in_order(
            &body("view_focused"),
            &[
                "if!state_is_free()||crate::drains_are_held(){",
                "if!crate::drains_are_held()&&has_focus(pane){go_to_focused(pane);}",
                "return;}go_to_focused(pane);",
            ],
        );
        assert!(
            body("go_to_focused").contains("ifgo_to_pane(pane){crate::deliver_after_signal();}")
        );
        in_order(
            &body("go_to_pane"),
            &[
                "crate::capture_active_dirty();",
                "shell.go_to_pane(",
                "crate::after_front_moved();",
            ],
        );
        in_order(
            &body("sync_views"),
            &[
                "letrefocus=front!=st.columns.focused;",
                "refocus&&was_here)})else{return;};",
                "ifwidth>1{paned.set_position(position_for(share,width));with_state(|st|st.columns.centred=true);repaint_window();}",
                "if!wanted.is_empty(){crate::menu::refresh_focus_other();}",
                "ifrefocus{front.grab_focus();}",
            ],
        );
        assert!(body("tab_at").contains("self.shell.strip(pane).get(place).copied()"));
    }
}

/// The two views in a real window, with the state the backend runs on.
/// Driven by `crate::display_tests`.
#[cfg(test)]
pub(crate) mod display_tests {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::Arc;

    use codepp_scintilla_sys::{
        scintilla_new, SCI_GETLENGTH, SCI_GETWRAPMODE, SCI_INSERTTEXT, SCI_SETEOLMODE,
        SCI_SETSAVEPOINT, SCI_SETSEL, SCI_SETTEXT, SC_EOL_LF,
    };
    use codepp_shell::UiPlatform;
    use gtk::glib::translate::FromGlibPtrNone;

    use super::*;

    /// Install a state over real widgets, with one untitled tab, in a shown
    /// window, as `crate::run` does but for what the views do not touch.
    fn install() {
        gtk::init().expect("gtk::init failed — no display?");
        let window = gtk::Window::new(gtk::WindowType::Toplevel);
        window.set_default_size(900, 500);
        let tabs = TabStrip::new();
        // SAFETY: after `gtk::init`; the state below keeps the widget.
        let sci_ptr = unsafe { scintilla_new() };
        let sci_widget =
            unsafe { gtk::Widget::from_glib_none(sci_ptr.cast::<gtk::ffi::GtkWidget>()) };
        // SAFETY: the live widget just made.
        let editor = unsafe { EditorHandle::from_gtk_widget(sci_ptr) }.expect("an editor");
        let (docmap_sci, docmap_editor) = crate::build_docmap_miniature().expect("a miniature");
        let columns = Columns::new(&tabs, &sci_widget);
        let fif_paned = gtk::Paned::new(gtk::Orientation::Vertical);
        fif_paned.pack1(&columns.paned, true, false);
        let fif_dock = crate::fif::build_dock(&fif_paned);
        window.add(&fif_paned);
        let menu = crate::menu::build();
        let state = GtkUiState {
            window: window.clone(),
            sci_widget: sci_widget.clone(),
            sci_ptr,
            main_editor: editor,
            second_view: None,
            columns,
            docmap: crate::docmap::DocMapPanel::build(&docmap_sci),
            docmap_sci,
            docmap_editor,
            status: crate::status::StatusBar::new(),
            menu_bar: menu.bar,
            menu_row: menu.row,
            toolbar: gtk::Toolbar::new(),
            tabs: tabs.clone(),
            shell: Shell::new(Arc::new(|| {})).expect("a shell"),
            find_replace: None,
            fif_dock,
            workspace: crate::workspace::WorkspacePanel::build(),
            select_mark: crate::menu::SelectMarkMode::None,
        };
        crate::state::install(&Rc::new(RefCell::new(state)));
        crate::connect_sci_relay(&sci_widget);
        crate::connect_view(&sci_widget, editor, &tabs, Pane::Main);
        new_tab();
        window.show_all();
        pump();
    }

    fn new_tab() -> i32 {
        let id = with_state(|st| {
            let (shell, mut ui) = st.split();
            shell.new_untitled(&mut ui);
            shell.active().expect("a tab").id
        });
        crate::rebind_active_view();
        id.expect("the state")
    }

    /// Run the main loop for a moment: layouts and idles are done then, and
    /// a caret that blinks keeps it from ever being idle for good.
    fn pump() {
        let until = std::time::Instant::now() + std::time::Duration::from_millis(150);
        while std::time::Instant::now() < until {
            gtk::main_iteration_do(false);
        }
    }

    fn type_text(pane: Pane, text: &str) {
        let view = with_state(|st| st.view(pane)).flatten().expect("the view");
        let text = std::ffi::CString::new(text).expect("no NUL");
        view.send(SCI_INSERTTEXT, 0, text.as_ptr() as isize);
    }

    /// What is on screen: each view's pages, or `None` for a hidden view;
    /// the view in front; and the one the window's keys go to.
    type Seen = ([Option<u32>; 2], Pane, Option<Pane>);

    fn seen() -> Seen {
        with_state(|st| {
            let pages = Pane::BOTH.map(|pane| {
                let column = st.columns.of(pane)?;
                column
                    .is_visible()
                    .then(|| st.strip(pane).expect("a strip").notebook.n_pages())
            });
            let focus = st.window.focused_widget();
            let keys = Pane::BOTH
                .into_iter()
                .find(|&pane| focus.is_some() && st.view_widget(pane) == focus.as_ref());
            (pages, st.shell.front_pane(), keys)
        })
        .expect("the state")
    }

    fn dirty(id: i32) -> bool {
        with_state(|st| st.shell.tabs.iter().any(|t| t.id == id && t.dirty)).expect("the state")
    }

    /// A tab moves to the second view, which is shown beside the main one
    /// and gets the keyboard; each view's text, unsaved marker and strip are
    /// its own; the front follows the keyboard, a press on the other view's
    /// tab and Focus on Another View; and a view left by its last tab goes,
    /// the main one too.
    pub(crate) fn tabs_move_between_two_views_on_screen() {
        const MAIN: Option<Pane> = Some(Pane::Main);
        const SECOND: Option<Pane> = Some(Pane::Second);
        install();
        with_state(|st| st.sci_widget.clone())
            .expect("the state")
            .grab_focus();
        let only = with_state(|st| st.shell.tabs[0].id).expect("the state");
        // As a plugin's load makes it: hidden, whatever the window shows.
        assert!(!crate::plugin::ensure_second_view().is_null());
        with_state(|st| st.window.clone())
            .expect("the state")
            .show_all();
        pump();
        assert_eq!(seen(), ([Some(1), None], Pane::Main, MAIN), "made hidden");
        move_to_other_view();
        pump();
        assert_eq!(seen(), ([Some(1), None], Pane::Main, MAIN), "the only tab");

        type_text(Pane::Main, "one");
        let second = new_tab();
        type_text(Pane::Main, "second");
        // As a load leaves it: nothing unsaved.
        with_state(|st| st.main_editor.send(SCI_SETSAVEPOINT, 0, 0));
        crate::refresh_tab_chrome();
        assert!(dirty(only) && !dirty(second));
        move_to_other_view();
        pump();
        assert_eq!(seen(), ([Some(1), Some(1)], Pane::Second, SECOND));
        let lengths =
            with_state(|st| Pane::BOTH.map(|p| st.view(p).map(|v| v.send(SCI_GETLENGTH, 0, 0))));
        assert_eq!(lengths, Some([Some(3), Some(6)]));
        // Half each, but for the splitter.
        let (left, right) = with_state(|st| {
            let w = |p| st.view_widget(p).expect("a view").allocated_width();
            (w(Pane::Main), w(Pane::Second))
        })
        .expect("the state");
        assert!((left - right).abs() <= 8 && left > 300, "{left} {right}");

        // Typed into, each tab is marked by its own view.
        type_text(Pane::Second, "x");
        assert!(dirty(second));
        with_state(|st| st.main_editor.send(SCI_SETSAVEPOINT, 0, 0));
        type_text(Pane::Second, "y");
        assert!(!dirty(only), "the other view's tab kept an old marker");

        // The keyboard going to a view brings it to the front.
        view_focused(Pane::Main);
        pump();
        assert_eq!(seen(), ([Some(1), Some(1)], Pane::Main, MAIN));
        view_focused(Pane::Main);
        assert_eq!(seen().1, Pane::Main);
        tab_pressed(Pane::Second, second);
        pump();
        assert_eq!(seen(), ([Some(1), Some(1)], Pane::Second, SECOND));
        focus_other_view();
        pump();
        assert_eq!(seen(), ([Some(1), Some(1)], Pane::Main, MAIN));

        // View settings are both views', from whichever is in front.
        focus_other_view();
        crate::menu::on_word_wrap(true);
        let wrap = with_state(|st| {
            Pane::BOTH.map(|p| st.view(p).map(|v| v.send(SCI_GETWRAPMODE, 0, 0) != 0))
        });
        assert_eq!(wrap, Some([Some(true); 2]));
        crate::menu::symbol_display_tests::show_symbol_and_the_toolbar_agree();

        // A tab of the main view made with that one in front.
        focus_other_view();
        new_tab();
        assert_eq!(seen().0, [Some(2), Some(1)]);

        // The main view emptied: the second has the window to itself, and
        // the tab bars hidden and shown there are both views'.
        move_to_other_view();
        focus_other_view();
        move_to_other_view();
        pump();
        assert_eq!(seen(), ([None, Some(3)], Pane::Second, SECOND));
        with_state(|st| {
            let (_, mut ui) = st.split();
            assert!(!ui.is_tabbar_hidden(), "hidden with its column only");
            assert!(!ui.set_tabbar_hidden(true));
            assert!(ui.is_tabbar_hidden());
            assert!(ui.set_tabbar_hidden(false));
        });
        // And back, until the second view has none.
        for left in [Some(2), Some(1), None] {
            if seen().1 == Pane::Main {
                focus_other_view();
            }
            move_to_other_view();
            pump();
            assert_eq!(seen().0[1], left);
            assert_eq!(seen().1, Pane::Main);
        }
        assert_eq!(seen(), ([Some(3), None], Pane::Main, MAIN));
        clones_on_screen();
        cut_takes_the_line_of_a_focused_view_only();
        a_copied_line_is_pasted_as_one();
        crate::state::uninstall();
    }

    /// Ctrl+X with nothing selected takes the caret's line with the keyboard
    /// in the editor, nothing with it in a list, and from a text field what is
    /// selected there. The window has the key in each case.
    fn cut_takes_the_line_of_a_focused_view_only() {
        let (view, text) = with_state(|st| (st.editor_widget(), st.editor())).expect("the state");
        let length = || text.send(SCI_GETLENGTH, 0, 0);
        type_text(seen().1, "a\nb");
        let window = with_state(|st| st.window.clone()).expect("the state");
        let below = window.child().and_downcast::<gtk::Paned>();
        let list = below
            .and_then(|paned| paned.child2())
            .and_downcast::<gtk::Box>();
        let list = list.expect("the results' dock");
        let (field, tree) = (gtk::Entry::new(), gtk::TreeView::new());
        list.add(&field);
        list.add(&tree);
        list.show_all();
        pump();
        let start = length();
        tree.grab_focus();
        crate::menu::on_cut();
        assert_eq!(length(), start, "the list has the keyboard");
        field.set_text("field");
        field.grab_focus();
        field.select_region(0, 2);
        crate::menu::on_cut();
        assert_eq!((length(), field.text().as_str()), (start, "eld"));
        view.grab_focus();
        crate::menu::on_cut();
        assert!(length() < start, "the editor has it");
    }

    /// A line copied with nothing selected is pasted above the caret's line,
    /// from inside it, and at the caret over a selection or once something
    /// else is on the clipboard.
    fn a_copied_line_is_pasted_as_one() {
        let text = with_state(|st| st.editor()).expect("the state");
        let paste_into = |from: usize, to: isize| {
            text.send(SCI_SETTEXT, 0, c"one\ntwo".as_ptr() as isize);
            text.send(SCI_SETSEL, from, to);
            crate::menu::on_paste();
            pump();
            with_state(|st| st.split().1.get_buffer_text()).expect("the state")
        };
        text.send(SCI_SETEOLMODE, SC_EOL_LF, 0);
        text.send(SCI_SETTEXT, 0, c"line".as_ptr() as isize);
        crate::menu::on_copy();
        assert_eq!(paste_into(5, 5), "one\nline\ntwo");
        assert_eq!(paste_into(5, 6), "one\ntline\no");
        gtk::Clipboard::get(&gtk::gdk::SELECTION_CLIPBOARD).set_text("x\n");
        assert_eq!(paste_into(5, 5), "one\ntx\nwo");
    }

    /// With both views shown: the splitter in the middle is nothing to keep,
    /// and one moved is put back there by the next start.
    fn the_session_keeps_the_splitter() {
        let split = || with_state(|st| st.shell.view_split()).expect("the state");
        let paned = with_state(|st| st.columns.paned.clone()).expect("the state");
        let width = paned.allocated_width();
        sync_to_shell();
        assert_eq!(split(), None, "never moved");
        paned.set_position(width / 4);
        pump();
        sync_to_shell();
        let share = split().expect("moved");
        assert!(share.abs_diff(2_500) <= SAME_SPLIT, "{share}");
        // As a start finds it.
        paned.set_position(width / 2);
        with_state(|st| st.columns.centred = false);
        sync_views();
        pump();
        assert!((paned.position() - width / 4).abs() <= 2);
        assert_eq!(split(), Some(share));
    }

    /// The View menu's toggles a session had on are on in both views.
    fn both_views_have_the_saved_settings() {
        let wrap = || {
            with_state(|st| {
                Pane::BOTH.map(|p| st.view(p).expect("a view").send(SCI_GETWRAPMODE, 0, 0))
            })
            .expect("the state")
        };
        let save = |word_wrap| {
            with_state(|st| {
                let mut view = st.shell.saved_view_settings();
                view.word_wrap = word_wrap;
                st.shell.set_view_settings(view);
            });
            crate::menu::apply_saved_view_settings();
        };
        let was = wrap();
        save(false);
        assert_eq!(wrap(), [0, 0]);
        save(true);
        assert!(wrap().iter().all(|&mode| mode != 0), "{:?}", wrap());
        save(was[0] != 0);
        assert_eq!(wrap(), was);
    }

    /// The tab in front shown in both views: what is typed into one is in
    /// the other, a press on either strip goes to that view's, and a close
    /// asks nothing and leaves the other.
    fn clones_on_screen() {
        let id = with_state(|st| st.shell.active().map(|t| t.id)).flatten();
        let id = id.expect("a tab");
        clone_to_other_view();
        pump();
        assert_eq!(
            seen(),
            ([Some(3), Some(1)], Pane::Second, Some(Pane::Second))
        );
        let docs = || {
            with_state(|st| {
                Pane::BOTH.map(|p| {
                    let view = st.view(p).expect("a view");
                    let doc = view.send(codepp_scintilla_sys::SCI_GETDOCPOINTER, 0, 0);
                    (doc, view.send(SCI_GETLENGTH, 0, 0))
                })
            })
            .expect("the state")
        };
        the_session_keeps_the_splitter();
        both_views_have_the_saved_settings();
        let before = docs()[0].1;
        type_text(Pane::Second, "typed");
        let now = docs();
        assert_eq!(now[0], now[1], "one document");
        assert_eq!(now[0].1, before + 5);
        assert!(dirty(id));
        tab_pressed(Pane::Main, id);
        pump();
        assert_eq!(seen().1, Pane::Main);
        crate::select_tab_in(Pane::Second, id);
        assert_eq!(seen().1, Pane::Second);
        // Unsaved, and still nothing to ask: the prompt would hang this.
        assert!(crate::close_tab_in(Pane::Main, id));
        pump();
        assert_eq!(seen().0, [Some(2), Some(1)]);
        assert!(dirty(id));
        // On its own again, it goes back.
        crate::select_tab_in(Pane::Second, id);
        move_to_other_view();
        pump();
        assert_eq!(seen().0, [Some(3), None]);
        clone_to_other_view();
        leave_one_view();
        pump();
        assert_eq!(seen().0, [Some(2), Some(1)]);
    }
}
