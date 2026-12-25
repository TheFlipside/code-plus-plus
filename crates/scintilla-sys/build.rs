// Phase 1 build script: compile vendored Scintilla 5.x and Lexilla 5.x as
// static libraries via the `cc` crate. See DESIGN.md §4.1.
//
// Layout:
//   vendor/scintilla/src/*.cxx       — cross-platform editor core (33 files,
//                                      see `scintilla_core_sources`)
//   vendor/scintilla/win32/*.cxx     — Win32 backend (6 files; ScintillaDLL.cxx
//                                      is intentionally excluded — it's the DLL
//                                      entry point, we link statically)
//   vendor/scintilla/gtk/*.cxx       — GTK 3 backend (3 files + one C
//                                      marshaller). See `build_scintilla_gtk`
//                                      for why GTK 3 rather than GTK 4.
//   vendor/lexilla/src/Lexilla.cxx   — lexer registry entry point
//   vendor/lexilla/lexlib/*.cxx      — lexer base classes (13 files)
//   vendor/lexilla/lexers/Lex*.cxx   — concrete lexers (Phase 4 m1 starter
//                                      set: LexCPP for C/C++, LexRust for
//                                      Rust, LexNull as the no-op fallback.
//                                      Adding more lexers here is a
//                                      one-line append — every Lex*.cxx
//                                      registers itself with Lexilla via
//                                      a global LexerModule constructor,
//                                      so static-linking the file is
//                                      enough to make `CreateLexer("name")`
//                                      find it. The list is kept small to
//                                      bound binary size and Phase 4
//                                      build time; subsequent milestones
//                                      add languages as the demo needs
//                                      them.)
//
// Win32 system libs linked: user32, imm32, ole32, oleaut32, msimg32, gdi32,
// comdlg32, advapi32, comctl32 — required by Scintilla's Win32 backend.

use std::path::{Path, PathBuf};

/// Warning opt-outs applied to every vendored third-party translation
/// unit. See `build_scintilla_gtk` for the per-flag rationale; kept at
/// module scope so the C++ and C builders there cannot drift apart.
const VENDORED_WARNING_OPTOUTS: [&str; 3] = [
    "-Wno-deprecated-declarations",
    "-Wno-cast-function-type",
    "-Wno-unused-parameter",
];

fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    let scintilla = PathBuf::from("vendor/scintilla");
    let lexilla = PathBuf::from("vendor/lexilla");

    // Sanity check: submodules must be initialised. The error message tells
    // the developer exactly what to run.
    assert!(
        scintilla.join("src/Editor.cxx").exists(),
        "Scintilla submodule missing at {}. Run \
         `git submodule update --init --recursive`.",
        scintilla.display()
    );
    assert!(
        lexilla.join("src/Lexilla.cxx").exists(),
        "Lexilla submodule missing at {}. Run \
         `git submodule update --init --recursive`.",
        lexilla.display()
    );

    println!("cargo:rerun-if-changed=vendor/scintilla/src");
    println!("cargo:rerun-if-changed=vendor/scintilla/win32");
    println!("cargo:rerun-if-changed=vendor/scintilla/include");
    println!("cargo:rerun-if-changed=vendor/lexilla/src");
    println!("cargo:rerun-if-changed=vendor/lexilla/lexlib");
    println!("cargo:rerun-if-changed=vendor/lexilla/lexers");
    println!("cargo:rerun-if-changed=vendor/lexilla/include");
    println!("cargo:rerun-if-changed=cxx/LexillaShim.cxx");
    println!("cargo:rerun-if-changed=cxx/CopySelectionRange.cxx");
    println!("cargo:rerun-if-changed=cxx/TickFor.cxx");
    println!("cargo:rerun-if-changed=cxx/PaintSelMargin.cxx");
    println!("cargo:rerun-if-changed=cxx/ScintillaCocoaShim.mm");
    println!("cargo:rerun-if-changed=cxx/CodeppCaret.mm");

    let target_os = std::env::var("CARGO_CFG_TARGET_OS").expect("CARGO_CFG_TARGET_OS");

    // Escape hatch for cross-target *type checking*.
    //
    // `cargo check --target x86_64-pc-windows-msvc` from a Linux host
    // is the only way to typecheck `ui_win32`'s ~29k lines without a
    // Windows machine — but it dies here, because build scripts still
    // *run* under `cargo check` and `cc` cannot find `windows.h`. That
    // leaves the largest crate in the workspace verifiable only by
    // pushing to CI, which is how the Phase 5 m1 `pkg_config` breakage
    // reached both non-Linux runners.
    //
    // With this set, the script emits no native library and no link
    // directives. `cargo check` is then fully useful (it never links);
    // `cargo build` will produce an artifact that **cannot link** and
    // must not be shipped, hence the loud warning. Never set this in
    // CI — the runners have real toolchains and must exercise them.
    println!("cargo:rerun-if-env-changed=CODEPP_SKIP_NATIVE_BUILD");
    println!("cargo:rerun-if-env-changed=CI");
    if std::env::var_os("CODEPP_SKIP_NATIVE_BUILD").is_some() {
        // Hard-stop in CI rather than warn. A binary or test target
        // that needs the archive fails at link time with unresolved
        // `scintilla_*` symbols, so the shipped artifact is never at
        // risk — but a library-only job (`cargo check -p codepp-core`,
        // say) links nothing and would exit 0 with the native build
        // silently skipped. That is a false green on the one gate
        // whose whole job is to catch what local builds miss. There is
        // no legitimate reason for a runner to set this: the runners
        // have real toolchains and exist to exercise them.
        assert!(
            std::env::var_os("CI").is_none(),
            "CODEPP_SKIP_NATIVE_BUILD must never be set in CI — it skips the Scintilla and \
             Lexilla native build, which would let a library-only job pass without ever \
             compiling them. Unset it in the workflow or runner environment."
        );
        println!(
            "cargo:warning=CODEPP_SKIP_NATIVE_BUILD is set: skipping the Scintilla/Lexilla \
             native build for {target_os}. Type checking only — anything that actually links \
             (a binary, a test target) will fail with unresolved scintilla_* symbols."
        );
        return;
    }

    match target_os.as_str() {
        "windows" => {
            build_scintilla_win32(&scintilla);
            build_lexilla(&scintilla, &lexilla);

            // Win32 system libraries that Scintilla's Win32 backend depends on.
            // advapi32: registry (Reg*Key APIs in PlatWin.cxx).
            // comctl32: common controls (used by Scintilla's auto-complete and call-tip).
            for lib in &[
                "user32", "imm32", "ole32", "oleaut32", "msimg32", "gdi32", "comdlg32", "advapi32",
                "comctl32",
            ] {
                println!("cargo:rustc-link-lib=dylib={lib}");
            }
        }
        "linux" => {
            println!("cargo:rerun-if-changed=vendor/scintilla/gtk");
            build_scintilla_gtk(&scintilla);
            build_lexilla(&scintilla, &lexilla);
            // GTK's own libraries are emitted as `cargo:rustc-link-lib`
            // lines by `pkg_config::probe_library` inside
            // `build_scintilla_gtk` — no manual list needed here, unlike
            // Win32 where the SDK has no pkg-config equivalent.
        }
        "macos" => {
            println!("cargo:rerun-if-changed=vendor/scintilla/cocoa");
            build_scintilla_cocoa(&scintilla);
            build_lexilla(&scintilla, &lexilla);

            // Frameworks Scintilla's Cocoa backend depends on
            // (DESIGN.md §4.1). Listed by hand rather than probed: macOS
            // has no pkg-config equivalent for system frameworks, so this
            // follows the Win32 arm's shape rather than the GTK one's.
            //   Cocoa      — AppKit/Foundation, the whole backend.
            //   QuartzCore — CALayer, used by PlatCocoa's rendering path.
            for framework in &["Cocoa", "QuartzCore"] {
                println!("cargo:rustc-link-lib=framework={framework}");
            }
        }
        other => {
            // Every platform Code++ targets now has a backend; this arm
            // exists so an unexpected target degrades to an empty rlib
            // with a clear warning rather than a confusing link error.
            println!(
                "cargo:warning=scintilla-sys: no native backend for {other}; \
                 skipping the Scintilla build."
            );
        }
    }
}

/// The cross-platform Scintilla editor core, shared verbatim by every
/// backend. Only the platform layer (`win32/`, `gtk/`, later `cocoa/`)
/// differs, so this list is the single source of truth — adding a file
/// here reaches all backends at once.
///
/// Alphabetical, matching the order in `vendor/scintilla/src/`.
fn scintilla_core_sources() -> [&'static str; 33] {
    [
        "AutoComplete",
        "CallTip",
        "CaseConvert",
        "CaseFolder",
        "CellBuffer",
        "ChangeHistory",
        "CharClassify",
        "CharacterCategoryMap",
        "CharacterType",
        "ContractionState",
        "DBCS",
        "Decoration",
        "Document",
        "EditModel",
        "EditView",
        "Editor",
        "Geometry",
        "Indicator",
        "KeyMap",
        "LineMarker",
        "MarginView",
        "PerLine",
        "PositionCache",
        "RESearch",
        "RunStyles",
        "ScintillaBase",
        "Selection",
        "Style",
        "UndoHistory",
        "UniConversion",
        "UniqueString",
        "ViewStyle",
        "XPM",
    ]
}

/// What every compile of the vendored sources starts from: their debug
/// checks off in a release build, as each of upstream's own makefiles has
/// them (`NDEBUG`), which `cc` leaves on.
///
/// On, a release reports a failed check in a box that offers to abort
/// (Windows) or aborts at once (GTK), and a plugin can fail one with a
/// position just past the end of the document, where Notepad++ answers
/// with the text there is. A debug build keeps them.
fn vendored_build() -> cc::Build {
    let mut build = cc::Build::new();
    if std::env::var("PROFILE").is_ok_and(|profile| profile == "release") {
        build.define("NDEBUG", None);
    }
    build
}

/// Copy the vendored `include/` into `OUT_DIR` with the two positions of
/// a `Sci_CharacterRange` as wide as a pointer, and return the folder,
/// which everything is compiled against in place of the vendored one.
///
/// Upstream keeps them a `long`, for Win32's `CHARRANGE`, which on 64-bit
/// Windows is half that. Notepad++ widened them in 8.3, so a 64-bit plugin
/// built for it hands `SCI_GETTEXTRANGE`, `SCI_FINDTEXT` and
/// `SCI_FORMATRANGE` a structure of another layout than upstream's
/// Scintilla reads: an end of 0, and a pointer that is none. Everywhere
/// else a `long` is as wide already, and nothing changes.
///
/// The whole folder, since the headers include one another from beside
/// themselves. Staged rather than patched into the submodule for the
/// reasons [`stage_cocoa_sources`] gives.
fn stage_include(scintilla: &Path) -> PathBuf {
    // The type is declared twice: for C, and for Scintilla's own C++.
    const WIDENED: [(&str, &str, &str); 2] = [
        (
            "Sci_Position.h",
            "typedef long Sci_PositionCR;",
            "typedef ptrdiff_t Sci_PositionCR;",
        ),
        (
            "ScintillaStructures.h",
            "using PositionCR = long;",
            "using PositionCR = Position;",
        ),
    ];
    let staged = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR set by cargo"))
        .join("scintilla-include-staged");
    std::fs::create_dir_all(&staged).expect("create the staging directory");
    let mut widened = 0;
    for entry in std::fs::read_dir(scintilla.join("include")).expect("read vendored include/") {
        let path = entry.expect("read vendored include/").path();
        let name = path.file_name().expect("a directory entry has a name");
        let to = staged.join(name);
        if let Some((_, upstream, ours)) = WIDENED.iter().find(|(file, ..)| name == *file) {
            let header = std::fs::read_to_string(&path).expect("read a vendored header");
            assert!(
                header.matches(upstream).count() == 1,
                "vendored include/{} no longer holds `{upstream}`.\n\
                 Code++ widens the type as Notepad++ does; see stage_include in this file.\n{AFTER_A_PULL}",
                name.display()
            );
            std::fs::write(to, header.replace(upstream, ours)).expect("stage a header");
            widened += 1;
        } else if path.is_file() {
            std::fs::copy(&path, to).expect("stage a vendored header");
        }
    }
    assert!(
        widened == WIDENED.len(),
        "a header Code++ changes is missing"
    );
    staged
}

/// Ends the message of each check on the vendored source. `git pull` leaves
/// a submodule where it was, so the likeliest reason for one to fail is a
/// checkout older than the pin, and not a change upstream.
const AFTER_A_PULL: &str = "\n\
    If you have just pulled and not moved the submodules yourself, they are out of date:\n\
    run `git submodule sync` and `git submodule update --init --recursive`, then build again.";

/// A function of the vendored `src/Editor.cxx` that Code++ replaces.
struct EditorReplacement {
    /// Its first line, which must occur exactly once.
    head: &'static str,
    /// The file under `cxx/` that takes its place. Its header says what
    /// changed and why.
    file: &'static str,
    /// The [`fingerprint`] of upstream's function, from its first line to
    /// the brace that closes it, at submodule pin rel-5-7-0.
    ///
    /// Checked on every build, for the reason
    /// [`VENDORED_QUARTZ_TEXT_LAYOUT_FINGERPRINT`] is: a Scintilla bump
    /// that changes the function fails loudly rather than having its
    /// change silently overwritten by Code++'s copy. Only the function is
    /// fingerprinted, so a bump that leaves it alone carries the
    /// replacement over. The bump procedure is to diff upstream's new
    /// function against the old, port whatever changed into `file`, and
    /// update this value.
    fingerprint: u64,
}

/// What [`stage_patched_editor`] replaces: how a selection of several
/// ranges is copied, what a caret blink repaints, and the margin's copy
/// to the window.
const EDITOR_REPLACEMENTS: [EditorReplacement; 3] = [
    EditorReplacement {
        head: "void Editor::CopySelectionRange(SelectionText *ss, bool allowLineCopy) {\n",
        file: "cxx/CopySelectionRange.cxx",
        fingerprint: 0x4196_510e_f097_2759,
    },
    EditorReplacement {
        head: "void Editor::TickFor(TickReason reason) {\n",
        file: "cxx/TickFor.cxx",
        fingerprint: 0xc0f7_0960_f22e_c60e,
    },
    EditorReplacement {
        head: "void Editor::PaintSelMargin(Surface *surfaceWindow, const PRectangle &rc) {\n",
        file: "cxx/PaintSelMargin.cxx",
        fingerprint: 0xcd33_78e6_5917_a4eb,
    },
];

/// Copy the vendored `src/Editor.cxx` into `OUT_DIR` with each of
/// [`EDITOR_REPLACEMENTS`] in place of upstream's function, then make the
/// changes of [`CORE_PATCHES`] to it and to copies of the other files of
/// [`STAGED_CORE_SOURCES`], and return their folder, which every backend
/// compiles in place of the vendored ones.
///
/// Staged rather than patched into the submodule for the reasons
/// [`stage_cocoa_sources`] gives. Every include in `Editor.cxx` is a bare
/// name resolved through the include path, which already holds `src/`,
/// so the staged copy compiles as the vendored one does.
fn stage_patched_editor(scintilla: &Path) -> PathBuf {
    let mut text = read_source(&scintilla.join("src").join("Editor.cxx"));
    for EditorReplacement {
        head,
        file,
        fingerprint: expected,
    } in EDITOR_REPLACEMENTS
    {
        assert!(
            text.matches(head).count() == 1,
            "vendored src/Editor.cxx no longer defines this function as expected:\n{head}\
             Code++ replaces it with {file}; see stage_patched_editor in this file.\n{AFTER_A_PULL}"
        );
        let start = text.find(head).expect("counted above");
        let end = start
            + text[start..]
                .find("\n}\n")
                .expect("the function's closing brace")
            + "\n}\n".len();
        let actual = fingerprint(&text.as_bytes()[start..end]);
        assert!(
            actual == expected,
            "a vendored Editor.cxx function has changed (fingerprint {actual:#x}, expected {expected:#x}):\n{head}\
             Code++ replaces it with {file}, whose header says why. Diff upstream's new\n\
             function against the old, port any change, then update its fingerprint here.\n{AFTER_A_PULL}"
        );
        let replacement = std::fs::read_to_string(file)
            .unwrap_or_else(|e| panic!("read {file}: {e}"))
            .replace("\r\n", "\n");
        text.replace_range(start..end, &replacement);
    }
    let staged = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR set by cargo"))
        .join("scintilla-src-staged");
    std::fs::create_dir_all(&staged).expect("create the staging directory");
    for name in STAGED_CORE_SOURCES {
        let text = if name == "Editor" {
            core::mem::take(&mut text)
        } else {
            read_source(&scintilla.join("src").join(format!("{name}.cxx")))
        };
        let patched = CORE_PATCHES
            .iter()
            .filter(|patch| patch.file == name)
            .fold(text, |text, patch| patch.apply(&text));
        std::fs::write(staged.join(format!("{name}.cxx")), patched)
            .unwrap_or_else(|e| panic!("stage the patched {name}.cxx: {e}"));
    }
    staged
}

/// The core sources [`stage_patched_editor`] stages, without `.cxx`.
const STAGED_CORE_SOURCES: [&str; 4] = ["Editor", "EditModel", "EditView", "DBCS"];

/// A vendored source file's text, with LF line ends.
fn read_source(path: &Path) -> String {
    std::fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("read the vendored {}: {e}", path.display()))
        .replace("\r\n", "\n")
}

/// The core sources every backend compiles: `src/<name>.cxx` from the
/// vendored tree, but from `staged`, the folder [`stage_patched_editor`]
/// returns, for [`STAGED_CORE_SOURCES`].
fn core_source_files(scintilla: &Path, staged: &Path) -> Vec<PathBuf> {
    let src = scintilla.join("src");
    scintilla_core_sources()
        .iter()
        .map(|f| {
            let folder = if STAGED_CORE_SOURCES.contains(f) {
                staged
            } else {
                &src
            };
            folder.join(format!("{f}.cxx"))
        })
        .collect()
}

/// A few lines of a vendored source file that Code++ changes.
struct SourcePatch {
    /// The file, without its extension.
    file: &'static str,
    /// Upstream's text, which must occur exactly once.
    upstream: &'static str,
    /// What takes its place.
    ours: &'static str,
}

impl SourcePatch {
    /// `text`, the file's, with the change made. The build stops when
    /// upstream's text is not there exactly once.
    fn apply(&self, text: &str) -> String {
        let Self {
            file,
            upstream,
            ours,
        } = self;
        assert!(
            text.matches(upstream).count() == 1,
            "vendored {file} no longer holds this text exactly once:\n{upstream}\
             Code++ changes it; see the SourcePatch for {file} in this file. Drop the\n\
             change if upstream makes it needless now, and port it otherwise.\n{AFTER_A_PULL}"
        );
        text.replace(upstream, ours)
    }
}

/// The vendored source file at `path` with the changes `patches` has for it.
fn patched_source(path: &Path, patches: &[SourcePatch]) -> String {
    patches
        .iter()
        .filter(|patch| path.file_stem().is_some_and(|stem| stem == patch.file))
        .fold(read_source(path), |text, patch| patch.apply(&text))
}

/// What [`stage_patched_editor`] changes beside the functions it
/// replaces. The first, third and fourth are things Scintilla came to do
/// between 5.5.2 and 5.7.0.
///
/// * An undo or a redo put the caret at the change, and scrolled to it,
///   in the view that was asked for it. It came to do so in every view of
///   the document, so that an undo in one view of a tab shown in two took
///   the other's selection and place. The first three keep it to the view
///   that was asked, whether or not it keeps its selections with the undo
///   history, and leave it alone where nothing was undone, as in a
///   read-only document.
/// * Code++ has a view keep them (`SCI_SETUNDOSELECTIONHISTORY`), so that
///   an undo selects again what was selected. What was kept was not
///   dropped with the undo steps it belonged to: not when the history was
///   emptied, as a reload does, and not always when an edit abandoned the
///   steps that could be redone, while the selection of the last step
///   still there was dropped. An undo could so put back a selection of
///   another text, past the end of this one too, which nothing checked.
///   And what a redo puts back was taken after the edit only for some: a
///   character typed, or `SCI_INSERTTEXT`, had it taken at some later
///   message, with the caret wherever the user had moved it by then.
///   The next five drop what goes and no more, keep what is put back
///   inside the text and out of characters, and take what a redo puts back
///   in the message that made the edit or not at all; the caret then goes
///   to the end of the change. They also have the host told that the
///   selection changed, and GTK given it as the primary one, as for any
///   other change of it.
/// * A line of more than 2000 bytes is measured with the widths of the
///   control characters' representations, read without a look whether each
///   has one. A plugin may have cleared or emptied one
///   (`SCI_CLEARREPRESENTATION`), which was a read through a null pointer.
///   The line is measured the ordinary way then.
/// * A document in a double-byte code page keeps a pointer to that code
///   page's case folding, which lies in a list of all of them. The list
///   was a `std::vector`, which moves what it holds as it grows, so a
///   search in a second code page left the first document's pointer at
///   freed memory. A `std::deque` moves nothing. Code++ keeps its documents
///   in UTF-8; a plugin can set another code page.
const CORE_PATCHES: [SourcePatch; 11] = [
    SourcePatch {
        file: "Editor",
        upstream: "\t\tpdoc->Undo();\n",
        ours: "\t\tconst int stepBefore = pdoc->UndoCurrent();\n\
               \t\tconst Sci::Position newPos = pdoc->Undo();\n\
               \t\tif (pdoc->UndoCurrent() != stepBefore)\n\
               \t\t\tRestoreSelection(newPos, UndoRedo::undo); // Code++: this view only, see build.rs\n",
    },
    SourcePatch {
        file: "Editor",
        upstream: "\t\tpdoc->Redo();\n",
        ours: "\t\tconst int stepBefore = pdoc->UndoCurrent();\n\
               \t\tconst Sci::Position newPos = pdoc->Redo();\n\
               \t\tif (pdoc->UndoCurrent() != stepBefore)\n\
               \t\t\tRestoreSelection(newPos, UndoRedo::redo); // Code++: this view only, see build.rs\n",
    },
    SourcePatch {
        file: "Editor",
        upstream: "\tif (FlagSet(mh.modificationType, ModificationFlags::Undo | ModificationFlags::Redo)\n\
                   \t\t&& FlagSet(mh.modificationType, ModificationFlags::LastStepInUndoRedo)\n\
                   \t\t&& !pdoc->TentativeActive()) {\n\
                   \t\t// Update selection and scroll\n\
                   \t\tRestoreSelection(mh.newPos,\n\
                   \t\t\tFlagSet(mh.modificationType, ModificationFlags::Undo) ? UndoRedo::undo : UndoRedo::redo);\n\
                   \t}\n",
        ours: "\t// Code++: Undo and Redo restore the selection, see build.rs\n",
    },
    SourcePatch {
        file: "Editor",
        upstream: "\t\t\tsel = Selection(selAndLine.selection);\n",
        ours: "\t\t\tsel = Selection(selAndLine.selection);\n\
               \t\t\t// Code++: inside the text and out of characters, see build.rs\n\
               \t\t\tconst auto inText = [this](SelectionPosition sp) {\n\
               \t\t\t\tsp = ClampPositionIntoDocument(sp);\n\
               \t\t\t\tconst Sci::Position pos = pdoc->MovePositionOutsideChar(sp.Position(), -1, true);\n\
               \t\t\t\tif (pos != sp.Position())\n\
               \t\t\t\t\tsp.SetPosition(pos);\n\
               \t\t\t\treturn sp;\n\
               \t\t\t};\n\
               \t\t\tfor (size_t r = 0; r < sel.Count(); r++) {\n\
               \t\t\t\tSelectionRange &range = sel.Range(r);\n\
               \t\t\t\trange = SelectionRange(inText(range.caret), inText(range.anchor));\n\
               \t\t\t}\n\
               \t\t\tif (sel.IsRectangular()) {\n\
               \t\t\t\tSelectionRange &range = sel.Rectangular();\n\
               \t\t\t\trange = SelectionRange(inText(range.caret), inText(range.anchor));\n\
               \t\t\t}\n",
    },
    SourcePatch {
        file: "Editor",
        upstream: "\t\t\tnewPos = -1; // Used selection from stack so don't use position returned from undo/redo.\n",
        ours: "\t\t\tnewPos = -1; // Used selection from stack so don't use position returned from undo/redo.\n\
               \t\t\tClaimSelection(); // Code++: see build.rs\n\
               \t\t\tContainerNeedsUpdate(Update::Selection);\n",
    },
    SourcePatch {
        file: "Editor",
        upstream: "\t\tpdoc->DeleteUndoHistory();\n",
        ours: "\t\tpdoc->DeleteUndoHistory();\n\
               \t\tpdoc->TruncateUndoComments(-1); // Code++: see build.rs\n",
    },
    SourcePatch {
        file: "Editor",
        upstream: "sptr_t Editor::WndProc(Message iMessage, uptr_t wParam, sptr_t lParam) {\n",
        ours: "sptr_t Editor::WndProc(Message iMessage, uptr_t wParam, sptr_t lParam) {\n\
               \tif (pdoc->UndoSequenceDepth() == 0)\n\
               \t\tneedRedoRemembered = false; // Code++: too late for it, see build.rs\n",
    },
    SourcePatch {
        file: "EditModel",
        upstream: "\tconst SelectionStack::const_iterator itUndo = historyForUndo.stack.find(index);\n\
                   \thistoryForUndo.stack.erase(itUndo, historyForUndo.stack.end());\n\
                   \tconst SelectionStack::const_iterator itRedo = historyForRedo.stack.find(index);\n\
                   \thistoryForRedo.stack.erase(itRedo, historyForRedo.stack.end());\n",
        ours: "\t// Code++: the steps after index go and index itself stays, see build.rs\n\
               \thistoryForUndo.stack.erase(historyForUndo.stack.upper_bound(index), historyForUndo.stack.end());\n\
               \thistoryForRedo.stack.erase(historyForRedo.stack.upper_bound(index), historyForRedo.stack.end());\n",
    },
    SourcePatch {
        file: "EditView",
        upstream: "\t\t\tposCache->MeasureWidths(surface, vstyle, StyleControlChar, true, repr->stringRep,\n",
        ours: "\t\t\tif (!repr || repr->stringRep.empty()) { // Code++: see build.rs\n\
               \t\t\t\tsinglesState = SinglesState::impossible;\n\
               \t\t\t\treturn;\n\
               \t\t\t}\n\
               \t\t\tposCache->MeasureWidths(surface, vstyle, StyleControlChar, true, repr->stringRep,\n",
    },
    SourcePatch {
        file: "DBCS",
        upstream: "#include <vector>\n",
        ours: "#include <vector>\n#include <deque> // Code++: see build.rs\n",
    },
    SourcePatch {
        file: "DBCS",
        upstream: "using CodePageToFoldMap = std::vector<CodePageFoldMap>;\n",
        ours: "using CodePageToFoldMap = std::deque<CodePageFoldMap>; // Code++: see build.rs\n",
    },
];

/// What [`build_scintilla_gtk`] changes in `gtk/`.
///
/// * The picture beside an entry of an autocompletion list is made into a
///   surface for each entry, and the list takes a reference of its own, so
///   Scintilla's was never given back.
/// * A line copied with nothing selected is pasted above the caret's line,
///   as on Windows, and not into the middle of it. Only the Win32 backend
///   tells such a copy from any other.
const GTK_PATCHES: [SourcePatch; 6] = [
    SourcePatch {
        file: "PlatGTK",
        upstream: "\t\t\t\t\t   PIXBUF_COLUMN, surface,\n\
                   \t\t\t\t\t   TEXT_COLUMN, s, -1);\n",
        ours: "\t\t\t\t\t   PIXBUF_COLUMN, surface,\n\
               \t\t\t\t\t   TEXT_COLUMN, s, -1);\n\
               \t\t\tcairo_surface_destroy(surface); // Code++: see build.rs\n",
    },
    SourcePatch {
        file: "ScintillaGTK",
        upstream: "constexpr gint nClipboardPasteTargets = static_cast<gint>(std::size(clipboardPasteTargets));\n",
        ours: "constexpr gint nClipboardPasteTargets = static_cast<gint>(std::size(clipboardPasteTargets));\n\
               \n\
               // Code++: see build.rs. Whether this process owns the clipboard with a whole line on it.\n\
               // shortcut: a line from another Code++ process pastes at the caret, use a clipboard target if that matters.\n\
               bool lineOnClipboard = false;\n",
    },
    SourcePatch {
        file: "ScintillaGTK",
        upstream: "\t\tUndoGroup ug(pdoc);\n\
                   \t\tif (selection == GDK_SELECTION_CLIPBOARD) {\n",
        ours: "\t\tconst bool isLine = lineOnClipboard && selection == GDK_SELECTION_CLIPBOARD && SelectionEmpty();\n\
               \t\tUndoGroup ug(pdoc);\n\
               \t\tif (selection == GDK_SELECTION_CLIPBOARD) {\n",
    },
    SourcePatch {
        file: "ScintillaGTK",
        upstream: "selText.rectangular ? PasteShape::rectangular : PasteShape::stream);\n",
        ours: "selText.rectangular ? PasteShape::rectangular : (isLine ? PasteShape::line : PasteShape::stream));\n",
    },
    SourcePatch {
        file: "ScintillaGTK",
        upstream: "\t\tgtk_clipboard_set_can_store(clipBoard, clipboardCopyTargets, nClipboardCopyTargets);\n",
        ours: "\t\tgtk_clipboard_set_can_store(clipBoard, clipboardCopyTargets, nClipboardCopyTargets);\n\
               \t\tlineOnClipboard = clipText->lineCopy; // after the last owner's ClipboardClearSelection\n",
    },
    SourcePatch {
        file: "ScintillaGTK",
        upstream: "\tSelectionText *obj = static_cast<SelectionText *>(data);\n\
                   \tdelete obj;\n",
        ours: "\tlineOnClipboard = false;\n\
               \tSelectionText *obj = static_cast<SelectionText *>(data);\n\
               \tdelete obj;\n",
    },
];

/// What [`stage_cocoa_sources`] changes in `cocoa/ScintillaCocoa.mm`: a
/// copied line is pasted as one, as [`GTK_PATCHES`] has it, by a type of
/// its own on the pasteboard, as a rectangle has.
const COCOA_PATCHES: [SourcePatch; 4] = [
    SourcePatch {
        file: "ScintillaCocoa",
        upstream: "NSString *ScintillaRecPboardType = @\"com.scintilla.utf16-plain-text.rectangular\";\n",
        ours: "NSString *ScintillaRecPboardType = @\"com.scintilla.utf16-plain-text.rectangular\";\n\
               static NSString *const LinePboardType = @\"org.code-plus-plus.codepp.line\"; // Code++: see build.rs\n",
    },
    SourcePatch {
        file: "ScintillaCocoa",
        upstream: "\t\tUndoGroup ug(pdoc);\n\
                   \t\tClearSelection(false);\n\
                   \t\tInsertPasteShape(selectedText.AsView(),\n\
                   \t\t\t\t selectedText.rectangular ? PasteShape::rectangular : PasteShape::stream);\n",
        ours: "\t\tconst bool isLine = selectedText.lineCopy && SelectionEmpty();\n\
               \t\tUndoGroup ug(pdoc);\n\
               \t\tClearSelection(false);\n\
               \t\tInsertPasteShape(selectedText.AsView(),\n\
               \t\t\t\t selectedText.rectangular ? PasteShape::rectangular : (isLine ? PasteShape::line : PasteShape::stream));\n",
    },
    SourcePatch {
        file: "ScintillaCocoa",
        upstream: "\t[board setString: (__bridge NSString *)cfsVal forType: NSPasteboardTypeString];\n",
        ours: "\t[board setString: (__bridge NSString *)cfsVal forType: NSPasteboardTypeString];\n\
               \tif (selectedText.lineCopy) {\n\
               \t\t[board addTypes: @[LinePboardType] owner: nil];\n\
               \t\t[board setString: @\"\" forType: LinePboardType];\n\
               \t}\n",
    },
    SourcePatch {
        file: "ScintillaCocoa",
        upstream: "vs.styles[StyleDefault].characterSet, rectangular, false);\n",
        ours: "vs.styles[StyleDefault].characterSet, rectangular,\n\
               \t\t\t\t\t   [board availableTypeFromArray: @[LinePboardType]] != nil);\n",
    },
];

/// What [`stage_patched_lexers`] changes: two things Lexilla 5.5 and
/// 5.6 added with no bound, which a crafted file turns into a hang. Code++
/// styles a file as it opens it, so opening one is enough.
///
/// * `LexHTML` keeps a stack of open `${` in a script's template strings
///   and copies it whole at every line end, so memory and time grow with
///   the square of the file: 32 KB took 2 s and 490 MB. Past 8 levels a
///   level is no longer kept, and what follows it is coloured as script.
/// * `LexLaTeX` looks for the `]` of a command's optional argument from
///   each command to the end of the document: 60 KB of `\a[` took 1.4 s,
///   16 times as long for 4 times as much. It looks 1000 bytes ahead now.
const LEXER_PATCHES: [SourcePatch; 2] = [
    SourcePatch {
        file: "LexHTML",
        upstream: "\t\t\t\tinterpolatingStack.push_back({type, 0}); // braceCount will be increased later\n",
        ours: "\t\t\t\tif (interpolatingStack.size() < 8) // Code++: bounded, see build.rs\n\
               \t\t\t\t\tinterpolatingStack.push_back({type, 0}); // braceCount will be increased later\n",
    },
    SourcePatch {
        file: "LexLaTeX",
        upstream: "\tbool beforeOptional = true;\n\tfor (; i < styler.Length(); i++) {\n",
        ours: "\tbool beforeOptional = true;\n\
               \tconst Sci_Position end = i + 1000; // Code++: bounded, see build.rs\n\
               \tfor (; i < end && i < styler.Length(); i++) {\n",
    },
];

/// Copy each lexer of [`LEXER_PATCHES`] into `OUT_DIR` with its change,
/// and return the folder. Staged rather than patched into the submodule
/// for the reasons [`stage_cocoa_sources`] gives.
fn stage_patched_lexers(lexilla: &Path) -> PathBuf {
    let staged = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR set by cargo"))
        .join("lexilla-lexers-staged");
    std::fs::create_dir_all(&staged).expect("create the staging directory");
    for patch in LEXER_PATCHES {
        let name = format!("{}.cxx", patch.file);
        let text = read_source(&lexilla.join("lexers").join(&name));
        std::fs::write(staged.join(&name), patch.apply(&text)).expect("stage a patched lexer");
    }
    staged
}

/// Compile Scintilla's GTK 3 backend.
///
/// **Why GTK 3 and not GTK 4:** Scintilla has no GTK 4 backend. Upstream
/// `vendor/scintilla/doc/ScintillaDoc.html` documents support for "GTK
/// 2.24 and 3.x" only, the highest version guard in `gtk/` is
/// `GTK_CHECK_VERSION(3,22,0)`, and the source uses APIs GTK 4 removed
/// outright (`GdkWindow`, `gtk_widget_get_window`, `gtk_container_add`,
/// `gtk_widget_set_events`, `gdk_window_get_origin`). Targeting GTK 4
/// would mean porting Scintilla's platform layer, which DESIGN.md §1.2
/// rules out as an explicit non-goal. GTK 3.24 is the final, API-frozen
/// GTK 3 series, so this is a stable target rather than a moving one.
fn build_scintilla_gtk(scintilla: &Path) {
    // `probe_library` emits the `cargo:rustc-link-lib` / `-L` lines for
    // GTK and its transitive deps (gdk, glib, gobject, cairo, pango,
    // atk, …) as a side effect, so the Rust link step is handled too.
    let gtk = pkg_config::Config::new()
        .probe("gtk+-3.0")
        .expect("gtk+-3.0 not found. Install libgtk-3-dev (Debian/Ubuntu), gtk3-devel (Fedora), or gtk3 (Arch) — see docs/DEVELOPMENT.md §3.1.");
    // `PlatGTK.cxx` and `ScintillaGTK.cxx` both `#include <gmodule.h>`,
    // and upstream's `gtk/makefile` links `gmodule-2.0` explicitly.
    // Mainstream distros ship that header in the same package as
    // `glib.h`, so omitting this probe happens to work — but relying
    // on that is an undeclared dependency, and the failure mode
    // (missing header on a distro that splits them) is a confusing
    // compile error rather than a clear one.
    let gmodule = pkg_config::Config::new().probe("gmodule-2.0").expect(
        "gmodule-2.0 not found; it ships with glib's dev package — see docs/DEVELOPMENT.md §3.1.",
    );

    let mut build = vendored_build();
    build
        .cpp(true)
        .std("c++20")
        .define("GTK", None)
        // GLib raises its macro-deprecation notices through
        // `#pragma GCC warning`, which no `-Wno-*` flag can suppress —
        // this define is the documented opt-out. Needed because
        // ScintillaGTKAccessible.cxx still uses `G_ADD_PRIVATE`'s
        // predecessor; see the flag list below for the wider rationale.
        .define("GLIB_DISABLE_DEPRECATION_WARNINGS", None)
        .include(stage_include(scintilla))
        .include(scintilla.join("src"))
        .include(scintilla.join("gtk"));
    for path in gtk.include_paths.iter().chain(&gmodule.include_paths) {
        build.include(path);
    }
    // Silence warnings originating in vendored third-party C++. These
    // are upstream Scintilla's to fix, not ours, and patching the
    // vendored tree would fork it (DESIGN.md §4.1 pins release tags and
    // expects a clean diff against the upstream tarball). Suppressing
    // them keeps the build output signal-carrying so a warning in code
    // we *do* own is visible. Each flag maps to a real, audited cause:
    //   deprecated-declarations — ATK's pre-`G_ADD_PRIVATE` macros in
    //       ScintillaGTKAccessible.cxx; GLib deprecated but still
    //       supports them.
    //   cast-function-type — the GObject type-system registration
    //       idiom, which casts typed init functions to GInstanceInitFunc
    //       / GInterfaceInitFunc. Load-bearing and correct by GObject's
    //       contract; GCC cannot see that.
    //   unused-parameter — signal handlers matching a GTK callback
    //       signature that ignore some of their arguments.
    for flag in &VENDORED_WARNING_OPTOUTS {
        build.flag_if_supported(flag);
    }

    let staged = stage_patched_editor(scintilla);
    for f in core_source_files(scintilla, &staged) {
        build.file(f);
    }
    // GTK backend. ScintillaGTKAccessible.cxx is required — ScintillaGTK.cxx
    // references `ScintillaGTKAccessible::` symbols directly.
    let gtk_dir = scintilla.join("gtk");
    for name in ["PlatGTK.cxx", "ScintillaGTK.cxx"] {
        let to = staged.join(name);
        std::fs::write(&to, patched_source(&gtk_dir.join(name), &GTK_PATCHES))
            .expect("stage a patched GTK source");
        build.file(to);
    }
    build.file(gtk_dir.join("ScintillaGTKAccessible.cxx"));
    build.compile("scintilla");

    // `scintilla-marshal.c` is plain C (GObject signal marshallers), so
    // it needs its own `cc::Build` — `cpp(true)` applies to the whole
    // builder and compiling C as C++ risks subtle linkage differences.
    let mut marshal = vendored_build();
    marshal
        .define("GLIB_DISABLE_DEPRECATION_WARNINGS", None)
        .include(stage_include(scintilla))
        .include(scintilla.join("gtk"));
    for path in gtk.include_paths.iter().chain(&gmodule.include_paths) {
        marshal.include(path);
    }
    // Same vendored-source opt-outs as the C++ builder above — this is
    // glib-genmarshal boilerplate, equally not ours to fix.
    for flag in &VENDORED_WARNING_OPTOUTS {
        marshal.flag_if_supported(flag);
    }
    marshal.file(scintilla.join("gtk").join("scintilla-marshal.c"));
    marshal.compile("scintilla-marshal");
}

/// Compile Scintilla's Cocoa backend, plus our own `ScintillaCocoaShim.mm`.
///
/// **Two builders, not one.** The cross-platform editor core is plain
/// C++; the backend is Objective-C++ and *must* be compiled with
/// `-fobjc-arc` (`cocoa/ScintillaView.mm:31` is a literal `#error ARC
/// must be enabled`, and `cocoa/PlatCocoa.mm` is written throughout in
/// `__bridge` casts). `cc::Build` applies its flags to every file it is
/// given, so mixing the two would push an Objective-C flag onto ~33
/// pure-C++ translation units. Splitting them is the same reasoning the
/// GTK arm uses for `scintilla-marshal.c` — a language difference gets
/// its own builder rather than a shared flag set that suits neither.
///
/// No `-x objective-c++` is needed: clang infers Objective-C++ from the
/// `.mm` extension, and `.cpp(true)` already selects the C++ driver.
/// FNV-1a over `bytes`, with CR stripped so a line-ending change is not
/// mistaken for a content change.
fn fingerprint(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes.iter().copied().filter(|b| *b != b'\r') {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    h
}

/// The fingerprint of the vendored `cocoa/QuartzTextLayout.h` that
/// `cxx/QuartzTextLayout.h` was derived from, at submodule pin
/// rel-5-7-0.
///
/// Checked on every build so a Scintilla bump that touches the file
/// fails loudly. A silent revert is the failure mode worth guarding: the
/// replacement is a *performance* change (DESIGN.md §8 — it is the whole
/// of the macOS keystroke-latency fix), so losing it breaks no test and
/// changes nothing visible. The bump procedure is to diff upstream's new
/// version against ours, port whatever changed, and update this constant.
const VENDORED_QUARTZ_TEXT_LAYOUT_FINGERPRINT: u64 = 0x650b_9514_5370_4356;

/// Copy the vendored `cocoa/` sources into `OUT_DIR` and drop Code++'s
/// modified `QuartzTextLayout.h` over the top, returning the staged
/// directory.
///
/// **Staging rather than patching the submodule**, because the submodule
/// is a pinned checkout that `git submodule update` will happily reset:
/// a patch applied in place would be silently lost, would leave the tree
/// dirty in the meantime, and could not be committed to this repository
/// at all. Copying leaves the vendored tree pristine and keeps the entire
/// modification in one reviewable file we own.
///
/// Every include in the vendored `cocoa/` sources is a bare name resolved
/// through the include path, so a staged copy compiles identically —
/// verified by grep at the time this was written, and the reason only
/// this directory needs staging.
fn stage_cocoa_sources(scintilla: &Path) -> PathBuf {
    let cocoa = scintilla.join("cocoa");
    let staged =
        PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR set by cargo")).join("cocoa-staged");
    std::fs::create_dir_all(&staged).expect("create the staging directory");

    let replaced = "QuartzTextLayout.h";
    let upstream = std::fs::read(cocoa.join(replaced)).expect("read the vendored header");
    let actual = fingerprint(&upstream);
    let expected = VENDORED_QUARTZ_TEXT_LAYOUT_FINGERPRINT;
    assert!(
        actual == expected,
        "vendored cocoa/{replaced} has changed (fingerprint {actual:#x}, expected {expected:#x}).\n\
         Code++ replaces this file with cxx/{replaced} to cache CTLine objects — see\n\
         DESIGN.md §8. Diff upstream's new version against ours, port any change, then\n\
         update VENDORED_QUARTZ_TEXT_LAYOUT_FINGERPRINT in this file.\n{AFTER_A_PULL}"
    );

    for entry in std::fs::read_dir(&cocoa).expect("read the vendored cocoa directory") {
        let path = entry.expect("read a directory entry").path();
        let is_source = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e == "h" || e == "mm");
        if !is_source {
            continue;
        }
        let name = path.file_name().expect("a file name");
        if name == std::ffi::OsStr::new(replaced) {
            continue;
        }
        std::fs::copy(&path, staged.join(name)).expect("stage a vendored source");
    }
    std::fs::copy(format!("cxx/{replaced}"), staged.join(replaced))
        .expect("stage the replacement header");
    println!("cargo:rerun-if-changed=cxx/{replaced}");

    let name = "ScintillaCocoa.mm";
    let text = patched_source(&cocoa.join(name), &COCOA_PATCHES);
    std::fs::write(staged.join(name), text).expect("stage the patched ScintillaCocoa.mm");

    staged
}

fn build_scintilla_cocoa(scintilla: &Path) {
    // 1. The cross-platform core, shared verbatim with Win32 and GTK.
    let mut core = vendored_build();
    core.cpp(true)
        .std("c++20")
        .include(stage_include(scintilla))
        .include(scintilla.join("src"));
    for flag in &VENDORED_WARNING_OPTOUTS {
        core.flag_if_supported(flag);
    }
    let staged = stage_patched_editor(scintilla);
    for f in core_source_files(scintilla, &staged) {
        core.file(f);
    }
    core.compile("scintilla");

    // 2. The Objective-C++ backend and our shim, compiled from a staged
    // copy of the vendored sources so Code++'s `QuartzTextLayout.h` can
    // replace upstream's. See `stage_cocoa_sources`.
    let staged = stage_cocoa_sources(scintilla);
    let mut backend = vendored_build();
    backend
        .cpp(true)
        .std("c++20")
        // Required by the vendored tree, not a preference — see the
        // function doc comment above and `cxx/ScintillaCocoaShim.mm`'s
        // ARC section for what it means for the shim's return value.
        .flag("-fobjc-arc")
        // ARC does not emit unwind cleanup for its locals by default in
        // Objective-C++; this asks for it. The one place it matters is
        // `-[ScintillaView initWithFrame:]`, whose bare
        // `new ScintillaCocoa(...)` can throw and whose frame would
        // otherwise unwind without releasing what it had already built.
        // The shim's `@catch` stops that reaching Rust either way — this
        // narrows how much is leaked when it happens. Costs a little
        // code size on a path taken twice per process.
        .flag("-fobjc-arc-exceptions")
        .include(stage_include(scintilla))
        .include(scintilla.join("src"))
        .include(&staged);
    for flag in &VENDORED_WARNING_OPTOUTS {
        backend.flag_if_supported(flag);
    }
    // Two more opt-outs the shared list does not carry, both specific to
    // this backend and both for the same reason as the flags above —
    // vendored source is upstream's to fix, and patching it would fork
    // the tree (DESIGN.md §4.1).
    //   unguarded-availability-new — fires where the vendored source
    //       calls an AppKit API newer than the deployment target without
    //       an `@available` guard.
    //   sign-compare — 13 instances across PlatCocoa.mm,
    //       ScintillaCocoa.mm and ScintillaView.mm, all of the
    //       `for (int i = 0; i < text.length(); i++)` shape against a
    //       `size_type`/`NSUInteger`. Left unsuppressed they are the only
    //       warnings a clean macOS build emits, which trains the reader
    //       to ignore build output — the exact outcome the shared list's
    //       rationale exists to prevent.
    // Scoped to this builder rather than added to
    // `VENDORED_WARNING_OPTOUTS` so the Win32 and GTK arms keep
    // reporting these two; nothing there emits them today, and that is
    // worth keeping true.
    for flag in &["-Wno-unguarded-availability-new", "-Wno-sign-compare"] {
        backend.flag_if_supported(flag);
    }

    for f in &["PlatCocoa", "ScintillaCocoa", "ScintillaView", "InfoBar"] {
        backend.file(staged.join(format!("{f}.mm")));
    }
    // Our own entry points. Compiled alongside the vendored backend
    // because it needs the identical ARC and include configuration —
    // it imports `ScintillaView.h` and hands out a `__bridge_retained`
    // reference to a `ScintillaView`.
    backend.file("cxx/ScintillaCocoaShim.mm");
    // The caret's float x for `ui_cocoa::caret`: same configuration,
    // since it includes `ScintillaCocoa.h`.
    backend.file("cxx/CodeppCaret.mm");
    backend.compile("scintilla-cocoa");
}

fn build_scintilla_win32(scintilla: &Path) {
    let mut build = vendored_build();
    build
        .cpp(true)
        .std("c++20")
        .define("STATIC_BUILD", None)
        .define("UNICODE", None)
        .define("_UNICODE", None)
        .define("WIN32_LEAN_AND_MEAN", None)
        .include(stage_include(scintilla))
        .include(scintilla.join("src"))
        .include(scintilla.join("win32"));

    let staged = stage_patched_editor(scintilla);
    for f in core_source_files(scintilla, &staged) {
        build.file(f);
    }

    // Win32 backend. ScintillaDLL.cxx is the DLL entry point and is
    // deliberately omitted (we link statically).
    for f in &[
        "HanjaDic",
        "ListBox",
        "PlatWin",
        "ScintillaWin",
        "SurfaceD2D",
        "SurfaceGDI",
    ] {
        build.file(scintilla.join("win32").join(format!("{f}.cxx")));
    }

    build.compile("scintilla");
}

/// Concrete lexers — Phase 4 m6 expanded set. Each `Lex*.cxx` file
/// contains a global `LexerModule` instance whose constructor
/// registers it with Lexilla's catalogue; static-linking the file
/// is therefore sufficient to make `CreateLexer("cpp")` etc.
/// resolve. To add a language, drop its filename in here AND add
/// a row to `crates/core/src/lang.rs::LANG_TABLE`. The two lists
/// must stay in sync — any `LangType` row whose `lexer` is `Some(_)`
/// refers to a name registered by one of these files.
///
/// Cross-reference (one `Lex*.cxx` may register multiple names):
///
/// ```text
///   LexBasic    → vb / freebasic / purebasic / blitzbasic / powerbasic
///   LexHTML     → hypertext / xml / asp / php
///   LexHex      → hex / srec / tehex
///   LexProps    → props (also covers ".ini")
///   LexLisp     → lisp (also used for Scheme via the same lexer)
///   LexFortran  → fortran (free form) and f77 (fixed form)
///   LexCPP      → cpp (also covers C, C#, Java, JS, TS, Obj-C, Go, Swift, RC)
/// ```
///
/// The list grows when a new `LangType` is added; performance impact
/// is marginal (each lexer adds ~50–150 KB to the static binary
/// and a single `LexerModule` global construction at startup).
const LEXERS: [&str; 69] = [
    "LexAda",
    "LexAsm",
    "LexAsn1",
    "LexAU3",
    "LexAVS",
    "LexBaan",
    "LexBash",
    "LexBasic",
    "LexBatch",
    "LexCOBOL",
    "LexCPP",
    "LexCSS",
    "LexCaml",
    "LexCmake",
    "LexCoffeeScript",
    "LexCrontab",
    "LexCsound",
    "LexD",
    "LexDiff",
    "LexErlang",
    "LexErrorList",
    "LexEScript",
    "LexForth",
    "LexFortran",
    "LexGDScript",
    "LexGui4Cli",
    "LexHTML",
    "LexHaskell",
    "LexHex",
    "LexHollywood",
    "LexInno",
    "LexJSON",
    "LexKix",
    "LexLaTeX",
    "LexLisp",
    "LexLua",
    "LexMMIXAL",
    // Linked but currently unreferenced from `LANG_TABLE` —
    // kept on hand for a future Microsoft Transact-SQL menu
    // entry distinct from the generic SQL one (LexSQL is what
    // the table uses today). Drop this line if the
    // specialisation never lands; the flag-the-deletion comment
    // here makes the intent visible to a cleanup pass.
    "LexMSSQL",
    "LexMake",
    "LexMatlab",
    "LexNim",
    "LexNsis",
    "LexNull",
    "LexOScript",
    "LexPS",
    "LexPascal",
    "LexPerl",
    "LexPowerShell",
    "LexProps",
    "LexPython",
    "LexR",
    "LexRaku",
    "LexRebol",
    "LexRegistry",
    "LexRuby",
    "LexRust",
    "LexSAS",
    "LexSQL",
    "LexSmalltalk",
    "LexSpice",
    "LexTCL",
    "LexTOML",
    "LexTeX",
    "LexTxt2tags",
    "LexVB",
    "LexVHDL",
    "LexVerilog",
    "LexVisualProlog",
    "LexYAML",
];

fn build_lexilla(scintilla: &Path, lexilla: &Path) {
    let mut build = vendored_build();
    build
        .cpp(true)
        .std("c++20")
        .define("STATIC_BUILD", None)
        // Lexilla needs Scintilla headers (ILexer.h etc.).
        .include(stage_include(scintilla))
        .include(lexilla.join("include"))
        .include(lexilla.join("lexlib"));

    // Use our slim shim instead of `vendor/lexilla/src/Lexilla.cxx`. The
    // shim implements the same C ABI but only references the lexer
    // modules we statically link below — upstream Lexilla.cxx hardcodes
    // refs to all 125 lexers and would fail to link with `unresolved
    // external symbol lmXxx` for every lexer not in our subset. See
    // `cxx/LexillaShim.cxx` for the maintenance contract.
    build.file("cxx/LexillaShim.cxx");

    // Lexer base classes.
    for f in &[
        "Accessor",
        "CharacterCategory",
        "CharacterSet",
        "DefaultLexer",
        "InList",
        "LexAccessor",
        "LexerBase",
        "LexerModule",
        "LexerSimple",
        "OptionSet",
        "PropSetSimple",
        "StyleContext",
        "WordList",
    ] {
        build.file(lexilla.join("lexlib").join(format!("{f}.cxx")));
    }

    let lexers = lexilla.join("lexers");
    let staged = stage_patched_lexers(lexilla);
    for f in LEXERS {
        let folder = if LEXER_PATCHES.iter().any(|patch| patch.file == f) {
            &staged
        } else {
            &lexers
        };
        build.file(folder.join(format!("{f}.cxx")));
    }

    build.compile("lexilla");
}
