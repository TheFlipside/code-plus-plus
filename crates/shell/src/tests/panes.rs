//! The two editor views: which tab each shows, what a move between them
//! does, and what plugins are told (`crate::panes`).

use super::*;
use crate::close_multi_tests::next_to_close;
use codepp_plugin_host::dispatch as npp;

/// A shell with `texts.len()` untitled tabs in the main view, each holding
/// its text as typed, the last in front, and nothing left to deliver.
pub(super) fn tabs_holding(texts: &[&str]) -> (Shell, FakeUi) {
    let wake = Arc::new(|| {}) as Arc<dyn Fn() + Send + Sync>;
    let mut shell = Shell::new(wake).unwrap();
    let mut ui = FakeUi::with_second_view();
    for text in texts {
        shell.new_untitled(&mut ui);
        type_text(&mut ui, text);
    }
    let _ = shell.take_notifications();
    (shell, ui)
}

/// Type `text` into the view in front.
pub(super) fn type_text(ui: &mut FakeUi, text: &str) {
    ui.buffer_text = text.to_string();
    ui.doc_text.insert(ui.current_doc, text.to_string());
    if let Some(other) = ui.view_on_the_same_document() {
        other.buffer_text = text.to_string();
    }
    ui.docs_with_history.insert(ui.current_doc);
    ui.doc_dirty.insert(ui.current_doc, true);
}

/// Bring the tab at `idx` to the front, as a click on it does.
pub(super) fn click(shell: &mut Shell, ui: &mut FakeUi, idx: usize) {
    shell.switch_to_tab(idx);
    shell.bind_active_view(ui);
}

/// Check what must hold whenever the shell is at rest.
pub(super) fn assert_at_rest(shell: &Shell, ui: &FakeUi) {
    ui.assert_documents_accounted_for(shell);
    assert!(shell.tabs.iter().map(|t| t.pane.index()).is_sorted());
    let shown = Pane::BOTH.map(|pane| shell.strip(pane));
    assert_eq!(shown[0].len() + shown[1].len(), shell.places());
    for pane in Pane::BOTH {
        let strip = shell.strip(pane);
        for (idx, tab) in shell.tabs.iter().enumerate() {
            assert_eq!(strip.contains(&idx), tab.is_in(pane), "{pane:?}");
            if let Some(twin) = tab.twin.as_ref().filter(|_| tab.pane != pane) {
                assert_eq!(strip.get(twin.place), Some(&idx), "{pane:?}");
            }
        }
        let shown = ui.view_of(pane).current_doc;
        match shell.front_of(pane) {
            Some(idx) => assert_eq!(shown, shell.tabs[idx].scintilla_doc, "{pane:?}"),
            None => assert_eq!(shown, OWN_DOC, "{pane:?} is empty"),
        }
        let pins: Vec<bool> = shell.strip_tabs(pane).iter().map(|t| t.pinned).collect();
        assert!(pins.is_sorted_by(|a, b| a >= b), "{pane:?}: {pins:?}");
    }
    assert_eq!(shell.active_tab.is_none(), shell.tabs.is_empty());
}

pub(super) fn ids(shell: &Shell, pane: Pane) -> Vec<i32> {
    shell.strip_tabs(pane).iter().map(|t| t.id).collect()
}

/// The `NPPN_*` a move queued, with the id each names.
fn heard(shell: &mut Shell) -> Vec<(&'static str, isize)> {
    shell
        .take_notifications()
        .into_iter()
        .map(|n| match n {
            Notification::FileBeforeClose { buffer_id } => ("before close", buffer_id),
            Notification::FileClosed { buffer_id } => ("closed", buffer_id),
            Notification::BufferActivated { buffer_id, .. } => ("activated", buffer_id),
            other => panic!("not expected: {other:?}"),
        })
        .collect()
}

#[test]
fn a_tab_moves_to_the_other_view_with_its_document_and_place() {
    let (mut shell, mut ui) = tabs_holding(&["one", "two", "three"]);
    assert_eq!(shell.front_pane(), Pane::Main);
    assert!(!shell.pane_is_shown(Pane::Second));
    click(&mut shell, &mut ui, 1);
    let _ = shell.take_notifications();
    let (one, two, three) = (shell.tabs[0].id, shell.tabs[1].id, shell.tabs[2].id);
    let doc = shell.tabs[1].scintilla_doc;
    ui.view = ViewPosition::at(2);

    assert!(shell.move_to_other_pane(&mut ui));
    assert_at_rest(&shell, &ui);
    assert_eq!(ids(&shell, Pane::Main), [one, three]);
    assert_eq!(ids(&shell, Pane::Second), [two]);
    assert!(shell.both_panes_shown());
    assert_eq!(shell.front_pane(), Pane::Second);
    assert_eq!(shell.tabs[2].scintilla_doc, doc, "the same document");
    assert!(!ui.freed_docs.contains(&doc));
    assert_eq!(ui.buffer_text, "two");
    assert_eq!(ui.view.caret, 2, "the caret came along");
    // The tab that took its place is shown where it was.
    assert_eq!(ui.view_of(Pane::Main).buffer_text, "three");
    // As in Notepad++ (measured, 8.9.9.1).
    let (two, three) = (two as isize, three as isize);
    assert_eq!(
        heard(&mut shell),
        [
            ("before close", two),
            ("activated", three),
            ("closed", two),
            ("activated", two),
        ]
    );
}

#[test]
fn the_last_tab_of_a_view_takes_the_view_with_it() {
    let (mut shell, mut ui) = tabs_holding(&["one", "two"]);
    let two = shell.tabs[1].id;
    assert!(shell.move_to_other_pane(&mut ui));
    let _ = shell.take_notifications();

    // Back: the second view has no tab left and is hidden, on an empty
    // document of its own.
    assert!(shell.move_to_other_pane(&mut ui));
    assert_at_rest(&shell, &ui);
    assert!(!shell.pane_is_shown(Pane::Second));
    assert_eq!(shell.front_pane(), Pane::Main);
    assert_eq!(ids(&shell, Pane::Main).last(), Some(&two));
    let second = ui.view_of(Pane::Second);
    assert_eq!((second.current_doc, &*second.buffer_text), (OWN_DOC, ""));
    let two = two as isize;
    assert_eq!(
        heard(&mut shell),
        [("before close", two), ("activated", two), ("closed", two)]
    );

    // Both over there instead: the main view is the hidden one.
    click(&mut shell, &mut ui, 0);
    assert!(shell.move_to_other_pane(&mut ui));
    click(&mut shell, &mut ui, 0);
    assert!(shell.move_to_other_pane(&mut ui));
    assert_at_rest(&shell, &ui);
    assert!(!shell.pane_is_shown(Pane::Main));
    assert!(shell.pane_is_shown(Pane::Second));
    assert_eq!(shell.hidden_buffer_id(Pane::Main), Some(i32::MAX - 1));
    assert_eq!(shell.hidden_buffer_id(Pane::Second), None);
}

#[test]
fn a_move_needs_another_tab_and_a_second_view() {
    let (mut shell, mut ui) = tabs_holding(&["one"]);
    assert!(!shell.can_move_to_other_pane());
    assert!(!shell.move_to_other_pane(&mut ui));
    assert_at_rest(&shell, &ui);
    assert!(shell.take_notifications().is_empty());

    // A backend that could not make the view keeps the tab.
    shell.new_untitled(&mut ui);
    let _ = shell.take_notifications();
    ui.other_view = None;
    assert!(shell.can_move_to_other_pane());
    assert!(!shell.move_to_other_pane(&mut ui));
    assert_eq!(shell.front_pane(), Pane::Main);
    assert_eq!(shell.tabs.len(), 2);
    assert!(shell.take_notifications().is_empty());
}

#[test]
fn a_pinned_tab_lands_behind_the_pinned_ones_there() {
    let (mut shell, mut ui) = tabs_holding(&["one", "two", "three", "four"]);
    // "four" unpinned, "three" pinned in the second view.
    assert!(shell.move_to_other_pane(&mut ui));
    click(&mut shell, &mut ui, 2);
    let three = shell.tabs[2].id;
    assert!(shell.set_pinned(2, true));
    assert!(shell.move_to_other_pane(&mut ui));
    assert_at_rest(&shell, &ui);
    assert_eq!(ids(&shell, Pane::Second)[0], three);
    // And "one", pinned too, behind it.
    let one = shell.tabs.iter().position(|t| t.untitled_seq == Some(1));
    click(&mut shell, &mut ui, one.unwrap());
    let one = shell.active().unwrap().id;
    assert!(shell.set_pinned(shell.active_tab.unwrap(), true));
    assert!(shell.move_to_other_pane(&mut ui));
    assert_at_rest(&shell, &ui);
    assert_eq!(ids(&shell, Pane::Second)[..2], [three, one]);
    assert_eq!(shell.active().unwrap().id, one);
}

#[test]
fn an_untouched_buffer_alone_in_the_other_view_gives_way() {
    for (typed, left, moved) in [(false, 1, true), (true, 2, true), (false, 1, false)] {
        let (mut shell, mut ui) = tabs_holding(&["one", "two"]);
        assert!(shell.move_to_other_pane(&mut ui));
        // A new buffer in the second view, and "two" closed there.
        shell.new_untitled(&mut ui);
        click(&mut shell, &mut ui, 1);
        let closed = shell.close_active_tab().unwrap();
        finish_close(&mut shell, &mut ui, &closed);
        assert_eq!(shell.strip(Pane::Second).len(), 1);
        if typed {
            type_text(&mut ui, "kept");
        }
        click(&mut shell, &mut ui, 0);
        // Another tab in the main view, so "one" is not alone anywhere.
        shell.new_untitled(&mut ui);
        click(&mut shell, &mut ui, 0);
        // A clone there as much as a move.
        assert!(if moved {
            shell.move_to_other_pane(&mut ui)
        } else {
            shell.clone_to_other_pane(&mut ui)
        });
        assert_at_rest(&shell, &ui);
        assert_eq!(shell.strip(Pane::Second).len(), left, "typed: {typed}");
        assert_eq!(ui.buffer_text, "one");
    }
}

#[test]
fn going_to_the_other_view_announces_its_tab_and_lexes_nothing() {
    let (mut shell, mut ui) = tabs_holding(&["one", "two"]);
    assert!(
        !shell.go_to_pane(&mut ui, Pane::Second),
        "hidden: nowhere to go"
    );
    assert_eq!(shell.other_pane_to_focus(), None);
    assert!(shell.move_to_other_pane(&mut ui));
    let _ = shell.take_notifications();
    let (one, two) = (shell.tabs[0].id as isize, shell.tabs[1].id as isize);

    assert_eq!(shell.other_pane_to_focus(), Some(Pane::Main));
    let lexed = ui.view_of(Pane::Main).apply_lang_calls.len();
    let told = ui.status_calls.len();
    assert!(shell.go_to_pane(&mut ui, Pane::Main));
    assert!(
        ui.status_calls.len() > told,
        "the status bar is the front's"
    );
    assert_at_rest(&shell, &ui);
    assert_eq!(heard(&mut shell), [("activated", one)]);
    assert_eq!(ui.apply_lang_calls.len(), lexed);
    assert_eq!(ui.buffer_text, "one");
    assert!(
        !shell.go_to_pane(&mut ui, Pane::Main),
        "already there: nothing to tell"
    );
    assert!(shell.take_notifications().is_empty());
    assert!(shell.go_to_pane(&mut ui, Pane::Second));
    assert_eq!(heard(&mut shell), [("activated", two)]);
}

/// A view whose tab's text has yet to go into its document, after a plugin
/// switched to a tab still loading say, is filled and lexed on the way.
#[test]
fn going_to_a_view_that_trails_its_tab_fills_and_lexes_it() {
    let (mut shell, mut ui) = tabs_holding(&["one", "two"]);
    assert!(shell.move_to_other_pane(&mut ui));
    shell.tabs[0].text = "from the file".to_string();
    shell.tabs[0].doc_needs_text = true;
    shell.tabs[0].lang = codepp_core::lang::L_RUST;
    let doc = shell.tabs[0].scintilla_doc;
    ui.doc_dirty.insert(doc, false);
    let lexed = ui.view_of(Pane::Main).apply_lang_calls.len();
    assert!(shell.go_to_pane(&mut ui, Pane::Main));
    assert_eq!(ui.buffer_text, "from the file");
    assert_eq!(
        ui.apply_lang_calls[lexed..],
        [codepp_core::lang::L_RUST],
        "the text put in has no styling"
    );
}

/// A file that opens beside text typed while it loaded moves no tab of its
/// view when it lands at that view's end, whatever the other view holds.
#[test]
fn a_file_opened_beside_typed_text_moves_no_tab_of_the_other_view() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.txt");
    std::fs::write(&path, "from disk").unwrap();
    let (mut shell, mut ui) = tabs_holding(&["one", "two"]);
    assert!(shell.move_to_other_pane(&mut ui));
    assert!(shell.go_to_pane(&mut ui, Pane::Main));
    shell.open_file(path);
    shell.bind_active_view(&mut ui);
    type_text(&mut ui, "typed meanwhile");
    let _ = shell.take_notifications();
    drain_until_loads_settle(&mut shell, &mut ui);
    assert_eq!(shell.strip(Pane::Main).len(), 3);
    assert_at_rest(&shell, &ui);
    let heard = shell.take_notifications();
    assert!(
        !heard
            .iter()
            .any(|n| matches!(n, Notification::DocOrderChanged { .. })),
        "{heard:?}"
    );
}

/// `one`, `two` and `three`, with `two` in front and in both views, and what
/// that announced not yet taken.
fn two_in_both() -> (Shell, FakeUi, i32) {
    let (mut shell, mut ui) = tabs_holding(&["one", "two", "three"]);
    click(&mut shell, &mut ui, 1);
    ui.view = ViewPosition::at(2);
    let _ = shell.take_notifications();
    assert!(shell.clone_to_other_pane(&mut ui));
    let two = shell.tabs[1].id;
    (shell, ui, two)
}

#[test]
fn a_cloned_tab_is_one_buffer_in_both_views() {
    let (mut shell, mut ui, two) = two_in_both();
    assert_at_rest(&shell, &ui);
    assert_eq!(shell.tabs.len(), 3, "still one tab");
    assert_eq!(ids(&shell, Pane::Main)[1], two);
    assert_eq!(ids(&shell, Pane::Second), [two]);
    assert_eq!(shell.front_pane(), Pane::Second);
    assert_eq!(heard(&mut shell), [("activated", two as isize)]);
    let doc = shell.tabs[1].scintilla_doc;
    assert_eq!(ui.shown_docs(), [doc, doc]);
    assert_eq!(ui.view.caret, 2, "at the same place in the text");

    // Each view has its own place in it from here on.
    ui.view = ViewPosition::at(1);
    type_text(&mut ui, "typed");
    assert_eq!(ui.view_of(Pane::Main).buffer_text, "typed");
    assert!(shell.go_to_pane(&mut ui, Pane::Main));
    assert_eq!(heard(&mut shell), [("activated", two as isize)]);
    assert_eq!((ui.view.caret, shell.active().unwrap().id), (2, two));
    click(&mut shell, &mut ui, 0);
    assert_eq!(shell.front_pane(), Pane::Main, "a tab of the view in front");
    click(&mut shell, &mut ui, 1);
    assert_at_rest(&shell, &ui);
    assert_eq!((shell.front_pane(), ui.view.caret), (Pane::Main, 2));
    assert_eq!(ui.view_of(Pane::Second).view.caret, 1);

    // Cloning it again goes to the one there is.
    let _ = shell.take_notifications();
    assert!(shell.clone_to_other_pane(&mut ui));
    assert_eq!(heard(&mut shell), [("activated", two as isize)]);
    assert_eq!((shell.places(), shell.front_pane()), (4, Pane::Second));
}

/// Nothing is asked about unsaved work when a tab in both views is closed
/// in one. A plugin that hears of it can leave the tab in one view, or go to
/// the other: the close would then take the buffer's last place, or the one
/// nobody closed, and is not made.
#[test]
fn a_close_announced_for_one_of_two_places_takes_no_other() {
    let nested_close = |shell: &mut Shell, ui: &mut FakeUi| {
        let nested = shell.begin_close_active_tab().unwrap();
        let closed = shell.close_announced_tab(&nested).expect("one of two");
        finish_close(shell, ui, &closed);
        assert_eq!(shell.places(), 3);
    };
    let moved = |shell: &mut Shell, ui: &mut FakeUi| assert!(shell.move_to_other_pane(ui));
    let gone_to = |shell: &mut Shell, ui: &mut FakeUi| {
        assert!(shell.go_to_pane(ui, Pane::Main));
    };
    let left = |shell: &mut Shell, ui: &mut FakeUi| {
        let idx = shell.active_tab.unwrap();
        shell.leave_one_view(ui, idx);
    };
    type Handler<'a> = &'a dyn Fn(&mut Shell, &mut FakeUi);
    let handlers: [(&str, Handler); 4] = [
        ("closed", &nested_close),
        ("moved", &moved),
        ("gone to", &gone_to),
        ("left", &left),
    ];
    for (what, handler) in handlers {
        let (mut shell, mut ui, two) = two_in_both();
        type_text(&mut ui, "typed");
        assert!(shell.close_keeps_buffer(), "nothing asked");
        let announced = shell.begin_close_active_tab().unwrap();
        handler(&mut shell, &mut ui);
        assert_eq!(shell.active().unwrap().id, two, "{what}: still in front");
        assert!(shell.close_announced_tab(&announced).is_none(), "{what}");
        assert_at_rest(&shell, &ui);
        assert_eq!(ui.buffer_text, "typed", "{what}");
    }
    // And one nobody touched is closed.
    let (mut shell, _ui, _) = two_in_both();
    let announced = shell.begin_close_active_tab().unwrap();
    assert!(shell.close_announced_tab(&announced).is_some());
}

/// Where a view stood in a tab it shows no more is kept for that view, also
/// once the tab has left the other one, which was its first.
#[test]
fn each_view_keeps_where_it_stood_in_a_tab_behind() {
    let (mut shell, mut ui, two) = two_in_both();
    ui.view = ViewPosition::at(1);
    ui.folds = vec![4];
    assert!(shell.go_to_pane(&mut ui, Pane::Main));
    // "one" is put before "two" in the second view, and so on both.
    click(&mut shell, &mut ui, 0);
    assert!(shell.clone_to_other_pane(&mut ui));
    let at = shell.index_of(two).unwrap();
    assert_eq!(shell.tab_position(&mut ui, Pane::Second, at).caret, 1);
    assert_eq!(shell.tab_folds(&mut ui, Pane::Second, at), [4]);
    assert!(shell.switch_to_tab_in(Pane::Main, at));
    shell.bind_active_view(&mut ui);
    let closed = shell.close_active_tab().unwrap();
    finish_close(&mut shell, &mut ui, &closed);
    assert_at_rest(&shell, &ui);
    let at = shell.index_of(two).unwrap();
    assert_eq!(shell.tabs[at].pane, Pane::Second);
    assert_eq!(shell.tab_position(&mut ui, Pane::Second, at).caret, 1);
    assert!(shell.switch_to_tab(at));
    shell.bind_active_view(&mut ui);
    assert_eq!((ui.view.caret, &ui.folds[..]), (1, &[4][..]));
}

#[test]
fn closing_one_of_two_clones_leaves_the_buffer_open() {
    for close_in in Pane::BOTH {
        let (mut shell, mut ui, two) = two_in_both();
        type_text(&mut ui, "typed");
        let doc = shell.tabs[1].scintilla_doc;
        ui.put_view(Pane::Main, ViewPosition::at(3));
        ui.put_view(Pane::Second, ViewPosition::at(5));
        shell.go_to_pane(&mut ui, close_in);
        assert!(shell.close_keeps_buffer(), "nothing to ask about");
        let _ = shell.take_notifications();
        let closed = shell.close_active_tab().unwrap();
        assert_eq!((closed.buffer_id, closed.scintilla_doc), (two, 0));
        finish_close(&mut shell, &mut ui, &closed);
        assert_at_rest(&shell, &ui);
        assert!(!ui.freed_docs.contains(&doc));
        let tab = shell.tabs.iter().find(|t| t.id == two).unwrap();
        assert_eq!((tab.pane, tab.is_cloned()), (close_in.other(), false));
        // As Notepad++ names them, if not in its order: an ordinary close
        // of Code++'s tells of the closed tab first.
        let front = shell.active().unwrap().id as isize;
        assert_eq!(
            heard(&mut shell),
            [
                ("before close", two as isize),
                ("closed", two as isize),
                ("activated", front),
            ]
        );
        // The view it stays in is where it was.
        let view = ui.view_of(close_in.other());
        assert_eq!(view.buffer_text, "typed");
        assert_eq!(view.view.caret, if close_in == Pane::Main { 5 } else { 3 });
        assert_eq!(shell.pane_is_shown(Pane::Second), close_in == Pane::Main);
        // Its last place: now there is something to ask about.
        shell.switch_to_tab(shell.index_of(two).unwrap());
        assert!(!shell.close_keeps_buffer());
        let closed = shell.close_active_tab().unwrap();
        assert_eq!(closed.scintilla_doc, doc);
    }
}

#[test]
fn moving_a_cloned_tab_leaves_it_in_the_other_view_alone() {
    let (mut shell, mut ui, two) = two_in_both();
    assert!(shell.go_to_pane(&mut ui, Pane::Main));
    let _ = shell.take_notifications();
    assert!(shell.move_to_other_pane(&mut ui));
    assert_at_rest(&shell, &ui);
    assert_eq!(ids(&shell, Pane::Second), [two]);
    assert_eq!(shell.strip(Pane::Main).len(), 2);
    assert_eq!(shell.front_pane(), Pane::Second);
    let three = shell.tabs[1].id as isize;
    let two = two as isize;
    assert_eq!(
        heard(&mut shell),
        [
            ("before close", two),
            ("activated", three),
            ("closed", two),
            ("activated", two),
        ],
        "as in Notepad++ (measured)"
    );
}

#[test]
fn the_only_tab_can_be_shown_in_both_views() {
    let (mut shell, mut ui) = tabs_holding(&["one"]);
    assert!(!shell.can_move_to_other_pane());
    assert!(shell.clone_to_other_pane(&mut ui));
    assert_at_rest(&shell, &ui);
    assert!(shell.both_panes_shown());
    assert!(shell.can_move_to_other_pane());
    assert!(shell.can_close_multiple(CloseMultiKind::AllButActive));
    assert!(shell.move_to_other_pane(&mut ui));
    assert_at_rest(&shell, &ui);
    assert_eq!(shell.strip(Pane::Main), [0]);
    assert!(!shell.pane_is_shown(Pane::Second));
}

/// Nothing can be cloned whose file has not arrived, nor without a view.
#[test]
fn what_cannot_be_cloned_stays_as_it_is() {
    let (mut shell, mut ui) = tabs_holding(&["one"]);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.txt");
    std::fs::write(&path, "a file").unwrap();
    shell.open_file(path);
    assert!(!shell.can_clone_to_other_pane());
    assert!(!shell.clone_to_other_pane(&mut ui));
    drain_until_loads_settle(&mut shell, &mut ui);
    assert!(shell.can_clone_to_other_pane());
    let _ = shell.take_notifications();
    ui.other_view = None;
    assert!(!shell.clone_to_other_pane(&mut ui));
    assert_eq!(shell.places(), 2);
    assert!(shell.take_notifications().is_empty());
}

/// What is the buffer's is seen in both strips, and asked about once.
#[test]
fn a_cloned_tab_is_pinned_saved_and_lexed_in_both_views() {
    let dir = tempfile::tempdir().unwrap();
    let (mut shell, mut ui, two) = two_in_both();
    let path = dir.path().join("two.txt");
    shell.tabs[1].path = Some(path.clone());
    shell.tabs[1].untitled_seq = None;
    // "one" joins it in the second view.
    assert!(shell.go_to_pane(&mut ui, Pane::Main));
    click(&mut shell, &mut ui, 0);
    let one = shell.tabs[0].id;
    assert!(shell.clone_to_other_pane(&mut ui));
    assert_eq!(ids(&shell, Pane::Second), [two, one]);
    assert!(shell.set_pinned(0, true));
    assert_at_rest(&shell, &ui);
    assert_eq!(ids(&shell, Pane::Second), [one, two]);
    assert_eq!(ids(&shell, Pane::Main)[0], one);

    // A pinned tab cloned lands behind the pinned ones.
    let three = shell.tabs[2].id;
    assert!(shell.set_pinned(2, true));
    shell.switch_to_tab_in(Pane::Main, shell.index_of(three).unwrap());
    shell.bind_active_view(&mut ui);
    assert!(shell.clone_to_other_pane(&mut ui));
    assert_at_rest(&shell, &ui);
    assert_eq!(ids(&shell, Pane::Second), [one, three, two]);

    // A save writes it once and leaves both views where they were.
    shell.switch_to_tab_in(Pane::Second, shell.index_of(two).unwrap());
    shell.bind_active_view(&mut ui);
    type_text(&mut ui, "typed");
    let shown = ui.shown_docs();
    let saved = ui.mark_saved_calls;
    assert!(shell.save_all(&mut ui).is_empty());
    assert_eq!(ui.mark_saved_calls, saved + 1);
    assert_eq!(ui.shown_docs(), shown);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "typed");

    // Its language is set on each view that shows it.
    shell.go_to_pane(&mut ui, Pane::Main);
    shell.switch_to_tab(shell.index_of(two).unwrap());
    shell.bind_active_view(&mut ui);
    assert!(shell.set_active_lang(&mut ui, codepp_core::lang::L_RUST));
    for pane in Pane::BOTH {
        let last = ui.view_of(pane).apply_lang_calls.last().copied();
        assert_eq!(last, Some(codepp_core::lang::L_RUST), "{pane:?}");
    }
}

#[test]
fn a_reload_reaches_both_views_of_a_cloned_tab() {
    let (mut shell, mut ui) = tabs_holding(&["one"]);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.txt");
    std::fs::write(&path, "before").unwrap();
    shell.open_file(path.clone());
    drain_until_loads_settle(&mut shell, &mut ui);
    assert!(shell.clone_to_other_pane(&mut ui));
    ui.view = ViewPosition::at(4);
    ui.put_view(Pane::Main, ViewPosition::at(2));
    std::fs::write(&path, "after it").unwrap();
    let id = shell.active().unwrap().id;
    assert!(shell.request_reload_tab(id, ReloadConsent::Confirmed));
    drain_until_loads_settle(&mut shell, &mut ui);
    assert_at_rest(&shell, &ui);
    for (pane, caret) in [(Pane::Main, 2), (Pane::Second, 4)] {
        let view = ui.view_of(pane);
        assert_eq!((&*view.buffer_text, view.view.caret), ("after it", caret));
    }
}

#[test]
fn closing_all_but_a_cloned_tab_leaves_it_in_one_view() {
    let (mut shell, _ui, two) = two_in_both();
    let next = |shell: &Shell, kind| {
        pick_next_close_target(&shell.tabs, kind, two, shell.front_pane())
            .map(|(pane, i)| (pane, shell.tabs[i].id))
    };
    let main = ids(&shell, Pane::Main);
    // In front in the second view: everything in the main one goes, its
    // own place there included, as in Notepad++ (measured).
    for id in main {
        let target = next(&shell, CloseMultiKind::AllButActive);
        assert_eq!(target, Some((Pane::Main, id)));
        shell.take_place(Pane::Main, shell.index_of(id).unwrap());
    }
    assert_eq!(next(&shell, CloseMultiKind::AllButActive), None);
    assert_eq!(ids(&shell, Pane::Second), [two]);
}

#[test]
fn a_tab_is_left_in_the_view_in_front() {
    let (mut shell, mut ui, two) = two_in_both();
    shell.leave_one_view(&mut ui, 1);
    assert_at_rest(&shell, &ui);
    assert_eq!(ids(&shell, Pane::Second), [two]);
    assert_eq!(shell.places(), 3);
    assert_eq!(shell.front_pane(), Pane::Second);
    // And one that is in neither view in front, in its own.
    shell.leave_one_view(&mut ui, 0);
    assert_at_rest(&shell, &ui);
    assert_eq!(shell.places(), 3);
    // The other view goes with its only tab.
    assert!(shell.go_to_pane(&mut ui, Pane::Main));
    click(&mut shell, &mut ui, 1);
    shell.leave_one_view(&mut ui, 1);
    let (mut shell, mut ui, two) = two_in_both();
    assert!(shell.go_to_pane(&mut ui, Pane::Main));
    shell.leave_one_view(&mut ui, 1);
    assert_at_rest(&shell, &ui);
    assert_eq!(ids(&shell, Pane::Main)[1], two);
    assert!(!shell.pane_is_shown(Pane::Second));
    assert_ne!(ui.shown_docs()[1], shell.tabs[1].scintilla_doc);
}

/// A session holds a cloned tab once, as it holds any.
#[test]
fn a_cloned_tab_is_recorded_once() {
    let (shell, mut ui, _) = two_in_both();
    let dir = tempfile::tempdir().unwrap();
    let saved = shell.session_to_save(&mut ui, Some(dir.path()), "t");
    assert_eq!(saved.session.tabs.len(), 3);
}

#[test]
fn plugins_find_a_cloned_buffer_in_either_view() {
    use npp::{
        NPPM_ACTIVATEDOC, NPPM_GETCURRENTDOCINDEX, NPPM_GETCURRENTVIEW, NPPM_GETNBOPENFILES,
        NPPM_GETPOSFROMBUFFERID, NPPM_SWITCHTOFILE,
    };
    let (mut shell, mut ui, two) = two_in_both();
    shell.set_custom_name(two, "both");
    let two = two as isize;
    let mut ask = |msg, w, l| send(&mut shell, &mut ui, msg, w, l);
    // One id, and a position in each view (measured, 8.9.9.1).
    assert_eq!(ask(NPPM_GETPOSFROMBUFFERID, two, 0), 1);
    assert_eq!(ask(NPPM_GETPOSFROMBUFFERID, two, 1), 0x4000_0000);
    assert_eq!(ask(NPPM_GETNBOPENFILES, 0, 0), 4);
    // Asked for by name, it is gone to in the view in front.
    let name: Vec<u16> = "both\0".encode_utf16().collect();
    let name = name.as_ptr() as isize;
    assert_eq!(ask(NPPM_SWITCHTOFILE, 0, name), 1);
    assert_eq!(ask(NPPM_GETCURRENTVIEW, 0, 0), 1);
    assert_eq!(ask(NPPM_ACTIVATEDOC, 0, 0), 1);
    assert_eq!(ask(NPPM_SWITCHTOFILE, 0, name), 1);
    assert_eq!(ask(NPPM_GETCURRENTVIEW, 0, 0), 0);
    // And by position in the view named, which comes to the front for one
    // past its last tab too, with the tab it shows.
    assert_eq!(ask(NPPM_ACTIVATEDOC, 1, 0), 1);
    assert_eq!(ask(NPPM_GETCURRENTVIEW, 0, 0), 1);
    assert_eq!(ask(NPPM_ACTIVATEDOC, 0, 7), 1);
    assert_eq!(ask(NPPM_GETCURRENTVIEW, 0, 0), 0);
    assert_eq!(ask(NPPM_GETCURRENTDOCINDEX, 0, 0), 1);
    assert_eq!(ask(NPPM_ACTIVATEDOC, 0, 7), 1);
    assert_eq!(ask(NPPM_GETCURRENTDOCINDEX, 0, 0), 1);
    shell.bind_active_view(&mut ui);
    assert_at_rest(&shell, &ui);
}

/// Work on one view leaves the host on the view in front.
#[test]
fn binding_the_other_view_goes_back_to_the_front() {
    let (mut shell, mut ui) = tabs_holding(&["one", "two"]);
    assert!(shell.move_to_other_pane(&mut ui));
    shell.bind_front(&mut ui, Pane::Main);
    assert_eq!(ui.pane(), Pane::Second);
    assert_at_rest(&shell, &ui);
}

/// A view left with no tab is left as it was made: empty, and plain text.
#[test]
fn an_emptied_view_forgets_its_language() {
    let (mut shell, mut ui) = tabs_holding(&["one", "two"]);
    assert!(shell.move_to_other_pane(&mut ui));
    assert!(shell.set_active_lang(&mut ui, codepp_core::lang::L_RUST));
    let last = |ui: &FakeUi| ui.view_of(Pane::Second).apply_lang_calls.last().copied();
    assert_eq!(last(&ui), Some(codepp_core::lang::L_RUST));
    assert!(shell.move_to_other_pane(&mut ui));
    assert_at_rest(&shell, &ui);
    assert_eq!(last(&ui), Some(codepp_core::lang::L_TEXT));
}

#[test]
fn files_and_new_buffers_open_in_the_view_in_front() {
    let (mut shell, mut ui) = tabs_holding(&["one", "two"]);
    assert!(shell.move_to_other_pane(&mut ui));
    shell.new_untitled(&mut ui);
    assert_eq!(shell.strip(Pane::Second).len(), 2);
    assert_eq!(shell.front_pane(), Pane::Second);

    assert!(shell.go_to_pane(&mut ui, Pane::Main));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.txt");
    std::fs::write(&path, "a file").unwrap();
    shell.open_file(path);
    drain_until_loads_settle(&mut shell, &mut ui);
    assert_at_rest(&shell, &ui);
    assert_eq!(shell.strip(Pane::Main).len(), 2);
    assert_eq!(shell.active_tab, Some(1));
    assert_eq!(ui.buffer_text, "a file");
}

#[test]
fn closing_in_one_view_leaves_the_other_as_it_was() {
    let (mut shell, mut ui) = tabs_holding(&["one", "two", "three"]);
    assert!(shell.move_to_other_pane(&mut ui));
    click(&mut shell, &mut ui, 0);
    assert!(shell.move_to_other_pane(&mut ui));
    // Main: two. Second: three, one, with one in front.
    let other = ui.view_of(Pane::Main).current_doc;
    let closed = shell.close_active_tab().unwrap();
    finish_close(&mut shell, &mut ui, &closed);
    assert_at_rest(&shell, &ui);
    assert_eq!(shell.front_pane(), Pane::Second);
    assert_eq!(ui.buffer_text, "three");
    assert_eq!(ui.view_of(Pane::Main).current_doc, other);
    // The last one there brings the other view to the front.
    let closed = shell.close_active_tab().unwrap();
    finish_close(&mut shell, &mut ui, &closed);
    assert_at_rest(&shell, &ui);
    assert!(!shell.pane_is_shown(Pane::Second));
    assert_eq!((shell.front_pane(), &*ui.buffer_text), (Pane::Main, "two"));
}

#[test]
fn closing_several_tabs_keeps_to_the_view_notepad_plus_plus_keeps_to() {
    let mk = |id, pane| Tab {
        id,
        pane,
        ..Tab::default()
    };
    use CloseMultiKind as K;
    use Pane::{Main, Second};
    // 1 2 3 | 4 5 6
    let tabs: Vec<Tab> = (1..=6)
        .map(|id| mk(id, if id < 4 { Main } else { Second }))
        .collect();
    let first = |kind, keeper, pane| next_to_close(&tabs, kind, keeper, pane);
    assert_eq!(
        first(K::AllButActive, 5, Second),
        Some(0),
        "both views, as it does"
    );
    assert_eq!(first(K::AllToLeft, 5, Second), Some(3));
    assert_eq!(first(K::AllToLeft, 4, Second), None);
    assert_eq!(first(K::AllToRight, 3, Main), None);
    assert_eq!(first(K::AllToRight, 2, Main), Some(2));
    assert_eq!(first(K::AllUnchanged, 4, Second), Some(3));
    assert_eq!(first(K::AllButPinned, 1, Main), Some(0));
}

#[test]
fn a_tab_is_reordered_within_its_own_view() {
    let (mut shell, mut ui) = tabs_holding(&["one", "two", "three", "four"]);
    assert!(shell.move_to_other_pane(&mut ui));
    click(&mut shell, &mut ui, 2);
    assert!(shell.move_to_other_pane(&mut ui));
    // one two | four three
    assert!(!shell.move_tab(1, 2), "not into the other view");
    assert!(!shell.move_tab(3, 0));
    let _ = shell.take_notifications();
    assert!(shell.move_tab(3, 2));
    assert_at_rest(&shell, &ui);
    assert_eq!(shell.active_tab, Some(2));
    // The place plugins are told is the one in the view.
    let moved = shell.tabs[2].id as isize;
    let told = shell.take_notifications();
    assert!(
        matches!(
            told[..],
            [Notification::DocOrderChanged { buffer_id, index: 0 }] if buffer_id == moved
        ),
        "{told:?}"
    );
    // Start and end are the view's.
    assert!(shell.move_tab_to_edge(2, true));
    assert_eq!(shell.active_tab, Some(3));
    assert!(shell.move_tab_to_edge(3, false));
    assert_eq!(shell.active_tab, Some(2));
    assert!(shell.move_tab_to_edge(0, true));
    assert_at_rest(&shell, &ui);
    assert_eq!(shell.strip(Pane::Main).len(), 2);
}

/// `new 1` is a hidden view's buffer's name, so no tab may take it from a
/// plugin while there is one.
#[test]
fn a_hidden_views_name_is_taken_only_while_it_is_hidden() {
    let (mut shell, mut ui) = tabs_holding(&["one", "two"]);
    shell.set_custom_name(shell.tabs[0].id, "notes");
    let _ = shell.take_notifications();
    assert!(!shell.set_untitled_name_for_plugin(0, "new 1"));
    assert!(shell.move_to_other_pane(&mut ui));
    assert!(shell.both_panes_shown());
    assert!(shell.set_untitled_name_for_plugin(0, "new 1"));
}

#[test]
fn saving_everything_leaves_both_views_where_they_were() {
    let dir = tempfile::tempdir().unwrap();
    let (mut shell, mut ui) = tabs_holding(&["one", "two", "three"]);
    for (i, tab) in shell.tabs.iter_mut().enumerate() {
        tab.path = Some(dir.path().join(format!("{i}.txt")));
        tab.untitled_seq = None;
    }
    assert!(shell.move_to_other_pane(&mut ui));
    ui.view = ViewPosition::at(1);
    let shown = Pane::BOTH.map(|p| ui.view_of(p).current_doc);
    assert!(shell.save_all(&mut ui).is_empty());
    assert_at_rest(&shell, &ui);
    assert_eq!(Pane::BOTH.map(|p| ui.view_of(p).current_doc), shown);
    assert_eq!(ui.view.caret, 1);
    for (i, text) in ["one", "two", "three"].iter().enumerate() {
        let on_disk = std::fs::read_to_string(dir.path().join(format!("{i}.txt")));
        assert_eq!(on_disk.unwrap(), *text);
    }
}

#[test]
fn a_reload_shows_in_the_other_view_too() {
    let (mut shell, mut ui) = tabs_holding(&["one"]);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.txt");
    std::fs::write(&path, "before").unwrap();
    shell.open_file(path.clone());
    drain_until_loads_settle(&mut shell, &mut ui);
    assert!(shell.move_to_other_pane(&mut ui));
    assert!(shell.go_to_pane(&mut ui, Pane::Main));
    let _ = shell.take_notifications();
    std::fs::write(&path, "after").unwrap();
    let id = shell.tabs[1].id;
    assert!(shell.request_reload_tab(id, ReloadConsent::Confirmed));
    drain_until_loads_settle(&mut shell, &mut ui);
    assert_at_rest(&shell, &ui);
    assert_eq!(ui.view_of(Pane::Second).buffer_text, "after");
    assert_eq!(ui.buffer_text, "one", "the view in front is left alone");
    assert_eq!(shell.front_pane(), Pane::Main);
}

#[test]
fn both_views_take_the_colour_scheme_and_their_tabs_language() {
    let (mut shell, mut ui) = tabs_holding(&["one", "two"]);
    assert!(shell.move_to_other_pane(&mut ui));
    assert!(shell.go_to_pane(&mut ui, Pane::Main));
    let counts = |ui: &FakeUi| Pane::BOTH.map(|p| ui.view_of(p).apply_lang_calls.len());
    let before = counts(&ui);
    let other = match shell.colour_scheme() {
        ColourScheme::Light => ColourScheme::Dark,
        ColourScheme::Dark => ColourScheme::Light,
    };
    assert!(shell.set_colour_scheme(&mut ui, other));
    assert_eq!(counts(&ui), before.map(|n| n + 1));

    // A plugin sets the language of the buffer the other view shows.
    let cpp = codepp_core::lang::L_CPP;
    let id = shell.tabs[1].id as isize;
    assert_eq!(
        send(
            &mut shell,
            &mut ui,
            npp::NPPM_SETBUFFERLANGTYPE,
            id,
            cpp.as_npp_id() as isize
        ),
        1
    );
    assert_at_rest(&shell, &ui);
    assert_eq!(ui.view_of(Pane::Second).apply_lang_calls.last(), Some(&cpp));
    assert_ne!(ui.apply_lang_calls.last(), Some(&cpp));
}

/// Send `msg` through the real dispatcher.
fn send(shell: &mut Shell, ui: &mut FakeUi, msg: u32, wparam: isize, lparam: isize) -> isize {
    // SAFETY: every caller passes integers, or a pointer to a live `i32`.
    unsafe {
        shell.dispatch_plugin_message(ui, HostHandles::null(), msg, wparam.cast_unsigned(), lparam)
    }
    .expect("a message the dispatcher knows")
}

#[test]
fn plugins_are_told_of_both_views() {
    use npp::{
        NPPM_ACTIVATEDOC, NPPM_GETBUFFERIDFROMPOS, NPPM_GETCURRENTDOCINDEX,
        NPPM_GETCURRENTSCINTILLA, NPPM_GETCURRENTVIEW, NPPM_GETNBOPENFILES,
        NPPM_GETPOSFROMBUFFERID, NPPM_SWITCHTOFILE,
    };
    let (mut shell, mut ui) = tabs_holding(&["one", "two", "three"]);
    assert!(shell.move_to_other_pane(&mut ui));
    let id: Vec<isize> = shell.tabs.iter().map(|t| t.id as isize).collect();
    let mut ask = |msg, w, l| send(&mut shell, &mut ui, msg, w, l);

    // The second view is in front.
    assert_eq!(ask(NPPM_GETCURRENTVIEW, 0, 0), 1);
    let mut view = -1_i32;
    let out = &raw mut view as isize;
    assert_eq!(ask(NPPM_GETCURRENTSCINTILLA, 0, out), 1);
    assert_eq!(view, 1);
    // Each view's own positions.
    assert_eq!(ask(NPPM_GETNBOPENFILES, 0, 0), 3);
    assert_eq!(ask(NPPM_GETNBOPENFILES, 0, 1), 2);
    assert_eq!(ask(NPPM_GETNBOPENFILES, 0, 2), 1);
    assert_eq!(ask(NPPM_GETBUFFERIDFROMPOS, 1, 0), id[1]);
    assert_eq!(ask(NPPM_GETBUFFERIDFROMPOS, 0, 1), id[2]);
    assert_eq!(ask(NPPM_GETBUFFERIDFROMPOS, 1, 1), 0);
    assert_eq!(ask(NPPM_GETPOSFROMBUFFERID, id[1], 0), 1);
    assert_eq!(ask(NPPM_GETPOSFROMBUFFERID, id[2], 0), 0x4000_0000);
    assert_eq!(ask(NPPM_GETCURRENTDOCINDEX, 0, 0), 1);
    assert_eq!(ask(NPPM_GETCURRENTDOCINDEX, 0, 1), 0);
    // A position in the other view goes there.
    assert_eq!(ask(NPPM_ACTIVATEDOC, 0, 0), 1);
    assert_eq!(ask(NPPM_GETCURRENTVIEW, 0, 0), 0);
    assert_eq!(ask(NPPM_GETCURRENTDOCINDEX, 0, 0), 0);
    shell.bind_active_view(&mut ui);
    assert_at_rest(&shell, &ui);
    assert_eq!(ui.buffer_text, "one");

    // With every tab in the second view the main one is hidden, holding a
    // `new 1` no name finds, and a position named there is taken in the
    // view in front, as in Notepad++.
    assert!(shell.move_to_other_pane(&mut ui));
    click(&mut shell, &mut ui, 0);
    assert!(shell.move_to_other_pane(&mut ui));
    assert_at_rest(&shell, &ui);
    let hidden = HIDDEN_VIEW_BUFFER_IDS[0] as isize;
    let mut ask = |msg, w, l| send(&mut shell, &mut ui, msg, w, l);
    assert_eq!(ask(NPPM_GETCURRENTDOCINDEX, 0, 0), -1);
    assert_eq!(ask(NPPM_GETBUFFERIDFROMPOS, 0, 0), hidden);
    assert_eq!(ask(NPPM_GETPOSFROMBUFFERID, hidden, 0), 0);
    assert_eq!(ask(NPPM_GETNBOPENFILES, 0, 1), 1);
    assert_eq!(ask(NPPM_GETNBOPENFILES, 0, 2), 3);
    ask(NPPM_ACTIVATEDOC, 0, 2);
    assert_eq!(ask(NPPM_GETCURRENTDOCINDEX, 0, 1), 2);
    let name: Vec<u16> = "new 1\0".encode_utf16().collect();
    assert_eq!(ask(NPPM_SWITCHTOFILE, 0, name.as_ptr() as isize), 1);
    assert_eq!(shell.active().unwrap().id as isize, id[0]);
}

/// Everything a user and a plugin can do to the tabs, at random, keeps each
/// view on the tab in front of it, every document accounted for and no text
/// in another tab's document.
#[test]
fn no_order_of_moves_mixes_the_two_views_up() {
    // A fixed sequence: a small linear generator, so a failure repeats.
    let mut seed = 0x2545_F491_u32;
    let mut pick = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed as usize % n.max(1)
    };
    for _ in 0..150 {
        let (mut shell, mut ui) = tabs_holding(&["0", "1", "2"]);
        let mut texts: std::collections::HashMap<i32, String> = shell
            .tabs
            .iter()
            .enumerate()
            .map(|(i, t)| (t.id, i.to_string()))
            .collect();
        for step in 0..40 {
            let active = shell.active_tab.unwrap();
            let any = pick(shell.tabs.len());
            match pick(12) {
                9 | 10 => {
                    shell.clone_to_other_pane(&mut ui);
                }
                11 => {
                    let pane = Pane::BOTH[pick(2)];
                    let strip = shell.strip(pane);
                    if !strip.is_empty() {
                        shell.switch_to_tab_in(pane, strip[pick(strip.len())]);
                        shell.bind_active_view(&mut ui);
                        let text = format!("retyped {step}");
                        type_text(&mut ui, &text);
                        texts.insert(shell.active().unwrap().id, text);
                    }
                }
                0 | 1 => {
                    shell.move_to_other_pane(&mut ui);
                }
                2 => click(&mut shell, &mut ui, any),
                3 => {
                    shell.go_to_pane(&mut ui, Pane::BOTH[pick(2)]);
                }
                4 if shell.tabs.len() < 8 => {
                    shell.new_untitled(&mut ui);
                    let text = format!("typed {step}");
                    type_text(&mut ui, &text);
                    texts.insert(shell.active().unwrap().id, text);
                }
                5 => {
                    let closed = shell.close_active_tab().unwrap();
                    finish_close(&mut shell, &mut ui, &closed);
                }
                6 => {
                    shell.set_pinned(any, pick(2) == 0);
                }
                7 => {
                    shell.move_tab(active, any);
                }
                _ => {
                    shell.move_tab_to_edge(active, pick(2) == 0);
                }
            }
            let _ = shell.take_notifications();
            assert_at_rest(&shell, &ui);
            for pane in Pane::BOTH {
                if let Some(idx) = shell.front_of(pane) {
                    let tab = &shell.tabs[idx];
                    let want = texts.get(&tab.id).map_or("", String::as_str);
                    assert_eq!(ui.view_of(pane).buffer_text, want, "{pane:?}");
                }
            }
        }
    }
}
