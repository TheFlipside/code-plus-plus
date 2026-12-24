//! The styles a user gave to pieces of a document's text (Style All
//! Occurrences of Token, Style One Token).
//!
//! In the editor they are Scintilla indicators, which belong to the document
//! and go with its text. So the shell keeps a list of them for each tab, puts
//! them back whenever text is put into its document, and `session.xml` records
//! it. Value types and pure rules only: reading and applying them is
//! `codepp_editor`'s.

use serde::{Deserialize, Serialize};

/// How many styles there are to give.
pub const TOKEN_STYLES: usize = 5;

/// The most styled pieces kept for one tab, the first ones in the text.
/// Styling a common word in a large file makes many, and each one kept is a
/// few Scintilla messages whenever the document is filled.
pub const MAX_KEPT_STYLED: usize = 50_000;

/// How many bytes of styled pieces one `session.xml` records, across every
/// tab ([`crate::Session::limit_styled`]): enough for some 100,000 pieces,
/// and small beside [`crate::session::MAX_SESSION_FILE_BYTES`], past which the
/// session would not be saved at all.
pub const MAX_SESSION_STYLED_BYTES: usize = 512 * 1024;

/// What a [`StyledRecord`] takes in the file besides [`StyledRecord::at`], at
/// most.
const RECORD_BYTES: usize = 80;

/// How much of each end of a piece [`StyledPiece::check_of`] looks at.
pub const CHECKED_BYTES: usize = 64;

/// A piece of a document's text that was given a style.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct StyledPiece {
    /// Which style, counted from 0.
    pub style: u8,
    /// Where it starts, in bytes.
    pub start: u64,
    /// How long it is, in bytes.
    pub len: u64,
    /// What the text was ([`Self::check_of`]). A file can change while it is
    /// not open here, and a style is put back only where the same text still
    /// is.
    pub check: u32,
}

impl StyledPiece {
    /// The check of a piece whose text starts with `head` and ends with
    /// `tail`, each its [`CHECKED_BYTES`] at that end, or the whole piece if
    /// it is shorter: FNV-1a. It tells a changed text from the same one, and
    /// is no protection against one made to match.
    #[must_use]
    pub fn check_of(head: &[u8], tail: &[u8]) -> u32 {
        head.iter()
            .chain(tail)
            .fold(0x811C_9DC5, |hash: u32, &byte| {
                (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
            })
    }
}

/// Styled pieces in `session.xml` that have the style, the length and the
/// check in common, as the occurrences of one word do.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StyledRecord {
    /// The style, counted from 1 as in the menus.
    #[serde(
        rename = "@style",
        default,
        deserialize_with = "crate::session::lenient_number"
    )]
    pub style: Option<u8>,
    /// [`StyledPiece::len`].
    #[serde(
        rename = "@len",
        default,
        deserialize_with = "crate::session::lenient_number"
    )]
    pub len: Option<u64>,
    /// [`StyledPiece::check`].
    #[serde(
        rename = "@check",
        default,
        deserialize_with = "crate::session::lenient_number"
    )]
    pub check: Option<u32>,
    /// Where they start: the first one's position, then how far each is from
    /// the start of the one before, with a space between.
    #[serde(rename = "@at", default)]
    pub at: String,
}

impl StyledRecord {
    /// Cut the record to at most `bytes` of the file, dropping its last
    /// pieces, and return how many bytes it takes; `None` if not one piece
    /// fits.
    pub(crate) fn cut_to(&mut self, bytes: usize) -> Option<usize> {
        let room = bytes.checked_sub(RECORD_BYTES)?;
        if self.at.len() > room {
            let cut = self.at.as_bytes()[..=room]
                .iter()
                .rposition(|&byte| byte == b' ')?;
            self.at.truncate(cut);
        }
        Some(RECORD_BYTES + self.at.len())
    }
}

/// `pieces` as `session.xml` records them, at most [`MAX_KEPT_STYLED`].
#[must_use]
pub fn styled_records(pieces: &[StyledPiece]) -> Vec<StyledRecord> {
    let mut sorted = pieces[..pieces.len().min(MAX_KEPT_STYLED)].to_vec();
    sorted.sort_unstable_by_key(|p| (p.style, p.len, p.check, p.start));
    sorted
        .chunk_by(|a, b| (a.style, a.len, a.check) == (b.style, b.len, b.check))
        .map(|alike| {
            let mut before = 0;
            let gaps: Vec<String> = alike
                .iter()
                .map(|piece| {
                    let gap = piece.start - before;
                    before = piece.start;
                    gap.to_string()
                })
                .collect();
            StyledRecord {
                style: Some(alike[0].style + 1),
                len: Some(alike[0].len),
                check: Some(alike[0].check),
                at: gaps.join(" "),
            }
        })
        .collect()
}

/// The pieces `records` name, in the order of the text, at most
/// [`MAX_KEPT_STYLED`]. Whatever makes no sense is passed over: the file can
/// be edited by hand.
#[must_use]
pub fn styled_pieces(records: &[StyledRecord]) -> Vec<StyledPiece> {
    let mut pieces = Vec::new();
    for record in records {
        let (Some(style), Some(len), Some(check)) = (record.style, record.len, record.check) else {
            continue;
        };
        if !(1..=TOKEN_STYLES).contains(&usize::from(style)) || len == 0 {
            continue;
        }
        let mut start = 0_u64;
        for gap in record.at.split_ascii_whitespace() {
            let next = gap.parse().ok().and_then(|gap| start.checked_add(gap));
            let Some(next) = next.filter(|_| pieces.len() < MAX_KEPT_STYLED) else {
                break;
            };
            start = next;
            pieces.push(StyledPiece {
                style: style - 1,
                start,
                len,
                check,
            });
        }
    }
    pieces.sort_unstable_by_key(|p| (p.start, p.style));
    pieces
}

#[cfg(test)]
mod tests {
    use super::*;

    fn piece(style: u8, start: u64, len: u64) -> StyledPiece {
        StyledPiece {
            style,
            start,
            len,
            check: 7,
        }
    }

    #[test]
    fn pieces_are_recorded_together_where_they_are_alike() {
        let pieces = [
            piece(0, 5, 3),
            piece(4, 9, 3),
            piece(0, 20, 3),
            piece(0, 30, 4),
            piece(0, 45, 3),
        ];
        let records = styled_records(&pieces);
        let written: Vec<_> = records
            .iter()
            .map(|r| (r.style.unwrap(), r.len.unwrap(), r.at.as_str()))
            .collect();
        assert_eq!(written, [(1, 3, "5 15 25"), (1, 4, "30"), (5, 3, "9")]);
        assert_eq!(styled_pieces(&records), pieces);
        assert!(styled_records(&[]).is_empty());
    }

    #[test]
    fn what_makes_no_sense_is_passed_over() {
        let record = |style, len, check, at: &str| StyledRecord {
            style,
            len,
            check,
            at: at.into(),
        };
        let records = [
            record(Some(0), Some(1), Some(7), "1"),
            record(Some(6), Some(1), Some(7), "1"),
            record(None, Some(1), Some(7), "1"),
            record(Some(1), Some(0), Some(7), "1"),
            record(Some(1), None, Some(7), "1"),
            record(Some(1), Some(2), None, "1"),
            record(Some(1), Some(2), Some(7), "4 x 5"),
            record(Some(2), Some(2), Some(7), "8 18446744073709551615 1"),
            record(Some(3), Some(2), Some(7), ""),
        ];
        assert_eq!(styled_pieces(&records), [piece(0, 4, 2), piece(1, 8, 2)]);
    }

    #[test]
    fn no_more_are_kept_than_the_limit() {
        let many: Vec<_> = (0..=MAX_KEPT_STYLED as u64)
            .map(|n| piece(0, n * 2, 1))
            .collect();
        let records = styled_records(&many);
        let kept = styled_pieces(&records);
        assert_eq!(kept, many[..MAX_KEPT_STYLED]);
        let twice = [records.clone(), records].concat();
        assert_eq!(styled_pieces(&twice).len(), MAX_KEPT_STYLED);
    }

    #[test]
    fn a_record_is_cut_between_two_pieces() {
        let record = StyledRecord {
            at: "10 200 3000".into(),
            ..StyledRecord::default()
        };
        let cut = |bytes| {
            let mut record = record.clone();
            record
                .cut_to(RECORD_BYTES + bytes)
                .map(|size| (size - RECORD_BYTES, record.at))
        };
        assert_eq!(cut(11), Some((11, "10 200 3000".into())));
        assert_eq!(cut(10), Some((6, "10 200".into())));
        assert_eq!(cut(6), Some((6, "10 200".into())));
        assert_eq!(cut(5), Some((2, "10".into())));
        assert_eq!(cut(1), None);
        assert_eq!(record.clone().cut_to(RECORD_BYTES - 1), None);
    }

    #[test]
    fn the_check_tells_texts_apart() {
        let check = |text: &[u8]| StyledPiece::check_of(text, &[]);
        assert_eq!(check(b""), 0x811C_9DC5);
        assert_eq!(check(b"foobar"), 0xBF9C_F968, "FNV-1a's own test vector");
        assert_ne!(check(b"token"), check(b"Token"));
    }
}
