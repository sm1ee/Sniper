//! What a body has of the words that rules look for first. Most rules can find nothing
//! without one of a few words, and most bodies have none of them. Each rule went over
//! the whole body for its own, which was a third of the scan of a page: here one pass
//! finds them all, and each rule asks for its own. A word says where a rule has to look,
//! and never what it finds there.

use std::{cell::OnceCell, ops::Range, sync::LazyLock};

use aho_corasick::{AhoCorasick, AhoCorasickKind};

use super::{credentials, debug_pages, failures, served, signed, source_code};

/// Whose words, in the order of `LISTS`.
#[derive(Clone, Copy)]
pub(super) enum Of {
    Secrets,
    SecretsInAnyCase,
    AwsKeys,
    Credentials,
    PasswordNames,
    SignedLinks,
    Failures,
    Traces,
    PhpErrors,
    DebugPages,
    Info,
    DataFiles,
    SourceCode,
    Developers,
}

/// How much of a word is searched: the rest is compared where that stands. A table
/// of whole words has 2.6 MB, for as long as Sniper runs.
const BEGINS: usize = 6;

struct Lists {
    search: AhoCorasick,
    /// Each word, and whether it counts in any case.
    words: Vec<(String, bool)>,
    of: Vec<Range<usize>>,
}

static LISTS: LazyLock<Lists> = LazyLock::new(|| {
    let secrets = &*super::SENSITIVE_PREFILTER;
    let owned = |words: &[&str]| words.iter().map(|it| it.to_string()).collect();
    let all: [(Vec<String>, bool); 14] = [
        (secrets.exact.0.clone(), false),
        (secrets.folded.0.clone(), true),
        (owned(&["AKIA", "ASIA"]), false),
        (owned(credentials::SIGNS), false),
        (owned(credentials::PASSWORD_NAMES), true),
        (owned(signed::SIGNS), false),
        (failures::texts().flat_map(around_a_blank).collect(), false),
        (
            super::near_a_trace().flat_map(around_a_blank).collect(),
            false,
        ),
        (owned(super::PHP_ERRORS), false),
        (
            debug_pages::of_a_fine_page().map(str::to_string).collect(),
            false,
        ),
        (owned(super::INFO_MARKERS), true),
        (owned(super::DATA_FILES), false),
        (owned(source_code::SIGNS), true),
        (
            served::near_developers().map(str::to_string).collect(),
            false,
        ),
    ];
    let (mut words, mut of) = (Vec::new(), Vec::new());
    for (list, in_any_case) in all {
        let from = words.len();
        words.extend(list.into_iter().map(|it| (it, in_any_case)));
        of.push(from..words.len());
    }
    let search = AhoCorasick::builder()
        .ascii_case_insensitive(true)
        .kind(Some(AhoCorasickKind::DFA))
        .build(
            words
                .iter()
                .map(|it| &it.0.as_bytes()[..it.0.len().min(BEGINS)]),
        )
        .expect("valid words");
    Lists { search, words, of }
});

/// What a body has where one of these texts stands once `around_the_page` has made
/// the page blank: a blank at the end of the text can be the first of the page, and
/// those before it the last, which take the place of a `>`.
fn around_a_blank(text: &str) -> Vec<String> {
    let text = text.trim_end();
    let words = text.trim_start();
    let blanks = 0..text.len() - words.len();
    let behind = blanks.map(|own| format!(">{}{words}", " ".repeat(own)));
    behind.chain([text.to_string()]).collect()
}

/// The words in one body, which is searched when the first rule asks.
pub(super) struct FirstWords<'a> {
    body: &'a str,
    seen: OnceCell<Vec<bool>>,
}

impl<'a> FirstWords<'a> {
    pub(super) fn new(body: &'a str) -> Self {
        let seen = OnceCell::new();
        Self { body, seen }
    }

    /// Which of these words the body has, in the order of their list.
    pub(super) fn which(&self, of: Of) -> &[bool] {
        let Lists {
            search,
            words,
            of: lists,
        } = &*LISTS;
        let seen = self.seen.get_or_init(|| {
            let mut seen = vec![false; words.len()];
            for m in search.find_overlapping_iter(self.body) {
                let seen = &mut seen[m.pattern()];
                if !*seen {
                    let (word, in_any_case) = &words[m.pattern()];
                    let here = self.body.as_bytes()[m.start()..].get(..word.len());
                    *seen = here.is_some_and(|it| match in_any_case {
                        true => it.eq_ignore_ascii_case(word.as_bytes()),
                        false => it == word.as_bytes(),
                    });
                }
            }
            seen
        });
        &seen[lists[of as usize].clone()]
    }

    pub(super) fn has(&self, of: Of) -> bool {
        self.which(of).contains(&true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_pass_finds_each_word_that_a_body_has() {
        let swapped = |it: &str| -> String {
            let swap = |it: char| match it.is_ascii_uppercase() {
                true => it.to_ascii_lowercase(),
                false => it.to_ascii_uppercase(),
            };
            it.chars().map(swap).collect()
        };
        let words = LISTS.words.iter().map(|(word, _)| word.as_str());
        let mut bodies: Vec<_> = words.map(|it| format!("é{it}é")).collect();
        bodies.push(bodies.concat());
        bodies.push(String::new());
        for body in bodies.iter().flat_map(|it| [it.clone(), swapped(it)]) {
            let found = FirstWords::new(&body);
            found.has(Of::Secrets);
            let lower = body.to_ascii_lowercase();
            for ((word, in_any_case), seen) in
                LISTS.words.iter().zip(&found.seen.into_inner().unwrap())
            {
                let has = match in_any_case {
                    true => lower.contains(&word.to_ascii_lowercase()),
                    false => body.contains(word),
                };
                assert_eq!(*seen, has, "{word:?} in {body:?}");
            }
        }
    }

    /// The rules for errors read a page with all blank but what is around it.
    #[test]
    fn a_text_that_ends_at_a_blanked_page_counts() {
        let texts = failures::texts().map(|it| (it, Of::Failures));
        for (text, of) in texts.chain(super::super::near_a_trace().map(|it| (it, Of::Traces))) {
            let (left, right) = (text.trim_start(), text.trim_end());
            let page = "<!doctype html><html><p>Hello</p></html>";
            let mut bodies = vec![
                format!("An error: {right}{page}"),
                format!("<html><!-- An error: {right}--><p>Hello</p></html>"),
            ];
            let own = 0..=text.len() - left.len();
            bodies.extend(own.map(|own| format!("{page}{}{left} and more", " ".repeat(own))));
            for body in bodies {
                let record = failures::tests::record(200, "/", "text/html", &body);
                let around = failures::around_the_page(record.response.as_ref().unwrap());
                let is_there = around.is_some_and(|it| it.contains(text));
                assert!(is_there, "{text:?} beside the page: {body}");
                assert!(FirstWords::new(&body).has(of), "{text:?} in {body}");
            }
        }
    }
}
