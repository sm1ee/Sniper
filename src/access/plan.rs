//! Which of the chosen requests go out again, and what is left out and why.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    sync::LazyLock,
};

use chrono::{DateTime, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{cache::Caches, has_random_name};
use crate::{
    graphql::{self, Kind},
    model::{EditableRequest, HeaderRecord, TrafficKind, TransactionRecord, INPUTS_NOTE},
    scanner::percent_decode,
    scope::is_host_in_scope,
    service_map::{path_group, request_kind},
    service_map_auth::{has_key_in_url, names_a_session},
    session::SessionContext,
    sign_ins::{may_sign_in, place_of, SignIns, Taken},
};

/// Why a request does not go out again.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeftOut {
    /// Another request stands for its endpoint.
    Duplicate,
    /// Neither GET nor HEAD, and no GraphQL query.
    Method,
    /// A WebSocket or a tunnel.
    WebSocket,
    StaticFile,
    /// It would end the sign-in that the rest needs.
    SignsOut,
    /// GraphQL that has a mutation in it.
    Mutation,
    /// GraphQL by POST with a hash for its text: nothing tells what it does.
    NoText,
    /// Nothing in it signs in, so it goes out as it did for anybody.
    NoSignIn,
    /// The URL has a key, or a code that works once.
    KeyInUrl,
    OutOfScope,
    /// The Fuzzer, a scan or a check made it up, it got nothing, and it was not
    /// chosen by itself.
    Guess,
    /// None of the chosen accounts can be asked there but its own.
    NoOtherAccount,
    /// It is no longer in History.
    Gone,
}

impl LeftOut {
    pub fn words(self) -> &'static str {
        match self {
            Self::Duplicate => "duplicates",
            Self::Method => "not GET or HEAD",
            Self::WebSocket => "WebSocket or CONNECT",
            Self::StaticFile => "static files",
            Self::SignsOut => "signing out",
            Self::Mutation => "GraphQL mutations",
            Self::NoText => "GraphQL without its text",
            Self::NoSignIn => "without a sign-in",
            Self::KeyInUrl => "with a key in the URL",
            Self::OutOfScope => "outside Scope",
            Self::Guess => "guessed by Sniper",
            Self::NoOtherAccount => "without another account",
            Self::Gone => "no longer in HTTP",
        }
    }
}

/// `40 duplicates, 12 static files`, the most first.
pub fn told(left_out: &BTreeMap<LeftOut, usize>) -> String {
    let mut counts: Vec<_> = left_out.iter().collect();
    counts.sort_by_key(|(_, count)| std::cmp::Reverse(**count));
    let counts = counts.iter().map(|(why, count)| match why.words() {
        words if **count == 1 => format!("1 {}", words.trim_end_matches('s')),
        words => format!("{count} {words}"),
    });
    counts.collect::<Vec<_>>().join(", ")
}

/// One endpoint, and the request that stands for it.
#[derive(Clone, Debug)]
pub(crate) struct Endpoint {
    pub request: Uuid,
    pub number: u64,
    /// The request without its body.
    pub asks: EditableRequest,
    /// `query GetOrder`: what of GraphQL it asks for.
    pub operation: Option<String>,
    /// `scheme://host[:port]`, as a sign-in is saved for one.
    pub place: String,
    /// The saved sign-in it carries.
    pub owner: Option<String>,
    /// The one whose newest values it gets, by `SignIns::id`.
    pub who: Option<Uuid>,
    /// The others that are saved for its place.
    pub others: Vec<String>,
    /// Those by `SignIns::id`: a name can be of another account while it runs.
    pub ids: HashMap<String, Uuid>,
}

#[derive(Debug, Default)]
pub(crate) struct Plan {
    pub chosen: usize,
    pub left_out: BTreeMap<LeftOut, usize>,
    pub endpoints: Vec<Endpoint>,
    /// The caches before their hosts, if it was asked for them.
    pub caches: Caches,
}

impl Plan {
    pub(crate) async fn of(session: &SessionContext, sign_ins: &SignIns, ids: &[Uuid]) -> Self {
        let ids: Vec<_> = ids.iter().collect::<BTreeSet<_>>().into_iter().collect();
        let ids: Vec<_> = ids.into_iter().map(|id| Some(*id)).collect();
        let (include, exclude) = session.runtime.scope_lists().await;
        let in_scope = |host: &str| is_host_in_scope(host, &include, &exclude);
        // Somebody pointed at the only one there is. Nothing else tells that from
        // the rows of a host.
        let is_chosen = ids.len() == 1;
        let read = |record: &TransactionRecord| Some(Candidate::of(record, &in_scope, is_chosen));
        let read = session.store.read_without_bodies(&ids, read).await;
        let mut plan = Self {
            chosen: ids.len(),
            ..Self::default()
        };
        // Each account's own: a request of the one that is asked for says
        // nothing of what it gets of another's.
        let mut best: HashMap<(Key, Option<String>), Candidate> = HashMap::new();
        let taken = Taken::of(&session.store);
        for candidate in read {
            let out = match candidate.unwrap_or(Err(LeftOut::Gone)) {
                Err(why) => why,
                Ok(mut new) => {
                    let Endpoint { asks, place, .. } = &new.endpoint;
                    let who = sign_ins
                        .goes_on_as(asks, place, new.only_reads, &taken)
                        .await;
                    let owner = sign_ins.owner(&asks.headers, place);
                    new.endpoint.who = who.and_then(|name| sign_ins.id(&name, place));
                    new.endpoint.owner = owner;
                    let had = best.entry((new.key.clone(), new.endpoint.owner.clone()));
                    match had {
                        std::collections::hash_map::Entry::Vacant(free) => {
                            free.insert(new);
                            continue;
                        }
                        std::collections::hash_map::Entry::Occupied(mut had) => {
                            if new.rank > had.get().rank {
                                had.insert(new);
                            }
                        }
                    }
                    LeftOut::Duplicate
                }
            };
            *plan.left_out.entry(out).or_default() += 1;
        }
        // What Sniper sent as another account is no request of that account's.
        let sent_by_sniper = |it: &Candidate| !it.rank.1;
        let walked = best.values().filter(|it| !sent_by_sniper(it));
        let walked: HashSet<_> = walked.map(|it| it.key.clone()).collect();
        let found = best.len();
        best.retain(|_, it| !sent_by_sniper(it) || !walked.contains(&it.key));
        if best.len() < found {
            *plan.left_out.entry(LeftOut::Duplicate).or_default() += found - best.len();
        }
        let mut saved: HashMap<String, Vec<String>> = HashMap::new();
        for Candidate { mut endpoint, .. } in best.into_values() {
            let place = &endpoint.place;
            let names = saved.entry(place.clone());
            let names = names.or_insert_with(|| sign_ins.names_for(place)).iter();
            let names = names.filter(|name| Some(*name) != endpoint.owner.as_ref());
            endpoint.others = names.cloned().collect();
            let id = |name: &String| Some((name.clone(), sign_ins.id(name, place)?));
            endpoint.ids = endpoint.others.iter().filter_map(id).collect();
            plan.endpoints.push(endpoint);
        }
        plan.endpoints.sort_by_key(|it| (it.number, it.request));
        plan
    }

    /// Keeps the accounts that were asked for, and the endpoints where somebody
    /// is asked. The error names one that is saved for none of the hosts.
    pub(crate) fn only(
        &mut self,
        accounts: &[String],
        signed_out: bool,
        sign_ins: &SignIns,
    ) -> Result<(), String> {
        for name in accounts {
            // Says that there is no such name, or where it was saved for.
            let fits = |at: &Endpoint| {
                at.owner.as_ref() == Some(name) || at.others.iter().any(|other| other == name)
            };
            if !self.endpoints.iter().any(fits) {
                if let Some(first) = self.endpoints.first() {
                    sign_ins.headers(name, &first.place)?;
                }
            }
        }
        for endpoint in &mut self.endpoints {
            endpoint.others.retain(|name| accounts.contains(name));
        }
        // With nobody chosen it is the dialog that counts, before a choice.
        if !signed_out && !accounts.is_empty() {
            let found = self.endpoints.len();
            self.endpoints.retain(|it| !it.others.is_empty());
            let alone = found - self.endpoints.len();
            if alone > 0 {
                self.left_out.insert(LeftOut::NoOtherAccount, alone);
            }
        }
        Ok(())
    }

    /// The requests that go out, as whom, and how often through a cache.
    pub(crate) fn reads(&self) -> serde_json::Value {
        let each = |it: &Endpoint| {
            serde_json::json!([it.request, it.owner, it.others, self.caches.sends(it)])
        };
        self.endpoints.iter().map(each).collect()
    }

    /// How many requests go out, if each is answered: the owner's twice. Without
    /// those through a cache.
    pub(crate) fn sends(&self, signed_out: bool) -> usize {
        let each = |it: &Endpoint| 2 + it.others.len() + usize::from(signed_out);
        self.endpoints.iter().map(each).sum()
    }

    /// The most requests that go out through a cache.
    pub(crate) fn sends_through_cache(&self) -> usize {
        let sends = self.endpoints.iter().map(|it| self.caches.sends(it));
        sends.sum()
    }

    pub(crate) fn places(&self) -> Vec<String> {
        let places: BTreeSet<_> = self.endpoints.iter().map(|it| &it.place).collect();
        places.into_iter().cloned().collect()
    }

    /// The sign-ins that can be asked for.
    pub(crate) fn accounts(&self) -> Vec<String> {
        let names: BTreeSet<_> = self.endpoints.iter().flat_map(|it| &it.others).collect();
        names.into_iter().cloned().collect()
    }
}

/// What a value of the query chooses, where it is a page or an operation: one
/// path can serve all of a site, and all of GraphQL.
// shortcut: the usual names only, add one when its pages count as duplicates.
fn choice(name: &str, value: &str) -> Option<String> {
    static LITERALS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#""(?:[^"\\]|\\.)*"|\b\d[\w.]*|[\s,]+"#).expect("a valid pattern")
    });
    match &*name.to_ascii_lowercase() {
        "operationname" => Some(value.to_string()),
        "query" if value.contains('{') => Some(LITERALS.replace_all(value, "").into_owned()),
        "act" | "action" | "cmd" | "do" | "method" | "mode" | "module" | "op" | "operation"
        | "option" | "r" | "route" | "task" | "view" => {
            // An id in it is one of many, as in a path.
            Some(path_group(value).unwrap_or_else(|| value.to_string()))
        }
        _ => None,
    }
}

/// The place, the path without its ids, and the names in the query.
type Key = (String, String, Vec<String>);

struct Candidate {
    key: Key,
    /// Which one stands for its endpoint: an answer to HEAD has no body, what
    /// Sniper sent may be altered, and with one that got nothing nothing can be
    /// said: the newest of the rest it is.
    rank: (bool, bool, bool, DateTime<Utc>, u64),
    only_reads: bool,
    endpoint: Endpoint,
}

impl Candidate {
    fn of(
        record: &TransactionRecord,
        in_scope: impl Fn(&str) -> bool,
        is_chosen: bool,
    ) -> Result<Self, LeftOut> {
        let upgrades = |status: Option<u16>| status == Some(101);
        let scheme = record.scheme.to_ascii_lowercase();
        if !matches!(record.kind, TrafficKind::Http)
            || record.method.eq_ignore_ascii_case("CONNECT")
            || scheme.starts_with("ws")
            || upgrades(record.status)
            || record.request.header_value("upgrade").is_some()
        {
            return Err(LeftOut::WebSocket);
        }
        // A row of an older version has no operations, but may have the text of
        // them in its URL.
        let is_read = matches!(record.method.as_str(), "GET" | "HEAD");
        let in_url = || graphql::of(&record.path, "").filter(|_| is_read);
        let graphql = record.graphql.clone().or_else(in_url);
        match graphql.as_ref().map(|it| it.does) {
            Some(Kind::Mutation) => return Err(LeftOut::Mutation),
            // GraphQL allows no mutation by GET, and some apps send all their
            // queries as a hash there.
            None | Some(Kind::Unknown) if is_read => {}
            Some(Kind::Unknown) => return Err(LeftOut::NoText),
            Some(Kind::Query) if is_read || record.method == "POST" => {}
            // A subscription stays open.
            _ => return Err(LeftOut::Method),
        }
        if matches!(request_kind(record), "script" | "static") {
            return Err(LeftOut::StaticFile);
        }
        let asks = graphql.iter().flat_map(|it| &it.names);
        if signs_out(record) || asks.clone().any(|name| SIGNS_OUT.is_match(name)) {
            return Err(LeftOut::SignsOut);
        }
        let (path, query) = record.path.split_once('?').unwrap_or((&record.path, ""));
        let query: Vec<_> = url::form_urlencoded::parse(query.as_bytes()).collect();
        let has = |name: &str| query.iter().any(|(it, _)| it.eq_ignore_ascii_case(name));
        if graphql.is_none() && has_a_mutation(&record.path) {
            return Err(LeftOut::Mutation);
        }
        if !may_sign_in(&record.request.headers) {
            return Err(LeftOut::NoSignIn);
        }
        if has_key_in_url(&record.path) || has("code") && has("state") || has("SAMLResponse") {
            return Err(LeftOut::KeyInUrl);
        }
        if !in_scope(&record.host) {
            return Err(LeftOut::OutOfScope);
        }
        let place = place_of(record).map_err(|_| LeftOut::Gone)?;
        let mut names: Vec<String> = query
            .iter()
            .map(|(name, value)| match choice(name, value) {
                Some(choice) => format!("{name}={choice}"),
                None => name.to_string(),
            })
            .chain(asks.cloned())
            .collect();
        names.sort();
        names.dedup();
        let group = path_group(path).unwrap_or_else(|| path.to_string());
        let good = matches!(record.status, Some(200..=299 | 304));
        // At a name that a check made up a 200 is the page before it, once more. So
        // is what Check inputs gets, as it writes a value of that page in other ways.
        let is_made_up =
            has_random_name(&record.path) || record.notes.iter().any(|note| note == INPUTS_NOTE);
        if record.is_a_guess() && !is_chosen && (!good || is_made_up) {
            return Err(LeftOut::Guess);
        }
        Ok(Self {
            key: (place.clone(), group, names),
            rank: (
                record.method != "HEAD",
                !record.is_sent_by_sniper(),
                good,
                record.started_at,
                record.sequence,
            ),
            only_reads: is_read && !names_another_method(&record.request.headers),
            endpoint: Endpoint {
                request: record.id,
                number: record.sequence,
                asks: EditableRequest::from_message_record(
                    &record.scheme,
                    &record.host,
                    &record.method,
                    &record.path,
                    &record.request,
                ),
                operation: graphql.and_then(|it| it.title()),
                place,
                owner: None,
                who: None,
                others: Vec::new(),
                ids: HashMap::new(),
            },
        })
    }
}

/// A word that is meant for a person can be in any language.
static SIGNS_OUT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
            r"(?i)logout|signout|logoff|signoff|(?:^|[^a-z])(?:log|sign)[-_ +.](?:out|off)|end[-_ +]?session|revoke|disconnect|disconnett|d[eé]connect|d[eé]connexion|abmeld|auslogg|afmeld|uitlogg|cerrar[-_ +]?sesi|desconect|encerrar[-_ +]?sess|wylogu|odhl[aá]s|kijelentk|logg?a[-_ +]?ut(?:$|[^a-z])|выход|выйти|çıkış|로그아웃|ログアウト|サインアウト|退出|登出|注销|註銷",
        )
        .expect("a valid pattern")
});

/// Whether an address has the text of a mutation that `graphql` cannot read.
fn has_a_mutation(path: &str) -> bool {
    let query = path.split_once('?').map_or("", |(_, query)| query);
    let mut query = url::form_urlencoded::parse(query.as_bytes());
    query.any(|(name, value)| {
        let mut words = value.split(|letter: char| !letter.is_alphanumeric() && letter != '_');
        name == "query" && words.any(|word| word == "mutation")
    })
}

/// `X-HTTP-Method-Override: DELETE`
fn names_another_method(headers: &[HeaderRecord]) -> bool {
    let mut headers = headers.iter();
    headers.any(|it| it.name.to_ascii_lowercase().contains("method"))
}

/// Whether a request changes nothing when it is sent once more, by all that is known of
/// it: a GET can sign out, have a mutation in its address or name another method.
pub(crate) fn only_reads(record: &TransactionRecord) -> bool {
    let graphql = record.graphql.as_ref().map(|it| it.does);
    let graphql = graphql.or_else(|| Some(graphql::of(&record.path, "")?.does));
    let mutates = match graphql {
        Some(does) => does == Kind::Mutation,
        None => has_a_mutation(&record.path),
    };
    matches!(&*record.method, "GET" | "HEAD")
        && !mutates
        && !names_another_method(&record.request.headers)
        && !signs_out(record)
}

/// Whether a request ends the sign-in: its URL says so, or its answer took the
/// cookie back.
pub(crate) fn signs_out(record: &TransactionRecord) -> bool {
    if SIGNS_OUT.is_match(&percent_decode(&record.path)) {
        return true;
    }
    let sent = record.request.headers.iter();
    let sent = sent.filter(|it| it.name.eq_ignore_ascii_case("cookie"));
    let sent: Vec<_> = sent
        .flat_map(|it| it.value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .filter(|(name, value)| names_a_session(name, value))
        .collect();
    let got = record.response.iter().flat_map(|it| &it.headers);
    let mut got = got.filter(|it| it.name.eq_ignore_ascii_case("set-cookie"));
    got.any(|cookie| {
        let mut parts = cookie.value.split(';').map(str::trim);
        let (name, value) = parts
            .next()
            .and_then(|it| it.split_once('='))
            .unwrap_or(("", ""));
        let is_past = |part: &str| {
            let (name, value) = part.split_once('=').unwrap_or((part, ""));
            match name.trim().to_ascii_lowercase().as_str() {
                "max-age" => value.trim().parse::<i64>().is_ok_and(|age| age <= 0),
                "expires" => DateTime::parse_from_rfc2822(&value.trim().replace('-', " "))
                    .is_ok_and(|until| until < record.started_at),
                _ => false,
            }
        };
        let gone = value.trim_matches('"').is_empty() || parts.any(is_past);
        gone && sent.iter().any(|(had, _)| *had == name)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{MessageRecord, REPLAY_NOTE};

    const SESSION: (&str, &str) = ("cookie", "sid=3f9a8b7c6d5e4f3a2b1c");

    fn row(
        method: &str,
        path: &str,
        sent: &[(&str, &str)],
        got: &[(&str, &str)],
    ) -> TransactionRecord {
        let message = |lines: &[(&str, &str)]| {
            let headers = lines.iter().map(|(name, value)| {
                let name: http::HeaderName = name.parse().unwrap();
                (name, value.parse().unwrap())
            });
            MessageRecord::from_headers_and_body(&headers.collect(), &[], 0)
        };
        TransactionRecord::http(
            Utc::now(),
            method.to_string(),
            "https".to_string(),
            "shop.example.com".to_string(),
            path.to_string(),
            Some(200),
            1,
            message(sent),
            Some(message(got)),
            Vec::new(),
            None,
            None,
        )
    }

    fn why(record: &TransactionRecord) -> Option<LeftOut> {
        Candidate::of(record, |host| host != "other.example.com", false).err()
    }

    #[test]
    fn what_does_not_go_out_again() {
        let json = [("content-type", "application/json")];
        let get = |path: &str| row("GET", path, &[SESSION], &json);
        assert_eq!(why(&get("/orders/1001")), None);
        assert_eq!(why(&row("HEAD", "/orders/1001", &[SESSION], &json)), None);
        for method in ["POST", "PUT", "PATCH", "DELETE", "OPTIONS", "get"] {
            let record = row(method, "/orders/1001", &[SESSION], &json);
            assert_eq!(why(&record), Some(LeftOut::Method), "{method}");
        }
        for path in [
            "/logout",
            "/api/userLogout.do",
            "/account/sign-out",
            "/log_out?next=/",
            "/?action=logoff",
            "/oidc/end_session",
            "/d%C3%A9connexion",
            "/%EB%A1%9C%EA%B7%B8%EC%95%84%EC%9B%83",
            "/cerrar-sesion",
        ] {
            assert_eq!(why(&get(path)), Some(LeftOut::SignsOut), "{path}");
        }
        for path in [
            "/blog-outline",
            "/catalog/output",
            "/designs/office",
            "/logs/outbound",
        ] {
            assert_eq!(why(&get(path)), None, "{path}");
        }
        let ended = |cookie| row("GET", "/bye", &[SESSION], &[("set-cookie", cookie)]);
        for cookie in [
            "sid=; Path=/",
            "sid=gone; Max-Age=0",
            "sid=x; expires=Thu, 01-Jan-1970 00:00:00 GMT; path=/",
            "sid=x; Expires=Thu, 01 Jan 1970 00:00:00 GMT",
        ] {
            assert_eq!(why(&ended(cookie)), Some(LeftOut::SignsOut), "{cookie}");
        }
        for cookie in [
            "sid=9c8b7a6d5e4f3a2b1c0d; Max-Age=3600",
            "flash=; Max-Age=0",
        ] {
            assert_eq!(why(&ended(cookie)), None, "{cookie}");
        }

        let mutation = get("/graphql?query=mutation%20%7B%20leave%20%7D");
        assert_eq!(why(&mutation), Some(LeftOut::Mutation));
        assert_eq!(why(&get("/graphql?query=%7B%20mutationLog%20%7D")), None);
        let picture = row(
            "GET",
            "/a.png",
            &[SESSION],
            &[("content-type", "image/png")],
        );
        assert_eq!(why(&picture), Some(LeftOut::StaticFile));
        let script = [SESSION, ("sec-fetch-dest", "script")];
        assert_eq!(
            why(&row("GET", "/a", &script, &json)),
            Some(LeftOut::StaticFile)
        );
        for sent in [&[][..], &[("cookie", "_ga=GA1.2.3; _gid=4")]] {
            assert_eq!(why(&row("GET", "/", sent, &json)), Some(LeftOut::NoSignIn));
        }
        let token = [("authorization", "Bearer abc")];
        assert_eq!(why(&row("GET", "/", &token, &json)), None);
        for path in ["/a?access_token=x", "/callback?code=1&state=2"] {
            assert_eq!(why(&get(path)), Some(LeftOut::KeyInUrl), "{path}");
        }
        let mut elsewhere = get("/orders");
        elsewhere.host = "other.example.com".to_string();
        assert_eq!(why(&elsewhere), Some(LeftOut::OutOfScope));
        let upgrade = [SESSION, ("upgrade", "websocket")];
        assert_eq!(
            why(&row("GET", "/live", &upgrade, &[])),
            Some(LeftOut::WebSocket)
        );
        let mut tunnel = row("CONNECT", "", &[], &[]);
        tunnel.kind = TrafficKind::Tunnel;
        assert_eq!(why(&tunnel), Some(LeftOut::WebSocket));
    }

    // A run of Try ways around left 23 of them, and the next check sent each
    // again as everybody.
    #[test]
    fn a_guess_goes_out_again_only_where_it_got_something() {
        let words = |note: &str, status: Option<u16>| {
            let mut record = row("GET", "/x/..;/admin/users", &[SESSION], &[]);
            (record.status, record.notes) = (status, vec![note.to_string()]);
            why(&record).map(LeftOut::words)
        };
        for note in [crate::model::ACCESS_NOTE, crate::model::FUZZER_NOTE] {
            for status in [Some(403), Some(404), Some(302), Some(500), None] {
                assert_eq!(words(note, status), Some("guessed by Sniper"), "{status:?}");
            }
            assert_eq!(words(note, Some(200)), None);
        }
        // No site has the random names of a check, whatever it answers there.
        for path in ["/me;k1411810ba2fe4fb.css", "/s/%2f..%2fme?k1411810ba2fe4fb"] {
            let mut record = row("GET", path, &[SESSION], &[]);
            record.notes = vec![crate::model::ACCESS_NOTE.to_string()];
            assert_eq!(why(&record), Some(LeftOut::Guess), "{path}");
            record.notes.clear();
            assert_eq!(why(&record), None, "{path}");
        }
        // Check inputs writes a value anew: `k4014/../1003` is the order 1003.
        for path in ["/orders/k4014%2F..%2F1003", "/orders/1004-1"] {
            let mut record = row("GET", path, &[SESSION], &[]);
            record.notes = vec![INPUTS_NOTE.to_string()];
            assert_eq!(why(&record), Some(LeftOut::Guess), "{path}");
        }
        // Somebody chose what Replay sent, and what a browser asked for is no guess.
        assert_eq!(words(REPLAY_NOTE, Some(403)), None);
        assert_eq!(words("", Some(403)), None);
    }

    #[test]
    fn one_request_stands_for_an_endpoint() {
        let of = |path: &str| {
            Candidate::of(&row("GET", path, &[SESSION], &[]), |_| true, false)
                .ok()
                .unwrap()
        };
        let same = |a: &str, b: &str| of(a).key == of(b).key;
        assert!(same("/orders/1001", "/orders/1002"));
        assert!(same("/orders?page=1&q=a", "/orders?q=b&page=2"));
        assert!(!same("/orders?page=1", "/orders?page=1&all=1"));
        assert!(!same("/orders", "/users"));
        assert!(!same(
            "/graphql?operationName=a&query=x",
            "/graphql?operationName=b&query=y"
        ));

        // One script serves every page of some sites.
        let route = |to: &str| format!("/index.php?route={to}");
        assert!(!same(&route("account/order"), &route("account/address")));
        assert!(same(&route("order/1001"), &route("order/1002")));
        assert!(!same("/member.do?method=list", "/member.do?method=detail"));
        assert!(same("/story?view=123", "/story?view=124"));
        assert!(same("/orders?sort=asc", "/orders?sort=desc"));
        let graphql = |query: &str| format!("/graphql?query={query}");
        assert!(!same(&graphql("{orders{id}}"), &graphql("{invoices{id}}")));
        assert!(same(
            &graphql("{order(id:1001,of:\"ada\"){id}}"),
            &graphql("{order(id:%201002,%20of:\"bob\")%20{id}}")
        ));
        assert!(same("/search?query=tent", "/search?query=lamp"));

        // The newest one, but not one that got nothing or that Sniper altered.
        let mut rows = [
            row("GET", "/orders/1", &[SESSION], &[]),
            row("GET", "/orders/2", &[SESSION], &[]),
            row("GET", "/orders/3", &[SESSION], &[]),
            row("GET", "/orders/4", &[SESSION], &[]),
            row("HEAD", "/orders/5", &[SESSION], &[]),
        ];
        rows[2].status = Some(404);
        rows[3].notes = vec![REPLAY_NOTE.to_string()];
        for (at, row) in rows.iter_mut().enumerate() {
            row.sequence = at as u64 + 1;
        }
        let best = rows
            .iter()
            .filter_map(|row| Candidate::of(row, |_| true, false).ok());
        let best = best.max_by_key(|it| it.rank).unwrap();
        assert_eq!(best.endpoint.number, 2);
    }

    fn graphql(body: serde_json::Value) -> TransactionRecord {
        let mut record = row("POST", "/graphql", &[SESSION], &[]);
        record.request.body_preview = body.to_string();
        record.graphql = graphql::of_record(&record);
        record
    }

    #[test]
    fn only_a_query_of_graphql_goes_out_again() {
        let query = |text: &str| serde_json::json!({ "query": text });
        let by = |text: &str| why(&graphql(query(text)));
        assert_eq!(by("query GetOrder { order(id: 1) { id } }"), None);
        assert_eq!(
            by("query Find { find(text: \"mutation\") { id } } # mutation"),
            None
        );
        assert_eq!(by("mutation Pay { pay }"), Some(LeftOut::Mutation));
        assert_eq!(
            by("# query A {a}\nmutation { pay }"),
            Some(LeftOut::Mutation)
        );
        assert_eq!(
            by("query A { a } mutation Pay { pay }"),
            Some(LeftOut::Mutation)
        );
        assert_eq!(by("subscription News { news }"), Some(LeftOut::Method));
        assert_eq!(by("query Me { logout }"), None);
        assert_eq!(by("query Logout { a }"), Some(LeftOut::SignsOut));
        assert_eq!(by("tent"), Some(LeftOut::Method));
        let batch = serde_json::json!([query("query A { a }"), query("mutation Pay { pay }")]);
        assert_eq!(why(&graphql(batch)), Some(LeftOut::Mutation));
        let hash =
            serde_json::json!({ "extensions": { "persistedQuery": { "sha256Hash": "9f" } } });
        assert_eq!(why(&graphql(hash.clone())), Some(LeftOut::NoText));
        let batch = serde_json::json!([query("query A { a }"), hash]);
        assert_eq!(why(&graphql(batch)), Some(LeftOut::NoText));
        // Nothing says that another method only reads.
        let mut put = graphql(query("{ a }"));
        put.method = "PUT".to_string();
        assert_eq!(why(&put), Some(LeftOut::Method));
        // An older version wrote no operations with its rows.
        let mut old = graphql(query("{ a }"));
        old.graphql = None;
        assert_eq!(why(&old), Some(LeftOut::Method));
        // By GET, a word of the text alone does not make it a mutation.
        let get = |text: &str| row("GET", &format!("/graphql?query={text}"), &[SESSION], &[]);
        assert_eq!(why(&get("{find(text:\"mutation\"){id}}")), None);
        assert_eq!(
            why(&get("{a}&query=mutation{pay}")),
            Some(LeftOut::Mutation)
        );
        assert_eq!(why(&get("subscription{news}")), Some(LeftOut::Method));
    }

    #[test]
    fn a_get_with_a_hash_for_its_text_goes_out_again() {
        let hash = r#"extensions={"persistedQuery":{"sha256Hash":"9f"}}"#;
        let get = |method: &str, name: &str, body: &str| {
            let path = format!("/graphql?operationName={name}&{hash}");
            let mut record = row(method, &path, &[SESSION], &[]);
            record.request.body_preview = body.to_string();
            record.graphql = graphql::of_record(&record);
            assert!(record.graphql.is_some(), "{path} {body}");
            record
        };
        assert_eq!(why(&get("GET", "GetOrder", "")), None);
        assert_eq!(why(&get("HEAD", "GetOrder", "")), None);
        let mut old = get("GET", "GetOrder", "");
        old.graphql = None;
        assert_eq!(why(&old), None, "of an older version");
        assert_eq!(why(&get("GET", "Logout", "")), Some(LeftOut::SignsOut));
        assert_eq!(why(&get("POST", "GetOrder", "")), Some(LeftOut::NoText));
        for (text, expected) in [
            ("mutation { pay }", LeftOut::Mutation),
            ("subscription { news }", LeftOut::Method),
        ] {
            let body = serde_json::json!({ "query": text }).to_string();
            assert_eq!(why(&get("GET", "", &body)), Some(expected), "{text}");
        }
    }

    #[test]
    fn an_operation_is_one_endpoint_whatever_its_variables() {
        let of = |query: &str, id: u32| {
            let asks = serde_json::json!({ "query": query, "variables": { "id": id } });
            let candidate = Candidate::of(&graphql(asks), |_| true, false).ok().unwrap();
            (candidate.key, candidate.endpoint.operation)
        };
        let order = "query GetOrder($id: ID!) { order(id: $id) { id } }";
        assert_eq!(of(order, 1001), of(order, 1002));
        assert_eq!(of(order, 1001).1.unwrap(), "query GetOrder");
        assert_ne!(
            of(order, 1001).0,
            of("query GetUser { user { id } }", 1001).0
        );
        assert_ne!(of("{ order { id } }", 1).0, of("{ user { id } }", 1).0);
    }

    #[test]
    fn a_line_says_what_was_left_out() {
        let left_out = BTreeMap::from([
            (LeftOut::Duplicate, 3),
            (LeftOut::StaticFile, 12),
            (LeftOut::SignsOut, 1),
        ]);
        assert_eq!(
            told(&left_out),
            "12 static files, 3 duplicates, 1 signing out"
        );
    }
}
