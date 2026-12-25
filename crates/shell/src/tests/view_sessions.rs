//! The two views in a session: `session.xml`'s, and Notepad++'s session
//! files, which a plugin's session messages use too
//! (`crate::view_sessions`).

use super::panes::{assert_at_rest, click, ids, tabs_holding, type_text};
use super::*;
use codepp_core::npp_session::{NppFile, NppSession, NppView};
use codepp_plugin_host::dispatch as npp;

/// Stop `shell` and start again from the session it saves, as a restart
/// does.
fn restarted(shell: &mut Shell, ui: &mut FakeUi, dir: &Path) -> (Shell, FakeUi) {
    let (xml, backups) = (dir.join("session.xml"), dir.join("backup"));
    shell
        .save_session_to(ui, &xml, Some(&backups), "2026-12-17_120000")
        .unwrap();
    started(&xml, &backups, FakeUi::with_second_view())
}

fn started(xml: &Path, backups: &Path, mut ui: FakeUi) -> (Shell, FakeUi) {
    let wake = Arc::new(|| {}) as Arc<dyn Fn() + Send + Sync>;
    let mut shell = Shell::new(wake).unwrap();
    for entry in shell.load_session_entries_from(xml, Some(backups)) {
        shell.restore_entry(&mut ui, entry);
    }
    shell.arrange_restored();
    shell.bind_both_views(&mut ui);
    (shell, ui)
}

/// What a user sees of the layout: each strip's tabs by name with the pinned
/// ones marked, the one in front of each, and which view is in front.
fn layout(shell: &Shell) -> ([Vec<String>; 2], [Option<String>; 2], Pane) {
    let named = |idx: usize| {
        let tab = &shell.tabs[idx];
        let name = tab.path.as_ref().map_or_else(
            || format!("new {}", tab.untitled_seq.unwrap_or(0)),
            |p| p.file_name().unwrap().to_string_lossy().into_owned(),
        );
        if tab.pinned {
            format!("{name}*")
        } else {
            name
        }
    };
    (
        Pane::BOTH.map(|p| shell.strip(p).into_iter().map(named).collect()),
        Pane::BOTH.map(|p| shell.front_of(p).map(named)),
        shell.front_pane(),
    )
}

/// A restart brings the two views back as they were: which tabs are in
/// each, one in both included, in what order, which is in front of each, and
/// which view is in front.
#[test]
fn a_restart_brings_every_layout_back() {
    // A fixed sequence, as in `no_order_of_moves_mixes_the_two_views_up`.
    let mut seed = 0x9E37_79B9_u32;
    let mut pick = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed as usize % n.max(1)
    };
    let dir = tempfile::tempdir().unwrap();
    let mut seen_both = 0;
    for round in 0..60 {
        let (mut shell, mut ui) = tabs_holding(&["0", "1", "2"]);
        for step in 0..12 {
            let any = pick(shell.tabs.len());
            match pick(9) {
                0 | 1 => {
                    shell.move_to_other_pane(&mut ui);
                }
                2 | 3 => {
                    shell.clone_to_other_pane(&mut ui);
                }
                4 => click(&mut shell, &mut ui, any),
                5 => {
                    shell.go_to_pane(&mut ui, Pane::BOTH[pick(2)]);
                }
                6 if shell.tabs.len() < 7 => {
                    shell.new_untitled(&mut ui);
                    type_text(&mut ui, &format!("{round} {step}"));
                }
                7 => {
                    shell.set_pinned(any, pick(2) == 0);
                }
                _ => {
                    let active = shell.active_tab.unwrap();
                    shell.move_tab_to_edge(active, pick(2) == 0);
                }
            }
        }
        let was = layout(&shell);
        let shown = Pane::BOTH.map(|p| ui.view_of(p).buffer_text.clone());
        seen_both += usize::from(shell.both_panes_shown());
        let (again, again_ui) = restarted(&mut shell, &mut ui, dir.path());
        assert_eq!(layout(&again), was, "round {round}");
        assert_at_rest(&again, &again_ui);
        for pane in Pane::BOTH.into_iter().filter(|&p| again.pane_is_shown(p)) {
            assert_eq!(
                again_ui.view_of(pane).buffer_text,
                shown[pane.index()],
                "round {round}, {pane:?}"
            );
        }
    }
    assert!(seen_both > 20, "only {seen_both} rounds had both views");
}

/// Files come back from disk one by one, after the layout: each view shows
/// its own caret and folds in a file that is in both, and a pin still
/// waiting for its file does not move it.
#[test]
fn files_land_in_the_views_the_session_had_them_in() {
    for main_shows_it_too in [true, false] {
        files_land(main_shows_it_too);
    }
}

fn files_land(main_shows_it_too: bool) {
    let (mut shell, _, dir, _paths) = open_settled(&["a.txt", "b.txt", "c.txt"]);
    let mut ui = FakeUi::with_second_view();
    shell.bind_active_view(&mut ui);
    // The two fixtures above are separate documents; start over with one.
    let (mut shell, mut ui) = restarted(&mut shell, &mut ui, dir.path());
    drain_until_loads_settle(&mut shell, &mut ui);
    click(&mut shell, &mut ui, 1);
    ui.view = ViewPosition::at(1);
    ui.folds = vec![3];
    assert!(shell.clone_to_other_pane(&mut ui));
    ui.view = ViewPosition {
        anchor: 4,
        caret: 2,
        ..ViewPosition::default()
    };
    ui.folds = vec![7];
    assert!(shell.set_pinned(shell.active_tab.unwrap(), true));
    if !main_shows_it_too {
        click_in(&mut shell, &mut ui, Pane::Main, 1);
        assert!(shell.go_to_pane(&mut ui, Pane::Second));
    }
    let was = layout(&shell);
    assert_eq!(was.0[0], ["b.txt*", "a.txt", "c.txt"], "precondition");
    assert_eq!(was.0[1], ["b.txt*"], "precondition");

    let (mut shell, mut ui) = restarted(&mut shell, &mut ui, dir.path());
    assert!(
        shell.tabs.iter().all(|t| t.pending_load.is_some()),
        "precondition: nothing has landed"
    );
    // A session saved before the files land has the layout too, which is
    // what a quit straight after the start saves.
    let (mut early, mut early_ui) = restarted(&mut shell, &mut ui, dir.path());
    for (shell, ui) in [(&mut shell, &mut ui), (&mut early, &mut early_ui)] {
        drain_until_loads_settle(shell, ui);
        assert_eq!(layout(shell), was);
        assert_at_rest(shell, ui);
        let second = ui.view_of(Pane::Second);
        assert_eq!((second.view.anchor, second.view.caret), (4, 2));
        assert_eq!(second.folds, [7]);
        assert_eq!(
            ui.view_of(Pane::Main).buffer_text == "b.txt",
            main_shows_it_too
        );
        let b = shell.index_of(shell.active().unwrap().id).unwrap();
        assert_eq!(shell.tab_position(ui, Pane::Main, b).caret, 1);
        assert_eq!(shell.tab_folds(ui, Pane::Main, b), [3]);
    }
}

/// Press the tab at `place` in `pane`'s strip.
fn click_in(shell: &mut Shell, ui: &mut FakeUi, pane: Pane, place: usize) {
    let idx = shell.strip(pane)[place];
    assert!(shell.switch_to_tab_in(pane, idx));
    shell.bind_active_view(ui);
}

/// A session of one view says nothing of a second: the file reads as it did
/// before there was one, and the backend is not asked for it.
#[test]
fn a_session_of_one_view_asks_for_no_second() {
    let (mut shell, mut ui) = tabs_holding(&["one", "two"]);
    let dir = tempfile::tempdir().unwrap();
    let (again, _) = restarted(&mut shell, &mut ui, dir.path());
    assert!(!again.pane_is_shown(Pane::Second));
    let xml = std::fs::read_to_string(dir.path().join("session.xml")).unwrap();
    for word in ["second_view", "<clone", "<views"] {
        assert!(!xml.contains(word), "{word} in {xml}");
    }
}

/// The splitter's place is kept, from one session to the next, whether or
/// not it has been moved since.
#[test]
fn the_splitter_is_kept() {
    let (mut shell, mut ui) = tabs_holding(&["one", "two"]);
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(shell.view_split(), None);
    shell.set_view_split(3_000);
    let (mut again, mut ui) = restarted(&mut shell, &mut ui, dir.path());
    assert_eq!(again.view_split(), Some(3_000));
    let (again, _) = restarted(&mut again, &mut ui, dir.path());
    assert_eq!(again.view_split(), Some(3_000));
}

/// Records that become no tab leave the rest where they were: the view that
/// showed one shows a neighbour, and a view left with none is not shown.
#[test]
fn a_tab_that_does_not_come_back_leaves_the_others_in_place() {
    let (mut shell, mut ui) = tabs_holding(&["one", "two", "three", "four"]);
    click(&mut shell, &mut ui, 1);
    assert!(shell.move_to_other_pane(&mut ui));
    click(&mut shell, &mut ui, 1);
    assert!(shell.move_to_other_pane(&mut ui));
    let dir = tempfile::tempdir().unwrap();
    let was = layout(&shell);
    assert_eq!(was.0[1], ["new 2", "new 3"], "precondition");
    assert_eq!(was.1[1].as_deref(), Some("new 3"), "precondition");
    drop(restarted(&mut shell, &mut ui, dir.path()));
    let (xml, backups) = (dir.path().join("session.xml"), dir.path().join("backup"));
    let lose = |seq: u32| {
        let name = read_session_file(&xml)
            .unwrap()
            .tabs
            .into_iter()
            .find(|t| t.untitled_seq == Some(seq))
            .and_then(|t| t.backup)
            .unwrap();
        std::fs::remove_file(backups.join(name)).unwrap();
    };

    lose(3);
    let (again, ui) = started(&xml, &backups, FakeUi::with_second_view());
    assert_at_rest(&again, &ui);
    let (strips, fronts, _) = layout(&again);
    assert_eq!(strips, [vec!["new 1", "new 4"], vec!["new 2"]]);
    assert_eq!(fronts[1].as_deref(), Some("new 2"));

    lose(2);
    let (again, ui) = started(&xml, &backups, FakeUi::with_second_view());
    assert_at_rest(&again, &ui);
    assert!(!again.pane_is_shown(Pane::Second));
    assert_eq!(again.front_pane(), Pane::Main);
}

/// A backend that cannot make the second view shows every tab in the main
/// one, each once and as the view it was in last had it.
#[test]
fn without_a_second_view_every_tab_is_in_the_main_one() {
    let (mut shell, mut ui) = tabs_holding(&["one", "two", "three"]);
    click(&mut shell, &mut ui, 0);
    assert!(shell.clone_to_other_pane(&mut ui));
    click(&mut shell, &mut ui, 1);
    ui.view = ViewPosition::at(2);
    assert!(shell.move_to_other_pane(&mut ui));
    shell.set_pinned(shell.active_tab.unwrap(), true);
    let dir = tempfile::tempdir().unwrap();
    drop(restarted(&mut shell, &mut ui, dir.path()));

    let wake = Arc::new(|| {}) as Arc<dyn Fn() + Send + Sync>;
    let (mut shell, mut ui) = (Shell::new(wake).unwrap(), FakeUi::default());
    let (xml, backups) = (dir.path().join("session.xml"), dir.path().join("backup"));
    for entry in shell.load_session_entries_from(&xml, Some(&backups)) {
        shell.restore_entry(&mut ui, entry);
    }
    shell.arrange_restored();
    assert!(shell.pane_is_shown(Pane::Second), "precondition");
    shell.leave_second_view();
    shell.bind_both_views(&mut ui);
    ui.assert_documents_accounted_for(&shell);
    let (strips, fronts, front) = layout(&shell);
    assert_eq!(strips, [vec!["new 2*", "new 1", "new 3"], vec![]]);
    assert_eq!((fronts[0].as_deref(), front), (Some("new 2*"), Pane::Main));
    assert_eq!(ui.view.caret, 2);
}

/// A hand-edited session cannot put a view on a tab that is not in it, nor a
/// clone past its strip's end.
#[test]
fn views_a_session_cannot_mean_are_read_as_near_as_they_go() {
    let dir = tempfile::tempdir().unwrap();
    let files: Vec<PathBuf> = ["a.txt", "b.txt"]
        .iter()
        .map(|n| {
            let p = dir.path().join(n);
            std::fs::write(&p, n).unwrap();
            p
        })
        .collect();
    let mut session = Session::new();
    session.tabs = files
        .iter()
        .map(|p| codepp_core::Tab {
            path: Some(p.clone()),
            ..codepp_core::Tab::default()
        })
        .collect();
    session.tabs[1].cloned = Some(ClonedTab::new(99, ViewPosition::at(1), &[]));
    // In front in a view it is not in, and the other view on the same.
    session.active = Some(0);
    session.views.second_in_front = true;
    session.views.other_active = Some(0);
    let wake = Arc::new(|| {}) as Arc<dyn Fn() + Send + Sync>;
    let (mut shell, mut ui) = (Shell::new(wake).unwrap(), FakeUi::with_second_view());
    restore_as_a_backend_does(&mut shell, &mut ui, session, None);
    drain_until_loads_settle(&mut shell, &mut ui);
    assert_at_rest(&shell, &ui);
    let (strips, fronts, front) = layout(&shell);
    assert_eq!(strips, [vec!["a.txt", "b.txt"], vec!["b.txt"]]);
    assert_eq!(fronts, ["a.txt", "b.txt"].map(|n| Some(n.to_string())));
    assert_eq!(front, Pane::Main);
}

/// The pinned tabs of each view go first in it, and the main view's records
/// before the second's, with both fronts following their records.
#[test]
fn the_restore_sorts_each_view_by_its_pins() {
    let mut session = Session::new();
    let tab = |second_view, pinned| codepp_core::Tab {
        second_view,
        pinned,
        ..codepp_core::Tab::default()
    };
    session.tabs = vec![
        tab(true, false),
        tab(false, false),
        tab(true, true),
        tab(false, true),
    ];
    session.active = Some(0);
    session.views.other_active = Some(1);
    normalize_session_pinning(&mut session);
    let order: Vec<(bool, bool)> = session
        .tabs
        .iter()
        .map(|t| (t.second_view, t.pinned))
        .collect();
    assert_eq!(
        order,
        [(false, true), (false, false), (true, true), (true, false)]
    );
    assert_eq!(session.active, Some(3));
    assert_eq!(session.views.other_active, Some(1));
}

/// The names of a Notepad++ session's two lists and what it says of the
/// fronts.
fn written(path: &Path) -> (Vec<String>, usize, Vec<String>, usize, u8) {
    let session = read_npp_session(path).unwrap().session;
    let names = |view: &NppView| {
        view.files
            .iter()
            .map(|f| {
                f.filename
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect::<Vec<_>>()
    };
    let second = session.sub_view.unwrap();
    (
        names(&session.main_view),
        session.main_view.active_index,
        names(&second),
        second.active_index,
        session.active_view,
    )
}

/// A shell whose files `names` are open and settled in the main view of a
/// backend with both views.
fn files_open(names: &[&str]) -> (Shell, FakeUi, tempfile::TempDir, Vec<PathBuf>) {
    let dir = tempfile::tempdir().unwrap();
    let paths: Vec<PathBuf> = names.iter().map(|n| dir.path().join(n)).collect();
    let mut session = Session::new();
    for path in &paths {
        std::fs::write(path, path.to_string_lossy().as_bytes()).unwrap();
        session.tabs.push(codepp_core::Tab {
            path: Some(path.clone()),
            ..codepp_core::Tab::default()
        });
    }
    session.active = session.tabs.len().checked_sub(1);
    let wake = Arc::new(|| {}) as Arc<dyn Fn() + Send + Sync>;
    let (mut shell, mut ui) = (Shell::new(wake).unwrap(), FakeUi::with_second_view());
    restore_as_a_backend_does(&mut shell, &mut ui, session, None);
    drain_until_loads_settle(&mut shell, &mut ui);
    let _ = shell.take_notifications();
    (shell, ui, dir, paths)
}

/// File → Save Session writes both views, a cloned file in each list with
/// that view's selection, and counts the tab in front among the files it
/// wrote.
#[test]
fn a_saved_notepad_plus_plus_session_has_both_views() {
    let (mut shell, mut ui, dir, _paths) = files_open(&["a.txt", "b.txt", "c.txt"]);
    click(&mut shell, &mut ui, 1);
    ui.view = ViewPosition::at(6);
    assert!(shell.clone_to_other_pane(&mut ui));
    ui.view = ViewPosition {
        anchor: 9,
        caret: 4,
        top_line: Some(2),
        ..ViewPosition::default()
    };
    // An untitled tab before c.txt, which is in front in the main view.
    assert!(shell.go_to_pane(&mut ui, Pane::Main));
    shell.new_untitled(&mut ui);
    shell.move_tab_to_edge(shell.active_tab.unwrap(), true);
    click(&mut shell, &mut ui, 3);
    assert!(shell.go_to_pane(&mut ui, Pane::Second));
    let path = dir.path().join("s.xml");
    shell.save_npp_session(&mut ui, &path).unwrap();

    let names = |n: &[&str]| n.iter().map(ToString::to_string).collect::<Vec<_>>();
    assert_eq!(
        written(&path),
        (
            names(&["a.txt", "b.txt", "c.txt"]),
            2,
            names(&["b.txt"]),
            0,
            1
        )
    );
    let session = read_npp_session(&path).unwrap().session;
    let at = |f: &NppFile| (f.start_pos, f.end_pos, f.first_visible_line);
    assert_eq!(at(&session.main_view.files[1]), (6, Some(6), 0));
    assert_eq!(
        at(&session.sub_view.unwrap().files[0]),
        (9, Some(4), 2),
        "the anchor, then the caret"
    );

    // And it comes back so in an empty workspace.
    let wake = Arc::new(|| {}) as Arc<dyn Fn() + Send + Sync>;
    let (mut shell, mut ui) = (Shell::new(wake).unwrap(), FakeUi::with_second_view());
    shell.new_untitled(&mut ui);
    let report = load_npp(&mut shell, &mut ui, &path, true);
    assert_eq!(report.opened, 4);
    drain_until_loads_settle(&mut shell, &mut ui);
    assert_at_rest(&shell, &ui);
    let (strips, fronts, front) = layout(&shell);
    assert_eq!(
        strips,
        [names(&["a.txt", "b.txt", "c.txt"]), names(&["b.txt"])]
    );
    assert_eq!(fronts, ["c.txt", "b.txt"].map(|n| Some(n.to_string())));
    assert_eq!(front, Pane::Second);
    assert_eq!((ui.view.anchor, ui.view.caret), (9, 4));
    let b = shell.index_of(ids(&shell, Pane::Second)[0]).unwrap();
    assert_eq!(shell.tab_position(&mut ui, Pane::Main, b).caret, 6);
}

/// Write a session of `main` and `second`, each with the index of its tab in
/// front, at `dir`/s.xml.
fn session_of(
    dir: &Path,
    main: (&[&Path], usize),
    second: (&[&Path], usize),
    active_view: u8,
) -> PathBuf {
    let view = |(files, active_index): (&[&Path], usize)| NppView {
        active_index,
        files: files
            .iter()
            .map(|p| NppFile {
                filename: p.to_path_buf(),
                ..NppFile::default()
            })
            .collect(),
    };
    let doc = NppSessionDoc {
        session: NppSession {
            active_view,
            main_view: view(main),
            sub_view: Some(view(second)),
        },
    };
    let path = dir.join("s.xml");
    doc.save_to_xml(&path).unwrap();
    path
}

/// Measured in Notepad++ 8.9.9.1: a file that is open stays in the view it
/// is in, but one the session has in the second view and that is in the main
/// one alone is shown in both. The same session again changes nothing.
#[test]
fn a_session_loaded_over_open_files_leaves_them_where_they_are() {
    let (mut shell, mut ui, dir, paths) = files_open(&["a.txt", "b.txt", "c.txt"]);
    // c.txt in the second view alone.
    assert!(shell.move_to_other_pane(&mut ui));
    let new = dir.path().join("new.txt");
    std::fs::write(&new, "new").unwrap();
    let [a, b, c] = [0, 1, 2].map(|i| paths[i].as_path());
    let session = session_of(dir.path(), (&[c, a], 1), (&[b, &new], 0), 1);
    for _ in 0..2 {
        load_npp(&mut shell, &mut ui, &session, false);
        drain_until_loads_settle(&mut shell, &mut ui);
        assert_at_rest(&shell, &ui);
        let (strips, fronts, front) = layout(&shell);
        assert_eq!(
            strips,
            [vec!["a.txt", "b.txt"], vec!["c.txt", "b.txt", "new.txt"]]
        );
        assert_eq!(fronts, ["a.txt", "b.txt"].map(|n| Some(n.to_string())));
        assert_eq!(front, Pane::Second);
    }
}

/// A session that only clones the tab in front leaves it there, and the
/// backend still hears that the strips are others; one whose view in front
/// has no file that opened shows the other view's.
#[test]
fn a_session_is_shown_where_the_front_does_not_move() {
    let (mut shell, mut ui, dir, paths) = files_open(&["a.txt", "b.txt"]);
    let [a, b] = [0, 1].map(|i| paths[i].as_path());
    let (front, revision) = (shell.front(), shell.label_revision());
    let session = session_of(dir.path(), (&[b], 0), (&[b], 0), 0);
    load_npp(&mut shell, &mut ui, &session, false);
    assert_eq!(shell.front(), front);
    assert!(shell.both_panes_shown());
    assert_ne!(shell.label_revision(), revision);

    // Nothing opened, nothing to bind.
    let nameless = Path::new("");
    let session = session_of(dir.path(), (&[], 0), (&[nameless], 0), 1);
    let revision = shell.label_revision();
    assert!(!load_npp(&mut shell, &mut ui, &session, false).needs_rebind);
    assert_eq!((shell.front(), shell.label_revision()), (front, revision));

    let session = session_of(dir.path(), (&[a, b], 0), (&[nameless], 0), 1);
    load_npp(&mut shell, &mut ui, &session, false);
    assert_eq!(layout(&shell).1[0].as_deref(), Some("a.txt"));
    assert_eq!(shell.front_pane(), Pane::Main);
}

/// A session with nothing in the main view, over the untouched `new 1`:
/// the buffer goes and the main view with it (measured, 8.9.9.1). One that
/// is not untouched stays.
#[test]
fn a_session_of_the_second_view_alone_replaces_an_untouched_new_1() {
    for pristine in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.txt");
        std::fs::write(&a, "a").unwrap();
        let session = session_of(dir.path(), (&[], 0), (&[&a], 0), 1);
        let wake = Arc::new(|| {}) as Arc<dyn Fn() + Send + Sync>;
        let (mut shell, mut ui) = (Shell::new(wake).unwrap(), FakeUi::with_second_view());
        shell.new_untitled(&mut ui);
        load_npp(&mut shell, &mut ui, &session, pristine);
        drain_until_loads_settle(&mut shell, &mut ui);
        assert_at_rest(&shell, &ui);
        assert_eq!(shell.pane_is_shown(Pane::Main), !pristine);
        assert_eq!(layout(&shell).0[1], ["a.txt"]);
        assert_eq!(ui.buffer_text, "a");
    }
}

/// Without a second view a session's every file opens in the main one, and
/// the two lists share one limit.
#[test]
fn a_session_loads_into_one_view_and_is_bounded_over_both() {
    let dir = tempfile::tempdir().unwrap();
    let [a, b] = ["a.txt", "b.txt"].map(|n| {
        let p = dir.path().join(n);
        std::fs::write(&p, n).unwrap();
        p
    });
    let session = session_of(dir.path(), (&[&a], 0), (&[&a, &b], 1), 1);
    let wake = Arc::new(|| {}) as Arc<dyn Fn() + Send + Sync>;
    let (mut shell, mut ui) = (Shell::new(wake).unwrap(), FakeUi::default());
    load_npp(&mut shell, &mut ui, &session, false);
    drain_until_loads_settle(&mut shell, &mut ui);
    let (strips, fronts, _) = layout(&shell);
    assert_eq!(strips, [vec!["a.txt", "b.txt"], vec![]]);
    assert_eq!(fronts[0].as_deref(), Some("b.txt"));

    // All but the last entry name no file, so nothing is opened to count.
    let none = Path::new("");
    let session = session_of(
        dir.path(),
        (&vec![none; MAX_SESSION_TABS], 0),
        (&[&b, &b, &b], 0),
        0,
    );
    let wake = Arc::new(|| {}) as Arc<dyn Fn() + Send + Sync>;
    let (mut shell, mut ui) = (Shell::new(wake).unwrap(), FakeUi::with_second_view());
    let report = load_npp(&mut shell, &mut ui, &session, false);
    assert_eq!((report.opened, report.dropped_over_cap), (0, 3));
    assert!(shell.tabs.is_empty());
}

/// Send `msg` naming `path` in lParam, as a plugin does.
fn ask(shell: &mut Shell, ui: &mut FakeUi, msg: u32, wparam: usize, path: &Path) -> isize {
    let wide: Vec<u16> = path.to_str().unwrap().encode_utf16().chain([0]).collect();
    // SAFETY: a NUL-terminated string that outlives the call, and whatever
    // the caller passes in `wparam`.
    unsafe {
        shell.dispatch_plugin_message(ui, HostHandles::null(), msg, wparam, wide.as_ptr() as isize)
    }
    .expect("a message the host answers")
}

/// A plugin's session messages read and write Notepad++'s session files, and
/// count a file in both views twice, as Notepad++ does (measured, 8.9.9.1).
#[test]
fn plugins_session_messages_speak_notepad_plus_plus() {
    let (mut shell, mut ui, dir, paths) = files_open(&["a.txt", "b.txt"]);
    assert!(shell.clone_to_other_pane(&mut ui));
    let path = dir.path().join("plugin.xml");
    assert_ne!(
        ask(&mut shell, &mut ui, npp::NPPM_SAVECURRENTSESSION, 0, &path),
        0
    );
    let names = |n: &[&str]| n.iter().map(ToString::to_string).collect::<Vec<_>>();
    assert_eq!(
        written(&path),
        (names(&["a.txt", "b.txt"]), 1, names(&["b.txt"]), 0, 1)
    );
    assert_eq!(
        ask(&mut shell, &mut ui, npp::NPPM_GETNBSESSIONFILES, 0, &path),
        3
    );
    let mut slots = vec![[0u16; 260]; 3];
    let mut array: Vec<*mut u16> = slots.iter_mut().map(|s| s.as_mut_ptr()).collect();
    let array = array.as_mut_ptr() as usize;
    assert_ne!(
        ask(&mut shell, &mut ui, npp::NPPM_GETSESSIONFILES, array, &path),
        0
    );
    let read: Vec<PathBuf> = slots
        .iter()
        .map(|s| {
            let end = s.iter().position(|&u| u == 0).unwrap();
            PathBuf::from(String::from_utf16(&s[..end]).unwrap())
        })
        .collect();
    assert_eq!(read, [&paths[0], &paths[1], &paths[1]].map(Clone::clone));

    // A plugin's own list of files, which a fresh start then loads.
    let list = dir.path().join("list.xml");
    write_npp_session(&NppSessionDoc::of_files(paths.clone()), &list).unwrap();
    assert_eq!(
        written(&list),
        (names(&["a.txt", "b.txt"]), 0, Vec::new(), 0, 0)
    );
    let wake = Arc::new(|| {}) as Arc<dyn Fn() + Send + Sync>;
    let (mut shell, mut ui) = (Shell::new(wake).unwrap(), FakeUi::with_second_view());
    shell.new_untitled(&mut ui);
    assert_ne!(ask(&mut shell, &mut ui, npp::NPPM_LOADSESSION, 0, &path), 0);
    drain_until_loads_settle(&mut shell, &mut ui);
    assert_at_rest(&shell, &ui);
    assert_eq!(
        layout(&shell).0,
        [names(&["a.txt", "b.txt"]), names(&["b.txt"])]
    );
}

/// A session file a plugin wrote before Code++ used Notepad++'s format is
/// still read, for the files it names; one that is neither is refused.
#[test]
fn a_plugins_older_session_file_is_still_read() {
    let (mut shell, mut ui, dir, paths) = files_open(&["a.txt", "b.txt"]);
    let older = dir.path().join("older.xml");
    let mut session = Session::new();
    session.tabs = paths
        .iter()
        .map(|p| codepp_core::Tab {
            path: Some(p.clone()),
            ..codepp_core::Tab::default()
        })
        .collect();
    session.save_to_xml(&older).unwrap();
    assert_eq!(
        ask(&mut shell, &mut ui, npp::NPPM_GETNBSESSIONFILES, 0, &older),
        2
    );
    for (name, text) in [("note.xml", "just text"), ("html.xml", "<html></html>")] {
        let other = dir.path().join(name);
        std::fs::write(&other, text).unwrap();
        for msg in [npp::NPPM_GETNBSESSIONFILES, npp::NPPM_LOADSESSION] {
            assert_eq!(ask(&mut shell, &mut ui, msg, 0, &other), 0, "{name}");
        }
    }
}

/// Clones a session lists out of their strip's order go to their places all
/// the same, a pinned one before the rest.
#[test]
fn clones_go_to_their_places_in_any_order() {
    for pinned in [None, Some("a.txt")] {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::new();
        for (place, name) in [(2, "a.txt"), (1, "b.txt"), (0, "c.txt")] {
            let path = dir.path().join(name);
            std::fs::write(&path, name).unwrap();
            session.tabs.push(codepp_core::Tab {
                path: Some(path),
                cloned: Some(ClonedTab::new(place, ViewPosition::at(0), &[])),
                pinned: pinned == Some(name),
                ..codepp_core::Tab::default()
            });
        }
        let xml = dir.path().join("session.xml");
        session.save_to_xml(&xml).unwrap();
        let (mut shell, mut ui) = started(&xml, dir.path(), FakeUi::with_second_view());
        drain_until_loads_settle(&mut shell, &mut ui);
        assert_at_rest(&shell, &ui);
        let strips = if pinned.is_some() {
            [["a.txt*", "b.txt", "c.txt"], ["a.txt*", "c.txt", "b.txt"]]
        } else {
            [["a.txt", "b.txt", "c.txt"], ["c.txt", "b.txt", "a.txt"]]
        };
        assert_eq!(layout(&shell).0, strips);
    }
}

/// A tab of the second view that is in the main one too stays there once,
/// standing as the main view had it, when the second cannot be made.
#[test]
fn without_a_second_view_a_tab_in_both_keeps_the_main_views_place() {
    let (mut shell, mut ui) = tabs_holding(&["one", "two"]);
    assert!(shell.move_to_other_pane(&mut ui));
    assert!(shell.clone_to_other_pane(&mut ui));
    let idx = shell.active_tab.unwrap();
    let tab = &mut shell.tabs[idx];
    assert_eq!(tab.pane, Pane::Second, "precondition");
    tab.view = ViewPosition::at(3);
    tab.twin.as_mut().unwrap().view = ViewPosition::at(1);
    shell.leave_second_view();
    let idx = shell.active_tab.unwrap();
    assert_eq!(shell.tabs[idx].view.caret, 1);
    assert!(shell.tabs[idx].twin.is_none());
    assert_eq!(layout(&shell).0, [vec!["new 1", "new 2"], vec![]]);
    assert_eq!(shell.strip(Pane::Main).len(), shell.tabs.len());
}

/// An entry without a file name is no file: not counted, and not written to
/// a plugin's slots.
#[test]
fn an_entry_without_a_name_is_not_counted() {
    let (mut shell, mut ui, dir, paths) = files_open(&["a.txt"]);
    let path = dir.path().join("s.xml");
    let mut doc = NppSessionDoc::of_files([PathBuf::new(), paths[0].clone()]);
    doc.session.sub_view = Some(NppView::default());
    write_npp_session(&doc, &path).unwrap();
    assert_eq!(
        ask(&mut shell, &mut ui, npp::NPPM_GETNBSESSIONFILES, 0, &path),
        1
    );
}

/// What is on another machine, or no file system's, is left alone for a
/// session the user picked, and not for one a plugin names.
#[cfg(windows)]
#[test]
fn only_a_picked_session_refuses_what_is_not_local() {
    for (network, opened) in [(NetworkPaths::Refused, 0), (NetworkPaths::Opened, 1)] {
        let (mut shell, mut ui) = tabs_holding(&["kept"]);
        let doc = NppSessionDoc::of_files([PathBuf::from(r"\\.\codepp-no-such-device\x.txt")]);
        let report = shell.load_npp_session(&mut ui, doc, false, network);
        assert_eq!(
            (report.opened, report.rejected_nonlocal),
            (opened, 1 - opened)
        );
        assert!(!report.needs_rebind);
        drain_until_loads_settle(&mut shell, &mut ui);
        assert_eq!(shell.tabs.len(), 1);
    }
}

/// A file comes back with its selection and the line at the top; without a
/// top line its caret is brought into view, and without an end it selects
/// nothing.
#[test]
fn a_session_files_place_is_put_back() {
    let (mut shell, mut ui, dir, _) = files_open(&["a.txt"]);
    let files = [(2, Some(5), 3), (4, None, 0)].map(|(start_pos, end_pos, line)| {
        let filename = dir.path().join(format!("at {start_pos}.txt"));
        std::fs::write(&filename, "1\n2\n3\n4\n5\n").unwrap();
        NppFile {
            filename,
            start_pos,
            end_pos,
            first_visible_line: line,
            ..NppFile::default()
        }
    });
    let mut doc = NppSessionDoc::of_files([]);
    doc.session.main_view.files = files.to_vec();
    doc.session.main_view.files.push(NppFile {
        filename: dir.path().join("a.txt"),
        ..NppFile::default()
    });
    doc.session.main_view.active_index = 2;
    shell.load_npp_session(&mut ui, doc, false, NetworkPaths::Refused);
    drain_until_loads_settle(&mut shell, &mut ui);
    let at = |name: &str| {
        let held = |t: &&Tab| t.path.as_ref().is_some_and(|p| p.ends_with(name));
        let view = shell.tabs.iter().find(held).unwrap().view;
        (view.anchor, view.caret, view.top_line)
    };
    assert_eq!(at("at 2.txt"), (2, 5, Some(3)));
    assert_eq!(at("at 4.txt"), (4, 4, None));
}

/// A file that lands in a tab of both views gives each its language: the
/// colours and the fold margin are the view's own, and both were bound before
/// the file was there, in plain text.
#[test]
fn a_landing_gives_both_views_of_a_clone_its_language() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.rs");
    std::fs::write(&path, "fn main() {}").unwrap();
    let mut session = Session::new();
    session.tabs.push(codepp_core::Tab {
        path: Some(path),
        cloned: Some(ClonedTab::new(0, ViewPosition::at(0), &[])),
        ..codepp_core::Tab::default()
    });
    session.active = Some(0);
    let xml = dir.path().join("session.xml");
    session.save_to_xml(&xml).unwrap();
    let (mut shell, mut ui) = started(&xml, dir.path(), FakeUi::with_second_view());
    let last = |ui: &FakeUi, pane| ui.view_of(pane).apply_lang_calls.last().copied();
    assert_eq!(last(&ui, Pane::Main), Some(codepp_core::lang::L_TEXT));
    drain_until_loads_settle(&mut shell, &mut ui);
    assert_at_rest(&shell, &ui);
    for pane in Pane::BOTH {
        assert_eq!(last(&ui, pane), Some(codepp_core::lang::L_RUST), "{pane:?}");
    }
}

/// Text typed into a tab of both views while its file still loads stays in
/// both, saved or landed, with the file beside it in the main view alone and
/// nothing of the file's place in the second.
#[test]
fn work_typed_over_a_loading_clone_keeps_both_views() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.txt");
    std::fs::write(&path, "the file").unwrap();
    let mut session = Session::new();
    session.tabs.push(codepp_core::Tab {
        path: Some(path),
        cloned: Some(ClonedTab::new(0, ViewPosition::at(5), &[])),
        ..codepp_core::Tab::default()
    });
    session.active = Some(0);
    let xml = dir.path().join("session.xml");
    session.save_to_xml(&xml).unwrap();
    let (mut shell, mut ui) = started(&xml, dir.path(), FakeUi::with_second_view());
    assert!(shell.tabs[0].pending_load.is_some(), "precondition");
    type_text(&mut ui, "work");

    let strips = [vec!["new 1", "a.txt"], vec!["new 1"]];
    let (mut again, mut again_ui) = restarted(&mut shell, &mut ui, dir.path());
    drain_until_loads_settle(&mut again, &mut again_ui);
    assert_at_rest(&again, &again_ui);
    assert_eq!(layout(&again).0, strips);

    drain_until_loads_settle(&mut shell, &mut ui);
    assert_at_rest(&shell, &ui);
    assert_eq!(layout(&shell).0, strips);
    assert_eq!(
        shell.tabs[0].twin.as_ref().map(|t| t.view_owed),
        Some(false)
    );
}
