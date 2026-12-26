//! A sign-in with OAuth whose first request leaves out what protects the way
//! back. The request is of the app, whoever's host answers it.

use std::collections::HashMap;

use url::Url;

use super::{
    host_is_loopback, location_for_line, make_finding, truncate_evidence, ScannerFinding, Severity,
};
use crate::model::TransactionRecord;

pub(super) const TITLES: [&str; 3] = [
    "Sign-in code goes back over HTTP",
    "Sign-in without state or PKCE",
    "Sign-in returns the token in the address",
];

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
}
