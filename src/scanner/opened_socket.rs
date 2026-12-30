//! A WebSocket that opened for a page of another site, with the cookies of the
//! person. No browser asks the server for its leave, as it does by CORS, so the
//! server has to look at the origin itself.

use super::{
    cors_single_header_value, is_serialized_cors_origin, is_session_token_parameter_name,
    make_finding, origin_is_same_site, request_has_auth_cookie,
    session_token_value_looks_sensitive, ScannerFinding, Severity,
};
use crate::{access::other_site::is_secret, model::TransactionRecord};

const TITLE: &str = "WebSocket opens for another site";

pub(super) fn finding(record: &TransactionRecord) -> Option<ScannerFinding> {
    // A person sends any origin, and Try as another site says itself what came of it.
    if !record.is_websocket() || record.is_sent_by_sniper() {
        return None;
    }
    let origin = cors_single_header_value(&record.request, "origin")?;
    if !is_serialized_cors_origin(origin)
        || origin_is_same_site(origin, &record.scheme, &record.host)
        || !request_has_auth_cookie(record)
        || has_what_no_other_page_knows(record)
    {
        return None;
    }
    Some(make_finding(
        record,
        Severity::Low,
        "cors",
        TITLE,
        format!(
            "This WebSocket opened for a page of {origin}, with a cookie that signs in. That \
             site may be allowed on purpose: open Try as another site to see whether any site may."
        ),
        format!("Origin: {origin}"),
    ))
}

/// A token in the address or the subprotocol: the cookie alone may open nothing.
fn has_what_no_other_page_knows(record: &TransactionRecord) -> bool {
    let query = record.path.split_once('?').map_or("", |it| it.1);
    let mut pairs = query.split('&').filter_map(|pair| pair.split_once('='));
    let protocols = record.request.header_value("sec-websocket-protocol");
    let mut protocols = protocols.unwrap_or("").split(',');
    let is_a_token = |name: &str, value: &str| {
        is_session_token_parameter_name(name) && session_token_value_looks_sensitive(name, value)
    };
    pairs.any(|(name, value)| is_secret(name, value) || is_a_token(name, value))
        || protocols.any(|it| is_secret("", it.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        model::{IMPORTED_NOTE, OTHER_SITE_NOTE, REPLAY_NOTE},
        scanner::{Rescan, ScannerConfig},
    };
    use serde_json::json;

    const SIGNED_IN: &str = "theme=dark; session=8f3b1c9d2e7a4f60";

    fn handshake(host: &str, path: &str, sent: &[(&str, &str)], status: u16) -> TransactionRecord {
        let of_all = [("Upgrade", "websocket"), ("Connection", "Upgrade")];
        let headers = of_all.iter().chain(sent);
        let headers: Vec<_> = headers
            .map(|(name, value)| json!({ "name": name, "value": value }))
            .collect();
        TransactionRecord::http(
            chrono::Utc::now(),
            "GET".into(),
            "https".into(),
            host.into(),
            path.into(),
            Some(status),
            1,
            serde_json::from_value(json!({ "headers": headers })).unwrap(),
            Some(serde_json::from_value(json!({})).unwrap()),
            vec![],
            None,
            None,
        )
    }

    fn found(record: &TransactionRecord) -> Vec<(String, String, Severity)> {
        let mut rescan = Rescan::new(ScannerConfig::default());
        rescan.scan(record);
        let (found, _) = rescan.finish();
        let found = found.into_iter().filter(|it| it.category == "cors");
        found
            .map(|it| (it.title, it.evidence, it.severity))
            .collect()
    }

    #[test]
    fn a_socket_counts_where_another_site_opened_it_with_a_session() {
        const PARTNER: &str = "https://widget.example.net";
        const CHAT: &str = "chat.example.com";
        let from = |origin: &'static str| vec![("Origin", origin), ("Cookie", SIGNED_IN)];
        for (why, host, path, sent, status, expected) in [
            ("a partner's page", CHAT, "/ws", from(PARTNER), 101, true),
            (
                "at a port of its own",
                "chat.example.com:8443",
                "/ws?v=4&room=general",
                from(PARTNER),
                101,
                true,
            ),
            (
                "a page over http, which anybody on the way can write into",
                CHAT,
                "/ws",
                from("http://www.example.com"),
                101,
                true,
            ),
            (
                "its own page",
                CHAT,
                "/ws",
                from("https://chat.example.com"),
                101,
                false,
            ),
            (
                "a page of its site",
                CHAT,
                "/ws",
                from("https://www.example.com"),
                101,
                false,
            ),
            (
                "another port of its host",
                CHAT,
                "/ws",
                from("https://chat.example.com:8443"),
                101,
                false,
            ),
            ("it was refused", CHAT, "/ws", from(PARTNER), 403, false),
            ("no socket", CHAT, "/ws", from(PARTNER), 200, false),
            // Anybody may open these.
            (
                "no cookie",
                CHAT,
                "/ws",
                vec![("Origin", PARTNER)],
                101,
                false,
            ),
            (
                "cookies that sign nobody in",
                CHAT,
                "/ws",
                vec![
                    ("Origin", PARTNER),
                    ("Cookie", "theme=dark; _ga=GA1.1.12.34"),
                ],
                101,
                false,
            ),
            // No page of a site.
            (
                "a client that is no browser",
                CHAT,
                "/ws",
                vec![("Cookie", SIGNED_IN)],
                101,
                false,
            ),
            (
                "an extension",
                CHAT,
                "/ws",
                from("chrome-extension://abcdefghijklmnopabcdefghijklmnop"),
                101,
                false,
            ),
            (
                "an app on a phone",
                CHAT,
                "/ws",
                from("capacitor://localhost"),
                101,
                false,
            ),
            ("a file or a sandbox", CHAT, "/ws", from("null"), 101, false),
            // Another page does not know these, so the cookie alone may open nothing.
            (
                "a token in the address",
                CHAT,
                "/ws?token=8f3b1c9d2e7a4f608f3b1c9d2e7a4f60",
                from(PARTNER),
                101,
                false,
            ),
            (
                "one that is a JWT",
                CHAT,
                "/ws?v=4&ticket=eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMDQyIn0.Zm9vYmFyYmF6cXV4",
                from(PARTNER),
                101,
                false,
            ),
            (
                "a token in the subprotocol",
                CHAT,
                "/ws",
                vec![
                    ("Origin", PARTNER),
                    ("Cookie", SIGNED_IN),
                    (
                        "Sec-WebSocket-Protocol",
                        "v1, eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMDQyIn0.Zm9vYmFyYmF6cXV4",
                    ),
                ],
                101,
                false,
            ),
        ] {
            let found = found(&handshake(host, path, &sent, status));
            let origin = sent[0].1;
            let expected: Vec<_> = expected
                .then(|| {
                    (
                        TITLE.to_string(),
                        format!("Origin: {origin}"),
                        Severity::Low,
                    )
                })
                .into_iter()
                .collect();
            assert_eq!(found, expected, "{why}");
        }
    }

    #[test]
    fn what_sniper_sent_itself_is_no_page_of_another_site() {
        let sent = [
            ("Origin", "https://widget.example.net"),
            ("Cookie", SIGNED_IN),
        ];
        for (note, count) in [(REPLAY_NOTE, 0), (OTHER_SITE_NOTE, 0), (IMPORTED_NOTE, 1)] {
            let mut record = handshake("chat.example.com", "/ws", &sent, 101);
            record.notes = vec![note.to_string()];
            assert_eq!(found(&record).len(), count, "{note}");
        }
    }

    #[test]
    fn each_site_that_may_is_listed_once_for_a_host() {
        let mut rescan = Rescan::new(ScannerConfig::default());
        for (origin, path) in [
            ("https://a.example.net", "/ws/1"),
            ("https://a.example.net", "/ws/2"),
            ("https://b.example.org", "/ws/1"),
        ] {
            let sent = [("Origin", origin), ("Cookie", SIGNED_IN)];
            rescan.scan(&handshake("chat.example.com", path, &sent, 101));
        }
        let (found, _) = rescan.finish();
        let found: Vec<_> = found.iter().filter(|it| it.title == TITLE).collect();
        let origins: Vec<_> = found.iter().map(|it| it.evidence.as_str()).collect();
        assert_eq!(
            origins,
            [
                "Origin: https://b.example.org",
                "Origin: https://a.example.net"
            ]
        );
        let line = found[0]
            .location
            .as_ref()
            .map(|it| (it.side.as_str(), it.line));
        // The start line, the Host that is added, and two headers before it.
        assert_eq!(line, Some(("request", Some(5))));
    }
}
