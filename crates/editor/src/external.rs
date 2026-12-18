//! Lexers that plugins supply.
//!
//! A plugin that exports Lexilla's `GetLexerCount`, `GetLexerName` and
//! `CreateLexer` offers lexers, and Notepad++ numbers them from
//! `L_EXTERNAL` (97) in the order it takes them. The shell registers each
//! one here, with its colours and keywords from the plugin's XML file
//! ([`codepp_core::plugin_lexer`]) and a factory that asks the plugin for
//! a new lexer; [`crate::theme::apply_lang_theme`] then applies one as it
//! applies a built-in language, so every backend and every view gets it
//! through the path they already take.
//!
//! The table is the UI thread's, like the views it styles, and it only
//! grows: a language number a plugin's lexer was given names that lexer
//! for the rest of the process, since tabs and plugins hold on to it. A
//! number a session only reserved can be given to another plugin's lexer
//! when the table is full ([`register_over_reservation`]); the caller puts
//! the tabs that held it back to plain text.

use std::cell::RefCell;
use std::ffi::{c_void, CStr, CString};
use std::rc::Rc;

use codepp_core::lang::{LangType, L_EXTERNAL};
use codepp_core::plugin_lexer::LexerStyleDef;

/// The most plugin lexers the table holds: as many as Notepad++ has
/// Language-menu command ids for, `IDM_LANG_EXTERNAL` up to
/// `IDM_LANG_EXTERNAL_LIMIT`.
pub const MAX_EXTERNAL_LEXERS: usize = 15;

/// Makes a new lexer of the name it is handed: an `ILexer5*` for
/// `SCI_SETILEXER`, or null for none. The shell's calls the plugin behind
/// its crash guard.
pub type LexerFactoryFn = Rc<dyn Fn(&CStr) -> *mut c_void>;

/// One plugin lexer.
#[derive(Clone)]
pub struct ExternalLexer {
    /// Its name, which `CreateLexer` is asked for.
    pub name: CString,
    /// What makes one. `None` while only a session has named the lexer
    /// and its plugin has not given it yet ([`reserve`]); the language
    /// then shows as plain text.
    pub create: Option<LexerFactoryFn>,
    /// Its styles, from the plugin's XML file.
    pub styles: Vec<LexerStyleDef>,
    /// Its keyword lists, by keyword set.
    pub keywords: Vec<(u8, String)>,
    /// The file extensions it is chosen for, lower-case and without a
    /// dot.
    pub extensions: Vec<String>,
}

impl ExternalLexer {
    /// A lexer known by name alone, as a session names one.
    #[must_use]
    pub fn named(name: CString) -> Self {
        Self {
            name,
            create: None,
            styles: Vec::new(),
            keywords: Vec::new(),
            extensions: Vec::new(),
        }
    }
}

impl std::fmt::Debug for ExternalLexer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExternalLexer")
            .field("name", &self.name)
            .field("available", &self.create.is_some())
            .field("styles", &self.styles.len())
            .field("keywords", &self.keywords.len())
            .finish_non_exhaustive()
    }
}

/// A table entry: the lexer, and its name as a `&'static str`, which the
/// plugin messages hand out. Leaked once per entry, and once more when a
/// reservation makes way for another lexer, which can happen once per
/// slot: at most twice [`MAX_EXTERNAL_LEXERS`] names. Kept when the entry
/// is updated, since an update keeps the name.
struct Entry {
    lexer: ExternalLexer,
    label: &'static str,
}

thread_local! {
    static LEXERS: RefCell<Vec<Entry>> = const { RefCell::new(Vec::new()) };
}

fn lang_at(at: usize) -> Option<LangType> {
    Some(LangType(L_EXTERNAL.0 + i32::try_from(at).ok()?))
}

/// Take `lexer` into the table, or update the one of its name already
/// there, and answer its language number: `L_EXTERNAL` plus its place.
/// A lexer a session reserved by name keeps the number it was given.
/// `None` once the table holds [`MAX_EXTERNAL_LEXERS`], or for a name
/// that is not UTF-8.
#[must_use = "the lexer's language number, or None when it was not taken"]
pub fn register(lexer: ExternalLexer) -> Option<LangType> {
    LEXERS.with(|lexers| {
        let mut lexers = lexers.borrow_mut();
        if let Some(at) = lexers.iter().position(|e| e.lexer.name == lexer.name) {
            // An entry a plugin gave keeps its lexer against a later
            // reservation by name, which has nothing to add.
            if lexer.create.is_some() || lexers[at].lexer.create.is_none() {
                if lexer.create.is_some() && lexers[at].lexer.create.is_some() {
                    tracing::warn!(
                        lexer = ?lexer.name,
                        "a second plugin offers a lexer of this name, and takes it over"
                    );
                }
                lexers[at].lexer = lexer;
            }
            return lang_at(at);
        }
        if lexers.len() >= MAX_EXTERNAL_LEXERS {
            return None;
        }
        let label: &'static str = Box::leak(lexer.name.to_str().ok()?.to_owned().into_boxed_str());
        lexers.push(Entry { lexer, label });
        lang_at(lexers.len() - 1)
    })
}

/// Give `lexer` the place of the last lexer a session only reserved, one
/// no plugin has given, for when [`register`] finds the table full; and
/// answer its language number with the name it takes the place of. The
/// caller puts whatever held that number back to plain text, since the
/// number now names another lexer. `None` when no reservation is left,
/// or for a name that is not UTF-8.
///
/// This keeps a hand-edited `session.xml` that names as many lexers as
/// there are numbers from keeping every plugin's lexer out.
#[must_use = "the lexer's language number, or None when it was not taken"]
pub fn register_over_reservation(lexer: ExternalLexer) -> Option<(LangType, String)> {
    LEXERS.with(|lexers| {
        let mut lexers = lexers.borrow_mut();
        let at = lexers.iter().rposition(|e| e.lexer.create.is_none())?;
        let label: &'static str = Box::leak(lexer.name.to_str().ok()?.to_owned().into_boxed_str());
        let old = std::mem::replace(&mut lexers[at], Entry { lexer, label });
        Some((lang_at(at)?, old.label.to_owned()))
    })
}

/// The language number for a lexer a session names: the registered one
/// of that name, or a number reserved for it until its plugin gives it.
/// `None` for a name no lexer can have, or once the table is full.
#[must_use]
pub fn reserve(name: &str) -> Option<LangType> {
    if name.is_empty() || name.len() > codepp_core::plugin_lexer::MAX_LEXER_NAME_BYTES {
        return None;
    }
    register(ExternalLexer::named(CString::new(name).ok()?))
}

/// The registered lexer that `lang` numbers, if any.
#[must_use]
pub fn lexer(lang: LangType) -> Option<ExternalLexer> {
    let at = usize::try_from(lang.0.checked_sub(L_EXTERNAL.0)?).ok()?;
    LEXERS.with(|lexers| lexers.borrow().get(at).map(|e| e.lexer.clone()))
}

/// Whether `lang` numbers a lexer its plugin has given, so that it can be
/// shown and chosen.
#[must_use]
pub fn is_available(lang: LangType) -> bool {
    lexer(lang).is_some_and(|l| l.create.is_some())
}

/// The language number of the registered lexer named `name`, if any.
#[must_use]
pub fn lang_of(name: &str) -> Option<LangType> {
    LEXERS.with(|lexers| {
        let at = lexers.borrow().iter().position(|e| e.label == name)?;
        lang_at(at)
    })
}

/// The name of the registered lexer that `lang` numbers, if any: what the
/// status bar and the plugin messages call the language.
#[must_use]
pub fn name_of(lang: LangType) -> Option<&'static str> {
    let at = usize::try_from(lang.0.checked_sub(L_EXTERNAL.0)?).ok()?;
    LEXERS.with(|lexers| lexers.borrow().get(at).map(|e| e.label))
}

/// The lexer its plugin has given that a file whose extension is `ext`
/// is opened in, if any: the first that lists it, compared regardless of
/// ASCII case.
#[must_use]
pub fn lang_for_extension(ext: &str) -> Option<LangType> {
    LEXERS.with(|lexers| {
        let at = lexers.borrow().iter().position(|e| {
            e.lexer.create.is_some()
                && e.lexer
                    .extensions
                    .iter()
                    .any(|x| x.eq_ignore_ascii_case(ext))
        })?;
        lang_at(at)
    })
}

/// The lexers their plugins have given, with their language numbers, in
/// order: what the Language menu lists.
#[must_use]
pub fn available() -> Vec<(LangType, &'static str)> {
    LEXERS.with(|lexers| {
        lexers
            .borrow()
            .iter()
            .enumerate()
            .filter(|(_, e)| e.lexer.create.is_some())
            .filter_map(|(at, e)| Some((lang_at(at)?, e.label)))
            .collect()
    })
}

/// Empty the table, for a test that needs it empty.
#[doc(hidden)]
pub fn clear_for_test() {
    LEXERS.with(|lexers| lexers.borrow_mut().clear());
}

/// Give `editor` the plugin lexer `lang` numbers, as Notepad++'s
/// `setExternalLexer` does: a new lexer from the plugin, the keywords,
/// the editor's default style through every style, then the file's
/// styles over it. `false` when `lang` is no plugin lexer's number, so
/// the caller styles it as a built-in language.
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
pub(crate) fn apply(
    editor: &crate::EditorHandle,
    lang: LangType,
    palette: &crate::theme::Palette,
) -> bool {
    use codepp_scintilla_sys::{SCI_COLOURISE, SCI_SETILEXER};
    if lang.0 < L_EXTERNAL.0 {
        return false;
    }
    // Cloned out, so no borrow of the table is held while the plugin
    // runs: its `CreateLexer` is its own code.
    let Some(lexer) = lexer(lang) else {
        // A number past the registered lexers is plain text, as Notepad++
        // shows one.
        editor.clear_lexer();
        crate::theme::apply_default_styles(editor, palette);
        editor.send(SCI_COLOURISE, 0, -1);
        return true;
    };
    let Some(create) = &lexer.create else {
        // Reserved by a session, its plugin not loaded yet: plain text.
        editor.clear_lexer();
        crate::theme::apply_default_styles(editor, palette);
        editor.send(SCI_COLOURISE, 0, -1);
        return true;
    };
    let made = create(&lexer.name);
    if made.is_null() {
        tracing::warn!(lexer = ?lexer.name, "a plugin's CreateLexer made no lexer");
        editor.clear_lexer();
        crate::theme::apply_default_styles(editor, palette);
        editor.send(SCI_COLOURISE, 0, -1);
        return true;
    }
    // Scintilla takes the lexer over and releases the one it replaces.
    editor.send(SCI_SETILEXER, 0, made as codepp_scintilla_sys::sptr_t);
    for (class, words) in &lexer.keywords {
        editor.set_keywords(u32::from(*class), words);
    }
    crate::theme::apply_default_styles(editor, palette);
    for style in &lexer.styles {
        apply_style(editor, style);
    }
    editor.set_property("fold", "1");
    editor.send(SCI_COLOURISE, 0, -1);
    true
}

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
fn apply_style(editor: &crate::EditorHandle, style: &LexerStyleDef) {
    use codepp_core::colour::to_colorref;
    let id = usize::from(style.id);
    if let Some(fore) = style.fore {
        editor.style_set_fore(id, to_colorref(fore));
    }
    if let Some(back) = style.back {
        editor.style_set_back(id, to_colorref(back));
    }
    if let Some(font) = &style.font {
        editor.style_set_font(id, font);
    }
    if let Some(size) = style.size {
        editor.style_set_size(id, size);
    }
    if let Some(fs) = style.font_style {
        editor.style_set_bold(id, fs.bold);
        editor.style_set_italic(id, fs.italic);
        editor.style_set_underline(id, fs.underline);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lexer_named(name: &str) -> ExternalLexer {
        ExternalLexer {
            create: Some(Rc::new(|_| std::ptr::null_mut())),
            extensions: vec![name.to_ascii_lowercase()],
            ..ExternalLexer::named(CString::new(name).unwrap())
        }
    }

    #[test]
    fn lexers_are_numbered_from_l_external_in_the_order_they_come() {
        clear_for_test();
        assert_eq!(register(lexer_named("A")), Some(L_EXTERNAL));
        assert_eq!(register(lexer_named("B")), Some(LangType(L_EXTERNAL.0 + 1)));
        assert_eq!(
            register(lexer_named("A")),
            Some(L_EXTERNAL),
            "the same name keeps its place"
        );
        assert_eq!(lang_of("B"), Some(LangType(L_EXTERNAL.0 + 1)));
        assert_eq!(lang_of("C"), None);
        assert_eq!(
            lexer(LangType(L_EXTERNAL.0 + 1)).unwrap().name.to_str(),
            Ok("B")
        );
        assert!(lexer(LangType(L_EXTERNAL.0 + 2)).is_none());
        assert!(lexer(LangType(5)).is_none());
        assert_eq!(lang_for_extension("B"), Some(LangType(L_EXTERNAL.0 + 1)));
        assert_eq!(lang_for_extension("z"), None);
        assert_eq!(name_of(L_EXTERNAL), Some("A"));
        for i in 2..MAX_EXTERNAL_LEXERS {
            assert!(register(lexer_named(&format!("L{i}"))).is_some());
        }
        assert_eq!(register(lexer_named("one too many")), None);
        assert_eq!(available().len(), MAX_EXTERNAL_LEXERS);
        clear_for_test();
    }

    #[test]
    fn a_full_table_of_reservations_makes_way_for_a_plugins_lexer() {
        clear_for_test();
        assert_eq!(register(lexer_named("Given")), Some(L_EXTERNAL));
        for i in 1..MAX_EXTERNAL_LEXERS {
            assert!(reserve(&format!("Squat{i}")).is_some());
        }
        assert_eq!(register(lexer_named("Real")), None, "the table is full");
        let last = LangType(L_EXTERNAL.0 + i32::try_from(MAX_EXTERNAL_LEXERS).unwrap() - 1);
        assert_eq!(
            register_over_reservation(lexer_named("Real")),
            Some((last, format!("Squat{}", MAX_EXTERNAL_LEXERS - 1))),
            "the last reservation makes way"
        );
        assert_eq!(name_of(last), Some("Real"));
        assert!(is_available(last));
        assert_eq!(name_of(L_EXTERNAL), Some("Given"), "a given lexer stays");
        for i in 2..MAX_EXTERNAL_LEXERS {
            assert!(register_over_reservation(lexer_named(&format!("R{i}"))).is_some());
        }
        assert_eq!(
            register_over_reservation(lexer_named("No room")),
            None,
            "no reservation is left to make way"
        );
        clear_for_test();
    }

    #[test]
    fn a_name_a_session_reserves_keeps_its_number_for_its_plugin() {
        clear_for_test();
        let reserved = reserve("Later").unwrap();
        assert_eq!(reserved, L_EXTERNAL);
        assert!(!is_available(reserved), "reserved, nothing to apply yet");
        assert!(available().is_empty(), "a reservation is not on the menu");
        assert_eq!(lang_for_extension("later"), None, "nor chosen by extension");
        assert_eq!(
            register(lexer_named("Other")),
            Some(LangType(L_EXTERNAL.0 + 1))
        );
        assert_eq!(
            register(lexer_named("Later")),
            Some(reserved),
            "the plugin's lexer takes it"
        );
        assert!(is_available(reserved));
        assert_eq!(reserve("Later"), Some(reserved));
        assert!(
            is_available(reserved),
            "a second reservation leaves the lexer"
        );
        assert_eq!(reserve(""), None);
        assert_eq!(reserve(&"x".repeat(200)), None);
        assert_eq!(reserve("a\0b"), None);
        clear_for_test();
    }
}
