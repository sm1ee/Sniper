//! Secrets and personal data that one pattern cannot tell: a cloud key counts
//! with the secret beside it, a resident registration number by its date and
//! its last digit, and a claim of a JWT by its name.

use std::{collections::HashSet, ops::Range, sync::LazyLock};

use chrono::{Datelike, Utc};
use regex::Regex;
use serde_json::Value;

use super::{
    at_least, contains_ascii_ci, location_for_line, make_finding, next_char_boundary,
    previous_char_boundary, request_names, secret_candidate_is_masked,
    secret_candidate_is_placeholder, truncate_evidence, ScannerFinding, Severity, MOST_SEARCHED,
};
use crate::model::{MessageRecord, TransactionRecord};

pub(super) const AWS_KEY: &str = "AWS access key with its secret in response";
pub(super) const TEMPORARY_AWS_KEY: &str = "Temporary AWS credentials in response";
pub(super) const RESIDENT_NUMBER: &str = "Resident registration number in response";
/// How far from the ID of an AWS key its secret stands.
const BESIDE: usize = 400;

/// The ID of an AWS key that has its secret beside it, and where the secret is.
/// An ID alone is in each signed URL, and gives nothing.
pub(super) fn aws_key(body: &str) -> Option<(Range<usize>, Range<usize>)> {
    static ID: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\b(?:AKIA|ASIA)[A-Z2-7]{16}\b").expect("valid"));
    static SECRET: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[A-Za-z0-9/+]{40,}=*").expect("valid"));
    ID.find_iter(body).take(20).find_map(|id| {
        let from = previous_char_boundary(body, id.start().saturating_sub(BESIDE));
        let to = next_char_boundary(body, (id.end() + BESIDE).min(body.len()));
        let near = &body[from..to];
        // As the documentation of AWS writes its samples.
        if id.as_str().ends_with("EXAMPLE") || !contains_ascii_ci(near, "secret") {
            return None;
        }
        // Of random signs, not a digest in hex or a word in capitals.
        let random = |it: &str| {
            [
                u8::is_ascii_digit,
                u8::is_ascii_uppercase,
                u8::is_ascii_lowercase,
            ]
            .iter()
            .all(|kind| it.as_bytes().iter().any(kind))
        };
        let secret = SECRET
            .find_iter(near)
            .find(|it| it.len() == 40 && random(it.as_str()))?;
        Some((id.range(), from + secret.start()..from + secret.end()))
    })
}

pub(super) fn aws_key_finding(
    record: &TransactionRecord,
    body: &str,
    id: Range<usize>,
) -> ScannerFinding {
    let id = &body[id];
    let (severity, title, detail) = if id.starts_with("ASIA") {
        (
            Severity::Low,
            TEMPORARY_AWS_KEY,
            "The answer gives its client credentials of an AWS role, as Cognito does. What the \
             role may do beyond the needs of the app is worth a look.",
        )
    } else {
        (
            Severity::High,
            AWS_KEY,
            "The answer has the ID of an AWS key and its secret. Whoever reads it acts as the \
             user of that key until it is deleted.",
        )
    };
    make_finding(record, severity, "disclosure", title, detail, id)
}

/// Whether the private key at `at` is that of a Google Cloud service account:
/// its file says what it is a few lines before the key or after it.
pub(super) fn is_a_service_account(body: &str, at: usize) -> bool {
    let from = previous_char_boundary(body, at.saturating_sub(1024));
    let to = next_char_boundary(body, (at + 4096).min(body.len()));
    body[from..to].contains("service_account")
}

/// Whether thirteen digits are a resident registration number: a date of birth,
/// a digit for the century and the sex, and at the end a sum of the rest. The
/// numbers given out since October 2020 have no such sum, and are not told
/// from any other. So a date of these days is that of an order, and so is one of
/// somebody who would be a hundred.
fn is_a_resident_number(digits: &[u8], this_year: i32) -> bool {
    let digit = |at: usize| u32::from(digits[at] - b'0');
    let pair = |at: usize| digit(at) * 10 + digit(at + 1);
    let sum: u32 = (0..12).map(|at| digit(at) * (at as u32 % 8 + 2)).sum();
    // Of a foreigner, two more.
    let more = if digit(6) > 4 { 13 } else { 11 };
    let can_be = match digit(6) {
        3 | 4 | 7 | 8 => pair(0) * 100 + pair(2) < 2010,
        _ => this_year - (1900 + pair(0) as i32) < 100,
    };
    (1..=12).contains(&pair(2))
        && (1..=31).contains(&pair(4))
        && (1..=8).contains(&digit(6))
        && can_be
        && (more - sum % 11) % 10 == digit(12)
}

/// The resident registration numbers in an answer. The finding has none of
/// their digits but the one for the century.
pub(super) fn resident_numbers(
    record: &TransactionRecord,
    response: &MessageRecord,
) -> Option<ScannerFinding> {
    let body = &response.body_preview;
    let bytes = body.as_bytes();
    let digits_only = |range: Range<usize>| {
        let part = bytes.get(range)?;
        part.iter().all(u8::is_ascii_digit).then_some(part)
    };
    let this_year = Utc::now().year();
    let (mut seen, mut left) = (HashSet::new(), MOST_SEARCHED);
    let mut found = 0;
    let mut first = None;
    for (at, _) in body.match_indices('-') {
        let Some(born) = at.checked_sub(6).and_then(|from| digits_only(from..at)) else {
            continue;
        };
        let Some(rest) = digits_only(at + 1..at + 8) else {
            continue;
        };
        let alone = |byte: Option<&u8>| {
            byte.is_none_or(|byte| !byte.is_ascii_alphanumeric() && !matches!(byte, b'-' | b'_'))
        };
        let before = at.checked_sub(7).map(|it| &bytes[it]);
        if alone(before)
            && alone(bytes.get(at + 8))
            && is_a_resident_number(&[born, rest].concat(), this_year)
            && seen.insert(&body[at - 6..at + 8])
            && !request_names(record, &body[at - 6..at + 8], &mut left)
        {
            found += 1;
            first.get_or_insert(at);
        }
    }
    let at = first?;
    let (severity, detail) = match found {
        1 => (
            Severity::Medium,
            "The answer has a resident registration number with all of its digits.".to_string(),
        ),
        many => (
            Severity::High,
            format!(
                "The answer has the resident registration numbers of {}{many} people.",
                at_least(left)
            ),
        ),
    };
    let shown = format!("******-{}******", &body[at + 1..at + 2]);
    let mut finding = make_finding(
        record,
        severity,
        "disclosure",
        RESIDENT_NUMBER,
        detail,
        shown,
    );
    let line = body[..at].matches('\n').count() + response.headers.len() + 3;
    finding.location = Some(location_for_line(record, "response", line));
    Some(finding)
}

/// The claims of a JWT that hold a secret, by name or by the form of a password
/// hash. Its payload is only encoded, and whoever gets the token reads it.
pub(super) fn secret_claims(payload: &Value) -> Vec<String> {
    let named = |name: &str| {
        let name: String = name
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .collect::<String>()
            .to_ascii_lowercase();
        matches!(
            name.as_str(),
            "password"
                | "passwd"
                | "pwd"
                | "userpassword"
                | "passwordhash"
                | "hashedpassword"
                | "secret"
                | "clientsecret"
                | "secretkey"
                | "apikey"
                | "apisecret"
                | "privatekey"
                | "totpsecret"
                | "cardnumber"
                | "creditcard"
                | "cvv"
                | "ssn"
        )
    };
    let hash = |value: &str| {
        ["$2a$", "$2b$", "$2y$", "$argon2", "$6$", "{bcrypt}"]
            .iter()
            .any(|start| value.starts_with(start))
    };
    let mut found = Vec::new();
    let mut rest = vec![(String::new(), payload)];
    while let Some((path, value)) = rest.pop() {
        let name = path.rsplit('.').next().unwrap_or("");
        match value {
            Value::String(text)
                if hash(text)
                    || named(name)
                        && text.len() >= 4
                        && !secret_candidate_is_masked(text)
                        && !secret_candidate_is_placeholder(text) =>
            {
                found.push(path);
            }
            Value::Object(fields) => {
                let path = |name: &str| match path.is_empty() {
                    true => name.to_string(),
                    false => format!("{path}.{name}"),
                };
                rest.extend(fields.iter().rev().map(|(name, it)| (path(name), it)));
            }
            _ => {}
        }
    }
    found
}

pub(super) const SECRET_CLAIM: &str = "Secret in the payload of a JWT";

pub(super) fn secret_claims_finding(
    record: &TransactionRecord,
    token: &str,
    claims: &[String],
) -> ScannerFinding {
    let (claims, more) = (claims.join(", "), token.find('.').unwrap_or(0));
    make_finding(
        record,
        Severity::Medium,
        "jwt",
        SECRET_CLAIM,
        format!(
            "The payload of a JWT is encoded, not encrypted. Whoever gets this one reads its {}.",
            truncate_evidence(&claims, 200)
        ),
        // Not its payload, which has the secret.
        &token[..more],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scanner::{scan_transaction, ScannerConfig, INTERNAL_IP};
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    use serde_json::json;

    fn listed(kind: &str, body: &str, path: &str, token: &str) -> Vec<ScannerFinding> {
        let request = json!({ "headers": [{ "name": "Authorization", "value": token }] });
        let answer = json!({
            "headers": [{ "name": "Content-Type", "value": kind }],
            "body_preview": body, "content_type": kind,
        });
        let record = TransactionRecord::http(
            chrono::Utc::now(),
            "GET".into(),
            "https".into(),
            "example.com".into(),
            path.into(),
            Some(200),
            1,
            serde_json::from_value(request).unwrap(),
            Some(serde_json::from_value(answer).unwrap()),
            vec![],
            None,
            None,
        );
        let mut config = ScannerConfig::default();
        for (rule, on) in &mut config.rules {
            *on = rule == "disclosure" || rule == "jwt";
        }
        let mut found = scan_transaction(&record, &config);
        found.retain(|it| it.title != "JWT without expiration");
        found
    }

    fn titles(kind: &str, body: &str) -> Vec<String> {
        let found = listed(kind, body, "/", "");
        found.into_iter().map(|it| it.title).collect()
    }

    const JSON: &str = "application/json";

    #[test]
    fn an_aws_key_counts_with_its_secret_beside_it() {
        let lasting = concat!("AKIA", "Q3EGSAMPLE7TESTX");
        let temporary = concat!("ASIA", "Q3EGSAMPLE7TESTX");
        let secret = concat!("wJalrXUtnFEMI/K7MDENG/", "bPxRfiCYsample9KEY");
        let digest = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b";
        for (kind, body, expected) in [
            (
                "text/plain",
                format!("[default]\naws_access_key_id = {lasting}\naws_secret_access_key = {secret}\n"),
                vec![AWS_KEY],
            ),
            (
                "text/csv",
                format!("Access key ID,Secret access key\n{lasting},{secret}\n"),
                vec![AWS_KEY],
            ),
            (
                "application/javascript",
                format!("S3({{accessKeyId:\"{lasting}\",secretAccessKey:\"{secret}\"}})"),
                vec![AWS_KEY],
            ),
            // What Cognito gives an app, once and not also as a secret key.
            (
                JSON,
                json!({ "Credentials": { "AccessKeyId": temporary, "SecretKey": secret } }).to_string(),
                vec![TEMPORARY_AWS_KEY],
            ),
            // An ID alone, as a signed URL has it.
            (
                JSON,
                format!("{{\"url\":\"https://s3.example.com/a?X-Amz-Credential={lasting}%2F20261224\"}}"),
                vec![],
            ),
            (
                JSON,
                format!("{{\"key\":\"{lasting}\",\"secret\":\"***\",\"etag\":\"{digest}\"}}"),
                vec![],
            ),
            // The pair that the documentation of AWS shows.
            (
                "application/javascript",
                format!(
                    "{{accessKeyId:'{}',secretAccessKey:'{}'}}",
                    concat!("AKIA", "IOSFODNN7EXAMPLE"),
                    concat!("wJalrXUtnFEMI/K7MDENG/", "bPxRfiCYEXAMPLEKEY"),
                ),
                vec![],
            ),
            // Far apart, and an ID that is part of a longer word.
            (
                "text/plain",
                format!("{lasting} secret {} {secret}", "- ".repeat(300)),
                vec![],
            ),
            ("text/plain", format!("x{lasting} secret {secret}"), vec![]),
        ] {
            assert_eq!(titles(kind, &body), expected, "{body}");
        }
    }

    #[test]
    fn a_service_account_is_one_finding_and_says_what_it_is() {
        let key = concat!("-----BEGIN ", "PRIVATE KEY-----\n");
        let key = format!("{key}{}\n", "MIIEvQIBADANBgkqhkiG9w0BAQEFAASC".repeat(2));
        let account = json!({
            "type": "service_account", "project_id": "sample", "private_key": key,
            "client_email": "app@sample.iam.gserviceaccount.com",
        });
        for (body, expected) in [
            (
                account.to_string(),
                "Google Cloud service account key detected in response",
            ),
            (
                json!({ "private_key": key }).to_string(),
                "Private Key detected in response",
            ),
        ] {
            assert_eq!(titles(JSON, &body), [expected]);
        }
        // The account without its key.
        let named = json!({ "type": "service_account", "client_email": "app@sample.iam" });
        assert!(titles(JSON, &named.to_string()).is_empty());
    }

    /// The thirtieth or thirty-first of February, so that it is nobody's.
    fn resident_number(first_twelve: &str) -> String {
        let is_one =
            |last: &i32| is_a_resident_number(format!("{first_twelve}{last}").as_bytes(), 2026);
        let last = (0..10).find(is_one);
        format!(
            "{}-{}{}",
            &first_twelve[..6],
            &first_twelve[6..],
            last.unwrap()
        )
    }

    #[test]
    fn a_resident_number_is_told_by_its_date_and_its_last_digit() {
        let (one, two) = (
            resident_number("800231123456"),
            resident_number("010230412345"),
        );
        let foreigner = resident_number("900230512345");
        let wrong = |number: &str| {
            let (rest, last) = number.split_at(13);
            format!("{rest}{}", (last.parse::<u32>().unwrap() + 1) % 10)
        };
        let page = "text/html";
        for (kind, body, expected) in [
            (
                JSON,
                json!({ "no": one }).to_string(),
                Some(Severity::Medium),
            ),
            (page, format!("<td>{one}</td>"), Some(Severity::Medium)),
            (
                page,
                format!("<td>{foreigner}</td>"),
                Some(Severity::Medium),
            ),
            (JSON, json!([one, one]).to_string(), Some(Severity::Medium)),
            (JSON, json!([one, two]).to_string(), Some(Severity::High)),
            // Another last digit, a date that is none, a masked one, parts of
            // longer numbers, an account number, and a sample in a script.
            (JSON, json!({ "no": wrong(&one) }).to_string(), None),
            (JSON, json!({ "no": "801331-1234567" }).to_string(), None),
            (JSON, json!({ "no": "800231-1******" }).to_string(), None),
            (JSON, json!({ "no": format!("1{one}") }).to_string(), None),
            (JSON, json!({ "no": format!("{one}-01") }).to_string(), None),
            (JSON, json!({ "no": "110-234-567890" }).to_string(), None),
            ("application/javascript", format!("var a='{one}'"), None),
        ] {
            let found = listed(kind, &body, "/", "");
            let severity = found.first().map(|it| it.severity.clone());
            assert_eq!(
                (severity, found.len()),
                (expected.clone(), usize::from(expected.is_some())),
                "{body}"
            );
            for finding in found {
                assert_eq!(finding.title, RESIDENT_NUMBER);
                assert!(
                    finding.evidence.starts_with("******-"),
                    "{}",
                    finding.evidence
                );
            }
        }
        // What the client asked about.
        assert!(listed(
            JSON,
            &json!({ "no": one }).to_string(),
            &format!("/?no={one}"),
            ""
        )
        .is_empty());
    }

    // One of ten numbers with a date in front, such as those of the orders of a day, has the
    // last digit too.
    #[test]
    fn a_resident_number_is_of_somebody_who_can_live_and_has_such_a_digit() {
        let is_one = |first_twelve: &str, year: i32| {
            let digits = |last: u8| format!("{first_twelve}{last}").into_bytes();
            (0..10).any(|last| is_a_resident_number(&digits(last), year))
        };
        for (first_twelve, expected) in [
            // The century of 1900: 1 and 2, and 5 and 6 of foreigners.
            ("261230100000", false),
            ("260101200471", false),
            ("261230500000", false),
            ("270101100000", true),
            ("270101600000", true),
            ("800231123456", true),
            // That of 2000: 3 and 4, and 7 and 8.
            ("200930300000", true),
            ("201001300000", false),
            ("201001700000", false),
            ("261230400000", false),
            ("010230412345", true),
            ("010230812345", true),
        ] {
            assert_eq!(is_one(first_twelve, 2026), expected, "{first_twelve}");
        }
        assert!(!is_one("270101100000", 2027));
    }

    // The request is searched for a value and not for each place that has it,
    // and not without an end for any number of values.
    #[test]
    fn a_large_request_is_not_searched_for_each_match() {
        let address = |at: usize| format!(" ip 10.{}.{}.{}", at >> 16, at >> 8 & 255, at & 255);
        let number = |at: usize| format!(" {}", resident_number(&format!("8002311{at:05}")));
        let of_them = |count: usize, one: &dyn Fn(usize) -> String| -> String {
            (0..count).map(one).collect()
        };
        let large = format!("/?q={}", "1".repeat(8 << 20));
        let small = "/".to_string();
        for (path, body, title, detail) in [
            (
                &large,
                of_them(100_000, &|_| address(1)),
                INTERNAL_IP,
                "network.",
            ),
            // No more of them than were looked up are counted, and it says so.
            (
                &large,
                of_them(100_000, &address),
                INTERNAL_IP,
                " The answer has at least 30 more.",
            ),
            (
                &large,
                of_them(100_000, &|_| number(1)),
                RESIDENT_NUMBER,
                "digits.",
            ),
            (
                &large,
                of_them(100_000, &number),
                RESIDENT_NUMBER,
                "The answer has the resident registration numbers of at least 31 people.",
            ),
            // Any number of them beside a request as they are.
            (
                &small,
                of_them(20_000, &address),
                INTERNAL_IP,
                " 19999 more.",
            ),
            (
                &small,
                of_them(20_000, &number),
                RESIDENT_NUMBER,
                " 20000 people.",
            ),
        ] {
            let (send, came) = std::sync::mpsc::channel();
            let path = path.clone();
            std::thread::spawn(move || send.send(listed("text/plain", &body, &path, "")).unwrap());
            let wait = std::time::Duration::from_secs(30);
            let found = came.recv_timeout(wait).expect("it takes too long");
            assert_eq!(found.len(), 1, "{title}");
            assert_eq!(found[0].title, title);
            assert!(found[0].detail.ends_with(detail), "{}", found[0].detail);
        }
    }

    #[test]
    fn a_claim_that_holds_a_secret_is_found_by_its_name() {
        let token = |payload: &Value| {
            let part = |it: &Value| URL_SAFE_NO_PAD.encode(it.to_string());
            let header = json!({ "alg": "RS256", "typ": "JWT" });
            format!(
                "Bearer {}.{}.c2lnbmF0dXJlLW9mLXNhbXBsZQ",
                part(&header),
                part(payload)
            )
        };
        let hash = "$2b$12$abcdefghijklmnopqrstuv";
        for (claims, expected) in [
            (
                json!({ "sub": "7", "password": "Rt58vBn2Zq" }),
                Some("password"),
            ),
            (
                json!({ "sub": "7", "user": { "id": 7, "pw_h": hash } }),
                Some("user.pw_h"),
            ),
            (
                json!({ "client_secret": "Rt58vBn2Zq", "apiKey": "Xk29pLm7Qw" }),
                Some("apiKey, client_secret"),
            ),
            // What a token has anyway, and names that only sound like it.
            (
                json!({ "sub": "7", "jti": "Rt58vBn2Zq", "at_hash": "Xk29pLm7Qw" }),
                None,
            ),
            (
                json!({ "password_changed_at": "2026-12-24", "pwd_exp": 1 }),
                None,
            ),
            (json!({ "password": "", "secret": null, "pwd": true }), None),
            (json!({ "password": "********" }), None),
        ] {
            let found = listed(JSON, "", "/", &token(&claims));
            let detail = found
                .first()
                .map(|it| it.detail.clone())
                .unwrap_or_default();
            assert_eq!(found.len(), usize::from(expected.is_some()), "{claims}");
            assert!(detail.contains(expected.unwrap_or("")), "{detail}");
            for finding in found {
                assert_eq!(finding.title, SECRET_CLAIM);
                assert!(!finding.evidence.contains('.'), "{}", finding.evidence);
            }
        }
    }

    #[test]
    fn a_key_with_a_form_of_its_own_is_told_by_it() {
        let hex = |n: usize| "0a1b2c3d4e5f6789".repeat(5)[..n].to_string();
        let word = |n: usize| "Ab1Cd2Ef3Gh4".repeat(12)[..n].to_string();
        for (label, value) in [
            (
                "Google OAuth client secret",
                format!("{}{}", concat!("GOC", "SPX-"), word(28)),
            ),
            (
                "Slack app token",
                format!(
                    "{}A0123ABCD-123456789012-{}",
                    concat!("xa", "pp-1-"),
                    hex(64)
                ),
            ),
            (
                "Stripe webhook secret",
                format!("{}{}", concat!("wh", "sec_"), word(32)),
            ),
            (
                "OpenAI Project API Key",
                format!(
                    "{}{}{}{}",
                    concat!("sk-", "proj-"),
                    word(74),
                    concat!("T3Blb", "kFJ"),
                    word(40)
                ),
            ),
            (
                "OpenAI API Key",
                format!(
                    "{}{}{}{}",
                    "sk-",
                    word(20),
                    concat!("T3Blb", "kFJ"),
                    word(20)
                ),
            ),
            (
                "Mapbox secret token",
                format!("{}{}.{}", concat!("sk", ".eyJ"), word(60), word(22)),
            ),
            (
                "Sentry auth token",
                format!("{}{}", concat!("sntr", "yu_"), hex(64)),
            ),
            (
                "Postman API Key",
                format!("{}{}-{}", concat!("PM", "AK-"), hex(24), hex(34)),
            ),
            (
                "Airtable token",
                format!("{}{}.{}", "pat", word(14), hex(64)),
            ),
            (
                "Brevo API Key",
                format!("{}{}-{}", concat!("xkey", "sib-"), hex(64), word(16)),
            ),
            ("Mailchimp API Key", format!("{}-us12", hex(32))),
            (
                "Terraform Cloud token",
                format!("{}{}{}", word(14), concat!(".atl", "asv1."), word(67)),
            ),
            (
                "Cloudinary URL",
                format!(
                    "{}123456789012345:{}@sample",
                    concat!("cloud", "inary://"),
                    word(27)
                ),
            ),
            (
                "AMQP connection string",
                format!("{}app:{}@example.com:5672/", "amqps://", word(12)),
            ),
        ] {
            let title = format!("{label} detected in response");
            let body = format!("window.sample = \"{value}\";");
            assert_eq!(titles("application/javascript", &body), [title], "{value}");
            // One that is cut short is no key, and neither is its beginning.
            let short = &value[..value.len() / 2];
            assert!(
                titles("application/javascript", &format!("x = \"{short}\"")).is_empty(),
                "{short}"
            );
        }
        for body in [
            "amqp://localhost:5672/ and amqp://example.com/vhost",
            "lang=\"en-us12\" id=\"0a1b2c3d-us1\"",
            "whsec_your_webhook_secret_goes_here_please",
            "pk.eyJ1Ijoic2FtcGxlIn0.c2lnbmF0dXJlb2ZzYW1wbGU",
            "path.0a1b2c3d4e5f67890a1b2c3d4e5f67890a1b2c3d4e5f67890a1b2c3d4e5f6789",
        ] {
            assert!(titles("text/plain", body).is_empty(), "{body}");
        }
    }
}
