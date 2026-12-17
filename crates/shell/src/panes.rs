//! The two editor views, and which tab is in which.
//!
//! Notepad++ has a main and a second editor view side by side, each with a
//! tab strip of its own, and hides the one that has nothing to show. Code++
//! keeps every open tab in one list, [`Shell::tabs`], the main view's tabs
//! before the second's, each tab saying which view it is in ([`Tab::pane`]).
//! So everything that looks a tab up by its id, its file or its document
//! covers both views without knowing there are two, and a tab strip shows
//! one contiguous run of the list ([`Shell::pane_tabs`]).
//!
//! [`Shell::active_tab`] is the tab in front of the view the user is in,
//! and that tab's view is the view in front ([`Shell::front_pane`]). The
//! other view keeps its own tab in front ([`Shell::front_of`]), which it
//! goes on showing.
//!
//! "View" already names where an editor stands in its document
//! ([`Tab::view`]), so the code calls the two views panes.

use crate::{
    is_untouched_scratch, slot_behind_pinned_tabs, Notification, SecondViewBuffer, Shell, Tab,
    UiPlatform, HIDDEN_VIEW_BUFFER_IDS,
};
use codepp_plugin_host::dispatch::{MAIN_VIEW, SUB_VIEW};
use std::ops::Range;

/// One of the two editor views.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Pane {
    /// The main view, on the left.
    #[default]
    Main,
    /// The second view, on the right.
    Second,
}

impl Pane {
    /// Both, the main view first.
    pub const BOTH: [Self; 2] = [Self::Main, Self::Second];

    /// The other view.
    #[must_use]
    pub fn other(self) -> Self {
        match self {
            Self::Main => Self::Second,
            Self::Second => Self::Main,
        }
    }

    /// The number plugins know the view by: `MAIN_VIEW` or `SUB_VIEW`.
    #[must_use]
    pub fn npp_view(self) -> i32 {
        match self {
            Self::Main => MAIN_VIEW,
            Self::Second => SUB_VIEW,
        }
    }

    /// The view plugins know by `view`.
    #[must_use]
    pub fn from_npp_view(view: i32) -> Option<Self> {
        Self::BOTH.into_iter().find(|pane| pane.npp_view() == view)
    }

    pub(crate) fn index(self) -> usize {
        match self {
            Self::Main => 0,
            Self::Second => 1,
        }
    }
}

/// What the shell keeps of the two views beside the tabs.
#[derive(Debug)]
pub(crate) struct Panes {
    /// The tab in front of the view that is not in front, by its id, so
    /// that nothing that moves tabs has to keep an index right.
    other_front: Option<i32>,
    /// The buffer each view holds while it is hidden, which only the plugin
    /// messages know ([`crate::HIDDEN_VIEW_BUFFER_IDS`]).
    pub(crate) hidden: [SecondViewBuffer; 2],
    /// Whether each view shows its hidden buffer's empty document, rather
    /// than one a tab put there.
    blank: [bool; 2],
}

impl Default for Panes {
    fn default() -> Self {
        Self {
            other_front: None,
            hidden: [SecondViewBuffer::default(), SecondViewBuffer::default()],
            // A view is made with an empty document of its own. The main
            // one gets its first tab's before anything could ask.
            blank: [true, true],
        }
    }
}

/// The tabs of `pane`, as a range of `tabs`.
pub(crate) fn pane_range(tabs: &[Tab], pane: Pane) -> Range<usize> {
    let split = tabs
        .iter()
        .position(|t| t.pane == Pane::Second)
        .unwrap_or(tabs.len());
    match pane {
        Pane::Main => 0..split,
        Pane::Second => split..tabs.len(),
    }
}

/// Run `f` with `ui` acting on `pane`'s editor view, and back on the one it
/// acted on before. `None` when the backend has not made that view, and
/// then `f` does not run.
pub(crate) fn in_pane<U: UiPlatform, R>(
    ui: &mut U,
    pane: Pane,
    f: impl FnOnce(&mut U) -> R,
) -> Option<R> {
    let before = ui.pane();
    if !ui.use_pane(pane) {
        return None;
    }
    let result = f(ui);
    let back = ui.use_pane(before);
    debug_assert!(back, "the view before was not put back");
    Some(result)
}

impl Shell {
    /// The view in front: the one the tab in front is in, where the user
    /// types and the menus act. The main one while no tab is open.
    #[must_use]
    pub fn front_pane(&self) -> Pane {
        self.active().map_or(Pane::Main, |tab| tab.pane)
    }

    /// `pane`'s tabs, in its strip's order, as a range of [`Self::tabs`]:
    /// the tab at place `n` of the strip is `pane_tabs(pane).start + n`.
    #[must_use]
    pub fn pane_tabs(&self, pane: Pane) -> Range<usize> {
        pane_range(&self.tabs, pane)
    }

    /// Whether the window shows `pane`. A view with no tab is hidden, as in
    /// Notepad++, except that the main one shows while no tab is open.
    #[must_use]
    pub fn pane_is_shown(&self, pane: Pane) -> bool {
        !self.pane_tabs(pane).is_empty() || (pane == Pane::Main && self.tabs.is_empty())
    }

    /// The id plugins know `pane`'s buffer by while that view is hidden.
    #[must_use]
    pub fn hidden_buffer_id(&self, pane: Pane) -> Option<i32> {
        (!self.pane_is_shown(pane)).then_some(HIDDEN_VIEW_BUFFER_IDS[pane.index()])
    }

    /// The hidden view whose buffer `id` names.
    pub(crate) fn hidden_pane_of(&self, id: isize) -> Option<Pane> {
        Pane::BOTH.into_iter().find(|&pane| {
            self.hidden_buffer_id(pane)
                .is_some_and(|b| b as isize == id)
        })
    }

    /// Whether both views are shown.
    #[must_use]
    pub fn both_panes_shown(&self) -> bool {
        Pane::BOTH.into_iter().all(|pane| self.pane_is_shown(pane))
    }

    /// The tab `pane` shows, as an index of [`Self::tabs`], or `None` for a
    /// view with no tab.
    #[must_use]
    pub fn front_of(&self, pane: Pane) -> Option<usize> {
        let tabs = self.pane_tabs(pane);
        match self.active_tab {
            Some(active) if tabs.contains(&active) => Some(active),
            _ => self
                .panes
                .other_front
                .and_then(|id| tabs.clone().find(|&i| self.tabs[i].id == id))
                .or_else(|| tabs.clone().next()),
        }
    }

    /// Whether the tab at `idx` is the one its view shows.
    #[must_use]
    pub fn is_front_tab(&self, idx: usize) -> bool {
        self.tabs
            .get(idx)
            .is_some_and(|tab| self.front_of(tab.pane) == Some(idx))
    }

    /// The place of the tab at `idx` in its own view's strip.
    #[must_use]
    pub fn place_in_pane(&self, idx: usize) -> usize {
        self.tabs
            .get(idx)
            .map_or(0, |tab| idx - self.pane_tabs(tab.pane).start)
    }

    /// Put the tab at `idx` in front, announcing nothing. When that brings
    /// the other view to the front, this one keeps the tab it shows.
    pub(crate) fn set_front(&mut self, idx: usize) {
        if let (Some(old), Some(new)) = (self.active(), self.tabs.get(idx)) {
            if old.pane != new.pane {
                self.panes.other_front = Some(old.id);
            }
        }
        self.active_tab = Some(idx);
    }

    /// Add `tab` at the end of `pane`'s tabs and return its index. The
    /// front does not move.
    pub(crate) fn add_tab(&mut self, pane: Pane, tab: Tab) -> usize {
        let idx = self.pane_tabs(pane).end;
        self.tabs.insert(idx, Tab { pane, ..tab });
        if let Some(active) = self.active_tab.as_mut() {
            if *active >= idx {
                *active += 1;
            }
        }
        idx
    }

    /// Take the tab at `idx` out of the list. Where it was in front of its
    /// view, the next tab there takes its place, else the one before it, as
    /// in Notepad++; and where it was that view's last, the other view
    /// comes to the front.
    pub(crate) fn take_tab(&mut self, idx: usize) -> Tab {
        let pane = self.tabs[idx].pane;
        let was_front = self.is_front_tab(idx);
        let was_active = self.active_tab == Some(idx);
        let tab = self.tabs.remove(idx);
        let left = self.pane_tabs(pane);
        let next = (!left.is_empty()).then(|| idx.min(left.end - 1));
        if was_active {
            self.active_tab = next.or_else(|| self.front_of_other_after(pane));
        } else {
            if let Some(active) = self.active_tab.as_mut() {
                if *active > idx {
                    *active -= 1;
                }
            }
            if was_front {
                self.panes.other_front = next.map(|i| self.tabs[i].id);
            }
        }
        tab
    }

    /// The tab that takes the front when `pane`, the view in front, has
    /// just lost its last tab: the one the other view shows.
    fn front_of_other_after(&mut self, pane: Pane) -> Option<usize> {
        self.active_tab = None;
        let front = self.front_of(pane.other());
        self.panes.other_front = None;
        front
    }

    /// Bind `pane`'s view to the tab it shows, as
    /// [`Self::bind_active_view`] does for the view in front, and leave `ui`
    /// on the view in front.
    pub(crate) fn bind_front<U: UiPlatform>(&mut self, ui: &mut U, pane: Pane) {
        if let Some(idx) = self.front_of(pane) {
            self.bind_and_fill(ui, idx);
            self.show_language(ui, idx);
            // After the language, which styles the document: the folds need
            // the lexer's fold levels.
            self.show_kept_view(ui, idx);
        }
        ui.use_pane(self.front_pane());
    }

    /// Whether `pane`'s view can be showing a document other than that of
    /// the tab in front of it: only while that tab is still loading, has no
    /// document yet, or holds a stale one. An open moves the front when it
    /// is asked for and the view only when its file lands, and a plugin's
    /// switch onto a tab whose load is in flight leaves the view where it
    /// was; every other move of the front binds the view as it happens.
    pub(crate) fn view_may_trail_the_front(&self, pane: Pane) -> bool {
        self.front_of(pane).is_some_and(|idx| {
            let tab = &self.tabs[idx];
            tab.pending_load.is_some() || tab.scintilla_doc == 0 || tab.doc_needs_text
        })
    }

    /// `pane`'s view has just been bound to a tab's document.
    pub(crate) fn pane_shows_a_tab(&mut self, pane: Pane) {
        self.panes.blank[pane.index()] = false;
    }

    /// Give each view with no tab an empty document of its own, if it still
    /// shows the one its last tab had: what Notepad++ leaves in a view it
    /// hides, and what a plugin that messages that view then finds. The
    /// view's reference on the old document goes with it.
    pub(crate) fn settle_panes<U: UiPlatform>(&mut self, ui: &mut U) {
        for pane in Pane::BOTH {
            if self.panes.blank[pane.index()] || !self.pane_tabs(pane).is_empty() {
                continue;
            }
            self.panes.hidden[pane.index()] = SecondViewBuffer::default();
            let lang = self.panes.hidden[pane.index()].lang;
            // The host's own work, no edit of anyone's.
            let _plumbing = codepp_editor::HostPlumbing::enter();
            let done = in_pane(ui, pane, |ui| {
                ui.bind_empty_doc();
                ui.apply_lang(lang);
            });
            self.panes.blank[pane.index()] = done.is_some();
        }
    }

    /// Whether Move to Other View moves the tab in front: not the only tab
    /// there is, as in Notepad++, where the view it left would stay empty.
    #[must_use]
    pub fn can_move_to_other_pane(&self) -> bool {
        self.active().is_some() && self.tabs.len() > 1
    }

    /// Move the tab in front to the other view and go there with it: Move
    /// to Other View, and `IDM_VIEW_GOTO_ANOTHER_VIEW`. The tab keeps its
    /// id, its document, undo history included, and its caret and scroll.
    /// The other view is shown if it was hidden, and this one is hidden if
    /// that was its last tab.
    ///
    /// The tab goes to the end of the other view's, or behind the pinned
    /// ones there if it is pinned. Where the other view holds nothing but an
    /// untouched untitled buffer, the tab takes its place, as in Notepad++.
    ///
    /// Plugins hear what they hear in Notepad++ (measured, 8.9.9.1):
    /// `NPPN_FILEBEFORECLOSE` for the buffer, `NPPN_BUFFERACTIVATED` for the
    /// tab that takes its place here, if there is one, `NPPN_FILECLOSED` for
    /// the buffer, and `NPPN_BUFFERACTIVATED` for it in the other view, the
    /// last two the other way round where it was this view's last tab. The
    /// buffer is not closed; Notepad++ closes it in one view after opening
    /// it in the other. They are queued, so a handler sees the tab already
    /// moved.
    ///
    /// The backend must have made the second view. Returns whether the tab
    /// moved; nothing changes when it did not.
    pub fn move_to_other_pane<U: UiPlatform>(&mut self, ui: &mut U) -> bool {
        let Some(idx) = self.active_tab.filter(|_| self.can_move_to_other_pane()) else {
            return false;
        };
        let from = self.front_pane();
        let to = from.other();
        let scratch = in_pane(ui, to, |ui| self.lone_scratch_in(ui, to));
        let Some(scratch) = scratch else {
            tracing::warn!("no second view to move a tab to");
            return false;
        };
        // Where this view stands in the document is where the other is put.
        ui.use_pane(from);
        self.note_bound_position(ui);

        let id = self.tabs[idx].id;
        let buffer_id = id as isize;
        self.pending_notifications
            .push(Notification::FileBeforeClose { buffer_id });
        let tab = self.take_tab(idx);
        let stays = !self.pane_tabs(from).is_empty();
        if stays {
            self.queue_buffer_activated();
        }
        let new_idx = self.add_tab(to, tab);
        let new_idx = if self.tabs[new_idx].pinned {
            let slot = slot_behind_pinned_tabs(&self.tabs, new_idx);
            self.move_within_list(new_idx, slot);
            slot
        } else {
            new_idx
        };
        self.set_front(new_idx);
        self.session.active = self.active_tab;

        // The view it left first, so that the document is never in both.
        if stays {
            self.bind_front(ui, from);
        }
        self.bind_active_view(ui);
        if let Some(scratch) = scratch {
            self.drop_scratch(ui, scratch);
        }
        // Where the move empties the view, the other is in front before the
        // buffer is closed here, as in Notepad++.
        let closed = Notification::FileClosed { buffer_id };
        if stays {
            self.pending_notifications.push(closed);
            self.queue_buffer_activated();
        } else {
            self.queue_buffer_activated();
            self.pending_notifications.push(closed);
        }
        true
    }

    /// The id of the one tab `pane` has, if it is an untouched untitled
    /// buffer, with `ui` on that view.
    fn lone_scratch_in<U: UiPlatform>(&self, ui: &mut U, pane: Pane) -> Option<i32> {
        let tabs = self.pane_tabs(pane);
        if tabs.len() != 1 {
            return None;
        }
        let tab = &self.tabs[tabs.start];
        let untouched = is_untouched_scratch(tab)
            && !self.marks_unsaved_work(tab)
            && tab.scintilla_doc != 0
            && ui.bound_doc() == tab.scintilla_doc
            && ui.bound_doc_is_pristine();
        untouched.then_some(tab.id)
    }

    /// Remove the untouched buffer `id`, whose place another tab has taken.
    /// No plugin is told, as in Notepad++.
    fn drop_scratch<U: UiPlatform>(&mut self, ui: &mut U, id: i32) {
        let Some(idx) = self.tabs.iter().position(|t| t.id == id) else {
            return;
        };
        let tab = self.take_tab(idx);
        self.session.active = self.active_tab;
        if tab.scintilla_doc != 0 {
            ui.release_doc(tab.scintilla_doc);
        }
    }

    /// The view Focus on Another View goes to, or `None` while one is shown.
    #[must_use]
    pub fn other_pane_to_focus(&self) -> Option<Pane> {
        self.both_panes_shown().then(|| self.front_pane().other())
    }

    /// Go to `pane`: the tab it shows comes to the front. For a click into
    /// that view's text, and for Focus on Another View.
    ///
    /// The view already shows that tab, styled, so unlike a switch of tabs
    /// nothing is lexed again. Queues `NPPN_BUFFERACTIVATED`, as Notepad++
    /// sends it (measured). Returns whether the front moved: not for the
    /// view already in front, nor for a hidden one.
    pub fn go_to_pane<U: UiPlatform>(&mut self, ui: &mut U, pane: Pane) -> bool {
        if pane == self.front_pane() {
            return false;
        }
        let Some(idx) = self.front_of(pane) else {
            return false;
        };
        if self.view_may_trail_the_front(pane) {
            self.switch_to_tab(idx);
            self.bind_active_view(ui);
            return true;
        }
        self.switch_to_tab(idx);
        // What follows the tab in front beside its text: the Document Map
        // and the status bar.
        self.bind_and_fill(ui, idx);
        self.show_status(ui, idx);
        true
    }
}
