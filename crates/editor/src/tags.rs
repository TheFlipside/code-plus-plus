//! The HTML or XML tag the caret is in, and the one it goes with, in a piece
//! of styled text. [`crate::occurrences`] fetches the text and marks what is
//! found.

/// A part of the text, from its first byte to the one after its last.
pub(crate) type Range = (usize, usize);

/// What to mark for a caret in a tag.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct TagMatch {
    /// The tag's name with its brackets, and the one it goes with, if it is
    /// not complete by itself.
    pub tags: Vec<Range>,
    /// The attributes, each with its value.
    pub attributes: Vec<Range>,
}

/// The outcome of [`find`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Search {
    /// The caret is in no tag.
    NoTag,
    /// The tag it is in, which starts here, has no counterpart in this text.
    Unmatched(usize),
    Found(TagMatch),
}

/// What a style of Lexilla's hypertext and xml lexers stands for
/// (`SciLexer.h`, `SCE_H_*` and the script styles after them).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Zone {
    /// Tags and the text between them.
    Markup,
    Comment,
    Php,
    Asp,
    /// What holds no tags: scripts for the browser, SGML, CDATA.
    Other,
}

fn zone(style: u8) -> Zone {
    match style {
        0..=8 | 10..=14 | 19 => Zone::Markup,
        9 | 20 | 29 => Zone::Comment,
        18 | 104 | 118..=127 => Zone::Php,
        15 | 16 | 55..=68 | 80..=87 | 105..=117 => Zone::Asp,
        _ => Zone::Other,
    }
}

/// `SCE_H_DOUBLESTRING` and `SCE_H_SINGLESTRING`: an attribute's value.
fn is_value(style: u8) -> bool {
    matches!(style, 6 | 7)
}

/// The most attributes marked in one tag. More on one line are data, and
/// each mark is drawn anew at every paint of the line.
const MAX_ATTRIBUTES: usize = 1000;

/// HTML's elements that have no end tag.
const VOID: [&str; 14] = [
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Start,
    End,
    /// `<name/>`.
    Empty,
}

struct Tag {
    kind: Kind,
    open: usize,
    name: Range,
    attributes: Vec<Range>,
    /// The `>`, or the `/` of a `/>`.
    close: usize,
    /// After the `>`.
    end: usize,
}

impl Tag {
    fn mark(&self, into: &mut TagMatch) {
        into.tags.push((self.open, self.name.1));
        into.tags.push((self.close, self.end));
        into.attributes.extend(&self.attributes);
    }
}

/// Look for the tag around `caret` in `text`, whose bytes have `styles`.
/// Right after its `>` still counts as in it. Tags are looked for in the
/// markup, and with `other_zones` also in the comment or the piece of PHP or
/// ASP code the caret is in, where only that same comment or piece is
/// searched. `xml` tells upper from lower case and knows no void elements.
pub(crate) fn find(
    text: &[u8],
    styles: &[u8],
    caret: usize,
    other_zones: bool,
    xml: bool,
) -> Search {
    debug_assert_eq!(text.len(), styles.len());
    let Some(before) = caret.checked_sub(1).filter(|at| *at < text.len()) else {
        return Search::NoTag;
    };
    let here = zone(styles[before]);
    if here == Zone::Other || (here != Zone::Markup && !other_zones) {
        return Search::NoTag;
    }
    let mut at = caret;
    let open = loop {
        if at == 0 {
            return Search::NoTag;
        }
        at -= 1;
        let same = zone(styles[at]) == here;
        if !same && here != Zone::Markup {
            return Search::NoTag;
        }
        match text[at] {
            b'<' if same && !is_value(styles[at]) => break at,
            b'>' if same && !is_value(styles[at]) && at != before => return Search::NoTag,
            _ => {}
        }
    };

    // Where a comment or a piece of code begins and ends. The markup goes on
    // after what interrupts it.
    let region = if here == Zone::Markup {
        (0, text.len())
    } else {
        let same = |style: &u8| zone(*style) == here;
        let start = styles[..caret].iter().rposition(|s| !same(s));
        let end = styles[caret..].iter().position(|s| !same(s));
        (
            start.map_or(0, |i| i + 1),
            end.map_or(text.len(), |i| caret + i),
        )
    };
    // What is not of this zone, such as PHP in an attribute's value, reads
    // as characters that mean nothing in a tag.
    let masked: Vec<u8> = text[..region.1]
        .iter()
        .zip(styles)
        .map(|(byte, style)| if zone(*style) == here { *byte } else { 1 })
        .collect();
    let mut parser = Parser {
        text: &masked,
        budget: masked.len().saturating_mul(4) + 1024,
    };

    let Some(tag) = parser.tag(open).filter(|tag| caret <= tag.end) else {
        return Search::NoTag;
    };
    let name = &masked[tag.name.0..tag.name.1];
    let is_void = |name: &[u8]| {
        !xml && VOID
            .iter()
            .any(|void| void.as_bytes().eq_ignore_ascii_case(name))
    };
    let mut found = TagMatch::default();
    if tag.kind == Kind::Empty || (tag.kind == Kind::Start && is_void(name)) {
        tag.mark(&mut found);
        return Search::Found(found);
    }
    let same_name = |other: &Tag| {
        let other = &masked[other.name.0..other.name.1];
        if xml {
            other == name
        } else {
            other.eq_ignore_ascii_case(name)
        }
    };
    let partner = if tag.kind == Kind::Start {
        let mut open_inside = 0usize;
        parser.tags(tag.end, masked.len()).find(|other| {
            if !same_name(other) {
                return false;
            }
            match other.kind {
                Kind::Start => open_inside += 1,
                Kind::End if open_inside == 0 => return true,
                Kind::End => open_inside -= 1,
                Kind::Empty => {}
            }
            false
        })
    } else {
        // The last one still open where this one closes.
        let mut open = Vec::new();
        for other in parser.tags(region.0, tag.open).filter(|t| same_name(t)) {
            match other.kind {
                Kind::Start => open.push(other),
                Kind::End => drop(open.pop()),
                Kind::Empty => {}
            }
        }
        open.pop().filter(|_| parser.budget > 0)
    };
    let Some(partner) = partner else {
        return Search::Unmatched(tag.open);
    };
    tag.mark(&mut found);
    partner.mark(&mut found);
    Search::Found(found)
}

struct Parser<'a> {
    text: &'a [u8],
    /// How many bytes may still be read. A quote that is never closed is
    /// read to the end of the text for each tag it hides, so a crafted file
    /// could make this quadratic.
    budget: usize,
}

impl<'t> Parser<'t> {
    /// Every tag that starts from `from` on and before `to`.
    fn tags<'a>(&'a mut self, from: usize, to: usize) -> impl Iterator<Item = Tag> + use<'a, 't> {
        let mut at = from;
        std::iter::from_fn(move || {
            while self.budget > 0 && at < to {
                at += self.text[at..to].iter().position(|b| *b == b'<')?;
                if let Some(tag) = self.tag(at) {
                    at = tag.end;
                    return Some(tag);
                }
                at += 1;
            }
            None
        })
    }

    /// The tag that starts with the `<` at `open`, or `None` if it is none.
    fn tag(&mut self, open: usize) -> Option<Tag> {
        let mut at = open + 1;
        let tag = self.read_tag(open, &mut at);
        self.budget = self.budget.saturating_sub(at - open);
        tag
    }

    fn read_tag(&self, open: usize, at: &mut usize) -> Option<Tag> {
        let text = self.text;
        let peek = |i: usize| text.get(i).copied();
        let skip = |i: &mut usize, wanted: fn(u8) -> bool| {
            while peek(*i).is_some_and(wanted) {
                *i += 1;
            }
        };
        let blank: fn(u8) -> bool = |b| b.is_ascii_whitespace();
        let in_name: fn(u8) -> bool =
            |b| !b.is_ascii_whitespace() && !matches!(b, b'/' | b'>' | b'<' | b'"' | b'\'' | b'=');

        let end_tag = peek(*at) == Some(b'/');
        *at += usize::from(end_tag);
        let start = *at;
        if !peek(start).is_some_and(|b| b.is_ascii_alphabetic() || b >= 0x80 || b"_:".contains(&b))
        {
            return None;
        }
        skip(at, in_name);
        let name = (start, *at);
        let mut attributes = Vec::new();
        loop {
            skip(at, blank);
            let kind = match peek(*at)? {
                b'<' => return None,
                b'>' if end_tag => Kind::End,
                b'>' => Kind::Start,
                b'/' if peek(*at + 1) == Some(b'>') => Kind::Empty,
                b'/' | b'=' | b'"' | b'\'' => {
                    *at += 1;
                    continue;
                }
                _ => {
                    let attribute = Self::attribute(text, at)?;
                    if attributes.len() < MAX_ATTRIBUTES {
                        attributes.push(attribute);
                    }
                    continue;
                }
            };
            let close = *at;
            *at += if kind == Kind::Empty { 2 } else { 1 };
            return Some(Tag {
                kind,
                open,
                name,
                attributes,
                close,
                end: *at,
            });
        }
    }

    /// The attribute at `at`, up to the end of its value; `None` where a
    /// quoted value has no end.
    fn attribute(text: &[u8], at: &mut usize) -> Option<Range> {
        let until = |from: usize, stop: &dyn Fn(u8) -> bool| {
            text[from..]
                .iter()
                .position(|b| stop(*b))
                .map_or(text.len(), |i| from + i)
        };
        let not_blank = |b: u8| !b.is_ascii_whitespace();
        let start = *at;
        *at = until(start, &|b| {
            b.is_ascii_whitespace() || matches!(b, b'/' | b'>' | b'<' | b'"' | b'\'' | b'=')
        });
        let end = *at;
        let equals = until(end, &not_blank);
        if text.get(equals) != Some(&b'=') {
            return Some((start, end));
        }
        let value = until(equals + 1, &not_blank);
        *at = match text.get(value) {
            Some(quote @ (b'"' | b'\'')) => {
                let close = until(value + 1, &|b| b == *quote);
                *at = close;
                if close == text.len() {
                    return None;
                }
                close + 1
            }
            _ => until(value, &|b| b.is_ascii_whitespace() || b == b'>'),
        };
        Some((start, *at))
    }
}

#[cfg(test)]
mod tests {
    use super::{find, Search};

    /// Search `text`, with the caret at the `|`. Each byte's style is 0, or
    /// the one the `styles` text, laid over the text without its caret,
    /// names: `c` a comment, `p` PHP, `s` a script, `q` a quoted value.
    fn at(text: &str, styles: &str, zones: bool, xml: bool) -> Option<(Vec<String>, Vec<String>)> {
        let caret = text.find('|').unwrap();
        let text = text.replacen('|', "", 1);
        let mut style = vec![0u8; text.len()];
        for (into, from) in style.iter_mut().zip(styles.bytes()) {
            *into = match from {
                b'c' => 9,
                b'p' => 118,
                b's' => 41,
                b'q' => 6,
                _ => 0,
            };
        }
        let texts = |ranges: Vec<(usize, usize)>| {
            ranges
                .into_iter()
                .map(|(a, b)| format!("{a}{}", &text[a..b]))
                .collect()
        };
        match find(text.as_bytes(), &style, caret, zones, xml) {
            Search::Found(found) => Some((texts(found.tags), texts(found.attributes))),
            Search::NoTag | Search::Unmatched(_) => None,
        }
    }

    fn tags(text: &str) -> Vec<String> {
        at(text, "", false, false).map_or(Vec::new(), |(tags, _)| tags)
    }

    #[test]
    fn a_tag_is_found_with_the_one_it_goes_with() {
        let pair = ["0<b", "2>", "4</b", "7>"];
        assert_eq!(tags("<b|>x</b>"), pair);
        assert_eq!(tags("<|b>x</b>"), pair);
        assert_eq!(tags("<b>|x</b>"), pair, "right after it");
        assert_eq!(tags("<b>x</b|>"), ["4</b", "7>", "0<b", "2>"]);
        for none in ["|<b>x</b>", "<b>x|</b>", "<b>xy|z</b>", "<b|>x", "x</b|>"] {
            assert_eq!(tags(none), [""; 0], "{none}");
        }
    }

    #[test]
    fn nested_and_empty_elements_are_told_apart() {
        assert_eq!(
            tags("<p|><p>a</p><P/><pre></pre></P>")[2..],
            ["26</P", "29>"]
        );
        assert_eq!(tags("<p>a</p><p>b<p>c</p></p|>")[2..], ["8<p", "10>"]);
        assert_eq!(tags("<p|/></p>"), ["0<p", "2/>"]);
        assert_eq!(tags("<br|>a</br>"), ["0<br", "3>"], "never has an end tag");
        assert_eq!(at("<br|>a</br>", "", false, true).unwrap().0.len(), 4);
        assert_eq!(at("<p|>a</P>", "", false, true), None, "xml has cases");
        for none in ["a <| b", "<!doc|type html>", "<?xm|l ?>", "<b <i|></b>"] {
            assert_eq!(tags(none).len() % 4, 0, "{none}");
        }
    }

    #[test]
    fn attributes_are_found_with_their_values() {
        let text = "<a href='x>y' b = \"</a>\" c=d e|>t</a>";
        let (found, attributes) = at(text, "        qqqqq     qqqqqq", false, false).unwrap();
        assert_eq!(found, ["0<a", "30>", "32</a", "35>"]);
        assert_eq!(
            attributes,
            ["3href='x>y'", "14b = \"</a>\"", "25c=d", "29e"]
        );
    }

    #[test]
    fn a_tag_has_at_most_so_many_attributes_marked() {
        let text = format!("<a| {}>x</a>", "b ".repeat(super::MAX_ATTRIBUTES * 3));
        let (found, attributes) = at(&text, "", false, false).unwrap();
        assert_eq!(found.len(), 4);
        assert_eq!(attributes.len(), super::MAX_ATTRIBUTES);
    }

    #[test]
    fn code_and_comments_are_apart_from_the_markup() {
        //          <b><!--<b>x</b>--></b>
        let styles = "   ccccccccccccccc    ";
        let outside = "<b|><!--<b>x</b>--></b>";
        let inside = "<b><!--<b|>x</b>--></b>";
        let found = |text, zones| at(text, styles, zones, false).map(|(tags, _)| tags);
        assert_eq!(found(outside, false).unwrap()[2..], ["18</b", "21>"]);
        assert_eq!(found(outside, true), found(outside, false));
        assert_eq!(found(inside, false), None);
        assert_eq!(found(inside, true).unwrap()[2..], ["11</b", "14>"]);
        // PHP in a value, and a `>` of its own.
        let (_, attributes) = at("<a b=\"<?\"?>\"|>x</a>", "     qpppppq", false, false).unwrap();
        assert_eq!(attributes, ["3b=\"<?\"?>\""]);
        assert_eq!(at("'<b|></b>'", "ssssssssss", true, false), None);
    }

    #[test]
    fn a_text_full_of_open_quotes_is_given_up_on() {
        let mut text = b"<b>".to_vec();
        text.extend(b"<a x=\"".repeat(100_000));
        // An odd number of quotes from every start is not to be had, but
        // each tag here reads to the next one's quote or to the end.
        text.extend(b"<a x='".repeat(100_000));
        let started = std::time::Instant::now();
        assert_eq!(
            find(&text, &vec![0; text.len()], 2, false, false),
            Search::Unmatched(0)
        );
        assert!(started.elapsed().as_secs() < 5, "{:?}", started.elapsed());
    }
}
