//! What a lexer plugin's XML file says about its lexers.
//!
//! A plugin that offers lexers (Lexilla's `GetLexerCount`,
//! `GetLexerName` and `CreateLexer`) keeps a file named after its
//! module in the plugins' configuration folder, `CSVLint.xml` for
//! `CSVLint.dll`, which Notepad++ reads when it loads the plugin. It is
//! Notepad++'s own `langs.xml` and `stylers.xml` shapes in one document,
//! read here for interface facts (Notepad++ 8.9.9.1's
//! `NppParameters::feedKeyWordsParameters`, `feedStylerArray` and
//! `StyleArray::addStyler`):
//!
//! ```xml
//! <NotepadPlus>
//!   <Languages>
//!     <Language name="CSVLint" ext="csv">
//!       <Keywords name="instre1">a b c</Keywords>
//!     </Language>
//!   </Languages>
//!   <LexerStyles>
//!     <LexerType name="CSVLint" desc="CSV Lint" ext="ssv tsv">
//!       <WordsStyle styleID="1" name="ColumnColor1" fgColor="000000"
//!                   bgColor="C0EFFF" fontName="" fontStyle="0"/>
//!     </LexerType>
//!   </LexerStyles>
//! </NotepadPlus>
//! ```
//!
//! The file belongs to the plugin, which usually writes it itself, so it
//! is read to bounds ([`MAX_PLUGIN_LEXER_FILE_BYTES`] and the others
//! below): past them an entry is dropped, never the whole file.

use serde::de::IgnoredAny;
use serde::Deserialize;

/// The most bytes of a plugin's lexer file read.
pub const MAX_PLUGIN_LEXER_FILE_BYTES: u64 = 1024 * 1024;

/// The most lexers read from one file.
pub const MAX_LEXERS_PER_FILE: usize = 64;

/// The most styles read for one lexer: a style number is a byte.
pub const MAX_STYLES_PER_LEXER: usize = 256;

/// The most extensions read for one lexer.
pub const MAX_EXTENSIONS_PER_LEXER: usize = 64;

/// The longest extension kept, in bytes.
pub const MAX_EXTENSION_BYTES: usize = 32;

/// The longest lexer name kept, in bytes: as long as the plugin's own
/// `GetLexerName` answer can be.
pub const MAX_LEXER_NAME_BYTES: usize = 127;

/// The longest font name kept, in bytes.
pub const MAX_FONT_NAME_BYTES: usize = 128;

/// The longest keyword list kept for one keyword set, in bytes.
pub const MAX_KEYWORD_BYTES: usize = 64 * 1024;

/// Scintilla's keyword sets, 0 to 8 (Notepad++'s `KEYWORDSET_MAX`).
pub const KEYWORD_SETS: usize = 9;

/// One lexer the file describes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PluginLexerDef {
    /// Its name, which is the name the plugin's `GetLexerName` gives it.
    pub name: String,
    /// The extensions it is chosen for, lower-case and without a dot:
    /// the `LexerType`'s own list first, then the `Language`'s, as
    /// Notepad++'s `getLangFromExt` looks at them.
    pub extensions: Vec<String>,
    /// Its styles, by style number.
    pub styles: Vec<LexerStyleDef>,
    /// The keyword lists to set, by keyword set: for each style that
    /// names a `keywordClass`, the `Language`'s words for that set and
    /// then the style's own, as Notepad++ joins them.
    pub keywords: Vec<(u8, String)>,
}

/// One style of a lexer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LexerStyleDef {
    /// Its style number.
    pub id: u8,
    /// Its text colour, `0xRRGGBB`.
    pub fore: Option<u32>,
    /// Its background colour, `0xRRGGBB`.
    pub back: Option<u32>,
    /// Its font, when the file names one.
    pub font: Option<String>,
    /// Its size in points, when the file gives one.
    pub size: Option<i32>,
    /// Bold, italic and underlined, when the file gives a `fontStyle`.
    pub font_style: Option<FontStyle>,
}

/// A style's `fontStyle` bits: 1 bold, 2 italic, 4 underlined.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FontStyle {
    /// Bold.
    pub bold: bool,
    /// Italic.
    pub italic: bool,
    /// Underlined.
    pub underline: bool,
}

/// Why a lexer file could not be read.
#[derive(Debug)]
pub enum PluginLexerError {
    /// Reading it failed.
    Io(std::io::Error),
    /// It is larger than [`MAX_PLUGIN_LEXER_FILE_BYTES`].
    TooLarge,
    /// It is not UTF-8.
    NotUtf8,
    /// It is not XML of the expected shape.
    Parse(String),
}

impl std::fmt::Display for PluginLexerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "{e}"),
            Self::TooLarge => write!(f, "larger than {MAX_PLUGIN_LEXER_FILE_BYTES} bytes"),
            Self::NotUtf8 => write!(f, "not UTF-8"),
            Self::Parse(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for PluginLexerError {}

/// Read a plugin's lexer file from `reader`, at most
/// [`MAX_PLUGIN_LEXER_FILE_BYTES`] of it.
///
/// # Errors
///
/// When it cannot be read, is too large, is not UTF-8 or does not parse.
pub fn read_from(reader: impl std::io::Read) -> Result<Vec<PluginLexerDef>, PluginLexerError> {
    use std::io::Read;
    let mut bytes = Vec::new();
    reader
        .take(MAX_PLUGIN_LEXER_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(PluginLexerError::Io)?;
    if bytes.len() as u64 > MAX_PLUGIN_LEXER_FILE_BYTES {
        return Err(PluginLexerError::TooLarge);
    }
    let text = String::from_utf8(bytes).map_err(|_| PluginLexerError::NotUtf8)?;
    parse(&text)
}

/// [`read_from`] for text already read.
///
/// # Errors
///
/// When it does not parse.
pub fn parse(text: &str) -> Result<Vec<PluginLexerDef>, PluginLexerError> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let doc: DocXml = quick_xml::de::from_str(text).map_err(|e| {
        let mut message = e.to_string();
        // The parser can quote the document; a log line needs no more.
        if let Some((cut, _)) = message.char_indices().nth(200) {
            message.truncate(cut);
        }
        PluginLexerError::Parse(message)
    })?;
    Ok(doc.into_lexers())
}

// The document is read as lists of children, each an enum by element
// name, and not as structs with one field per element: a struct refuses
// a document that puts another element between two of a list, or repeats
// a block, and either would cost every lexer in the file. Read this way,
// an element this module does not use is one `Other`, wherever it is.

/// The document: every `Languages` and `LexerStyles` block's entries.
#[derive(Deserialize, Default)]
#[serde(from = "DocRaw")]
struct DocXml {
    languages: Vec<LanguageXml>,
    lexer_types: Vec<LexerTypeXml>,
}

#[derive(Deserialize)]
struct DocRaw {
    #[serde(rename = "$value", default)]
    children: Vec<DocChild>,
}

#[derive(Deserialize)]
enum DocChild {
    #[serde(rename = "Languages")]
    Languages(LanguagesRaw),
    #[serde(rename = "LexerStyles")]
    LexerStyles(LexerStylesRaw),
    #[serde(rename = "$text")]
    Text(IgnoredAny),
    #[serde(other)]
    Other,
}

impl From<DocRaw> for DocXml {
    fn from(raw: DocRaw) -> Self {
        let mut doc = DocXml::default();
        for child in raw.children {
            match child {
                DocChild::Languages(l) => {
                    doc.languages
                        .extend(l.children.into_iter().filter_map(|c| match c {
                            LanguagesChild::Language(l) => Some(l),
                            LanguagesChild::Text(_) | LanguagesChild::Other => None,
                        }));
                }
                DocChild::LexerStyles(l) => {
                    doc.lexer_types
                        .extend(l.children.into_iter().filter_map(|c| match c {
                            LexerStylesChild::LexerType(t) => Some(t),
                            LexerStylesChild::Text(_) | LexerStylesChild::Other => None,
                        }));
                }
                DocChild::Text(_) | DocChild::Other => {}
            }
        }
        doc
    }
}

#[derive(Deserialize)]
struct LanguagesRaw {
    #[serde(rename = "$value", default)]
    children: Vec<LanguagesChild>,
}

#[derive(Deserialize)]
enum LanguagesChild {
    #[serde(rename = "Language")]
    Language(LanguageXml),
    #[serde(rename = "$text")]
    Text(IgnoredAny),
    #[serde(other)]
    Other,
}

#[derive(Default)]
struct LanguageXml {
    name: String,
    ext: String,
    keywords: Vec<KeywordsXml>,
}

#[derive(Deserialize)]
struct LanguageRaw {
    #[serde(rename = "@name", default)]
    name: String,
    #[serde(rename = "@ext", default)]
    ext: String,
    #[serde(rename = "$value", default)]
    children: Vec<LanguageChild>,
}

#[derive(Deserialize)]
enum LanguageChild {
    #[serde(rename = "Keywords")]
    Keywords(KeywordsXml),
    #[serde(rename = "$text")]
    Text(IgnoredAny),
    #[serde(other)]
    Other,
}

impl<'de> Deserialize<'de> for LanguageXml {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = LanguageRaw::deserialize(d)?;
        Ok(Self {
            name: raw.name,
            ext: raw.ext,
            keywords: raw
                .children
                .into_iter()
                .filter_map(|c| match c {
                    LanguageChild::Keywords(k) => Some(k),
                    LanguageChild::Text(_) | LanguageChild::Other => None,
                })
                .collect(),
        })
    }
}

#[derive(Deserialize, Default)]
struct KeywordsXml {
    #[serde(rename = "@name", default)]
    name: String,
    #[serde(rename = "$text", default)]
    text: String,
}

#[derive(Deserialize)]
struct LexerStylesRaw {
    #[serde(rename = "$value", default)]
    children: Vec<LexerStylesChild>,
}

#[derive(Deserialize)]
enum LexerStylesChild {
    #[serde(rename = "LexerType")]
    LexerType(LexerTypeXml),
    #[serde(rename = "$text")]
    Text(IgnoredAny),
    #[serde(other)]
    Other,
}

#[derive(Default)]
struct LexerTypeXml {
    name: String,
    ext: String,
    words_style: Vec<WordsStyleXml>,
}

#[derive(Deserialize)]
struct LexerTypeRaw {
    #[serde(rename = "@name", default)]
    name: String,
    #[serde(rename = "@ext", default)]
    ext: String,
    #[serde(rename = "$value", default)]
    children: Vec<LexerTypeChild>,
}

#[derive(Deserialize)]
enum LexerTypeChild {
    #[serde(rename = "WordsStyle")]
    WordsStyle(Box<WordsStyleXml>),
    #[serde(rename = "$text")]
    Text(IgnoredAny),
    #[serde(other)]
    Other,
}

impl<'de> Deserialize<'de> for LexerTypeXml {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = LexerTypeRaw::deserialize(d)?;
        Ok(Self {
            name: raw.name,
            ext: raw.ext,
            words_style: raw
                .children
                .into_iter()
                .filter_map(|c| match c {
                    LexerTypeChild::WordsStyle(w) => Some(*w),
                    LexerTypeChild::Text(_) | LexerTypeChild::Other => None,
                })
                .collect(),
        })
    }
}

#[derive(Deserialize, Default)]
struct WordsStyleXml {
    #[serde(rename = "@styleID", default)]
    style_id: String,
    #[serde(rename = "@fgColor", default)]
    fg_color: Option<String>,
    #[serde(rename = "@bgColor", default)]
    bg_color: Option<String>,
    #[serde(rename = "@colorStyle", default)]
    color_style: Option<String>,
    #[serde(rename = "@fontName", default)]
    font_name: Option<String>,
    #[serde(rename = "@fontStyle", default)]
    font_style: Option<String>,
    #[serde(rename = "@fontSize", default)]
    font_size: Option<String>,
    #[serde(rename = "@keywordClass", default)]
    keyword_class: Option<String>,
    #[serde(rename = "$text", default)]
    text: String,
}

impl DocXml {
    fn into_lexers(self) -> Vec<PluginLexerDef> {
        let languages = self.languages;
        let types = self.lexer_types;
        let mut out: Vec<PluginLexerDef> = Vec::new();
        for ty in types {
            if out.len() >= MAX_LEXERS_PER_FILE {
                break;
            }
            if !valid_name(&ty.name) || out.iter().any(|l| l.name == ty.name) {
                continue;
            }
            let language = languages.iter().find(|l| l.name == ty.name);
            out.push(lexer_def(&ty, language));
        }
        // A `Language` with no `LexerType` still names its extensions.
        for language in &languages {
            if out.len() >= MAX_LEXERS_PER_FILE {
                break;
            }
            if valid_name(&language.name) && !out.iter().any(|l| l.name == language.name) {
                let ty = LexerTypeXml {
                    name: language.name.clone(),
                    ..LexerTypeXml::default()
                };
                out.push(lexer_def(&ty, Some(language)));
            }
        }
        out
    }
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= MAX_LEXER_NAME_BYTES && !name.contains('\0')
}

fn lexer_def(ty: &LexerTypeXml, language: Option<&LanguageXml>) -> PluginLexerDef {
    let mut extensions = Vec::new();
    let lists = [Some(ty.ext.as_str()), language.map(|l| l.ext.as_str())];
    for ext in lists.into_iter().flatten().flat_map(str::split_whitespace) {
        let ext = ext.trim_start_matches('.').to_ascii_lowercase();
        if extensions.len() < MAX_EXTENSIONS_PER_LEXER
            && !ext.is_empty()
            && ext.len() <= MAX_EXTENSION_BYTES
            && !extensions.contains(&ext)
        {
            extensions.push(ext);
        }
    }
    let mut styles: Vec<LexerStyleDef> = Vec::new();
    let mut keywords: Vec<(u8, String)> = Vec::new();
    // Keyword sets already decided on, taken or too long, so a set is
    // built once whatever number of styles name it.
    let mut classes_seen: Vec<u8> = Vec::new();
    for ws in &ty.words_style {
        if styles.len() >= MAX_STYLES_PER_LEXER {
            break;
        }
        let Ok(id) = ws.style_id.trim().parse::<u8>() else {
            continue;
        };
        if styles.iter().any(|s| s.id == id) {
            continue;
        }
        styles.push(style_def(id, ws));
        let class = ws
            .keyword_class
            .as_deref()
            .and_then(keyword_class)
            .filter(|class| !classes_seen.contains(class));
        if let Some(class) = class {
            classes_seen.push(class);
            let words = language_words(language, class)
                .into_iter()
                .chain(Some(ws.text.as_str()))
                .map(str::trim)
                .filter(|w| !w.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            if words.len() <= MAX_KEYWORD_BYTES {
                keywords.push((class, words));
            }
        }
    }
    PluginLexerDef {
        name: ty.name.clone(),
        extensions,
        styles,
        keywords,
    }
}

fn style_def(id: u8, ws: &WordsStyleXml) -> LexerStyleDef {
    // `colorStyle`: 1 the text colour only, 2 the background only, and
    // both by default (Notepad++'s `COLORSTYLE_ALL`).
    let color_style = ws
        .color_style
        .as_deref()
        .and_then(|s| s.trim().parse::<i32>().ok())
        .unwrap_or(3);
    let colour = |s: &Option<String>| s.as_deref().and_then(hex_colour);
    LexerStyleDef {
        id,
        fore: if color_style & 1 != 0 {
            colour(&ws.fg_color)
        } else {
            None
        },
        back: if color_style & 2 != 0 {
            colour(&ws.bg_color)
        } else {
            None
        },
        font: ws
            .font_name
            .as_deref()
            .map(str::trim)
            .filter(|f| !f.is_empty() && f.len() <= MAX_FONT_NAME_BYTES && !f.contains('\0'))
            .map(str::to_string),
        size: ws
            .font_size
            .as_deref()
            .and_then(|s| s.trim().parse::<i32>().ok())
            .filter(|&n| (1..=200).contains(&n)),
        font_style: ws
            .font_style
            .as_deref()
            .and_then(|s| s.trim().parse::<i32>().ok())
            .filter(|&n| n >= 0)
            .map(|n| FontStyle {
                bold: n & 1 != 0,
                italic: n & 2 != 0,
                underline: n & 4 != 0,
            }),
    }
}

/// `RRGGBB`, as Notepad++'s style files write a colour.
fn hex_colour(s: &str) -> Option<u32> {
    let s = s.trim();
    if s.len() != 6 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(s, 16).ok()
}

/// The keyword set a `keywordClass` or a `Keywords` name names, as
/// Notepad++'s `getKwClassFromName` reads it: `instre1`, `instre2`,
/// `type1` to `type7`, or a digit 0 to 8.
fn keyword_class(name: &str) -> Option<u8> {
    let name = name.trim();
    match name {
        "instre1" => Some(0),
        "instre2" => Some(1),
        _ => {
            if let Some(n) = name.strip_prefix("type") {
                return n
                    .parse::<u8>()
                    .ok()
                    .filter(|n| (1..=7).contains(n))
                    .map(|n| n + 1);
            }
            let digit = name.parse::<u8>().ok()?;
            (name.len() == 1 && usize::from(digit) < KEYWORD_SETS).then_some(digit)
        }
    }
}

fn language_words(language: Option<&LanguageXml>, class: u8) -> Option<&str> {
    language?
        .keywords
        .iter()
        .find(|k| keyword_class(&k.name) == Some(class))
        .map(|k| k.text.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    const CSVLINT: &str = r##"<?xml version="1.0" encoding="utf-8"?>
<NotepadPlus>
	<Languages>
		<Language name="CSVLint" ext="csv" commentLine="#">
			<Keywords name="instre1" />
			<Keywords name="instre2">alpha beta</Keywords>
		</Language>
	</Languages>
	<LexerStyles>
		<LexerType name="CSVLint" desc="CSV Lint" excluded="no" ext="ssv TSV .skv">
			<!--light mode-->
			<WordsStyle styleID="0" name="Default" fgColor="000000" bgColor="FFFFFF" fontName="" fontStyle="0" />
			<WordsStyle styleID="1" name="ColumnColor1" fgColor="000000" bgColor="C0EFFF" fontName="Consolas" fontStyle="3" fontSize="11" />
			<WordsStyle styleID="2" name="Words" fgColor="FF0000" bgColor="00FF00" colorStyle="1" keywordClass="instre2">gamma</WordsStyle>
			<WordsStyle styleID="3" name="Back" fgColor="123456" bgColor="654321" colorStyle="2" />
		</LexerType>
	</LexerStyles>
</NotepadPlus>"##;

    #[test]
    fn a_lexer_file_is_read_as_notepad_plus_plus_reads_it() {
        let lexers = parse(CSVLINT).unwrap();
        assert_eq!(lexers.len(), 1);
        let l = &lexers[0];
        assert_eq!(l.name, "CSVLint");
        assert_eq!(l.extensions, ["ssv", "tsv", "skv", "csv"]);
        assert_eq!(l.styles.len(), 4);
        assert_eq!(l.styles[0].back, Some(0xFF_FFFF));
        assert_eq!(l.styles[0].font, None);
        assert_eq!(
            l.styles[0].font_style,
            Some(FontStyle::default()),
            "fontStyle 0 clears all three"
        );
        assert_eq!(l.styles[1].back, Some(0xC0_EFFF));
        assert_eq!(l.styles[1].font.as_deref(), Some("Consolas"));
        assert_eq!(l.styles[1].size, Some(11));
        assert_eq!(
            l.styles[1].font_style,
            Some(FontStyle {
                bold: true,
                italic: true,
                underline: false
            })
        );
        assert_eq!(l.styles[2].fore, Some(0xFF_0000));
        assert_eq!(
            l.styles[2].back, None,
            "colorStyle 1 sets the text colour alone"
        );
        assert_eq!(
            l.styles[2].font_style, None,
            "no fontStyle leaves the font as it is"
        );
        assert_eq!(
            (l.styles[3].fore, l.styles[3].back),
            (None, Some(0x65_4321)),
            "colorStyle 2 sets the background alone"
        );
        assert_eq!(l.keywords, [(1, "alpha beta gamma".to_string())]);
    }

    #[test]
    fn what_is_out_of_bounds_is_dropped_and_the_rest_kept() {
        let long = "x".repeat(MAX_LEXER_NAME_BYTES + 1);
        let xml = format!(
            r#"<NotepadPlus><LexerStyles>
            <LexerType name="{long}"/>
            <LexerType name=""/>
            <LexerType name="Ok" ext="a {ext} b">
              <WordsStyle styleID="300" fgColor="000000"/>
              <WordsStyle styleID="x" fgColor="000000"/>
              <WordsStyle styleID="4" fgColor="12345" bgColor="GGGGGG" fontSize="9999"/>
              <WordsStyle styleID="4" fgColor="111111"/>
            </LexerType>
            <LexerType name="Ok"/>
            </LexerStyles></NotepadPlus>"#,
            ext = "e".repeat(MAX_EXTENSION_BYTES + 1)
        );
        let lexers = parse(&xml).unwrap();
        assert_eq!(lexers.len(), 1, "{lexers:?}");
        assert_eq!(lexers[0].extensions, ["a", "b"]);
        assert_eq!(lexers[0].styles.len(), 1, "one style 4, the first");
        let s = &lexers[0].styles[0];
        assert_eq!((s.id, s.fore, s.back, s.size), (4, None, None, None));
    }

    #[test]
    fn elements_between_and_around_the_lists_cost_nothing() {
        let lexers = parse(
            r#"<NotepadPlus>
            <Languages>
              <Language name="L" ext="aa">
                <Keywords name="instre1">one</Keywords>
                <Other/>
                <Keywords name="instre2">two</Keywords>
              </Language>
              <Note/>
              <Language name="M" ext="mm"/>
            </Languages>
            <Unrelated><LexerType name="Ignored"/></Unrelated>
            <LexerStyles>
              <LexerType name="L">
                <WordsStyle styleID="1" fgColor="111111" colorStyle="1" keywordClass="instre1"/>
                <Comment>between two styles</Comment>
                <WordsStyle styleID="2" fgColor="222222" colorStyle="1" keywordClass="instre2"/>
                <WordsStyle styleID="3" fgColor="333333" colorStyle="1" keywordClass="instre1">three</WordsStyle>
              </LexerType>
            </LexerStyles>
            <LexerStyles>
              <LexerType name="N" ext="nn"/>
            </LexerStyles>
            </NotepadPlus>"#,
        )
        .unwrap();
        let names: Vec<&str> = lexers.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(names, ["L", "N", "M"], "every block read, nothing else");
        assert_eq!(
            lexers[0].styles.len(),
            3,
            "both styles either side of the stray element"
        );
        assert_eq!(
            lexers[0].keywords,
            [(0, "one".to_string()), (1, "two".to_string())],
            "a set is taken from the first style that names it"
        );
        assert_eq!(lexers[0].extensions, ["aa"]);
        assert_eq!(lexers[2].extensions, ["mm"]);
    }

    #[test]
    fn a_language_alone_names_its_extensions() {
        let lexers = parse(
            r#"<NotepadPlus><Languages><Language name="L" ext="q"/></Languages></NotepadPlus>"#,
        )
        .unwrap();
        assert_eq!(lexers.len(), 1);
        assert_eq!(lexers[0].extensions, ["q"]);
        assert!(lexers[0].styles.is_empty());
    }

    #[test]
    fn keyword_classes_are_named_as_notepad_plus_plus_names_them() {
        let cases = [
            ("instre1", Some(0)),
            ("instre2", Some(1)),
            ("type1", Some(2)),
            ("type7", Some(8)),
            ("type8", None),
            ("type0", None),
            ("0", Some(0)),
            ("8", Some(8)),
            ("9", None),
            ("08", None),
            ("substyle1", None),
            ("", None),
        ];
        for (name, class) in cases {
            assert_eq!(keyword_class(name), class, "{name:?}");
        }
    }

    #[test]
    fn a_file_past_its_cap_or_not_utf8_is_refused() {
        let big = vec![b' '; usize::try_from(MAX_PLUGIN_LEXER_FILE_BYTES).unwrap() + 1];
        assert!(matches!(
            read_from(&big[..]),
            Err(PluginLexerError::TooLarge)
        ));
        assert!(matches!(
            read_from(&[0xFF, 0xFE][..]),
            Err(PluginLexerError::NotUtf8)
        ));
        assert!(matches!(
            parse("<NotepadPlus>"),
            Err(PluginLexerError::Parse(_))
        ));
        assert_eq!(parse("\u{feff}<NotepadPlus/>").unwrap(), []);
    }
}
