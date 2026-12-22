//! Finds what signs a session in inside a text that an agent is about to read.

use std::{collections::HashSet, ops::Range};

use aho_corasick::AhoCorasick;

/// Where a text was cut.
pub const CUT: char = '…';
/// A shorter value is a word that a text can have for another reason.
const SHORTEST: usize = 16;
/// As much of a value beside a cut tells that it is a part of it.
const SHORTEST_PART: usize = 8;

/// A text to look for many values in: a session can have a new cookie in every
/// response, so a value that is not here has to be told quickly.
pub struct Text<'a> {
    text: &'a str,
    /// Every eight bytes in a row.
    runs: HashSet<[u8; SHORTEST_PART]>,
    /// What lies between the cuts.
    pieces: Vec<Range<usize>>,
    /// The first and the last eight bytes of each piece that a cut touches, by
    /// `ends`: the piece, and whether it is its beginning.
    edges: AhoCorasick,
    ends: Vec<(usize, bool)>,
}

impl<'a> Text<'a> {
    pub fn new(text: &'a str) -> Result<Self, aho_corasick::BuildError> {
        let bytes = text.as_bytes();
        let runs = bytes.windows(SHORTEST_PART);
        let mut pieces = Vec::new();
        let mut from = 0;
        for (at, cut) in text.match_indices(CUT) {
            pieces.push(from..at);
            from = at + cut.len();
        }
        pieces.push(from..text.len());
        let (mut ends, mut edges) = (Vec::new(), Vec::new());
        for (index, piece) in pieces.iter().enumerate() {
            if piece.len() < SHORTEST_PART {
                continue;
            }
            if index > 0 {
                ends.push((index, true));
                edges.push(&bytes[piece.start..piece.start + SHORTEST_PART]);
            }
            if index + 1 < pieces.len() {
                ends.push((index, false));
                edges.push(&bytes[piece.end - SHORTEST_PART..piece.end]);
            }
        }
        Ok(Self {
            text,
            runs: runs.map(|run| run.try_into().expect("eight")).collect(),
            edges: AhoCorasick::new(edges)?,
            pieces,
            ends,
        })
    }

    /// Where a value is, whole or as far as a cut left it.
    pub fn find(&self, value: &str) -> Vec<Range<usize>> {
        let mut found = Vec::new();
        if value.len() < SHORTEST {
            return found;
        }
        let bytes = value.as_bytes();
        let has = |run: &[u8]| self.runs.contains(run);
        if has(&bytes[..SHORTEST_PART]) && has(&bytes[value.len() - SHORTEST_PART..]) {
            let whole = self.text.match_indices(value);
            found.extend(whole.map(|(at, value)| at..at + value.len()));
        }
        if self.ends.is_empty() {
            return found;
        }
        for edge in self.edges.find_overlapping_iter(bytes) {
            let (index, begins) = self.ends[edge.pattern().as_usize()];
            let piece = self.pieces[index].clone();
            let shown = &self.text.as_bytes()[piece.clone()];
            // The value goes on to the left of a cut at the beginning of the
            // piece, and to the right of one at its end.
            let (rest, place) = if begins {
                let rest = &bytes[edge.start()..];
                (rest, piece.start..piece.end.min(piece.start + rest.len()))
            } else {
                let rest = &bytes[..edge.end()];
                (
                    rest,
                    piece.start.max(piece.end.saturating_sub(rest.len()))..piece.end,
                )
            };
            let cut_on_both_sides = index > 0 && index + 1 < self.pieces.len();
            let is_part = match begins {
                true => shown.starts_with(rest) || cut_on_both_sides && rest.starts_with(shown),
                false => shown.ends_with(rest) || cut_on_both_sides && rest.ends_with(shown),
            };
            if is_part {
                found.push(place);
            }
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_is_found_whole_and_where_a_cut_goes_through_it() {
        for (text, there) in [
            ("a 0123456789abcdefghij b", &["0123456789abcdefghij"][..]),
            // Cut before its end, after its beginning, and on both sides.
            ("id=0123456789abc… b", &["0123456789abc"]),
            ("…89abcdefghij\" b", &["89abcdefghij"]),
            ("a …3456789abcd… b", &["3456789abcd"]),
            ("…abcdefghij 0123456789…", &["abcdefghij", "0123456789"]),
            // Not a part of it, or too little to tell.
            ("a 0123456789abc b", &[]),
            ("a 0123456789abc b… c", &[]),
            ("id=0123… b", &[]),
            ("…3456789abcd b", &[]),
            ("a … b", &[]),
            ("", &[]),
        ] {
            let mut found = Text::new(text).unwrap().find("0123456789abcdefghij");
            found.sort_by_key(|place| place.start);
            found.dedup();
            let found: Vec<_> = found.into_iter().map(|place| &text[place]).collect();
            assert_eq!(found, there, "{text}");
        }
        // A short value is a word like any other.
        assert!(Text::new("a dark b").unwrap().find("dark").is_empty());
        // Letters of more than one byte, beside a cut and in the value.
        let text = "키 비밀번호가나다라마… 끝";
        let found = Text::new(text).unwrap().find("비밀번호가나다라마바사");
        assert_eq!(found, ["키 ".len().."키 비밀번호가나다라마".len()]);
    }
}
