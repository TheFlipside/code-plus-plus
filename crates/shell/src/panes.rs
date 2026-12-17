//! The two editor views, and which tab is in which.
//!
//! Notepad++ has a main and a second editor view side by side, each with a
//! tab strip of its own, and hides the one that has nothing to show. Code++
//! keeps every open tab in one list, [`Shell::tabs`], the main view's tabs
//! before the second's, each tab saying which view it is in ([`Tab::pane`]).
//! So everything that looks a tab up by its id, its file or its document
//! covers both views without knowing there are two.
//!
//! A tab cloned to the other view is in both, and is still one tab: one
//! buffer with one id, one document, one file and one "unsaved". What it has
//! twice is a place in a strip and a place in its text, and the second of
//! each is its [`Twin`]. So nothing has to be kept in step between two
//! records, and a buffer shown twice is saved, backed up and asked about
//! once. [`Shell::strip`] is what a view's tab strip shows: its own tabs,
//! and among them the ones cloned from the other view.
//!
//! [`Shell::active_tab`] is the tab in front of the view the user is in,
//! the view in front ([`Shell::front_pane`]). The other view keeps its own
//! tab in front ([`Shell::front_of`]), which it goes on showing, and which
//! can be the same tab.
//!
//! "View" already names where an editor stands in its document
//! ([`Tab::view`]), so the code calls the two views panes.

use crate::{
    is_untouched_scratch, slot_behind_pinned_tabs, Notification, SecondViewBuffer, Shell, Tab,
    UiPlatform, ViewPosition, HIDDEN_VIEW_BUFFER_IDS,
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
    pub(crate) other_front: Option<i32>,
    /// The view in front, read only while the tab in front is in both:
    /// otherwise that tab's own view is ([`Shell::front_pane`]). So
    /// [`Shell::set_front`] sets it with the tab. A save that visits tabs
    /// by writing [`Shell::active_tab`] alone leaves it, for the tab it puts
    /// back in front.
    in_front: Pane,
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
            in_front: Pane::Main,
            hidden: [SecondViewBuffer::default(), SecondViewBuffer::default()],
            // A view is made with an empty document of its own. The main
            // one gets its first tab's before anything could ask.
            blank: [true, true],
        }
    }
}

/// The second place of a tab that is in both views: in the strip of the
/// view that is not its [`Tab::pane`], and in the document as that view
/// shows it.
#[derive(Clone, Debug, Default)]
pub struct Twin {
    /// Its place in that view's strip.
    pub(crate) place: usize,
    /// [`Tab::view`], [`Tab::folds`] and [`Tab::view_owed`] for that view.
    pub(crate) view: ViewPosition,
    pub(crate) folds: Vec<u64>,
    pub(crate) view_owed: bool,
}

impl Tab {
    /// Whether `pane`'s strip has the tab.
    #[must_use]
    pub fn is_in(&self, pane: Pane) -> bool {
        self.pane == pane || self.twin.is_some()
    }

    /// Whether the tab is in both views.
    #[must_use]
    pub fn is_cloned(&self) -> bool {
        self.twin.is_some()
    }

    /// Where `pane`'s view stood in the tab's document when it last left
    /// it, and the folds contracted there.
    pub(crate) fn standing(&self, pane: Pane) -> (ViewPosition, &[u64]) {
        match &self.twin {
            Some(twin) if pane != self.pane => (twin.view, &twin.folds),
            _ => (self.view, &self.folds),
        }
    }

    /// Keep each view's caret and no selection.
    pub(crate) fn select_nothing(&mut self) {
        for pane in Pane::BOTH {
            let view = self.standing_mut(pane).0;
            view.anchor = view.caret;
        }
    }

    /// [`Self::standing`] to change, with whether it is owed to that view
    /// ([`Tab::view_owed`]).
    pub(crate) fn standing_mut(
        &mut self,
        pane: Pane,
    ) -> (&mut ViewPosition, &mut Vec<u64>, &mut bool) {
        match &mut self.twin {
            Some(twin) if pane != self.pane => {
                (&mut twin.view, &mut twin.folds, &mut twin.view_owed)
            }
            _ => (&mut self.view, &mut self.folds, &mut self.view_owed),
        }
    }
}

/// The tabs whose [`Tab::pane`] is `pane`, as a range of `tabs`.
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

/// What `pane`'s tab strip shows, in order, as indices of `tabs`.
pub(crate) fn strip_of(tabs: &[Tab], pane: Pane) -> Vec<usize> {
    let mut strip: Vec<usize> = pane_range(tabs, pane).collect();
    let mut twins: Vec<(usize, usize)> = pane_range(tabs, pane.other())
        .filter_map(|i| Some((tabs[i].twin.as_ref()?.place, i)))
        .collect();
    // In order, so that each is put where it will stay.
    twins.sort_unstable();
    for (place, i) in twins {
        strip.insert(place.min(strip.len()), i);
    }
    strip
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
    /// The view in front, where the user types and the menus act: the one the
    /// tab in front is in, and for a tab in both the one it was last brought
    /// to the front in. The main one while no tab is open.
    #[must_use]
    pub fn front_pane(&self) -> Pane {
        match self.active() {
            Some(tab) if tab.is_cloned() => self.panes.in_front,
            Some(tab) => tab.pane,
            None => Pane::Main,
        }
    }

    /// What `pane`'s tab strip shows, in order, as indices of
    /// [`Self::tabs`].
    #[must_use]
    pub fn strip(&self, pane: Pane) -> Vec<usize> {
        strip_of(&self.tabs, pane)
    }

    /// The place of the tab at `idx` in `pane`'s strip, if it is there.
    #[must_use]
    pub fn place_in(&self, pane: Pane, idx: usize) -> Option<usize> {
        self.strip(pane).into_iter().position(|i| i == idx)
    }

    /// How many tabs the two strips show, a cloned one counted in each.
    #[must_use]
    pub fn places(&self) -> usize {
        self.tabs.len() + self.tabs.iter().filter(|t| t.is_cloned()).count()
    }

    /// Whether `pane`'s strip has no tab.
    fn pane_is_empty(&self, pane: Pane) -> bool {
        !self.tabs.iter().any(|t| t.is_in(pane))
    }

    /// Whether the window shows `pane`. A view with no tab is hidden, as in
    /// Notepad++, except that the main one shows while no tab is open.
    #[must_use]
    pub fn pane_is_shown(&self, pane: Pane) -> bool {
        !self.pane_is_empty(pane) || (pane == Pane::Main && self.tabs.is_empty())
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
        if self.active().is_some() && pane == self.front_pane() {
            return self.active_tab;
        }
        self.panes
            .other_front
            .and_then(|id| self.tabs.iter().position(|t| t.id == id && t.is_in(pane)))
            .or_else(|| self.strip(pane).first().copied())
    }

    /// Whether the tab at `idx` is the one `pane` shows.
    #[must_use]
    pub fn is_front_in(&self, pane: Pane, idx: usize) -> bool {
        self.front_of(pane) == Some(idx)
    }

    /// Whether a view shows the tab at `idx`.
    #[must_use]
    pub fn is_front_tab(&self, idx: usize) -> bool {
        Pane::BOTH
            .into_iter()
            .any(|pane| self.is_front_in(pane, idx))
    }

    /// The view the tab at `idx` is worked on in when no view is named: the
    /// one in front if the tab is there, else its own.
    pub(crate) fn pane_for(&self, idx: usize) -> Pane {
        let front = self.front_pane();
        match self.tabs.get(idx) {
            Some(tab) if !tab.is_in(front) => tab.pane,
            _ => front,
        }
    }

    /// Put the tab at `idx` in front, in `pane`, announcing nothing. When
    /// that brings the other view to the front, this one keeps the tab it
    /// shows.
    pub(crate) fn set_front(&mut self, pane: Pane, idx: usize) {
        if let Some(old) = self.active() {
            if self.front_pane() != pane {
                self.panes.other_front = Some(old.id);
            }
        }
        self.active_tab = Some(idx);
        self.panes.in_front = pane;
    }

    /// Add `tab` at the end of `pane`'s tabs and return its index. The
    /// front does not move.
    pub(crate) fn add_tab(&mut self, pane: Pane, tab: Tab) -> usize {
        // A tab cloned into this view keeps its place: it is before the end.
        let idx = pane_range(&self.tabs, pane).end;
        self.tabs.insert(idx, Tab { pane, ..tab });
        if let Some(active) = self.active_tab.as_mut() {
            if *active >= idx {
                *active += 1;
            }
        }
        idx
    }

    /// Put the tabs in the order `strips` gives, as indices of
    /// [`Self::tabs`] as it is now, with the tab and view `active` names in
    /// front. Every tab must say which views it is in as `strips` has it. A
    /// tab that is in neither strip is taken out and handed back.
    ///
    /// The one place the list is reordered, so that its order, the twins'
    /// places and the index of the tab in front cannot drift apart.
    pub(crate) fn lay_out(
        &mut self,
        strips: &[Vec<usize>; 2],
        active: Option<(Pane, usize)>,
    ) -> Option<Tab> {
        let mut old: Vec<Option<Tab>> = std::mem::take(&mut self.tabs)
            .into_iter()
            .map(Some)
            .collect();
        let mut now = vec![0; old.len()];
        for pane in Pane::BOTH {
            for &i in &strips[pane.index()] {
                if let Some(tab) = old[i].take_if(|t| t.pane == pane) {
                    now[i] = self.tabs.len();
                    self.tabs.push(tab);
                }
            }
        }
        for pane in Pane::BOTH {
            for (place, &i) in strips[pane.index()].iter().enumerate() {
                let tab = &mut self.tabs[now[i]];
                if tab.pane != pane {
                    if let Some(twin) = tab.twin.as_mut() {
                        twin.place = place;
                    }
                }
            }
        }
        self.active_tab = active.map(|(_, i)| now[i]);
        if let Some((pane, _)) = active {
            self.panes.in_front = pane;
        }
        // So that a save right after this records the tab in front.
        self.session.active = self.active_tab;
        old.into_iter().flatten().next()
    }

    /// The view in front and the tab in front, as an index of
    /// [`Self::tabs`]. What moves the front without another tab coming to it
    /// is a tab that is in both views: the tab alone does not show it.
    #[must_use]
    pub fn front(&self) -> Option<(Pane, usize)> {
        self.active_tab.map(|idx| (self.front_pane(), idx))
    }

    /// Take the tab at place `from` of `pane`'s strip to place `to`, counted
    /// with it taken out. No rule about where a tab may go is applied and
    /// nothing is announced.
    pub(crate) fn move_place(&mut self, pane: Pane, from: usize, to: usize) {
        let mut strips = Pane::BOTH.map(|p| self.strip(p));
        let strip = &mut strips[pane.index()];
        let idx = strip.remove(from);
        strip.insert(to, idx);
        self.lay_out(&strips, self.front());
    }

    /// Take the tab at `idx` out of `pane`'s strip, and out of the list if
    /// that was its only place, which hands it back. Where it was in front
    /// of that view, the next tab there takes its place, else the one before
    /// it, as in Notepad++; and where it was the view's last, the other view
    /// comes to the front.
    pub(crate) fn take_place(&mut self, pane: Pane, idx: usize) -> Option<Tab> {
        let place = self.place_in(pane, idx)?;
        let was_front = self.is_front_in(pane, idx);
        let front = self.front();
        let was_active = front == Some((pane, idx));
        let other = self.front_of(pane.other());

        let mut strips = Pane::BOTH.map(|p| self.strip(p));
        let left = &mut strips[pane.index()];
        left.remove(place);
        let next = left.get(place).or(left.last()).copied();
        let active = if was_active {
            let next_there = next.map(|i| (pane, i));
            if next_there.is_none() {
                self.panes.other_front = None;
            }
            next_there.or_else(|| other.map(|i| (pane.other(), i)))
        } else {
            if was_front {
                self.panes.other_front = next.map(|i| self.tabs[i].id);
            }
            front
        };
        let tab = &mut self.tabs[idx];
        if let Some(twin) = tab.twin.take() {
            if tab.pane == pane {
                tab.pane = pane.other();
                tab.view = twin.view;
                tab.folds = twin.folds;
                tab.view_owed = twin.view_owed;
            }
        }
        self.lay_out(&strips, active)
    }

    /// Take the tab at `idx` out of both views and out of the list, with
    /// what [`Self::take_place`] does for each.
    pub(crate) fn take_tab(&mut self, idx: usize) -> Tab {
        let id = self.tabs[idx].id;
        let pane = self.tabs[idx].pane;
        let last = if self.tabs[idx].is_cloned() {
            self.take_place(pane.other(), idx);
            self.tabs.iter().position(|t| t.id == id).unwrap_or(idx)
        } else {
            idx
        };
        self.take_place(pane, last)
            .expect("a tab leaves the list with its last place")
    }

    /// Bind `pane`'s view to the tab it shows, as
    /// [`Self::bind_active_view`] does for the view in front, and leave `ui`
    /// on the view in front.
    pub(crate) fn bind_front<U: UiPlatform>(&mut self, ui: &mut U, pane: Pane) {
        if let Some(idx) = self.front_of(pane) {
            self.bind_and_fill(ui, pane, idx);
            self.show_language(ui, idx);
            // After the language, which styles the document: the folds need
            // the lexer's fold levels.
            self.show_kept_view(ui, idx);
        }
        ui.use_pane(self.front_pane());
    }

    /// [`Self::note_bound_position`] for each view.
    pub(crate) fn note_both_positions<U: UiPlatform>(&mut self, ui: &mut U) {
        for pane in Pane::BOTH {
            in_pane(ui, pane, |ui| self.note_bound_position(ui));
        }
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
            if self.panes.blank[pane.index()] || !self.pane_is_empty(pane) {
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
        self.active().is_some() && self.places() > 1
    }

    /// Whether Clone to Other View can show the tab in front there. Not one
    /// whose file is still on its first load: there is nothing of it yet.
    #[must_use]
    pub fn can_clone_to_other_pane(&self) -> bool {
        self.active()
            .is_some_and(|tab| tab.pending_load.is_none() || tab.path.is_some())
    }

    /// Give the tab in front a place in `to`'s strip too, if it has none, at
    /// its end or behind the pinned ones there if it is pinned, and at the
    /// same place in its text. Hands back the untouched untitled buffer that
    /// was alone in that view, which the tab is to take the place of, as in
    /// Notepad++. `Err` when the backend has not made that view.
    fn put_in_other_pane<U: UiPlatform>(
        &mut self,
        ui: &mut U,
        idx: usize,
        to: Pane,
    ) -> Result<Option<i32>, ()> {
        let scratch = in_pane(ui, to, |ui| self.lone_scratch_in(ui, to));
        let Some(scratch) = scratch else {
            tracing::warn!("no second view to show a tab in");
            return Err(());
        };
        // Where this view stands in the document is where the other is put.
        ui.use_pane(to.other());
        self.note_bound_position(ui);
        if self.tabs[idx].is_cloned() {
            return Ok(None);
        }
        let tab = &self.tabs[idx];
        let (view, folds) = (tab.view, tab.folds.clone());
        self.add_twin(idx, view, folds);
        Ok(scratch)
    }

    /// Give the tab at `idx`, which is in one view, a place in the other's
    /// strip too, at its end or behind the pinned ones there if it is
    /// pinned, standing at `view` with `folds` contracted there.
    pub(crate) fn add_twin(&mut self, idx: usize, view: ViewPosition, folds: Vec<u64>) {
        let to = self.tabs[idx].pane.other();
        let end = self.strip(to).len();
        let tab = &mut self.tabs[idx];
        tab.twin = Some(Twin {
            place: end,
            view,
            folds,
            view_owed: true,
        });
        if tab.pinned {
            let strip: Vec<&Tab> = self.strip(to).iter().map(|&i| &self.tabs[i]).collect();
            let slot = slot_behind_pinned_tabs(&strip, end);
            self.move_place(to, end, slot);
        }
    }

    /// Show the tab in front in the other view too, and go there: Clone to
    /// Other View. The two show one document, so an edit in one is seen in
    /// the other, each with its own caret, scroll and folds. The other view
    /// is shown if it was hidden. For a tab that is in both already this
    /// only goes to the other view's.
    ///
    /// Plugins hear `NPPN_BUFFERACTIVATED` for the buffer, as in Notepad++
    /// (measured, 8.9.9.1).
    ///
    /// The backend must have made the second view. Returns whether the
    /// other view came to the front; nothing changes when it did not.
    pub fn clone_to_other_pane<U: UiPlatform>(&mut self, ui: &mut U) -> bool {
        let Some(idx) = self.active_tab.filter(|_| self.can_clone_to_other_pane()) else {
            return false;
        };
        let id = self.tabs[idx].id;
        let to = self.front_pane().other();
        let Ok(scratch) = self.put_in_other_pane(ui, idx, to) else {
            return false;
        };
        let idx = self.index_of(id).unwrap_or(idx);
        self.switch_to_tab_in(to, idx);
        self.bind_active_view(ui);
        if let Some(scratch) = scratch {
            self.drop_scratch(ui, scratch);
        }
        true
    }

    /// The index of the tab whose id is `id`.
    pub(crate) fn index_of(&self, id: i32) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == id)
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
    /// A tab that is in both views already goes from this one, and the other
    /// view's comes to the front.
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
        let id = self.tabs[idx].id;
        let buffer_id = id as isize;
        let from = self.front_pane();
        let to = from.other();
        let Ok(scratch) = self.put_in_other_pane(ui, idx, to) else {
            return false;
        };
        self.pending_notifications
            .push(Notification::FileBeforeClose { buffer_id });
        self.take_place(from, self.index_of(id).unwrap_or(idx));
        let stays = !self.pane_is_empty(from);
        if stays {
            self.queue_buffer_activated();
        }
        if let Some(idx) = self.index_of(id) {
            self.set_front(to, idx);
        }
        self.session.active = self.active_tab;

        // The view it left, too.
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

    /// Leave the tab at `idx` in one view, the one in front if it is there:
    /// what comes before a tab is closed for good, as when its file has
    /// been deleted. Nothing is announced; the buffer stays open.
    pub fn leave_one_view<U: UiPlatform>(&mut self, ui: &mut U, idx: usize) {
        if !self.tabs.get(idx).is_some_and(Tab::is_cloned) {
            return;
        }
        let gone = self.pane_for(idx).other();
        self.take_place(gone, idx);
        self.bind_front(ui, gone);
        self.settle_panes(ui);
    }

    /// The id of the one tab `pane` has, if it is an untouched untitled
    /// buffer, with `ui` on that view.
    fn lone_scratch_in<U: UiPlatform>(&self, ui: &mut U, pane: Pane) -> Option<i32> {
        let &[only] = &self.strip(pane)[..] else {
            return None;
        };
        let tab = &self.tabs[only];
        let untouched = is_untouched_scratch(tab)
            && !self.marks_unsaved_work(tab)
            && tab.scintilla_doc != 0
            && ui.bound_doc() == tab.scintilla_doc
            && ui.bound_doc_is_pristine();
        untouched.then_some(tab.id)
    }

    /// Remove the untouched buffer `id`, whose place another tab has taken.
    /// No plugin is told, as in Notepad++.
    pub(crate) fn drop_scratch<U: UiPlatform>(&mut self, ui: &mut U, id: i32) {
        let Some(idx) = self.tabs.iter().position(|t| t.id == id) else {
            return;
        };
        let tab = self.take_tab(idx);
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
        let trails = self.view_may_trail_the_front(pane);
        self.switch_to_tab_in(pane, idx);
        if trails {
            self.bind_active_view(ui);
            return true;
        }
        // What follows the tab in front beside its text: the Document Map
        // and the status bar.
        self.bind_and_fill(ui, pane, idx);
        self.show_status(ui, idx);
        true
    }
}
