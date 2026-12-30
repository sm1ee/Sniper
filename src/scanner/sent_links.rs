//! A sign-in link that reaches another site. An analytics script sends the
//! address of the page it is on, and on the way back from a sign-in, or on the
//! page of a reset mail, that address has a code or a token in it. Whoever
//! reads the requests there can use it.

use std::borrow::Cow;

use url::Url;

use super::{
    is_session_token_parameter_name, line_number_for_record_side, location_for_line, make_finding,
    origin_is_same_site, response_is_snipers_own, returned_input::values,
    session_token_value_looks_sensitive, truncate_evidence, FindingLocation, ScannerFinding,
    Severity,
};
use crate::{model::TransactionRecord, scope::is_host_in_scope, service_map::path_group};

pub(crate) const TITLE: &str = "Sign-in link sent to another site";

/// Whether a parameter of this name signs in. Not `sid` and its like: under
/// those, a page keeps the numbers of its visits too.
fn signs_in(name: &str) -> bool {
    is_session_token_parameter_name(name)
        && !matches!(name, "sessionid" | "session_id" | "sid" | "api_key")
        || matches!(
            name,
            "id_token"
                | "refresh_token"
                | "login_token"
                | "magic_token"
                | "reset_token"
                | "reset_password_token"
                | "password_reset_token"
                | "confirmation_token"
                | "verification_token"
                | "invitation_token"
        )
}

/// The parameter of a link that signs in, behind its `?` or its `#`.
fn secret_in(link: &Url) -> Option<String> {
    let after = url::form_urlencoded::parse(link.fragment().unwrap_or("").as_bytes());
    let pairs: Vec<_> = (link.query_pairs().chain(after))
        .map(|(name, value)| (name.to_ascii_lowercase(), value.into_owned()))
        .collect();
    let of_a_sign_in = pairs.iter().any(|(name, _)| name == "state");
    let found = pairs.into_iter().find(|(name, value)| {
        (signs_in(name) || name == "code" && of_a_sign_in)
            && session_token_value_looks_sensitive(name, value)
    });
    found.map(|(name, _)| name)
}

/// Whether the request is to who signs the person in, and so made the code.
/// The link can say who that is.
fn is_identity_provider(record: &TransactionRecord, link: &Url) -> bool {
    let issued = |(name, value): (Cow<str>, Cow<str>)| {
        name == "iss" && origin_is_same_site(&value, &record.scheme, &record.host)
    };
    let path = record.path.split(['?', '#']).next().unwrap_or("");
    let mut words = path.split(|it: char| !it.is_ascii_alphanumeric());
    link.query_pairs().any(issued)
        || (record.host.split('.').next()).is_some_and(|it| {
            matches!(
                &*it.to_ascii_lowercase(),
                "accounts" | "auth" | "id" | "identity" | "idp" | "login" | "signin" | "sso"
            )
        })
        || words.any(|it| {
            let it = it.to_ascii_lowercase();
            it.starts_with("oauth")
                || it.starts_with("openid")
                || matches!(&*it, "authorize" | "oidc" | "saml" | "saml2" | "token")
        })
}

/// The first sign-in link of a site in Scope that this request takes to
/// another one.
pub(crate) fn finding(
    record: &TransactionRecord,
    include: &[String],
    exclude: &[String],
) -> Option<ScannerFinding> {
    // What the person sends by hand goes where they want it.
    if record.is_sent_by_sniper() || response_is_snipers_own(record) {
        return None;
    }
    if !include.is_empty() && is_host_in_scope(&record.host, include, exclude) {
        return None;
    }
    let request = record.original_request.as_ref().unwrap_or(&record.request);
    let referer = request.header_value("referer").map(str::to_string);
    let mut sent = values(&record.path, request);
    sent.extend(referer.map(|link| ("Referer".to_string(), link)));
    sent.iter().find_map(|(name, value)| {
        let link = Url::parse(value.trim()).ok()?;
        let host = link.host_str()?;
        if !matches!(link.scheme(), "http" | "https")
            || !is_host_in_scope(host, include, exclude)
            || origin_is_same_site(link.as_str(), link.scheme(), &record.host)
        {
            return None;
        }
        let secret = secret_in(&link)?;
        if is_identity_provider(record, &link) {
            return None;
        }
        let path = path_group(link.path()).unwrap_or_else(|| link.path().to_string());
        let origin = link.origin().ascii_serialization();
        let sign = if link
            .query_pairs()
            .any(|(it, _)| it.to_ascii_lowercase() == secret)
        {
            '?'
        } else {
            '#'
        };
        let name = truncate_evidence(name, 60);
        let mut finding = make_finding(
            record,
            Severity::Medium,
            "auth",
            TITLE,
            format!(
                "This request takes the address of a page of {host} to {}, with the {secret} \
                 that is in it. Whoever reads the requests there can use it for as long as it \
                 is valid.",
                record.host
            ),
            format!("{name}: {origin}{path}{sign}{secret}=***"),
        );
        let line = line_number_for_record_side(record, "request", &format!("{name}:"));
        finding.location = Some(match line.filter(|_| name == "Referer") {
            Some(line) => location_for_line(record, "request", line),
            None if record.path.contains(&format!("{name}=")) => {
                location_for_line(record, "request", 1)
            }
            None => FindingLocation {
                side: "request".into(),
                section: "body".into(),
                line: None,
            },
        });
        Some(finding)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn request(host: &str, path: &str, referer: &str, sent: (&str, &str)) -> TransactionRecord {
        let (kind, body) = sent;
        let headers = json!([
            { "name": "Referer", "value": referer },
            { "name": "Content-Type", "value": kind },
        ]);
        TransactionRecord::http(
            chrono::Utc::now(),
            if body.is_empty() { "GET" } else { "POST" }.into(),
            "https".into(),
            host.into(),
            path.into(),
            Some(204),
            1,
            serde_json::from_value(
                json!({ "headers": headers, "body_preview": body, "content_type": kind }),
            )
            .unwrap(),
            Some(serde_json::from_value(json!({})).unwrap()),
            vec![],
            None,
            None,
        )
    }

    #[test]
    fn a_link_that_signs_in_is_found_where_another_site_gets_it() {
        const RESET: &str = "https://shop.example.com/reset?token=8f3b1c9d2e7a4f60";
        const HOME: &str = "https://shop.example.com/";
        const STATS: &str = "stats.example.org";
        const NOTHING: (&str, &str) = ("", "");
        let encoded = |link: &str| -> String {
            url::form_urlencoded::byte_serialize(link.as_bytes()).collect()
        };
        let collect = |link: &str| format!("/collect?v=2&dl={}", encoded(link));
        let back = "https://shop.example.com/callback?code=4a7d1ed414474e40&state=xyz12345";
        let json_body = json!({ "page": { "url": RESET } }).to_string();
        // An event in each line, as a beacon has them.
        let lines = format!("{{\"id\":1}}\n{json_body}\n");
        let form = format!("a=1&page={}", encoded(RESET));
        for (why, host, path, referer, sent, expected) in [
            (
                "in the address of the page",
                STATS,
                collect(RESET),
                HOME,
                NOTHING,
                Some("dl: https://shop.example.com/reset?token=***"),
            ),
            (
                "a code of a sign-in",
                STATS,
                collect(back),
                HOME,
                NOTHING,
                Some("dl: https://shop.example.com/callback?code=***"),
            ),
            (
                "in the Referer",
                STATS,
                "/pixel.gif".to_string(),
                RESET,
                NOTHING,
                Some("Referer: https://shop.example.com/reset?token=***"),
            ),
            (
                "after the #",
                STATS,
                collect("https://shop.example.com/7/in#access_token=8f3b1c9d2e7a4f60&type=bearer"),
                HOME,
                NOTHING,
                Some("dl: https://shop.example.com/{number}/in#access_token=***"),
            ),
            (
                "in JSON",
                STATS,
                "/events".to_string(),
                HOME,
                ("text/plain;charset=UTF-8", lines.as_str()),
                Some("url: https://shop.example.com/reset?token=***"),
            ),
            (
                "in a form",
                STATS,
                "/events".to_string(),
                HOME,
                ("application/x-www-form-urlencoded", form.as_str()),
                Some("page: https://shop.example.com/reset?token=***"),
            ),
            ("the same site", "log.example.com", collect(RESET), RESET, NOTHING, None),
            (
                "a page that signs nobody in",
                STATS,
                collect("https://shop.example.com/sale?code=SUMMER2026&token=1&page=2"),
                HOME,
                NOTHING,
                None,
            ),
            (
                "a site outside Scope",
                STATS,
                collect("https://blog.example.net/reset?token=8f3b1c9d2e7a4f60"),
                HOME,
                NOTHING,
                None,
            ),
            // It made the code.
            (
                "the identity provider",
                "idp.example.org",
                "/oauth2/token".to_string(),
                back,
                ("application/x-www-form-urlencoded", "grant_type=authorization_code"),
                None,
            ),
            (
                "as it names itself",
                "idp.example.org",
                "/logo.svg".to_string(),
                "https://shop.example.com/callback?code=4a7d1ed414474e40&state=1&iss=https%3A%2F%2Fidp.example.org",
                NOTHING,
                None,
            ),
            (
                "as its host is called, with a port and in capitals",
                "LOGIN.example.org:443",
                "/logo.svg".to_string(),
                back,
                NOTHING,
                None,
            ),
            // The person says that it is a part of the same target.
            ("in Scope as well", "cdn.example.edu", collect(RESET), HOME, NOTHING, None),
        ] {
            let record = request(host, &path, referer, sent);
            let include = ["*.example.com", "cdn.example.edu"].map(String::from);
            let found = finding(&record, &include, &[]);
            let evidence = found.as_ref().map(|it| it.evidence.as_str());
            assert_eq!(evidence, expected, "{why}");
            if let Some(found) = found {
                let told = serde_json::to_string(&(&found.title, &found.detail)).unwrap();
                assert!(!told.contains("8f3b1c9d") && !told.contains("4a7d1ed4"), "{why}: {told}");
                assert_eq!(found.location.unwrap().side, "request", "{why}");
            }
        }
        let mut by_hand = request(STATS, &collect(RESET), HOME, NOTHING);
        assert!(
            finding(&by_hand, &[], &[]).is_some(),
            "no Scope is all of it"
        );
        by_hand.notes = vec![crate::model::REPLAY_NOTE.into()];
        assert!(finding(&by_hand, &[], &[]).is_none(), "the person sent it");
    }

    #[test]
    fn a_rescan_lists_each_link_once_for_each_site_that_gets_it() {
        let mut rescan = super::super::Rescan::new(Default::default())
            .with_scope((vec!["shop.example.com".into()], vec![]));
        for (host, token) in [
            ("a.example.org", "8f3b1c9d2e7a4f60"),
            ("a.example.org", "1c9d2e7a4f608f3b"),
            ("b.example.org", "8f3b1c9d2e7a4f60"),
        ] {
            let link = format!("https://shop.example.com/reset?token={token}");
            rescan.scan(&request(host, "/pixel.gif", &link, ("", "")));
        }
        let (found, _) = rescan.finish();
        let hosts = found.iter().filter(|it| it.title == TITLE);
        assert_eq!(
            hosts.map(|it| it.host.as_str()).collect::<Vec<_>>(),
            ["b.example.org", "a.example.org"]
        );
    }
}
