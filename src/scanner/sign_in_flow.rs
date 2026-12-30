//! A sign-in with OAuth whose first request leaves out what protects the way
//! back. The request is of the app, whoever's host answers it.

use std::{borrow::Cow, collections::HashMap};

use url::Url;

use super::{
    host_is_loopback, location_for_line, make_finding, origin_is_same_site,
    response_is_snipers_own, session_token_value_has_enough_signal,
    session_token_value_looks_sensitive, truncate_evidence, ScannerFinding, Severity,
};
use crate::{
    model::TransactionRecord,
    scope::{host_without_port, is_host_in_scope},
    service_map::path_group,
    store::TransactionStore,
};

pub(super) const TITLES: [&str; 3] = [
    "Sign-in code goes back over HTTP",
    "Sign-in without state or PKCE",
    "Sign-in returns the token in the address",
];

pub(super) const CODE_SENT: &str = "Sign-in code sent to another site";

pub(super) fn finding(record: &TransactionRecord) -> Option<ScannerFinding> {
    // One sent by hand leaves out what the person took out of it.
    if record.is_sent_by_sniper() || record.status.is_none_or(|status| status >= 400) {
        return None;
    }
    let (_, query) = record.path.split_once('?')?;
    if !["client_id=", "redirect_uri=", "response_type="]
        .iter()
        .all(|name| query.contains(name))
    {
        return None;
    }
    let sent: HashMap<_, _> = url::form_urlencoded::parse(query.as_bytes()).collect();
    let has = |name: &str| sent.get(name).is_some_and(|value| !value.is_empty());
    let back = Url::parse(sent.get("redirect_uri")?).ok()?;
    let host = back.host_str().unwrap_or("");
    let kinds: Vec<&str> = sent.get("response_type")?.split(' ').collect();
    let [over_http, open, in_address] = TITLES;
    let (severity, title, detail) = if back.scheme() == "http" && !host_is_loopback(host) {
        (
            Severity::Medium,
            over_http,
            format!("The sign-in goes back to {host} over HTTP, with the code or the token in the address. Whoever is on the network reads it."),
        )
    } else if !has("state") && !has("code_challenge") && !has("nonce") {
        (
            Severity::Low,
            open,
            format!("Nothing ties the way back to {host} to the browser that began the sign-in. Somebody may get a person to follow a link with a code of another account, and be signed in or linked to it. Try it: the app may tie them in another way."),
        )
    } else if kinds.contains(&"token") {
        (
            Severity::Info,
            in_address,
            format!("The sign-in gives {host} an access token in the address, where scripts of the page and the history of the browser have it."),
        )
    } else {
        return None;
    };
    let client = query
        .split('&')
        .find(|pair| pair.starts_with("client_id="))?;
    let client = truncate_evidence(client, 120);
    let mut finding = make_finding(record, severity, "auth", title, detail, client);
    finding.location = Some(location_for_line(record, "request", 1));
    Some(finding)
}

/// Whether a browser takes the code of a sign-in here, for a link or a redirect. A
/// script of the app hands it to whom it likes.
pub(super) fn may_take_a_code(record: &TransactionRecord) -> bool {
    let says = |name, word| {
        let value = record.request.header_value(name);
        value.map(|it| it.to_ascii_lowercase().contains(word))
    };
    record.path.contains("code=")
        && record.path.contains("state=")
        && says("sec-fetch-mode", "navigate")
            .or_else(|| says("accept", "text/html"))
            .unwrap_or(false)
        && !record.is_sent_by_sniper()
        && !response_is_snipers_own(record)
}

fn query_of(path: &str) -> HashMap<Cow<'_, str>, Cow<'_, str>> {
    let query = path.split_once('?').map_or("", |it| it.1);
    url::form_urlencoded::parse(query.as_bytes()).collect()
}

/// A code that goes to another site than the sign-in with its `state` asked for. Not
/// for the proxy's own threads.
pub(super) fn code_sent(
    store: &TransactionStore,
    record: &TransactionRecord,
    (include, exclude): (&[String], &[String]),
) -> Option<ScannerFinding> {
    let sent = query_of(&record.path);
    let (code, state) = (sent.get("code")?, sent.get("state")?);
    if !session_token_value_looks_sensitive("code", code)
        // It can be JSON, and has to be one that no other sign-in shares.
        || !session_token_value_has_enough_signal(state)
        || host_is_loopback(&record.host)
        || !include.is_empty() && is_host_in_scope(&record.host, include, exclude)
    {
        return None;
    }
    let asked = store.earlier(record, 5_000, 20, |it| {
        it.path.contains("redirect_uri=") && query_of(&it.path).get("state") == Some(state)
    });
    let is_here = |host: &str| {
        let origin = format!("{}://{host}", record.scheme);
        origin_is_same_site(&origin, &record.scheme, &record.host)
    };
    // Where the code belongs. The host that asked for it made it.
    let backs = asked.iter().map(|it| {
        let back = Url::parse(query_of(&it.path).get("redirect_uri")?).ok()?;
        let is_web = matches!(back.scheme(), "http" | "https");
        (is_web && !is_here(back.host_str()?) && !is_here(&it.host)).then_some(back)
    });
    let backs: Vec<_> = backs.collect::<Option<_>>()?;
    let (asked, back) = (asked.first()?, backs.first()?);
    let host = back.host_str()?;
    if !is_host_in_scope(host, include, exclude) {
        return None;
    }
    // A back end that signed in can send the browser on with a code of its own.
    let came_back = |it: &TransactionRecord| {
        host_without_port(&it.host).eq_ignore_ascii_case(host) && it.path.contains("code=") && {
            let sent = query_of(&it.path);
            sent.get("code") == Some(code) && sent.get("state") == Some(state)
        }
    };
    if store.earlier(record, 5_000, 1, came_back).is_empty() {
        return None;
    }
    let path = path_group(back.path()).unwrap_or_else(|| back.path().to_string());
    let (severity, says) = match query_of(&asked.path).contains_key("code_challenge") {
        true => (Severity::Low, "PKCE keeps others from using it."),
        false => (
            Severity::Medium,
            "Whoever reads the requests there may sign in with it.",
        ),
    };
    let mut finding = make_finding(
        record,
        severity,
        "auth",
        CODE_SENT,
        format!(
            "The sign-in of #{} goes back to {host}, and a browser took its code on to {}. {says}",
            asked.sequence, record.host
        ),
        format!(
            "redirect_uri: {}{path}",
            back.origin().ascii_serialization()
        ),
    );
    finding.location = Some(location_for_line(record, "request", 1));
    Some(finding)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scanner::{scan_transaction, ScannerConfig};
    use serde_json::json;

    #[test]
    fn a_sign_in_is_judged_by_its_first_request() {
        let [over_http, open, in_address] = TITLES;
        let there = "client_id=shop&redirect_uri=https%3A%2F%2Fshop.example.com%2Fback";
        for (status, path, expected) in [
            (302, format!("/authorize?response_type=code&{there}"), Some((open, Severity::Low))),
            (200, format!("/authorize?response_type=code&{there}&state="), Some((open, Severity::Low))),
            (302, format!("/authorize?response_type=token&{there}&state=k29"), Some((in_address, Severity::Info))),
            (
                302,
                "/authorize?response_type=code&client_id=shop&redirect_uri=http%3A%2F%2Fshop.example.com%2Fback&state=k29".into(),
                Some((over_http, Severity::Medium)),
            ),
            // Tied by one of the three, refused, and an app on this computer.
            (302, format!("/authorize?response_type=code&{there}&state=k29"), None),
            (302, format!("/authorize?response_type=code&{there}&code_challenge=k29"), None),
            (200, format!("/authorize?response_type=id_token&{there}&nonce=k29"), None),
            (400, format!("/authorize?response_type=code&{there}"), None),
            (
                302,
                "/authorize?response_type=code&client_id=cli&redirect_uri=http%3A%2F%2F127.0.0.1%3A4000%2F&state=k29".into(),
                None,
            ),
            (302, "/authorize?client_id=shop&redirect_uri=https%3A%2F%2Fshop.example.com".into(), None),
            (200, "/search?q=response_type".into(), None),
        ] {
            let record = TransactionRecord::http(
                chrono::Utc::now(),
                "GET".into(),
                "https".into(),
                "login.example.com".into(),
                path.clone(),
                Some(status),
                1,
                serde_json::from_value(json!({})).unwrap(),
                Some(serde_json::from_value(json!({})).unwrap()),
                vec![],
                None,
                None,
            );
            let mut config = ScannerConfig::default();
            for (rule, on) in &mut config.rules {
                *on = rule == "auth";
            }
            let found = scan_transaction(&record, &config).into_iter();
            let found: Vec<_> = found.map(|it| (it.title, it.severity)).collect();
            let expected: Vec<_> = expected.map(|(it, severity)| (it.to_string(), severity)).into_iter().collect();
            assert_eq!(found, expected, "{status} {path}");
        }
    }

    const STATE: &str = "Zk29vQmX7pLr";
    const TAKEN: &str = "/go?code=4a7d1ed414474e40&state=Zk29vQmX7pLr";
    const PAGE: (&str, &str) = ("Sec-Fetch-Mode", "navigate");

    fn get(host: &str, path: &str, header: (&str, &str)) -> TransactionRecord {
        let headers = json!([{ "name": header.0, "value": header.1 }]);
        TransactionRecord::http(
            chrono::Utc::now(),
            "GET".into(),
            "https".into(),
            host.into(),
            path.into(),
            Some(302),
            1,
            serde_json::from_value(json!({ "headers": headers })).unwrap(),
            Some(serde_json::from_value(json!({})).unwrap()),
            vec![],
            None,
            None,
        )
    }

    /// The first request of a sign-in that goes back to `back`.
    fn asked(host: &str, back: &str, state: &str) -> TransactionRecord {
        let back: String = url::form_urlencoded::byte_serialize(back.as_bytes()).collect();
        let path = format!(
            "/authorize?response_type=code&client_id=shop&redirect_uri={back}&state={state}"
        );
        get(host, &path, PAGE)
    }

    fn codes_sent(rows: &[TransactionRecord]) -> Vec<ScannerFinding> {
        let store = std::sync::Arc::new(crate::store::TransactionStore::new());
        let runtime = tokio::runtime::Runtime::new().unwrap();
        for row in rows {
            runtime.block_on(store.insert(row.clone()));
        }
        let scope = ["*.example.com", "cdn.example.edu"].map(String::from);
        let mut rescan = crate::scanner::Rescan::new(ScannerConfig::default())
            .with_history(Some(store))
            .with_scope((scope.to_vec(), vec![]));
        rows.iter().for_each(|row| rescan.scan(row));
        let (found, _) = rescan.finish();
        let found = found.into_iter().filter(|it| it.title == CODE_SENT);
        found.collect()
    }

    #[test]
    fn a_code_counts_where_another_site_than_the_one_asked_for_gets_it() {
        const BACK: &str = "https://shop.example.com/back/501?from=home";
        const IDP: &str = "login.example.org";
        const OTHER: &str = "files.example.net";
        let sign_in = || asked(IDP, BACK, STATE);
        let accept = |kind| ("Accept", kind);
        let page = accept("text/html,application/xhtml+xml");
        let came_back = || get("shop.example.com", TAKEN, PAGE);
        const JSON: &str = "%7B%22csrf%22%3A%22Zk29vQmX7pLr%22%2C%22next%22%3A%22%2Fhome%22%7D";
        let with_json = TAKEN.replace(STATE, JSON);
        for (why, rows, count) in [
            (
                "a redirect took it on",
                vec![sign_in(), came_back(), get(OTHER, TAKEN, PAGE)],
                1,
            ),
            (
                "a browser that says less",
                vec![sign_in(), came_back(), get(OTHER, TAKEN, page)],
                1,
            ),
            (
                "a state in JSON",
                vec![
                    asked(IDP, BACK, JSON),
                    get("shop.example.com", &with_json, PAGE),
                    get(OTHER, &with_json, PAGE),
                ],
                1,
            ),
            // The back end that signed in made a code of its own.
            (
                "another code came back",
                vec![
                    sign_in(),
                    get("shop.example.com", &TAKEN.replace("4a7d", "b91c"), PAGE),
                    get(OTHER, TAKEN, PAGE),
                ],
                0,
            ),
            (
                "nothing came back",
                vec![sign_in(), get(OTHER, TAKEN, PAGE)],
                0,
            ),
            (
                "it came back with another state",
                vec![
                    sign_in(),
                    get("shop.example.com", &TAKEN.replace("Zk29", "Hd81"), PAGE),
                    get(OTHER, TAKEN, PAGE),
                ],
                0,
            ),
            // Where it was asked to go, or a page of the same site.
            ("its own site", vec![sign_in(), came_back()], 0),
            (
                "a host beside it",
                vec![
                    sign_in(),
                    came_back(),
                    get("www.example.com:8443", TAKEN, PAGE),
                ],
                0,
            ),
            // Who made the code has it.
            (
                "the identity provider",
                vec![sign_in(), came_back(), get("sso.example.org", TAKEN, PAGE)],
                0,
            ),
            (
                "another sign-in of the same state, there",
                vec![
                    asked(IDP, "https://files.example.net/in", STATE),
                    sign_in(),
                    came_back(),
                    get(OTHER, TAKEN, PAGE),
                ],
                0,
            ),
            (
                "an app on a phone",
                vec![
                    asked(IDP, "com.example.shop:/back", STATE),
                    get(OTHER, TAKEN, PAGE),
                ],
                0,
            ),
            // No captured sign-in says where it belongs.
            ("no sign-in", vec![came_back(), get(OTHER, TAKEN, PAGE)], 0),
            (
                "one of another state",
                vec![
                    asked(IDP, BACK, "Hd81kWnB5tYc"),
                    came_back(),
                    get(OTHER, TAKEN, PAGE),
                ],
                0,
            ),
            (
                "one that came later",
                vec![came_back(), get(OTHER, TAKEN, PAGE), sign_in()],
                0,
            ),
            // A script of the app hands the code to the API that takes it.
            (
                "a fetch",
                vec![
                    sign_in(),
                    came_back(),
                    get(OTHER, TAKEN, ("Sec-Fetch-Mode", "cors")),
                ],
                0,
            ),
            (
                "what does not say",
                vec![sign_in(), came_back(), get(OTHER, TAKEN, accept("*/*"))],
                0,
            ),
            // No code of a sign-in.
            (
                "a coupon",
                vec![
                    sign_in(),
                    get("shop.example.com", "/go?code=1042&state=Zk29vQmX7pLr", PAGE),
                    get(OTHER, "/go?code=1042&state=Zk29vQmX7pLr", PAGE),
                ],
                0,
            ),
            (
                "a state that others have too",
                vec![
                    asked(IDP, BACK, "1"),
                    get(
                        "shop.example.com",
                        "/go?code=4a7d1ed414474e40&state=1",
                        PAGE,
                    ),
                    get(OTHER, "/go?code=4a7d1ed414474e40&state=1", PAGE),
                ],
                0,
            ),
            (
                "an app on this computer",
                vec![sign_in(), came_back(), get("127.0.0.1:4000", TAKEN, PAGE)],
                0,
            ),
            // The person says that it is a part of the same target, or that the app is none.
            (
                "in Scope as well",
                vec![sign_in(), came_back(), get("cdn.example.edu", TAKEN, PAGE)],
                0,
            ),
            (
                "an app outside Scope",
                vec![
                    asked(IDP, "https://blog.example.net/back", STATE),
                    get("blog.example.net", TAKEN, PAGE),
                    get("a.example.edu", TAKEN, PAGE),
                ],
                0,
            ),
        ] {
            assert_eq!(codes_sent(&rows).len(), count, "{why}");
        }
        let mut by_hand = get(OTHER, TAKEN, PAGE);
        by_hand.notes = vec![crate::model::REPLAY_NOTE.into()];
        assert!(
            codes_sent(&[sign_in(), came_back(), by_hand]).is_empty(),
            "the person sent it"
        );
    }

    #[test]
    fn a_code_that_is_sent_is_listed_once_for_a_site_and_not_repeated() {
        let sign_in = asked(
            "login.example.org",
            "https://shop.example.com/back/501",
            STATE,
        );
        let next = TAKEN.replace("4a7d1ed4", "91c0be37");
        let came_back = |taken| get("shop.example.com", taken, PAGE);
        let found = codes_sent(&[
            sign_in,
            came_back(TAKEN),
            came_back(&next),
            get("files.example.net", TAKEN, PAGE),
            get("files.example.net", &next, PAGE),
            get("a.example.edu", &next, PAGE),
        ]);
        let hosts: Vec<_> = found.iter().map(|it| it.host.as_str()).collect();
        assert_eq!(hosts, ["a.example.edu", "files.example.net"]);
        for it in &found {
            assert_eq!(it.severity, Severity::Medium);
            assert_eq!(
                it.evidence,
                "redirect_uri: https://shop.example.com/back/{number}"
            );
            assert!(!it.detail.contains("14474e40") && !it.detail.contains(STATE));
        }
        // The code alone signs nobody in there.
        let mut sign_in = asked("login.example.org", "https://shop.example.com/", STATE);
        sign_in.path += "&code_challenge=9pQ2";
        let there = get("files.example.net", TAKEN, PAGE);
        let found = codes_sent(&[sign_in, came_back(TAKEN), there]);
        assert_eq!(found[0].severity, Severity::Low);
    }
}
