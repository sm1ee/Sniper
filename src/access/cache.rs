//! Whether a cache in front of the app gives an account's page away. Some keep
//! what looks like a file, and some a whole folder. IF the app reads
//! `/me;x.css` as `/me`, one link makes the cache keep the page of whoever
//! follows it, and anybody can read it there.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use tokio::sync::Mutex as AsyncMutex;
use uuid::Uuid;

use super::{
    around::RULE,
    is_kept,
    plan::Endpoint,
    random_name,
    verdict::{judge, Verdict},
    AccessAnswer, Run, Sent,
};
use crate::{
    model::{EditableRequest, HeaderRecord, MessageRecord, TransactionRecord},
    scanner::percent_decode,
    session::SessionContext,
    sign_ins::{place_of, put_as},
};

/// What stands between the path and the name of a file that is not there. An app
/// can end the path at each of these, where a cache reads on.
const ENDINGS: [&str; 7] = ["/", ";", "%3b", "%0a", "%00", "%23", "%3f"];

/// A form of an address that the app can read as the plain one.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Form {
    Ending(&'static str),
    /// Out of this folder, which a cache keeps.
    Folder(String),
}

impl Form {
    fn address(&self, path: &str, name: &str) -> String {
        let (path, query) = match path.split_once('?') {
            Some((path, query)) => (path, Some(query)),
            None => (path, None),
        };
        let asks = |query: &str| format!("?{query}");
        match self {
            Self::Ending(ending) => {
                let path = match *ending {
                    "/" => path.trim_end_matches('/'),
                    _ => path,
                };
                let query = query.map(asks).unwrap_or_default();
                format!("{path}{ending}{name}.css{query}")
            }
            Self::Folder(folder) => {
                let query = query.map(|query| format!("{query}&")).unwrap_or_default();
                let path = path.trim_start_matches('/');
                format!("/{folder}/%2f..%2f{path}?{query}{name}")
            }
        }
    }
}

/// The hosts whose captured answers show a cache, and a folder that it keeps.
#[derive(Debug, Default)]
pub(crate) struct Caches(HashMap<String, Option<String>>);

fn first_part(path: &str) -> &str {
    let path = path.split('?').next().unwrap_or_default();
    path.trim_start_matches('/').split('/').next().unwrap_or("")
}

/// Whether an answer says that a cache stands before the app, and whether it came
/// out of it.
pub(crate) fn shows_a_cache(answer: &MessageRecord) -> (bool, bool) {
    let (mut is_there, mut is_kept) = (false, false);
    for header in &answer.headers {
        let hit = match header.name.eq_ignore_ascii_case("age") {
            true => Some(header.value.trim().parse::<u64>().is_ok_and(|age| age > 0)),
            false => says_a_hit(header),
        };
        is_there |= hit.is_some();
        is_kept |= hit == Some(true);
    }
    (is_there, is_kept)
}

/// Whether a cache says that it had the answer, or that it asked the app.
fn says_a_hit(header: &HeaderRecord) -> Option<bool> {
    let value = header.value.to_ascii_lowercase();
    match &*header.name.to_ascii_lowercase() {
        "x-cache" | "x-cache-status" | "cf-cache-status" | "x-proxy-cache" | "x-vercel-cache" => {
            Some(value.contains("hit") || matches!(value.trim(), "stale" | "updating"))
        }
        "cache-status" => Some(value.contains("hit")),
        _ => None,
    }
}

/// Why an answer can be an old one, so that what it lacks says nothing.
pub(crate) fn out_of_a_cache(answer: &MessageRecord) -> Option<&'static str> {
    let asked_the_app = answer.headers.iter().any(|it| says_a_hit(it).is_some());
    match shows_a_cache(answer).1 {
        true => Some("The look came from a cache"),
        // `Age: 0` is that of a copy too that is not a second old.
        false if asked_the_app => None,
        false => may_be_kept(answer).then_some("The look can come from a cache"),
    }
}

/// Whether a cache that says nothing of itself may give an answer to the next
/// one: for how long, and to more than one browser.
fn may_be_kept(answer: &MessageRecord) -> bool {
    let headers = answer.headers.iter();
    let headers = headers.filter(|it| it.name.eq_ignore_ascii_case("cache-control"));
    let all: Vec<_> = headers.map(|it| it.value.to_ascii_lowercase()).collect();
    let words = || all.iter().flat_map(|it| it.split(',')).map(str::trim);
    let mut never = words().map(|it| it.split('=').next().unwrap_or_default());
    let age = |name: &str| {
        let mut ages = words().filter_map(|it| it.split_once('='));
        let age = ages.find(|(it, _)| *it == name)?.1;
        age.trim_matches('"').parse::<u64>().ok()
    };
    !never.any(|it| matches!(it, "no-store" | "no-cache" | "private"))
        && age("s-maxage")
            .or_else(|| age("max-age"))
            .is_some_and(|age| age > 0)
}

impl Caches {
    pub(crate) async fn of(session: &SessionContext, places: &[String]) -> Self {
        let read = |record: &TransactionRecord| {
            // What a check asked for is no sign of what the site keeps.
            let answer = record.response.as_ref().filter(|_| !record.is_a_guess())?;
            let (is_there, is_kept) = shows_a_cache(answer);
            let place = is_there.then(|| place_of(record).ok())??;
            let path = record.path.split('?').next().unwrap_or_default();
            let last = path.rsplit('/').next().unwrap_or_default();
            let folder = first_part(path);
            let is_below = is_kept && path.len() > folder.len() + 2;
            // A file can be there for its ending alone.
            let folder = is_below.then(|| (!last.contains('.'), folder.to_string()));
            places.contains(&place).then_some((place, folder))
        };
        let ids: Vec<_> = session.store.ids().await.into_iter().map(Some).collect();
        let mut counts: HashMap<String, HashMap<(bool, String), usize>> = HashMap::new();
        let found = session.store.read_without_bodies(&ids, read).await;
        for (place, folder) in found.into_iter().flatten() {
            let folders = counts.entry(place).or_default();
            if let Some(folder) = folder {
                *folders.entry(folder).or_default() += 1;
            }
        }
        let most = |folders: HashMap<(bool, String), usize>| {
            let folders = folders.into_iter();
            let most = folders.max_by_key(|((is_no_file, name), count)| {
                (*is_no_file, *count, std::cmp::Reverse(name.clone()))
            });
            most.map(|((_, name), _)| name)
        };
        let counts = counts.into_iter();
        Self(counts.map(|(place, it)| (place, most(it))).collect())
    }

    /// The forms to ask an endpoint in: none where nothing shows a cache.
    fn forms(&self, endpoint: &Endpoint) -> Vec<Form> {
        let Some(folder) = self.0.get(&endpoint.place) else {
            return Vec::new();
        };
        let path = &endpoint.asks.path;
        if endpoint.asks.method != "GET" || !path.starts_with('/') {
            return Vec::new();
        }
        let folder = folder.iter().filter(|it| *it != first_part(path));
        let folder = folder.cloned().map(Form::Folder);
        ENDINGS
            .map(Form::Ending)
            .into_iter()
            .chain(folder)
            .collect()
    }

    /// The most requests that an endpoint takes: two in each form, and one that
    /// shows that it was the cache.
    pub(crate) fn sends(&self, endpoint: &Endpoint) -> usize {
        match self.forms(endpoint).len() {
            0 => 0,
            forms => 2 * forms + 1,
        }
    }
}

// ── The run ──

/// The forms that brought the account's page or may have, by the place and the
/// first part of the path. None until an endpoint there was asked in all of them.
#[derive(Default)]
pub(super) struct Learned(Mutex<HashMap<(String, String), Arc<AsyncMutex<Option<Vec<Form>>>>>>);

/// The owner's answers at the plain address.
pub(super) type Own = Arc<(TransactionRecord, TransactionRecord)>;

const NO_FORM: &str = "No form of the address brings the page";
const OPEN: &str = "Open to anybody under this form";
const NO_SIGN: &str = "Nothing shows that it was the cache";

impl Run {
    /// Asks for the owner's page in each form, and then for the same address
    /// signed out. The first endpoint of a part of the path is asked in all of
    /// them, and the others in those that it does not rule out.
    pub(super) async fn ask_the_cache(
        &self,
        endpoint: &Endpoint,
        request: &EditableRequest,
        own: &Own,
    ) -> Option<AccessAnswer> {
        let forms = self.caches.as_ref()?.forms(endpoint);
        let part = first_part(&endpoint.asks.path).to_string();
        let part = (endpoint.place.clone(), part);
        let learned = Arc::clone(self.learned.0.lock().unwrap().entry(part).or_default());
        let mut learned = learned.lock().await;
        let forms = learned.clone().unwrap_or(forms);
        if forms.is_empty() && learned.is_some() {
            let part = first_part(&endpoint.asks.path);
            return Some(AccessAnswer {
                why: Some(format!(
                    "Not asked: no form of another address in /{part} brought its page"
                )),
                ..AccessAnswer::default()
            });
        }
        let mut owner = request.clone();
        owner.headers.retain(|it| !asks_for_a_fresh_one(it));
        let mut nobody = owner.clone();
        let (state, place) = (&self.state, &endpoint.place);
        let put = put_as(state, &self.session, &mut nobody, None, place);
        put.await.ok()?;
        let source = endpoint.request;
        let is_unclear = |it: &AccessAnswer| it.verdict == Some(Verdict::Unclear);
        let (mut brought, mut answer) = (Vec::new(), None);
        for form in forms {
            // Whoever knows the address can read the page, so nobody may guess it.
            let address = || form.address(&owner.path, &random_name());
            let at = address();
            let given = self.ask_at(&owner, &at, source, own, false).await;
            if given.status == Some(429) || given.why.as_deref() == Some(RULE) {
                // The rest was not asked, so nothing was learned.
                return Some(given);
            }
            if given.verdict != Some(Verdict::Same) {
                // An answer that says little, or a server that fails, is no word
                // about this form for the others.
                if !is_kept(&given) {
                    brought.push(form);
                }
                if is_unclear(&given) && matches!(given.status, Some(200..=299)) {
                    answer = answer.filter(is_unclear).or(Some(given));
                    continue;
                }
                answer.get_or_insert(AccessAnswer {
                    verdict: Some(Verdict::Refused),
                    why: Some(NO_FORM.to_string()),
                    ..given
                });
                continue;
            }
            brought.push(form.clone());
            let mut got = self.ask_at(&nobody, &at, source, own, true).await;
            if got.verdict == Some(Verdict::Same) {
                let other = self.ask_at(&nobody, &address(), source, own, true).await;
                let (verdict, why) = match other.verdict {
                    _ if is_kept(&other) => (Verdict::Same, format!("Anybody can read it at {at}")),
                    Some(Verdict::Same) => (Verdict::Unclear, OPEN.to_string()),
                    _ => (Verdict::Unclear, NO_SIGN.to_string()),
                };
                (got.verdict, got.why) = (Some(verdict), Some(why));
                answer = Some(got);
                break;
            }
            if is_kept(&got) {
                got.verdict = Some(Verdict::Refused);
            }
            answer = answer.filter(is_unclear).or(Some(got));
        }
        learned.get_or_insert(brought);
        answer
    }

    /// Asks once at another address, and judges the answer by the owner's at the
    /// plain one.
    async fn ask_at(
        &self,
        request: &EditableRequest,
        address: &str,
        source: Uuid,
        own: &Own,
        nobody: bool,
    ) -> AccessAnswer {
        let mut asks = request.clone();
        asks.path = address.to_string();
        self.turn().await;
        let Sent { mut answer, record } = self.send(&asks, source).await;
        if record.as_ref().is_some_and(|it| it.path != asks.path) {
            (answer.verdict, answer.why) = (Some(Verdict::Unclear), Some(RULE.to_string()));
            return answer;
        }
        let (own, path) = (Arc::clone(own), request.path.clone());
        let judging = tokio::task::spawn_blocking(move || {
            let mut record = record?;
            // A page that names its own address is the same page all the same.
            let plain = |path: &str| path.split('?').next().unwrap_or_default().to_string();
            let (path, address) = (plain(&path), plain(&asks.path));
            if let Some(answer) = &mut record.response {
                let body = answer.body_preview.replace(&address, &path);
                answer.body_preview = body.replace(&percent_decode(&address), &path);
            }
            Some(judge(&own.0, &own.1, &record, nobody))
        });
        let judged = judging.await.ok().flatten();
        let (verdict, why) = judged.unwrap_or((Verdict::Unclear, answer.why.take()));
        (answer.verdict, answer.why) = (Some(verdict), why);
        answer
    }
}

/// A cache would ask the app then, and keep nothing.
pub(super) fn asks_for_a_fresh_one(header: &HeaderRecord) -> bool {
    let name = header.name.to_ascii_lowercase();
    matches!(name.as_str(), "cache-control" | "pragma")
}

#[cfg(test)]
#[path = "cache_tests.rs"]
mod tests;
