//! How odd each result of an attack is among the others, so that the one that
//! matters need not be found by eye. The idea is that of Turbo Intruder's
//! anomaly rank: what few answers have in common counts, whatever it is.

use std::{
    collections::HashMap,
    hash::{DefaultHasher, Hash, Hasher},
};

use super::{encode_url_payload, FuzzerAttackResult};
use crate::model::MessageRecord;

/// What a response's head says beside its status.
#[derive(Clone, Debug)]
pub struct ResponseHead {
    media_type: String,
    /// A hash of the names in order; nothing but their being the same is asked.
    names: u64,
    location: Option<String>,
}

impl ResponseHead {
    pub fn of(response: &MessageRecord) -> Self {
        let mut names: Vec<_> = response
            .headers
            .iter()
            .map(|header| header.name.to_ascii_lowercase())
            .collect();
        names.sort_unstable();
        names.dedup();
        let mut hasher = DefaultHasher::new();
        names.hash(&mut hasher);
        let content_type = response.content_type.as_deref().unwrap_or_default();
        let media_type = content_type.split(';').next().unwrap_or_default();
        Self {
            media_type: media_type.trim().to_ascii_lowercase(),
            names: hasher.finish(),
            location: response
                .headers
                .iter()
                .find(|header| header.name.eq_ignore_ascii_case("location"))
                .map(|header| header.value.clone()),
        }
    }
}

/// A number for each result, 0 when at least half of the attack answers as it
/// did. Six things are asked: status or error, type, header names, redirect,
/// size, and a time far from the others. Each adds one for every halving, below
/// a half, of the share of results whose own answer is about as seldom.
///
/// So a value that is another in every response adds nothing: each is as seldom
/// as all the others. A size and a redirect are read without the payload that
/// came back in them, or a longer payload would be odd for its length.
///
/// `heads` has one for each result, `None` where History has no request of it.
pub fn oddness(results: &[FuzzerAttackResult], heads: &[Option<ResponseHead>]) -> Vec<u32> {
    let mut odd = vec![0.0; results.len()];
    // One with a note got no answer; its record holds Sniper's own error page.
    let answered = |at: &usize| results[*at].note.is_none();
    let heads: Vec<(usize, &ResponseHead)> = (0..results.len())
        .filter(answered)
        .filter_map(|at| Some((at, heads.get(at)?.as_ref()?)))
        .collect();

    let outcomes = results.iter().map(|result| {
        let status = result.note.is_none().then_some(result.status);
        (status, result.cut_off.is_some())
    });
    add(&mut odd, &alike(outcomes.enumerate()));
    add(
        &mut odd,
        &alike(heads.iter().map(|(at, head)| (*at, &head.media_type))),
    );
    add(
        &mut odd,
        &alike(heads.iter().map(|(at, head)| (*at, head.names))),
    );
    add(&mut odd, &alike(redirects(results, &heads).into_iter()));
    add(
        &mut odd,
        &alike_sizes(results, (0..results.len()).filter(answered)),
    );
    add(&mut odd, &alike(far_times(results).into_iter()));
    odd.into_iter()
        .map(|points| points.round() as u32)
        .collect()
}

/// Adds what one thing says: `counts` has, by result, how many answered alike.
fn add(odd: &mut [f64], counts: &[(usize, usize)]) {
    let mut sorted: Vec<usize> = counts.iter().map(|(_, count)| *count).collect();
    sorted.sort_unstable();
    for (at, count) in counts {
        // Up to twice as many is as seldom: of three positions that answer each
        // in its own way, the one with a result less is not the odd one. Of
        // sizes close to each other the outer ones have the fewest beside them,
        // and still they are many.
        let as_seldom = sorted
            .partition_point(|other| *other <= 2 * count)
            .max(*count);
        odd[*at] += (counts.len() as f64 / (2 * as_seldom) as f64)
            .log2()
            .max(0.0);
    }
}

/// How many have the same value, for each.
fn alike<T: Eq + Hash>(values: impl Iterator<Item = (usize, T)>) -> Vec<(usize, usize)> {
    let values: Vec<_> = values.collect();
    let mut counts: HashMap<&T, usize> = HashMap::new();
    for (_, value) in &values {
        *counts.entry(value).or_default() += 1;
    }
    values
        .iter()
        .map(|(at, value)| (*at, counts[value]))
        .collect()
}

/// How a payload comes back: as it is, as a URL carries it, as a form's value,
/// in HTML and in JSON.
const SHOWN: [fn(&str) -> String; 5] = [
    str::to_string,
    encode_url_payload,
    |payload| url::form_urlencoded::byte_serialize(payload.as_bytes()).collect(),
    |payload| {
        [
            ("&", "&amp;"),
            ("<", "&lt;"),
            (">", "&gt;"),
            ("\"", "&quot;"),
            ("'", "&#39;"),
        ]
        .iter()
        .fold(payload.to_string(), |text, (from, to)| {
            text.replace(from, to)
        })
    },
    |payload| {
        let quoted = serde_json::Value::from(payload).to_string();
        quoted[1..quoted.len() - 1].to_string()
    },
];

/// A payload, and each of Pitchfork's, which are its lines.
fn parts(payload: &str) -> impl Iterator<Item = &str> {
    let lines = payload
        .split('\n')
        .filter(|line| line.len() < payload.len());
    std::iter::once(payload).chain(lines)
}

/// Where each redirect goes, with `§` in the payload's place.
fn redirects(
    results: &[FuzzerAttackResult],
    heads: &[(usize, &ResponseHead)],
) -> Vec<(usize, String)> {
    let shown = |at: usize| {
        SHOWN[..3]
            .iter()
            .flat_map(move |show| parts(&results[at].payload).map(show))
    };
    let found: Vec<(usize, &str)> = heads
        .iter()
        .filter_map(|(at, head)| Some((*at, head.location.as_deref()?)))
        .collect();
    let mut targets: Vec<(usize, String)> = found
        .iter()
        .map(|(at, location)| {
            // The longest form first: a shorter one may be a part of it.
            let mut forms: Vec<_> = shown(*at).filter(|form| !form.is_empty()).collect();
            forms.sort_by_key(|form| std::cmp::Reverse(form.len()));
            let target = forms.iter().fold(location.to_string(), |target, form| {
                target.replace(form, "§")
            });
            (*at, target)
        })
        .collect();
    // A payload of one letter is in other parts of the address too, so what most
    // redirects say is tried with it.
    let usual = alike(targets.iter().map(|(at, target)| (*at, target)))
        .into_iter()
        .zip(&targets)
        .max_by_key(|((_, count), _)| *count)
        .map(|(_, (_, target))| target.clone())
        .unwrap_or_default();
    for ((at, target), (_, location)) in targets.iter_mut().zip(&found) {
        if *target != usual && shown(*at).any(|form| usual.replace('§', &form) == *location) {
            target.clone_from(&usual);
        }
    }
    targets
}

/// How often a payload may be in a page and its size still be told from it.
const MOST_TIMES_SHOWN: i64 = 8;

/// How many have the same size, for each, once the payload is taken out of it.
/// Where the sizes of one status still differ from response to response, those
/// close to each other are the same.
fn alike_sizes(
    results: &[FuzzerAttackResult],
    answered: impl Iterator<Item = usize>,
) -> Vec<(usize, usize)> {
    let mut groups: HashMap<_, Vec<usize>> = HashMap::new();
    for at in answered {
        let group = (results[at].status, results[at].position);
        groups.entry(group).or_default().push(at);
    }
    let mut sizes = Vec::with_capacity(results.len());
    for group in groups.into_values() {
        // The way it is shown and the number of times that give most of them one
        // size. shortcut: read from some 1,000 of a status, not from all 50,000.
        let sample: Vec<usize> = group
            .iter()
            .copied()
            .step_by(group.len() / 1_000 + 1)
            .collect();
        let size = |at: usize| results[at].response_bytes as i64;
        let shown = |show: fn(&str) -> String, part: usize, at: usize| {
            parts(&results[at].payload)
                .nth(part)
                .map_or(0, |payload| show(payload).len() as i64)
        };
        let most_parts = group.iter().map(|at| parts(&results[*at].payload).count());
        let most_parts = most_parts.max().unwrap_or_default();
        let most_alike = |sizes: &mut dyn Iterator<Item = i64>| {
            alike(sizes.enumerate())
                .iter()
                .map(|(_, count)| *count)
                .max()
        };
        // Among sizes that all differ, fewer than a tenth agree by chance.
        let by_chance = Some(sample.len() / 10);
        let mut most = most_alike(&mut sample.iter().map(|at| size(*at))).max(by_chance);
        let mut way = (SHOWN[0], 0, 0);
        let ways = (0..most_parts).flat_map(|part| SHOWN.map(|show| (show, part)));
        for (show, part) in ways {
            let lengths: Vec<i64> = sample.iter().map(|at| shown(show, part, *at)).collect();
            for times in 1..=MOST_TIMES_SHOWN {
                let without = sample.iter().zip(&lengths);
                let count = most_alike(&mut without.map(|(at, length)| size(*at) - times * length));
                if count > most {
                    (way, most) = ((show, part, times), count);
                }
            }
        }
        let (show, part, times) = way;
        let own: Vec<i64> = group
            .iter()
            .map(|at| size(*at) - times * shown(show, part, *at))
            .collect();
        // Three times how far the nearest quarter is from the middle: none
        // when the sizes repeat, so that one more byte is seen there.
        let middle = nth(own.iter().copied(), 2);
        let near = 3 * nth(own.iter().map(|size| (size - middle).abs()), 4);
        sizes.extend(
            group
                .into_iter()
                .zip(own)
                .map(|(at, size)| (at, size, near)),
        );
    }
    let mut sorted: Vec<i64> = sizes.iter().map(|(_, size, _)| *size).collect();
    sorted.sort_unstable();
    sizes
        .into_iter()
        .map(|(at, size, near)| {
            let below = sorted.partition_point(|other| *other < size - near);
            let to = sorted.partition_point(|other| *other <= size + near);
            (at, to - below)
        })
        .collect()
}

/// The value a `part`th of the way up, 2 being the middle.
fn nth(values: impl Iterator<Item = i64>, part: usize) -> i64 {
    let mut values: Vec<i64> = values.collect();
    values.sort_unstable();
    values.get(values.len() / part).copied().unwrap_or_default()
}

/// Whether each took a time far from the middle one. A time is another in every
/// response, so nothing finer is asked of it.
fn far_times(results: &[FuzzerAttackResult]) -> Vec<(usize, bool)> {
    let times: Vec<(usize, i64)> = results
        .iter()
        .enumerate()
        .filter_map(|(at, result)| Some((at, i64::try_from(result.duration_ms?).ok()?)))
        .collect();
    let middle = nth(times.iter().map(|(_, ms)| *ms), 2);
    let far = |long: i64, short: i64| long > 3 * short + 100;
    times
        .into_iter()
        .map(|(at, ms)| (at, far(ms, middle) || far(middle, ms)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An attack of these payloads, answered with a page of `size` bytes.
    fn attack(payloads: &[String], size: impl Fn(&str) -> usize) -> Vec<FuzzerAttackResult> {
        payloads
            .iter()
            .enumerate()
            .map(|(index, payload)| FuzzerAttackResult {
                index,
                payload: payload.clone(),
                transaction_id: None,
                status: Some(200),
                duration_ms: Some(20 + index as u64 % 40),
                response_bytes: size(payload),
                note: None,
                cut_off: None,
                position: None,
                matched: false,
            })
            .collect()
    }

    /// Payloads of many lengths, a few with what HTML and a URL escape.
    fn payloads(count: usize) -> Vec<String> {
        (0..count)
            .map(|index| {
                let word = ["admin", "<b>", "it's", "a b", "\"x\"", "z"][index % 6];
                format!("{index}{}", word.repeat(index % 7))
            })
            .collect()
    }

    fn head(headers: &[(&str, &str)]) -> Option<ResponseHead> {
        let headers = headers
            .iter()
            .map(|(name, value)| (name.parse().unwrap(), value.parse().unwrap()))
            .collect::<http::HeaderMap>();
        let record = MessageRecord::from_headers_and_body(&headers, b"", 0);
        Some(ResponseHead::of(&record))
    }

    fn odd_ones(odd: &[u32]) -> Vec<usize> {
        (0..odd.len()).filter(|at| odd[*at] > 0).collect()
    }

    #[test]
    fn the_one_that_answers_unlike_the_others_is_odd() {
        let mut results = attack(&payloads(400), |_| 1_000);
        let mut heads = vec![head(&[("Content-Type", "text/html"), ("Date", "a")]); 400];
        assert_eq!(odd_ones(&oddness(&results, &heads)), [] as [usize; 0]);

        results[7].status = Some(500);
        results[31].response_bytes = 1_001;
        heads[90] = head(&[("Content-Type", "application/json"), ("Date", "b")]);
        heads[120] = head(&[
            ("content-type", "text/html"),
            ("date", "a"),
            ("X-Debug", "1"),
        ]);
        results[200].duration_ms = Some(5_000);
        results[300].note = Some("Connection refused".to_string());
        let odd = oddness(&results, &heads);
        assert_eq!(odd_ones(&odd), [7, 31, 90, 120, 200, 300]);
        // Two statuses are seldom, 500 and none; the rest is seldom alone.
        assert_eq!(odd[31], 8);
        assert_eq!((odd[7], odd[300]), (7, 7));
    }

    #[test]
    fn an_answer_that_was_cut_off_is_odd_with_the_status_of_the_others() {
        let mut results = attack(&payloads(400), |_| 1_000);
        results[7].cut_off = Some("end of file".to_string());
        assert_eq!(odd_ones(&oddness(&results, &[])), [7]);
    }

    #[test]
    fn a_payload_in_the_page_does_not_make_every_result_odd() {
        let plain = |payload: &str| 1_000 + 2 * payload.len();
        let in_html = |payload: &str| {
            let escaped = |c: char| match c {
                '<' | '>' => 4,
                '\'' | '&' => 5,
                '"' => 6,
                _ => c.len_utf8(),
            };
            1_000 + 3 * payload.chars().map(escaped).sum::<usize>()
        };
        let in_url = |payload: &str| 1_000 + encode_url_payload(payload).len();
        let in_json = |payload: &str| 40 + serde_json::to_string(payload).unwrap().len();
        let sizes: [&dyn Fn(&str) -> usize; 4] = [&plain, &in_html, &in_url, &in_json];
        for (way, size) in sizes.into_iter().enumerate() {
            let mut results = attack(&payloads(500), size);
            results[44].response_bytes += 1;
            let odd = oddness(&results, &[]);
            assert_eq!(odd_ones(&odd), [44], "way {way}");
        }

        // Sniper puts a payload in each position, and only one is on the page.
        let mut results = attack(&payloads(300), |_| 0);
        for (at, result) in results.iter_mut().enumerate() {
            result.position = Some(at % 3);
            result.response_bytes = 900 + (at % 3) * 10;
            if at % 3 == 1 {
                result.response_bytes += result.payload.len();
            }
        }
        results[10].response_bytes += 7;
        assert_eq!(odd_ones(&oddness(&results, &[])), [10]);

        // Of Pitchfork's payloads the page shows the first.
        let mut results = attack(&payloads(300), |payload| 1_000 + payload.len());
        for (at, result) in results.iter_mut().enumerate() {
            result.payload += &format!("\n{}", "p".repeat(at * 7 % 12));
        }
        results[10].response_bytes += 7;
        assert_eq!(odd_ones(&oddness(&results, &[])), [10]);
    }

    #[test]
    fn what_is_another_in_every_response_says_nothing() {
        // A size of its own for each, and one far from all of them.
        let mut results = attack(&payloads(400), |_| 0);
        for (at, result) in results.iter_mut().enumerate() {
            result.response_bytes = 5_000 + at * 7919 % 1_009;
        }
        assert_eq!(odd_ones(&oddness(&results, &[])), [] as [usize; 0]);
        results[12].response_bytes = 90_000;
        assert_eq!(odd_ones(&oddness(&results, &[])), [12]);

        // A few bytes more or less, as a number of its own on the page gives.
        for (at, result) in results.iter_mut().enumerate() {
            result.response_bytes = 5_000 + at * 7919 % 6;
        }
        results[12].response_bytes = 5_100;
        assert_eq!(odd_ones(&oddness(&results, &[])), [12]);
    }

    #[test]
    fn a_redirect_is_read_without_the_payload() {
        let words = [
            "admin", "a", "log", "/x y", "id", "in", "n", "zz", "7", "/etc",
        ];
        let words: Vec<String> = words.iter().map(|word| word.to_string()).collect();
        let results = attack(&words, |_| 0);
        let encoded = SHOWN[2];
        let to = |at: usize| format!("/login?next={}", encoded(&words[at]));
        let mut heads: Vec<_> = (0..10).map(|at| head(&[("Location", &to(at))])).collect();
        assert_eq!(odd_ones(&oddness(&results, &heads)), [] as [usize; 0]);
        heads[4] = head(&[("Location", "/home")]);
        assert_eq!(odd_ones(&oddness(&results, &heads)), [4]);
    }

    #[test]
    fn a_small_or_empty_attack_has_a_number_for_each() {
        assert_eq!(oddness(&[], &[]), [] as [u32; 0]);
        let results = attack(&payloads(2), |payload| payload.len());
        assert_eq!(oddness(&results, &[None, None]), [0, 0]);
    }
}
