//! A host that the request named beside the one it went to, in the links or
//! the redirect of its answer. A cache keeps that answer for everybody, and a
//! mail with a link made the same way leads its reader to the other host.

use super::{
    host_is_ip_literal, is_binary_body, make_finding, next_char_boundary, previous_char_boundary,
    returned_input, site_of, truncate_evidence, ScannerFinding, Severity,
};
use crate::{model::TransactionRecord, scope::host_without_port};

const NAMES: [&str; 6] = [
    "x-forwarded-host",
    "x-host",
    "x-forwarded-server",
    "x-original-host",
    "x-http-host-override",
    "forwarded",
];

pub(super) fn finding(record: &TransactionRecord) -> Option<ScannerFinding> {
    let response = record.response.as_ref()?;
    let request = &record.request;
    let server = host_without_port(&record.host).to_ascii_lowercase();
    let sent = request.headers.iter().filter_map(|header| {
        let name = header.name.to_ascii_lowercase();
        let value = match &*name {
            "forwarded" => {
                let mut parts = header.value.split([';', ',']);
                parts.find_map(|it| it.trim().strip_prefix("host="))?
            }
            // Asked at the address of its server, the site says its own name.
            "host" if !host_is_ip_literal(&record.host) && record.host.contains('.') => {
                &header.value
            }
            _ if NAMES.contains(&&*name) => &header.value,
            _ => return None,
        };
        let host = value.trim().trim_matches('"').to_ascii_lowercase();
        let host = host.split(':').next()?.to_string();
        let fits = host.contains('.')
            && host.len() < 200
            && host
                .bytes()
                .all(|it| it.is_ascii_alphanumeric() || matches!(it, b'.' | b'-'))
            && site_of(&host) != site_of(&server);
        fits.then_some((header.name.as_str(), name == "host", host))
    });
    // A header that whoever asks can set for a cache says more than Host.
    let mut sent: Vec<_> = sent.collect();
    sent.sort_by_key(|(_, is_host, _)| *is_host);
    sent.into_iter().find_map(|(name, is_host, host)| {
        let has = |text: &str| text.to_ascii_lowercase().contains(&host);
        let elsewhere = |header: &str| request.header_value(header).is_some_and(has);
        if has(&record.path) || elsewhere("origin") || elsewhere("referer") || has(&request.body_preview) {
            return None;
        }
        let link = format!("//{host}");
        let ends = |text: &str, at: usize| {
            let next = text.as_bytes().get(at + link.len());
            next.is_none_or(|it| !(it.is_ascii_alphanumeric() || matches!(it, b'.' | b'-' | b'@')))
        };
        let location = response.header_value("location").unwrap_or("");
        let (place, evidence) = if location
            .to_ascii_lowercase()
            .match_indices(&link)
            .next()
            .is_some_and(|(at, _)| at <= 6 && ends(location, at))
        {
            ("its redirect", format!("Location: {}", truncate_evidence(location, 120)))
        } else {
            if is_binary_body(response) {
                return None;
            }
            let body = response.body_preview.as_str();
            let links = [link.clone(), format!("\\/\\/{host}")];
            let at = links.iter().find_map(|link| {
                body.match_indices(link.as_str())
                    .map(|(at, _)| (at, at + link.len()))
                    .find(|(at, end)| {
                        let next = body.as_bytes().get(*end);
                        body[..*at].ends_with([':', '"', '\'', '=', '('])
                            && next.is_none_or(|it| !(it.is_ascii_alphanumeric() || matches!(it, b'.' | b'-' | b'@')))
                    })
            })?;
            let from = previous_char_boundary(body, at.0.saturating_sub(40));
            let to = next_char_boundary(body, (at.1 + 40).min(body.len()));
            ("a link of it", body[from..to].to_string())
        };
        let cached = ["age", "x-cache", "cf-cache-status"]
            .iter()
            .any(|it| response.header_value(it).is_some());
        let then = match (cached, is_host) {
            (true, _) => " A cache answered or passed it on: look at whether it keeps this for others.",
            (_, true) => " Look at the links that the server mails, as the one of a password reset.",
            _ => " A cache in front may keep it for others, and a link that is mailed may be made the same way.",
        };
        Some(make_finding(
            record,
            if is_host { Severity::Low } else { Severity::Medium },
            returned_input::CATEGORY,
            format!("{} leads the links of the answer", canonical(name)),
            format!("The request named another host in {name}, and the answer has it in {place}.{then}"),
            evidence,
        ))
    })
}

/// One title for a name, however it was written.
fn canonical(name: &str) -> String {
    let parts = name.split('-').map(|part| {
        let part = part.to_ascii_lowercase();
        let mut chars = part.chars();
        match (&*part, chars.next()) {
            ("http", _) => "HTTP".to_string(),
            (_, Some(first)) => first.to_ascii_uppercase().to_string() + chars.as_str(),
            _ => String::new(),
        }
    });
    parts.collect::<Vec<_>>().join("-")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scanner::{scan_transaction, ScannerConfig};
    use serde_json::json;

    fn listed(
        path: &str,
        asked: &[(&str, &str)],
        answered: &[(&str, &str)],
        body: &str,
    ) -> Vec<ScannerFinding> {
        listed_at("www.example.com", path, asked, answered, body)
    }

    fn listed_at(
        host: &str,
        path: &str,
        asked: &[(&str, &str)],
        answered: &[(&str, &str)],
        body: &str,
    ) -> Vec<ScannerFinding> {
        let headers = |all: &[(&str, &str)]| {
            let all = all
                .iter()
                .map(|(name, value)| json!({ "name": name, "value": value }));
            all.collect::<Vec<_>>()
        };
        let record = TransactionRecord::http(
            chrono::Utc::now(),
            "GET".into(),
            "https".into(),
            host.into(),
            path.into(),
            Some(200),
            1,
            serde_json::from_value(json!({ "headers": headers(asked) })).unwrap(),
            Some(
                serde_json::from_value(json!({
                    "headers": headers(answered), "body_preview": body,
                }))
                .unwrap(),
            ),
            vec![],
            None,
            None,
        );
        let mut config = ScannerConfig::default();
        for (rule, on) in &mut config.rules {
            *on = rule == "input";
        }
        scan_transaction(&record, &config)
    }

    #[test]
    fn a_host_that_was_sent_and_comes_back_is_listed() {
        let page = "<link rel=canonical href=\"https://other.example.org/a\">";
        let title = "X-Forwarded-Host leads the links of the answer";
        for (asked, answered, body) in [
            (
                ("X-Forwarded-Host", "other.example.org"),
                ("Content-Type", "text/html"),
                page,
            ),
            (
                ("x-forwarded-host", "other.example.org:443"),
                ("Age", "3"),
                "<script src=//other.example.org/a.js>",
            ),
            (
                ("X-Forwarded-Host", "other.example.org"),
                ("Location", "https://other.example.org/login"),
                "",
            ),
            (
                ("X-Forwarded-Host", "other.example.org"),
                ("A", "b"),
                "{\"next\":\"https:\\/\\/other.example.org\\/2\"}",
            ),
        ] {
            let found = listed("/a", &[asked], &[answered], body);
            assert_eq!(found.len(), 1, "{asked:?} {body}: {found:?}");
            assert_eq!(
                (&*found[0].title, &found[0].severity),
                (title, &Severity::Medium)
            );
        }
        let found = listed(
            "/a",
            &[("Forwarded", "for=1.2.3.4;host=other.example.org")],
            &[],
            page,
        );
        assert_eq!(found[0].title, "Forwarded leads the links of the answer");
        let found = listed("/a", &[("Host", "other.example.org")], &[], page);
        assert_eq!(
            (&*found[0].title, &found[0].severity),
            ("Host leads the links of the answer", &Severity::Low)
        );
    }

    #[test]
    fn a_host_that_is_there_anyway_is_none() {
        let sent = ("X-Forwarded-Host", "other.example.org");
        let page = "<a href=\"https://other.example.org/a\">";
        for (path, asked, body) in [
            // The site itself, and a page that says it as a text.
            (
                "/a",
                vec![("X-Forwarded-Host", "cdn.example.com")],
                "<a href=\"https://cdn.example.com/a\">",
            ),
            (
                "/a",
                vec![("Host", "www.example.com")],
                "<a href=\"https://www.example.com/a\">",
            ),
            ("/a", vec![sent], "<p>Unknown host other.example.org</p>"),
            (
                "/a",
                vec![sent],
                "<a href=\"https://other.example.org.example.com/a\">",
            ),
            (
                "/a",
                vec![sent],
                "<a href=\"https://example.com/?u=//other.example.orgs\">",
            ),
            ("/a", vec![], page),
            ("/a", vec![("X-Forwarded-For", "other.example.org")], page),
            // Named elsewhere in the request.
            ("/a?u=other.example.org", vec![sent], page),
            (
                "/a",
                vec![sent, ("Referer", "https://other.example.org/")],
                page,
            ),
            (
                "/a",
                vec![sent, ("Origin", "https://other.example.org")],
                page,
            ),
        ] {
            let found = listed(path, &asked, &[], body);
            assert!(found.is_empty(), "{path} {asked:?} {body}: {found:?}");
        }
        let to = [(
            "Location",
            "https://example.com/?next=https://other.example.org/",
        )];
        assert!(listed("/a", &[sent], &to, "").is_empty());
        // The site itself, asked at the address of its server.
        for server in ["192.0.2.7", "[2001:db8::7]", "localhost"] {
            let host = [("Host", "other.example.org")];
            let found = listed_at(server, "/a", &host, &[], page);
            assert!(found.is_empty(), "{server}: {found:?}");
            assert_eq!(listed_at(server, "/a", &[sent], &[], page).len(), 1);
        }
        // The host of an HTTPS request is kept with its port, and Host has none.
        for server in ["www.example.com:443", "other.example.org:8443"] {
            let own = server.split(':').next().unwrap();
            let page = format!(r#"<link rel="canonical" href="https://{own}/">"#);
            let found = listed_at(server, "/a", &[("Host", own)], &[], &page);
            assert!(found.is_empty(), "{server}: {found:?}");
        }
        let page_of_another = listed_at("www.example.com:443", "/a", &[sent], &[], page);
        assert_eq!(page_of_another.len(), 1);
    }
}
