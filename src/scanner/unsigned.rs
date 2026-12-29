//! A JWT that nobody signed, in a request that got the very answer that an earlier
//! one got with a signed token. Whether the server took it is told by what came
//! back, and by what shows that the answer needs a token at all.

use std::{borrow::Cow, collections::BTreeSet};

use super::{
    decode_jwt_part, jwt_alg_from_header, looks_like_jwt, make_finding,
    normalize_jwt_token_candidate, served_a_page_or_data, truncate_evidence, ScannerFinding,
    Severity,
};
use crate::{
    access::cache::out_of_a_cache,
    model::TransactionRecord,
    response_changes::text,
    sign_ins::{looks_signed_out, who},
    store::TransactionStore,
};

const ACCEPTED: &str = "JWT accepted without a signature";
const SAME: &str = "JWT without a signature gets the same answer";

/// How far back the same request is looked for, and how many of them are read.
const MOST_BACK: usize = 5_000;
const MOST_READ: usize = 20;

/// What signs a request in: the header or `cookie jwt`, and its value.
type SignsIn = BTreeSet<(String, String)>;

fn signs_in(record: &TransactionRecord) -> SignsIn {
    who(&record.request.headers)
}

fn token_in(value: &str) -> Option<String> {
    let token = normalize_jwt_token_candidate(value.rsplit(' ').next()?);
    looks_like_jwt(&token).then_some(token)
}

fn is_unsigned(token: &str) -> bool {
    let header = token.split('.').next().and_then(decode_jwt_part);
    let alg = header.and_then(|it| jwt_alg_from_header(&it));
    token.ends_with('.') || alg.as_deref() == Some("none")
}

/// The first token that nobody signed, behind the place that it stands in.
fn unsigned(of: SignsIn) -> Option<(String, String)> {
    of.into_iter().find_map(|(place, value)| {
        let token = token_in(&value).filter(|it| is_unsigned(it))?;
        Some((place, token))
    })
}

/// Whether the server says that it does not know who asks, or that they may not.
pub(super) fn is_refused(record: &TransactionRecord) -> bool {
    matches!(record.status, Some(401 | 403)) || looks_signed_out(record)
}

/// The answer as the server gave it, whatever was made of it on its way.
fn answer(record: &TransactionRecord) -> (Option<u16>, Option<Cow<'_, str>>) {
    let response = record.original_response.as_ref();
    let status = record.original_status.or(record.status);
    (status, text(response.or(record.response.as_ref())))
}

/// Several of them are in memory at the same time.
fn is_small(record: &TransactionRecord) -> bool {
    let answer = record.response.as_ref().map_or(0, |it| it.body_size);
    answer.max(record.request.body_size) <= 1024 * 1024
}

/// Whether the rows before this one are worth a look. One out of a cache was never
/// asked for its token.
pub(super) fn may_be_accepted(record: &TransactionRecord) -> bool {
    let mut headers = record.request.headers.iter();
    headers.any(|it| it.value.contains("ey"))
        && matches!(record.status, Some(200..=299))
        && is_small(record)
        && (record.response.as_ref()).is_some_and(|it| out_of_a_cache(it).is_none())
        && unsigned(signs_in(record)).is_some()
}

/// What the same request with a signed token says of this one. Reads earlier rows
/// from the disk: not for the proxy's own threads.
pub(super) fn finding(
    store: &TransactionStore,
    record: &TransactionRecord,
) -> Option<ScannerFinding> {
    let (place, token) = unsigned(signs_in(record))?;
    let is_again = |it: &TransactionRecord| {
        (&it.path, &it.method, &it.host, &it.scheme)
            == (&record.path, &record.method, &record.host, &record.scheme)
            && it.request.body_size == record.request.body_size
            && is_small(it)
    };
    let at_place = |it: &TransactionRecord| {
        let mut all = signs_in(it).into_iter();
        all.find(|(at, _)| *at == place).map(|(_, value)| value)
    };
    let is_signed = |it: &TransactionRecord| {
        let token = at_place(it).and_then(|value| token_in(&value));
        token.is_some_and(|it| !is_unsigned(&it))
    };
    let mut rows = store.earlier(record, MOST_BACK, MOST_READ, is_again);
    // An app can sign none of its tokens: no body is read for each of its rows then.
    if !rows.iter().any(|it| is_signed(it)) {
        return None;
    }
    let size = |it: &TransactionRecord| {
        let response = it.original_response.as_ref().or(it.response.as_ref());
        response.map(|it| it.decoded_body_size.unwrap_or(it.body_size))
    };
    let can_be_same = |it: &TransactionRecord| size(it) == size(record);
    for it in &mut rows {
        if record.request.body_size > 0 || can_be_same(it) {
            *it = store.whole(it);
        }
    }
    rows.retain(|it| it.request.body_preview == record.request.body_preview);
    let own = answer(record);
    let is_same = |it: &TransactionRecord| can_be_same(it) && own.1.is_some() && answer(it) == own;
    // Whoever sends none gets it too.
    if rows.iter().any(|it| is_same(it) && at_place(it).is_none()) {
        return None;
    }
    // Newest first, so what comes in front of it was sent behind it.
    let signed_at = rows.iter().position(|it| is_same(it) && is_signed(it))?;
    let signed = rows[signed_at].sequence;
    let beside = |it: &TransactionRecord| {
        let mut all = signs_in(it);
        all.retain(|(at, _)| *at != place);
        all
    };
    // A session beside the token can be what signs in, and was not yet signed in then.
    let others = beside(record);
    // A 403 can be for another header that was not there, against forgery for one.
    let has_the_headers = |it: &TransactionRecord| {
        let mut names = record.request.headers.iter().map(|it| &it.name);
        names.all(|name| {
            let is_the_place = name.eq_ignore_ascii_case(place.split(' ').next().unwrap_or(""));
            is_the_place || it.request.header_value(name).is_some()
        })
    };
    let refused = rows.iter().enumerate().find(|(at, it)| {
        (looks_signed_out(it) || it.status == Some(403) && has_the_headers(it))
            && (others.is_empty() || *at < signed_at && beside(it) == others)
    });
    let claims = token.split('.').nth(1).and_then(decode_jwt_part)?;
    let claims: serde_json::Value = serde_json::from_str(&claims).ok()?;
    let names_the_person = |claim: &&str| {
        let value = claims[*claim].as_str().filter(|it| it.len() >= 8);
        value.is_some_and(|it| {
            let has = |text: &str| text.contains(&format!("\"{it}\""));
            own.1.as_deref().is_some_and(has) && !record.path.contains(it)
        })
    };
    let named = ["sub", "email"].into_iter().find(names_the_person);
    let needs = match (refused, named.filter(|_| others.is_empty())) {
        (Some((_, it)), _) => Some(format!("#{} was refused without it.", it.sequence)),
        (None, Some(claim)) => Some(format!("The answer has the {claim} of the token.")),
        (None, None) => None,
    };
    // Many answers are empty, and an image is the same for everybody.
    let says_something = |it| served_a_page_or_data(record, it);
    let (severity, title) = match needs {
        Some(_) => (Severity::High, ACCEPTED),
        None if record.response.as_ref().is_some_and(says_something) => (Severity::Medium, SAME),
        None => return None,
    };
    let needs = needs.unwrap_or_else(|| {
        format!(
            "Nothing captured shows that the answer needs a token: Check token of #{signed} tells."
        )
    });
    let place = match place.starts_with("cookie ") {
        true => place,
        false => format!("{place} header"),
    };
    Some(make_finding(
        record,
        severity,
        "jwt",
        title,
        format!(
            "Nobody signed the token in the {place}, and the answer is the one that #{signed} \
             got with a signed one. {needs}"
        ),
        truncate_evidence(&token, 120),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scanner::{Rescan, ScannerConfig};
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
    use serde_json::{json, Value};
    use std::sync::Arc;

    const SUB: &str = "auth|7f1c9a52e04b";
    const ORDERS: &str = r#"{"orders":[{"id":501,"total":30}]}"#;
    const ME: &str = r#"{"id":"auth|7f1c9a52e04b","plan":"pro"}"#;
    const LOGIN: &str = "<html><form action=/login></form></html>";

    fn token(alg: &str, signature: &str) -> String {
        let part = |it: Value| URL_SAFE_NO_PAD.encode(it.to_string());
        let claims = json!({ "sub": SUB, "exp": 4_102_444_800_i64 });
        format!(
            "{}.{}.{signature}",
            part(json!({ "alg": alg })),
            part(claims)
        )
    }

    /// `GET /api/orders` with these headers, and its answer.
    type Row<'a> = (&'a str, Vec<(&'a str, String)>, u16, &'a str);

    fn row((target, headers, status, body): &Row) -> TransactionRecord {
        let (method, path) = target.split_once(' ').unwrap();
        let (path, sent) = path.split_once(' ').unwrap_or((path, ""));
        let (host, path) = match path.split_once('/').unwrap() {
            ("", _) => ("api.example.com", path),
            (host, _) => (host, &path[host.len()..]),
        };
        let kind = match body.as_bytes().first() {
            Some(b'{') => "application/json",
            Some(b'<') => "text/html",
            _ => "image/png",
        };
        let headers: Vec<_> = headers
            .iter()
            .map(|(name, value)| json!({ "name": name, "value": value }))
            .collect();
        let mut given = vec![json!({ "name": "Content-Type", "value": kind })];
        if path.starts_with("/cached/") {
            given.push(json!({ "name": "Age", "value": "31" }));
        }
        if *status == 302 {
            given.push(json!({ "name": "Location", "value": body }));
        }
        TransactionRecord::http(
            chrono::Utc::now(),
            method.into(),
            "https".into(),
            host.into(),
            path.into(),
            Some(*status),
            1,
            serde_json::from_value(json!({
                "headers": headers, "body_preview": sent, "body_size": sent.len(),
            }))
            .unwrap(),
            Some(
                serde_json::from_value(json!({
                    "headers": given, "body_preview": body, "body_size": body.len(),
                    "content_type": kind,
                }))
                .unwrap(),
            ),
            vec![],
            None,
            None,
        )
    }

    fn found(rows: &[Row]) -> Vec<String> {
        let store = Arc::new(TransactionStore::new());
        let rows: Vec<_> = rows.iter().map(row).collect();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        for row in &rows {
            runtime.block_on(store.insert(row.clone()));
        }
        let mut rescan = Rescan::new(ScannerConfig::default()).with_history(Some(store));
        rows.iter().for_each(|row| rescan.scan(row));
        let (found, _) = rescan.finish();
        let found = found.into_iter().filter(|it| it.category == "jwt");
        found
            .map(|it| format!("{:?} {}", it.severity, it.title))
            .collect()
    }

    #[test]
    fn an_unsigned_token_counts_by_what_came_back_for_it() {
        const GET: &str = "GET /api/orders";
        let signed = token("HS256", "Zm9vYmFyYmF6cXV4");
        let (none, empty) = (token("none", ""), token("HS256", ""));
        let bearer = |token: &str| vec![("Authorization", format!("Bearer {token}"))];
        let cookie = |token: &str| vec![("Cookie", format!("theme=dark; jwt={token}"))];
        let own = |token: &str| vec![("X-Access-Token", token.to_string())];
        let beside = |token: &str| {
            let sid = "sid=8f3b1c9d2e7a4f60".to_string();
            [bearer(token), vec![("Cookie", sid)]].concat()
        };
        let sid = beside("")[1..].to_vec();
        let form = |token: &str| {
            let forgery = ("X-CSRF-Token", "Qm9vZ2ll".to_string());
            [bearer(token), vec![forgery]].concat()
        };
        let nobody = Vec::new;
        let accepted = Some(format!("High {ACCEPTED}"));
        let same = Some(format!("Medium {SAME}"));
        let told = Some("Low JWT with alg:none".to_string());
        let [accepted, same, told] = [&accepted, &same, &told].map(Option::as_deref);
        let search = |long: usize| format!("POST /graphql {{\"q\":\"{}\"}}", "a".repeat(long));
        let searches: Vec<_> = (1..27).map(search).collect();
        let mut others = vec![
            (&*searches[0], nobody(), 401, "{}"),
            (&*searches[0], bearer(&signed), 200, ORDERS),
        ];
        others.extend((searches[1..].iter()).map(|it| (&**it, bearer(&signed), 200, ORDERS)));
        others.push((&*searches[0], bearer(&none), 200, ORDERS));
        for (why, rows, expected) in [
            // The server took it: the same request is refused without a token.
            (
                "alg none",
                vec![
                    (GET, nobody(), 401, "{}"),
                    (GET, bearer(&signed), 200, ORDERS),
                    (GET, bearer(&none), 200, ORDERS),
                ],
                accepted,
            ),
            (
                "an empty signature",
                vec![
                    (GET, bearer(&signed), 200, ORDERS),
                    (GET, nobody(), 403, "{}"),
                    (GET, bearer(&empty), 200, ORDERS),
                ],
                accepted,
            ),
            (
                "in a cookie, and sent to sign in without it",
                vec![
                    (GET, nobody(), 302, "/login"),
                    (GET, cookie(&signed), 200, ORDERS),
                    (GET, cookie(&none), 200, ORDERS),
                ],
                accepted,
            ),
            (
                "in a header of its own, with a body",
                vec![
                    ("POST /api/find {\"a\":1}", nobody(), 401, "{}"),
                    ("POST /api/find {\"a\":1}", own(&signed), 200, ORDERS),
                    ("POST /api/find {\"a\":1}", own(&none), 200, ORDERS),
                ],
                accepted,
            ),
            (
                "an answer with nothing in it",
                vec![
                    ("DELETE /api/orders/501", nobody(), 401, "{}"),
                    ("DELETE /api/orders/501", bearer(&signed), 204, ""),
                    ("DELETE /api/orders/501", bearer(&none), 204, ""),
                ],
                accepted,
            ),
            (
                "the answer says who the token is of",
                vec![
                    ("GET /api/me", bearer(&signed), 200, ME),
                    ("GET /api/me", bearer(&none), 200, ME),
                ],
                accepted,
            ),
            (
                "beside a session, which alone was refused behind the signed one",
                vec![
                    (GET, beside(&signed), 200, ORDERS),
                    (GET, sid.clone(), 401, "{}"),
                    (GET, beside(&none), 200, ORDERS),
                ],
                accepted,
            ),
            // The same answer, and nothing shows that it needs a token.
            (
                "nobody asked without one",
                vec![
                    (GET, bearer(&signed), 200, ORDERS),
                    (GET, bearer(&none), 200, ORDERS),
                ],
                same,
            ),
            (
                "the session beside it may sign in",
                vec![
                    ("GET /api/me", beside(&signed), 200, ME),
                    ("GET /api/me", beside(&none), 200, ME),
                ],
                same,
            ),
            (
                "that session was refused before the person signed in",
                vec![
                    (GET, sid.clone(), 401, "{}"),
                    (GET, beside(&signed), 200, ORDERS),
                    (GET, beside(&none), 200, ORDERS),
                ],
                same,
            ),
            (
                "a 403 that a header beside it is for",
                vec![
                    ("POST /api/like {}", nobody(), 403, "{}"),
                    ("POST /api/like {}", form(&signed), 200, ORDERS),
                    ("POST /api/like {}", form(&none), 200, ORDERS),
                ],
                same,
            ),
            (
                "whose page it is stands in the address",
                vec![
                    ("GET /u/auth|7f1c9a52e04b", bearer(&signed), 200, ME),
                    ("GET /u/auth|7f1c9a52e04b", bearer(&none), 200, ME),
                ],
                same,
            ),
            // It was refused.
            (
                "401",
                vec![
                    (GET, bearer(&signed), 200, ORDERS),
                    (GET, bearer(&none), 401, "{}"),
                ],
                None,
            ),
            ("403 alone", vec![(GET, bearer(&none), 403, "{}")], None),
            (
                "a redirect to sign in",
                vec![
                    (GET, cookie(&signed), 200, ORDERS),
                    (GET, cookie(&none), 302, "/login"),
                ],
                None,
            ),
            // Nothing to compare with.
            (
                "the first request",
                vec![(GET, bearer(&none), 200, ORDERS)],
                told,
            ),
            (
                "an empty signature, first",
                vec![(GET, bearer(&empty), 200, ORDERS)],
                None,
            ),
            (
                "the signed one came later",
                vec![
                    (GET, bearer(&none), 200, ORDERS),
                    (GET, bearer(&signed), 200, ORDERS),
                ],
                told,
            ),
            (
                "another query",
                vec![
                    ("GET /api/orders?page=2", bearer(&signed), 200, ORDERS),
                    (GET, bearer(&none), 200, ORDERS),
                ],
                told,
            ),
            (
                "another host",
                vec![
                    (
                        "GET www.example.com/api/orders",
                        bearer(&signed),
                        200,
                        ORDERS,
                    ),
                    (GET, bearer(&none), 200, ORDERS),
                ],
                told,
            ),
            (
                "another body",
                vec![
                    ("POST /graphql {\"q\":1}", bearer(&signed), 200, ORDERS),
                    ("POST /graphql {\"q\":2}", bearer(&none), 200, ORDERS),
                ],
                told,
            ),
            (
                "a signed one in another place",
                vec![
                    (GET, cookie(&signed), 200, ORDERS),
                    (GET, bearer(&none), 200, ORDERS),
                ],
                told,
            ),
            // Another answer, or one that anybody gets.
            (
                "a page to sign in on, with 200",
                vec![
                    (GET, cookie(&signed), 200, ORDERS),
                    (GET, cookie(&none), 200, LOGIN),
                ],
                told,
            ),
            (
                "the signed one was refused",
                vec![
                    (GET, bearer(&signed), 401, "{}"),
                    (GET, bearer(&none), 200, ORDERS),
                ],
                told,
            ),
            (
                "it is public",
                vec![
                    (GET, nobody(), 200, ORDERS),
                    (GET, bearer(&signed), 200, ORDERS),
                    (GET, bearer(&none), 200, ORDERS),
                ],
                told,
            ),
            (
                "the session alone gets it",
                vec![
                    (GET, beside(&signed), 200, ORDERS),
                    (GET, sid.clone(), 200, ORDERS),
                    (GET, beside(&none), 200, ORDERS),
                ],
                told,
            ),
            (
                "an image",
                vec![
                    (GET, cookie(&signed), 200, "PNG"),
                    (GET, cookie(&none), 200, "PNG"),
                ],
                told,
            ),
            (
                "nothing in it",
                vec![
                    ("POST /api/seen", bearer(&signed), 204, ""),
                    ("POST /api/seen", bearer(&none), 204, ""),
                ],
                told,
            ),
            (
                "out of a cache",
                vec![
                    ("GET /cached/orders", nobody(), 401, "{}"),
                    ("GET /cached/orders", bearer(&signed), 200, ORDERS),
                    ("GET /cached/orders", bearer(&none), 200, ORDERS),
                ],
                told,
            ),
            (
                "the server fails",
                vec![
                    (GET, bearer(&signed), 500, "{}"),
                    (GET, bearer(&none), 500, "{}"),
                ],
                told,
            ),
            (
                "signed ones alone",
                vec![
                    (GET, nobody(), 401, "{}"),
                    (GET, bearer(&signed), 200, ORDERS),
                ],
                None,
            ),
            ("behind 25 others to its address", others, accepted),
        ] {
            assert_eq!(found(&rows), Vec::from_iter(expected), "{why}");
        }
    }
}
