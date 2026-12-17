//! The two editor views in a session: how `session.xml` records which tab is
//! in which view, how the next start puts each back, and the Notepad++
//! session files of File → Save Session, File → Load Session and a plugin's
//! session messages, which keep a list of files for each view.
//!
//! A tab in both views is one record in `session.xml`, with its second place
//! beside the first ([`ClonedTab`]), as it is one [`Tab`](crate::Tab) here. A Notepad++
//! session names its file in both lists.

use crate::{
    is_untouched_scratch, OpenFileOutcome, Pane, Shell, Twin, UiPlatform, ViewPosition,
    MAX_SESSION_TABS, TEMP_FILE_ROOM,
};
use codepp_core::lang::LangType;
use codepp_core::npp_session::{
    is_non_local_windows_path, lang_type_from_npp_name, npp_name_for_lang, NppFile, NppSession,
    NppSessionDoc, NppSessionError, NppView, YesNo,
};
use codepp_core::session::{ClonedTab, ViewsSession};
use codepp_core::Session;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use crate::panes::in_pane;

/// The record of a session being saved that stands for the tab a view shows.
#[derive(Clone, Copy)]
pub(crate) struct RecordedFront<'a> {
    /// The tab, as an index of [`Shell::tabs`]; `None` for a view with none.
    tab: Option<usize>,
    record: Option<usize>,
    /// The tab's file, where another tab's record holds it.
    file: Option<&'a Path>,
}

impl<'a> RecordedFront<'a> {
    pub(crate) fn of(tab: Option<usize>) -> Self {
        Self {
            tab,
            record: None,
            file: None,
        }
    }

    /// The tab at `idx` is recorded at `record`. The first of a tab's two
    /// records counts.
    pub(crate) fn recorded(&mut self, idx: usize, record: usize) {
        if self.tab == Some(idx) && self.record.is_none() {
            self.record = Some(record);
        }
    }

    /// The file at `path`, which the tab at `idx` is loading, is recorded
    /// for another tab.
    pub(crate) fn recorded_elsewhere(&mut self, idx: usize, path: &'a Path) {
        if self.tab == Some(idx) {
            self.file = Some(path);
        }
    }

    /// The record among `records` that the next start puts in front.
    pub(crate) fn record(self, records: &[codepp_core::Tab]) -> Option<usize> {
        self.record.or_else(|| {
            let file = self.file?;
            records.iter().position(|t| t.path.as_deref() == Some(file))
        })
    }
}

/// Where a restored tab goes, from its record.
#[derive(Debug)]
pub(crate) struct RestoredPlace {
    /// The record's index in [`Session::tabs`].
    record: usize,
    pane: Pane,
    /// Asked of the record: a tab reads unpinned until its file has landed.
    pinned: bool,
    cloned: Option<ClonedTab>,
    /// The tab the record became, once it has.
    id: Option<i32>,
}

impl RestoredPlace {
    pub(crate) fn of(record: usize, tab: &codepp_core::Tab) -> Self {
        Self {
            record,
            pane: if tab.second_view {
                Pane::Second
            } else {
                Pane::Main
            },
            pinned: tab.pinned,
            cloned: tab.cloned.clone(),
            id: None,
        }
    }
}

/// A session on its way back: what [`Shell::arrange_restored`] needs once
/// every entry of it has become a tab.
#[derive(Debug, Default)]
pub(crate) struct RestoringViews {
    /// One for each entry not restored yet, in order.
    to_come: VecDeque<RestoredPlace>,
    done: Vec<RestoredPlace>,
    /// [`Session::active`] and [`Session::views`] of the session read.
    active: Option<usize>,
    views: ViewsSession,
}

impl RestoringViews {
    pub(crate) fn new(places: VecDeque<RestoredPlace>, session: &Session) -> Self {
        Self {
            to_come: places,
            done: Vec::new(),
            active: session.active,
            views: session.views,
        }
    }

    /// The next entry became the tab `id`, or none.
    pub(crate) fn restored(&mut self, id: Option<i32>) {
        if let Some(mut place) = self.to_come.pop_front() {
            place.id = id;
            self.done.push(place);
        }
    }
}

/// Whether [`Shell::load_npp_session`] opens the files a session names on
/// other machines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetworkPaths {
    /// Not on Windows, where opening one hands the account's credentials to
    /// whatever machine it names: for a file the user picked, which may
    /// have come from anywhere.
    Refused,
    /// For a session file a plugin names, which could open them itself.
    Opened,
}

/// Counts from a [`Shell::load_npp_session`] run, for the UI to surface to
/// the user (a dialog) and the log.
#[derive(Clone, Copy, Debug, Default)]
pub struct LoadSessionReport {
    /// `<File>` entries opened, or found open already.
    pub opened: usize,
    /// Entries dropped as non-local (UNC / device / verbatim) paths
    /// ([`NetworkPaths::Refused`]).
    pub rejected_nonlocal: usize,
    /// Entries dropped because the lists exceeded [`MAX_SESSION_TABS`].
    pub dropped_over_cap: usize,
    /// True iff the load needs a synchronous view rebind: an already-open
    /// path was switched-to (no async wake fires for it), the recorded
    /// active tab overrode the last-opened one, or the session has tabs in
    /// the second view. When false, the async load completions bind the view
    /// on their own.
    pub needs_rebind: bool,
}

/// Read the Notepad++ session file at `path`. Opened so that a named pipe or
/// a device the user picks is refused rather than waited on: this runs on
/// the UI thread.
///
/// # Errors
///
/// Returns the [`NppSessionError`] when the file can't be read or parsed.
pub fn read_npp_session(path: &Path) -> Result<NppSessionDoc, NppSessionError> {
    let file = codepp_platform::open_regular_file(path)
        .map_err(NppSessionError::Io)?
        .ok_or_else(|| NppSessionError::Io(codepp_platform::not_a_regular_file()))?;
    NppSessionDoc::read_from(file)
}

/// [`read_npp_session`] for a file a plugin names. Until Phase 5 the session
/// messages wrote Code++'s own format, so a session file in that is read
/// too, for the files it names. One with no tab in it is taken for no session:
/// nothing then tells it from any other XML file.
pub(crate) fn read_plugin_session(path: &Path) -> Result<NppSessionDoc, NppSessionError> {
    read_npp_session(path).or_else(|e| match crate::read_session_file(path) {
        Ok(older) if !older.tabs.is_empty() => Ok(NppSessionDoc::of_files(
            older.tabs.into_iter().filter_map(|t| t.path),
        )),
        _ => Err(e),
    })
}

/// Write `doc` to `path`. `save_to_xml` renames a temporary file over it with
/// tempfile, as `replace_file` does, so a long path goes to it in the form
/// Windows takes at any length.
pub(crate) fn write_npp_session(doc: &NppSessionDoc, path: &Path) -> Result<(), NppSessionError> {
    doc.save_to_xml(&codepp_platform::long_path(path, TEMP_FILE_ROOM))
}

/// The record an open of `file` hands its first load, and the view position
/// and language it holds.
fn record_of(file: &NppFile) -> codepp_core::Tab {
    let mut record = codepp_core::Tab {
        path: Some(file.filename.clone()),
        // By name, as a session record keeps a language; one with no name
        // (none of Notepad++'s menu names has none) is left to the file's
        // extension.
        language: lang_type_from_npp_name(&file.lang)
            .and_then(LangType::session_name)
            .map(str::to_owned),
        pinned: file.tab_pinned.as_bool(),
        ..codepp_core::Tab::default()
    };
    record.set_view_position(ViewPosition {
        anchor: file.start_pos,
        caret: file.end_pos.unwrap_or(file.start_pos),
        // The first line is also what a file says that does not say; the
        // caret is then scrolled into view.
        top_line: Some(u64::from(file.first_visible_line)).filter(|&line| line > 0),
        ..ViewPosition::default()
    });
    record
}

impl Shell {
    /// Put the tabs [`Self::restore_entry`] has brought back where the
    /// session had them: each in its view, a cloned one in both, and in front
    /// the tab that was, in the view that was. Called once every entry is
    /// back, before anything else is opened.
    ///
    /// Nothing is bound. The backend makes the second view if it is now
    /// shown ([`Self::pane_is_shown`]), or gives it up
    /// ([`Self::leave_second_view`]), and then binds both
    /// ([`Self::bind_both_views`]).
    ///
    /// A record that became no tab, its backup unreadable say, leaves no gap.
    /// Where that was the tab in front, the last one restored is.
    pub fn arrange_restored(&mut self) {
        let RestoringViews {
            done,
            active,
            views,
            ..
        } = std::mem::take(&mut self.restoring);
        let tab_of = |shell: &Self, record: Option<usize>| {
            let place = done.iter().find(|p| Some(p.record) == record)?;
            shell.index_of(place.id?)
        };
        let front = tab_of(self, active);
        if front.is_none() && active.is_some() {
            tracing::warn!(
                session_active = active,
                restored = self.tabs.len(),
                "the session's tab in front did not come back; using the last one restored",
            );
        }
        let Some(front) = front.or(self.active_tab) else {
            return;
        };
        let other_front = tab_of(self, views.other_active).map(|idx| self.tabs[idx].id);

        let mut strips: [Vec<usize>; 2] = [Vec::new(), Vec::new()];
        let mut clones: [Vec<(usize, usize)>; 2] = [Vec::new(), Vec::new()];
        let mut pinned = vec![false; self.tabs.len()];
        let mut placed = vec![false; self.tabs.len()];
        for place in &done {
            let Some(idx) = place.id.and_then(|id| self.index_of(id)) else {
                continue;
            };
            if std::mem::replace(&mut placed[idx], true) {
                continue;
            }
            pinned[idx] = place.pinned;
            strips[place.pane.index()].push(idx);
            let tab = &mut self.tabs[idx];
            tab.pane = place.pane;
            if let Some(clone) = &place.cloned {
                clones[place.pane.other().index()].push((clone.place, idx));
                tab.twin = Some(Twin {
                    place: 0,
                    view: clone.view_position(),
                    folds: clone.fold_lines(),
                    view_owed: true,
                });
            }
        }
        // A tab of no record: none is known.
        strips[Pane::Main.index()].extend((0..self.tabs.len()).filter(|&i| !placed[i]));
        for (strip, mut clones) in strips.iter_mut().zip(clones) {
            // In order, so that each is put where it will stay.
            clones.sort_by_key(|&(place, _)| place);
            for (place, idx) in clones {
                strip.insert(place.min(strip.len()), idx);
            }
            // Every record's own view has its pinned tabs first already
            // (`normalize_session_pinning`); a clone's place is as written.
            strip.sort_by_key(|&idx| !pinned[idx]);
        }
        let tab = &self.tabs[front];
        let pane = match tab.is_cloned() {
            true if views.second_in_front => Pane::Second,
            true => Pane::Main,
            false => tab.pane,
        };
        self.lay_out(&strips, Some((pane, front)));
        self.panes.other_front = other_front;
    }

    /// Bind both views to the tabs they show, as [`Self::bind_active_view`]
    /// binds the one in front.
    pub fn bind_both_views<U: UiPlatform>(&mut self, ui: &mut U) {
        self.bind_front(ui, self.front_pane().other());
        self.bind_active_view(ui);
    }

    /// Put every tab of the second view at the end of the main one's: for a
    /// backend that could not make the second view.
    pub fn leave_second_view(&mut self) {
        let front = self.active_tab;
        let mut strip = self.strip(Pane::Main);
        for idx in self.strip(Pane::Second) {
            if !strip.contains(&idx) {
                strip.push(idx);
            }
            let tab = &mut self.tabs[idx];
            if let Some(twin) = tab.twin.take().filter(|_| tab.pane == Pane::Second) {
                tab.view = twin.view;
                tab.folds = twin.folds;
                tab.view_owed = twin.view_owed;
            }
            tab.pane = Pane::Main;
        }
        strip.sort_by_key(|&idx| !self.tabs[idx].pinned);
        self.lay_out(&[strip, Vec::new()], front.map(|idx| (Pane::Main, idx)));
        self.panes.other_front = None;
    }

    /// File → Save Session, and a plugin's `NPPM_SAVECURRENTSESSION`: write a
    /// Notepad++-shape session XML at `path` with every file open in each
    /// view, a cloned one in both, in each strip's order. Untitled buffers
    /// are left out, as Notepad++ leaves them out (measured, 8.9.9.1): there
    /// is no path to record. Each `<File>` entry carries its view's selection
    /// and top line ([`Self::tab_position`]): the live ones where the view
    /// shows the tab's document, and the position kept otherwise.
    /// Cross-platform: the UI picks the path, this builds and writes the
    /// N++-shape document so the file is reopenable by Notepad++ too.
    ///
    /// `activeIndex` counts the files written. Notepad++ writes the tab's
    /// place among all its tabs, the untitled ones included (measured), and
    /// its own reader then finds another file or none.
    ///
    /// # Errors
    ///
    /// Returns the underlying [`NppSessionError`] on serialisation / I/O
    /// failure (the UI surfaces it in an error dialog).
    pub fn save_npp_session<U: UiPlatform>(
        &self,
        ui: &mut U,
        path: &Path,
    ) -> Result<(), NppSessionError> {
        let [main_view, sub_view] = Pane::BOTH.map(|pane| self.npp_view(ui, pane));
        let doc = NppSessionDoc {
            session: NppSession {
                active_view: u8::from(self.front_pane() == Pane::Second),
                main_view,
                sub_view: Some(sub_view),
            },
        };
        write_npp_session(&doc, path)
    }

    /// `pane` in a Notepad++ session file.
    fn npp_view<U: UiPlatform>(&self, ui: &mut U, pane: Pane) -> NppView {
        let front = self.front_of(pane);
        let mut view = NppView::default();
        for idx in self.strip(pane) {
            if front == Some(idx) {
                view.active_index = view.files.len();
            }
            let tab = &self.tabs[idx];
            let Some(filename) = tab.path.clone() else {
                continue;
            };
            let pos = self.tab_position(ui, pane, idx);
            let line = pos.top_line.unwrap_or(0);
            view.files.push(NppFile {
                filename,
                lang: npp_name_for_lang(tab.lang).to_string(),
                first_visible_line: u32::try_from(line).unwrap_or(u32::MAX),
                start_pos: pos.anchor,
                end_pos: Some(pos.caret),
                tab_pinned: YesNo::from_bool(tab.pinned),
                encoding: -1,
                user_read_only: YesNo::No,
            });
        }
        // An untitled tab in front behind every file has no entry.
        view.active_index = view.active_index.min(view.files.len().saturating_sub(1));
        view
    }

    /// File → Load Session, and a plugin's `NPPM_LOADSESSION`: open every
    /// file `doc` names, in the view it names it in, applying its recorded
    /// selection, top line, language and pin. Each open hands its first load
    /// a record built from the entry, which
    /// [`apply_load_result`](Self::apply_load_result) applies on async load
    /// completion — the record a startup restore's open takes from
    /// [`Self::session`].
    ///
    /// As in Notepad++ (measured, 8.9.9.1): the tabs already open stay, and
    /// so does a file that is open, in the view it is in. One the session has
    /// in the second view and that is open in the main one alone is shown in
    /// both, which is how a cloned file comes back. Each view then shows the
    /// session's active tab of that view, and the session's active view is in
    /// front. The tabs are found again by their stable `id` (positional
    /// indices shift under the pin relocations below).
    ///
    /// The backend must have made the second view if
    /// [`NppSessionDoc::uses_second_view`]; without it every file goes into
    /// the main one.
    ///
    /// Untrusted input: empty-`filename` entries are skipped, the two lists
    /// are capped at [`MAX_SESSION_TABS`] together, and `network` says
    /// whether non-local paths are. The [`LoadSessionReport`] the UI surfaces
    /// carries the drop counts.
    ///
    /// The loads are asynchronous — the caller drains as usual after this
    /// returns.
    ///
    /// `editor_is_pristine` is the editor half of
    /// [`Self::open_file_replacing_scratch`]'s decision, measured by the
    /// caller against the bound document *before* this call: a session
    /// loaded into an otherwise-empty workspace consumes the untouched
    /// `new 1` rather than opening beside it, exactly as a File → Open
    /// would. The first file of the main view takes its tab; if the session
    /// has none there, the buffer goes and the main view is hidden, as in
    /// Notepad++ (measured). A session that opens nothing leaves the
    /// workspace exactly as it found it.
    ///
    /// Re-entrancy: the whole open loop runs under one `&mut self` borrow,
    /// sound because `open_file` only *queues* notifications. The views may be
    /// bound and filled here, which Scintilla notifies of: no plugin hears of
    /// that ([`codepp_editor::HostPlumbing`]), and a backend whose own handler
    /// would take the state again keeps it from doing so (`ui_win32`).
    pub fn load_npp_session<U: UiPlatform>(
        &mut self,
        ui: &mut U,
        doc: NppSessionDoc,
        editor_is_pristine: bool,
        network: NetworkPaths,
    ) -> LoadSessionReport {
        let _plumbing = codepp_editor::HostPlumbing::enter();
        let has_second = in_pane(ui, Pane::Second, |_| ()).is_some();
        let uses_second = has_second && doc.uses_second_view();
        let NppSession {
            active_view,
            main_view,
            sub_view,
        } = doc.session;
        let views = [main_view, sub_view.unwrap_or_default()];
        let named: usize = views.iter().map(|v| v.files.len()).sum();
        let mut report = LoadSessionReport {
            dropped_over_cap: named.saturating_sub(MAX_SESSION_TABS),
            ..LoadSessionReport::default()
        };
        let scratch = self
            .active()
            .filter(|_| editor_is_pristine && self.tabs.len() == 1)
            .filter(|t| is_untouched_scratch(t) && !self.marks_unsaved_work(t))
            .map(|t| t.id);

        let mut room = MAX_SESSION_TABS;
        // The tab each view is to show.
        let mut fronts: [Option<i32>; 2] = [None; 2];
        for (pane, view) in Pane::BOTH.into_iter().zip(views) {
            let to = if has_second { pane } else { Pane::Main };
            for (at, file) in view.files.into_iter().enumerate().take(room) {
                room -= 1;
                if file.filename.as_os_str().is_empty() {
                    continue;
                }
                if network == NetworkPaths::Refused && is_non_local_windows_path(&file.filename) {
                    tracing::warn!(
                        path = ?file.filename,
                        "load_npp_session: rejected non-local (UNC/device) path"
                    );
                    report.rejected_nonlocal += 1;
                    continue;
                }
                let Some((id, was_open)) = self.open_session_file(to, &file, editor_is_pristine)
                else {
                    continue;
                };
                report.opened += 1;
                report.needs_rebind |= was_open;
                if at == view.active_index {
                    fronts[pane.index()] = Some(id);
                }
            }
        }

        // The loop left the last opened file in front. Making a tab active
        // before its async load completes lets the paint land on the right
        // buffer. The last switch is one like any other, so plugins hear of
        // it here: the UI's rebind after a load announces nothing.
        let wanted = if active_view == 1 {
            Pane::Second
        } else {
            Pane::Main
        };
        let there = |shell: &Self, pane: Pane| {
            let idx = shell.index_of(fronts[pane.index()]?)?;
            let pane = if has_second { pane } else { Pane::Main };
            shell.tabs[idx].is_in(pane).then_some((pane, idx))
        };
        let other = there(self, wanted.other());
        let front = there(self, wanted);
        if let (Some(_), Some((pane, idx))) = (front, other) {
            self.set_front(pane, idx);
        }
        if let Some((pane, idx)) = front.or(other) {
            report.needs_rebind |= self.switch_to_tab_in(pane, idx);
        }

        if report.opened > 0 {
            // For a plugin's session that clones a tab and leaves the front
            // where it is: nothing else tells the backend of a new strip.
            self.label_revision = self.label_revision.wrapping_add(1);
        }

        // Untouched still, so no file took its tab.
        let left = scratch.filter(|_| report.opened > 0).filter(|&id| {
            self.index_of(id)
                .is_some_and(|i| is_untouched_scratch(&self.tabs[i]))
        });
        if let Some(scratch) = left {
            self.drop_scratch(ui, scratch);
        }
        if (uses_second && report.opened > 0) || left.is_some() {
            self.bind_both_views(ui);
            report.needs_rebind = true;
        }
        report
    }

    /// Open one file of a Notepad++ session in `pane`, and return its tab's
    /// id and whether it was open already. `None` when it was refused.
    fn open_session_file(
        &mut self,
        pane: Pane,
        file: &NppFile,
        editor_is_pristine: bool,
    ) -> Option<(i32, bool)> {
        let record = record_of(file);
        let pinned = record.pinned;
        let path: PathBuf = file.filename.clone();
        if pane == Pane::Second {
            if let Some(idx) = self.tab_for_path(&path) {
                if !self.tabs[idx].is_in(pane) {
                    let id = self.tabs[idx].id;
                    self.add_twin(idx, record.view_position(), Vec::new());
                    return Some((id, true));
                }
            }
        }
        // The record is built fresh from the N++ file, which is the
        // authority for it: one the session read at startup still holds for
        // the file is dropped, not merged into, since its `@udl` would
        // otherwise outrank the built-in language the N++ file names (its
        // `lang` attribute can never name a UDL), and its folds belong to
        // another session.
        let outcome =
            self.open_file_with_record(Some(pane), path, editor_is_pristine, Some(record));
        if matches!(outcome, OpenFileOutcome::Rejected) {
            return None;
        }
        // The open leaves the tab in front. Its id is taken before the pin
        // relocates it.
        let idx = self.active_tab?;
        let id = self.tabs.get(idx)?.id;
        let _ = self.set_pinned(idx, pinned);
        Some((id, !matches!(outcome, OpenFileOutcome::Loading)))
    }
}
