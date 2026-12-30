//! How each request authenticates, read from names and shapes only: the
//! Authorization scheme, an API key header, the session cookies a request
//! carried or a response set, the challenge a response made, and the OAuth,
//! OpenID Connect and SAML parameters in a URL. ZAP's authentication and
//! session-management passive rules were the checklist; the rules are
//! Sniper's own. A credential's value is never kept or reported: a JWT is told
//! from an opaque token by its shape, and only names from fixed lists or a
//! cookie's own name leave this module.

use crate::{
    agent::hidden::looks_random,
    model::{HeaderRecord, TransactionRecord, PARAMS_NOTE},
    response_changes::is_random,
    scanner::percent_decode,
};

/// Every kind, in the order a card and the inspector present them: what a
/// request carries first, then the flows that hand credentials out.
pub const KINDS: [&str; 15] = [
    "bearer_jwt",
    "bearer",
    "basic",
    "digest",
    "negotiate",
    "ntlm",
    "aws_sigv4",
    "scheme",
    "api_key_header",
    "session_cookie",
    "jwt_cookie",
    "query_key",
    "oauth2",
    "oidc",
    "saml",
];

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AuthSignal {
    pub kind: &'static str,
    /// The header, cookie or parameter name, or the scheme, for the kinds
    /// that carry one.
    pub name: Option<String>,
}

// Headers that carry an API key or token by name.
const API_KEY_HEADERS: [&str; 11] = [
    "x-api-key",
    "api-key",
    "apikey",
    "x-apikey",
    "x-auth-token",
    "x-access-token",
    "x-api-token",
    "x-token",
    "x-goog-api-key",
    "ocp-apim-subscription-key",
    "x-functions-key",
];
// Query parameters that carry a credential in the URL itself.
const QUERY_KEYS: [&str; 5] = [
    "access_token",
    "id_token",
    "api_key",
    "apikey",
    "auth_token",
];
// Authorization schemes beyond the standard ones, by their usual spelling.
// Anything else is reported without a name: an unknown first word may be the
// credential itself.
const SCHEMES: [(&str, &str); 13] = [
    ("token", "Token"),
    ("jwt", "JWT"),
    ("apikey", "ApiKey"),
    ("api-key", "ApiKey"),
    ("hmac", "HMAC"),
    ("hawk", "Hawk"),
    ("oauth", "OAuth"),
    ("sharedkey", "SharedKey"),
    ("ssws", "SSWS"),
    ("bot", "Bot"),
    ("key", "Key"),
    ("signature", "Signature"),
    ("mac", "MAC"),
];
const MAX_HEADERS: usize = 64;
const MAX_VALUE_BYTES: usize = 16 * 1024;
const MAX_PAIRS: usize = 64;

/// What this row's request and response say about how it authenticates.
pub fn detect(record: &TransactionRecord) -> Vec<AuthSignal> {
    let mut found = Vec::new();
    for header in bounded(&record.request.headers) {
        let name = header.name.to_ascii_lowercase();
        match name.as_str() {
            "authorization" => found.extend(authorization(&header.value)),
            "cookie" => {
                for pair in header.value.split(';').take(MAX_PAIRS) {
                    let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
                    found.extend(cookie(name.trim(), value));
                }
            }
            // Reported by name, so bounded as a cookie's is: the CLI refuses a
            // whole map that names `x~api-key` or a 65-byte `…-token`.
            _ if api_key_header(&name) && reportable_name(&name) => found.push(AuthSignal {
                kind: "api_key_header",
                name: Some(name),
            }),
            _ => {}
        }
    }
    if let Some(response) = &record.response {
        for header in bounded(&response.headers) {
            if header.name.eq_ignore_ascii_case("www-authenticate") {
                found.extend(challenge(&header.value));
            } else if header.name.eq_ignore_ascii_case("set-cookie") {
                let pair = header.value.split(';').next().unwrap_or("");
                let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
                found.extend(cookie(name.trim(), value));
            }
        }
    }
    // Most names in the address of a guess are the list's, `api_key` too.
    if !record.notes.iter().any(|note| note == PARAMS_NOTE) {
        found.extend(url(&record.path));
    }
    found.sort();
    found.dedup();
    found
}

/// Whether a word names the scheme in front of a credential. Another first word
/// may be the credential itself.
pub fn is_scheme(word: &str) -> bool {
    let word = word.to_ascii_lowercase();
    matches!(
        word.as_str(),
        "basic" | "bearer" | "digest" | "negotiate" | "ntlm" | "aws4-hmac-sha256"
    ) || SCHEMES.iter().any(|(spelling, _)| *spelling == word)
}

/// A header that carries an API key or token by name: one of the fixed names,
/// or a vendor's own spelling of one (`x-airbnb-api-key`, `phantom-token`).
/// A CSRF or CAPTCHA token says nothing about who sent the request. The name is
/// in lower case.
pub fn api_key_header(name: &str) -> bool {
    API_KEY_HEADERS.contains(&name)
        || (["api-key", "apikey", "api_key", "-token", "_token"]
            .iter()
            .any(|end| name.ends_with(end))
            && !["csrf", "xsrf", "captcha", "turnstile"]
                .iter()
                .any(|word| name.contains(word)))
}

/// Whether a request signs in with this header.
pub fn signs_in(name: &str, value: &str) -> bool {
    let name = name.trim().to_ascii_lowercase();
    matches!(name.as_str(), "cookie" | "authorization")
        || api_key_header(&name)
        || credential_header(&name, value)
}

/// A header with a name of its own that has a credential (`X-Example-Auth`),
/// by a word of the name and by what the value looks like: `X-Auth-Type` says
/// `basic`. The name is in lower case.
fn credential_header(name: &str, value: &str) -> bool {
    let word = |word: &str| {
        "auth authentication authorization token secret session sessionid jwt apikey credential \
         credentials password"
            .split(' ')
            .any(|it| it == word)
    };
    (name.split(['-', '_']).any(word)
        || ["api-key", "access-key", "secret-key"]
            .iter()
            .any(|words| name.contains(words)))
        && !["csrf", "xsrf", "captcha", "turnstile"]
            .iter()
            .any(|word| name.contains(word))
        && looks_random(credentials(value).1)
}

/// What signs a request in by its look alone: a long random value in a header
/// that is the app's own, or in the address of a WebSocket, whose page can send
/// no header. A name that tells what else the value is keeps it out, and so
/// does the shape of an id. As it is written, and decoded.
pub(crate) fn unnamed(path: &str, headers: &[HeaderRecord]) -> Vec<String> {
    let mut found = Vec::new();
    for header in headers {
        // The app writes one of these.
        let is_browsers = |name: &str| {
            let sec = name
                .get(..4)
                .is_some_and(|it| it.eq_ignore_ascii_case("sec-"));
            sec && !name.eq_ignore_ascii_case("sec-websocket-protocol")
        };
        for value in header.value.split(',').map(str::trim) {
            if is_unnamed(&header.name, value)
                && !is_browsers(&header.name)
                && !signs_in(&header.name, value)
            {
                found.push(value.to_string());
            }
        }
    }
    let is_websocket = headers.iter().any(|header| {
        header.name.eq_ignore_ascii_case("upgrade")
            && header.value.trim().eq_ignore_ascii_case("websocket")
    });
    let query = path.split_once('?').filter(|_| is_websocket);
    let query = query.map_or("", |(_, query)| query);
    for (name, value) in query.split('&').filter_map(|pair| pair.split_once('=')) {
        let decoded = percent_decode(value);
        if is_unnamed(name, &decoded) {
            found.extend([value.to_string(), decoded]);
        }
    }
    found
}

fn is_unnamed(name: &str, value: &str) -> bool {
    // Most values are out here: this is asked of every header of a session.
    if value.len() < 20 || !looks_random(value) || !is_random(value) {
        return false;
    }
    let is_uuid = value.len() == 36 && uuid::Uuid::parse_str(value).is_ok();
    let is_host = value.split('.').any(|part| part.len() < 10);
    let name = name.to_ascii_lowercase();
    let says_what = ["id", "ids"].iter().any(|end| name.ends_with(end))
        || "trace hash digest etag version csrf xsrf captcha turnstile"
            .split(' ')
            .any(|part| name.contains(part))
        || name.split(|c: char| !c.is_ascii_alphanumeric()).any(|word| {
            "v ver build release commit revision checksum md5 sha1 sha256 match range baggage b3 \
             span context idempotency cache cursor page before after offset date time timestamp \
             host origin nonce"
                .split(' ')
                .any(|it| it == word)
        });
    !(is_uuid || is_host || says_what)
}

/// The scheme in front of a credential, if there is one, and the credential.
pub(crate) fn credentials(value: &str) -> (Option<&str>, &str) {
    match value.trim().split_once(' ') {
        Some((scheme, credentials)) if is_scheme(scheme) => (Some(scheme), credentials.trim()),
        _ => (None, value.trim()),
    }
}

/// A header's value with what signs in replaced: the names and flags of cookies
/// stay, and so does the scheme of a credential. Replay sends a name with a
/// space at its end as it is written, and some servers read it.
pub fn mask(name: &str, value: &str, stand_in: &dyn Fn(&str) -> String) -> String {
    let value = value.trim();
    // `Bearer {{token}}` of a sequence has nothing to hide.
    let stand_in = |value: &str| match value.starts_with("{{") && value.ends_with("}}") {
        true => value.to_string(),
        false => stand_in(value),
    };
    let with_scheme = |value: &str| match credentials(value) {
        (Some(scheme), credentials) => format!("{scheme} {}", stand_in(credentials)),
        (None, value) => stand_in(value),
    };
    let cookie = |pair: &str| {
        let (name, value) = pair.split_once('=').unwrap_or(("", pair));
        if value.is_empty() {
            return pair.to_string();
        }
        let hidden = stand_in(value.trim());
        if name.is_empty() {
            hidden
        } else {
            format!("{name}={hidden}")
        }
    };
    let name = name.trim().to_ascii_lowercase();
    match name.as_str() {
        "cookie" => {
            let pairs = value.split(';').map(str::trim).map(cookie);
            pairs.collect::<Vec<_>>().join("; ")
        }
        "set-cookie" => match value.split_once(';') {
            Some((pair, flags)) => format!("{};{flags}", cookie(pair)),
            None => cookie(value),
        },
        "authorization" | "proxy-authorization" => with_scheme(value),
        name if api_key_header(name) => stand_in(value),
        name if credential_header(name, value) => with_scheme(value),
        _ => value.to_string(),
    }
}

fn bounded(headers: &[HeaderRecord]) -> impl Iterator<Item = &HeaderRecord> {
    headers
        .iter()
        .take(MAX_HEADERS)
        .filter(|header| header.value.len() <= MAX_VALUE_BYTES)
}

fn signal(kind: &'static str) -> AuthSignal {
    AuthSignal { kind, name: None }
}

fn authorization(value: &str) -> Option<AuthSignal> {
    let value = value.trim();
    let (scheme, credentials) = value
        .split_once(char::is_whitespace)
        .map_or((value, ""), |(scheme, rest)| (scheme, rest.trim()));
    let lower = scheme.to_ascii_lowercase();
    Some(match lower.as_str() {
        "basic" => signal("basic"),
        "bearer" if jwt(credentials) => signal("bearer_jwt"),
        "bearer" => signal("bearer"),
        "digest" => signal("digest"),
        "negotiate" => signal("negotiate"),
        "ntlm" => signal("ntlm"),
        "aws4-hmac-sha256" => signal("aws_sigv4"),
        // A bare token with no scheme in front of it.
        _ if credentials.is_empty() && jwt(scheme) => signal("bearer_jwt"),
        _ if scheme.is_empty() => return None,
        _ => AuthSignal {
            kind: "scheme",
            name: SCHEMES
                .iter()
                .find(|(spelling, _)| *spelling == lower)
                .map(|(_, name)| (*name).to_string()),
        },
    })
}

fn challenge(value: &str) -> Option<AuthSignal> {
    let scheme = value
        .trim()
        .split(|c: char| c.is_whitespace() || c == ',')
        .next()?;
    Some(match scheme.to_ascii_lowercase().as_str() {
        "basic" => signal("basic"),
        "bearer" => signal("bearer"),
        "digest" => signal("digest"),
        "negotiate" => signal("negotiate"),
        "ntlm" => signal("ntlm"),
        _ => return None,
    })
}

/// A cookie that carries a JWT, or whose name says it holds a session.
fn reportable_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

fn cookie(name: &str, value: &str) -> Option<AuthSignal> {
    if !reportable_name(name) {
        return None;
    }
    let kind = if jwt(value) {
        "jwt_cookie"
    } else if session_cookie(name) {
        "session_cookie"
    } else {
        return None;
    };
    Some(AuthSignal {
        kind,
        name: Some(name.to_string()),
    })
}

/// Whether a cookie holds a session, by its name or its shape.
pub(crate) fn names_a_session(name: &str, value: &str) -> bool {
    cookie(name, value).is_some()
}

fn session_cookie(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower.contains("csrf") || lower.contains("xsrf") {
        return false;
    }
    // Short words count only as a whole part, so `inside` is not a `sid`.
    lower.contains("sess")
        || lower.starts_with("wordpress_logged_in")
        || lower
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|part| matches!(part, "sid" | "sso" | "jwt" | "auth" | "token" | "login"))
}

/// A JSON Web Signature's shape: three base64url parts, the first two JSON.
fn jwt(value: &str) -> bool {
    let value = value.trim().trim_matches('"');
    let parts: Vec<&str> = value.split('.').collect();
    parts.len() == 3
        && parts[0].starts_with("eyJ")
        && parts[1].starts_with("eyJ")
        && parts.iter().all(|part| {
            part.len() >= 10
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
}

/// Whether a URL has a credential in it, so that it opens for whoever has it.
pub(crate) fn has_key_in_url(target: &str) -> bool {
    let is_key = |signal: &AuthSignal| matches!(signal.kind, "query_key" | "aws_sigv4");
    url(target).iter().any(is_key)
}

fn url(target: &str) -> Vec<AuthSignal> {
    let mut found = Vec::new();
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let path = path.split('#').next().unwrap_or("");
    if path.ends_with("/.well-known/openid-configuration") {
        found.push(signal("oidc"));
    }
    if path.ends_with("/.well-known/oauth-authorization-server") {
        found.push(signal("oauth2"));
    }
    let pairs: Vec<(String, &str)> = query
        .split('#')
        .next()
        .unwrap_or("")
        .split('&')
        .take(MAX_PAIRS)
        .map(|pair| {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            (name.to_ascii_lowercase(), value)
        })
        .collect();
    let has = |name: &str| pairs.iter().any(|(key, _)| key == name);
    // An authorization request names the client and what it wants back.
    if has("response_type") && has("client_id") {
        found.push(signal("oauth2"));
        if pairs.iter().any(|(key, value)| {
            key == "scope"
                && value
                    .split(['+', ' ', ','])
                    .chain(value.split("%20"))
                    .any(|scope| scope.eq_ignore_ascii_case("openid"))
        }) {
            found.push(signal("oidc"));
        }
    }
    if has("samlrequest") || has("samlresponse") {
        found.push(signal("saml"));
    }
    if has("x-amz-signature") || has("x-amz-credential") {
        found.push(signal("aws_sigv4"));
    }
    for key in QUERY_KEYS {
        if has(key) {
            found.push(AuthSignal {
                kind: "query_key",
                name: Some(key.to_string()),
            });
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_signs_a_request_in_is_hidden_and_the_rest_is_not() {
        for (name, value, shown) in [
            ("Cookie", "a=1; b=x=y; c=", "a=<1>; b=<3>; c="),
            ("cookie", "bare", "<4>"),
            // Some servers read these too, and Replay sends them as written.
            ("Cookie ", "a=1", "a=<1>"),
            ("COOKIE\t", "a=1", "a=<1>"),
            ("Authorization ", "Bearer abc", "Bearer <3>"),
            (
                "Set-Cookie",
                "id=7; Secure; SameSite=Lax",
                "id=<1>; Secure; SameSite=Lax",
            ),
            ("Authorization", "Bearer abc", "Bearer <3>"),
            ("Authorization", "abc def", "<7>"),
            ("Proxy-Authorization", "Basic abc=", "Basic <4>"),
            ("X-Api-Key", "abc", "<3>"),
            ("X-CSRF-Token", "abc", "abc"),
            ("Authorization", "Bearer {{token}}", "Bearer {{token}}"),
            ("X-Example-Auth", "3f9a8b7c6d5e4f3a2b1c", "<20>"),
            ("X-Example-Auth", "Token 3f9a8b7c6d5e4f3a2b1c", "Token <20>"),
            ("X_Example_Session", "3f9a8b7c-6d5e-4f3a-2b1c", "<23>"),
            ("X-Auth-Type", "basic", "basic"),
            (
                "X-Session-Expires",
                "2026-12-23T10:00:00Z",
                "2026-12-23T10:00:00Z",
            ),
            ("X-Session-Started", "1760000000000000", "1760000000000000"),
            (
                "X-Auth-User",
                "alice.example@example.com",
                "alice.example@example.com",
            ),
            (
                "X-Auth-Redirect",
                "/orders/3f9a8b7c6d5e",
                "/orders/3f9a8b7c6d5e",
            ),
            (
                "X-CSRF-Session",
                "3f9a8b7c6d5e4f3a2b1c",
                "3f9a8b7c6d5e4f3a2b1c",
            ),
            ("X-Author", "3f9a8b7c6d5e4f3a2b1c", "3f9a8b7c6d5e4f3a2b1c"),
            ("Accept", "text/html; q=1", "text/html; q=1"),
        ] {
            let short = |value: &str| format!("<{}>", value.len());
            assert_eq!(mask(name, value, &short), shown, "{name}: {value}");
        }
        assert!(signs_in("Cookie ", "a=1") && signs_in("authorization\t", "abc"));
    }

    #[test]
    fn a_random_value_whose_name_says_nothing_signs_in() {
        const RANDOM: &str = "9fK2mQ7xLp4Rt8Zb3Vn6Tq";
        const HEX: &str = "3f9a8b7c6d5e4f3a2b1c0d9e";
        let header = |name: &str, value: &str| {
            let header = |name: &str, value: &str| HeaderRecord {
                name: name.to_string(),
                value: value.to_string(),
            };
            unnamed("/?s=9fK2mQ7xLp4Rt8Zb3Vn6Tq", &[header(name, value)])
        };
        for (name, value, is_found) in [
            ("user-shop", RANDOM, true),
            ("X-Shop", HEX, true),
            ("X-Shop", TOKEN, true),
            // `mask` knows what of it is hidden.
            ("Cookie", "session=9fK2mQ7xLp4Rt8Zb3Vn6Tq", false),
            ("Sec-WebSocket-Protocol", RANDOM, true),
            ("Sec-WebSocket-Key", "k9fK2mQ7xLp4Rt8Zb3Vn6A==", false),
            // Ids, and what tells one request, version or time from another.
            ("X-User-Id", HEX, false),
            ("X-Request-ID", RANDOM, false),
            ("X-Shop", "3f9a8b7c-6d5e-4f3a-9b1c-0d9e8f7a6b5c", false),
            (
                "traceparent",
                "00-3f9a8b7c6d5e4f3a2b1c0d9e8f7a6b5c-3f9a8b7c6d5e4f3a-01",
                false,
            ),
            ("X-B3-TraceId", HEX, false),
            ("X-App-Version", HEX, false),
            ("X-Build", HEX, false),
            ("If-None-Match", HEX, false),
            ("X-Amz-Content-Sha256", HEX, false),
            ("Idempotency-Key", RANDOM, false),
            ("X-CSRF", RANDOM, false),
            ("X-Shop", "2026-12-24T10:20:30.123456Z", false),
            ("X-Shop", "3f9a8b7c6d5e4f3a2b1c.shop.example.com", false),
            ("X-Shop", "https://example.com/3f9a8b7c6d5e4f3a2b1c", false),
            ("X-Shop", "api/orders/3f9a8b7c6d5e4f3a2b1c", false),
            ("X-Shop", "android-14-release-2026.12.24", false),
            ("X-Shop", "a word and 3f9a8b7c6d5e4f3a2b1c", false),
            ("User-Agent", "ExampleBrowser/5.0 (Example; rv:120)", false),
        ] {
            assert_eq!(!header(name, value).is_empty(), is_found, "{name}: {value}");
        }
        let list = format!("chat, {RANDOM}");
        assert_eq!(header("Sec-WebSocket-Protocol", &list), [RANDOM]);
        let upgrade = [HeaderRecord {
            name: "Upgrade".into(),
            value: "websocket".into(),
        }];
        let address = "/live?s=9fK2mQ7x%2BLp4Rt8Zb3Vn6Tq&room=lobby&v=9fK2mQ7xLp4Rt8Zb3Vn6Tq\
                       &userId=9fK2mQ7xLp4Rt8Zb3Vn6Tq";
        assert_eq!(
            unnamed(address, &upgrade),
            ["9fK2mQ7x%2BLp4Rt8Zb3Vn6Tq", "9fK2mQ7x+Lp4Rt8Zb3Vn6Tq"]
        );
        assert!(unnamed(address, &[]).is_empty());
    }
    use crate::model::MessageRecord;

    // Split so secret scanning does not take a test sample for a leaked token.
    const TOKEN: &str = concat!(
        "eyJhbGciOiJIUzI1NiJ9.",
        "eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U"
    );

    fn record(
        path: &str,
        request: &[(&str, &str)],
        response: &[(&str, &str)],
    ) -> TransactionRecord {
        let headers = |pairs: &[(&str, &str)]| {
            let mut map = http::HeaderMap::new();
            for (name, value) in pairs {
                map.append(
                    http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                    value.parse().unwrap(),
                );
            }
            MessageRecord::from_headers_and_body(&map, b"", 0)
        };
        TransactionRecord::http(
            chrono::Utc::now(),
            "GET".into(),
            "https".into(),
            "api.example.com".into(),
            path.into(),
            Some(200),
            1,
            headers(request),
            Some(headers(response)),
            vec![],
            None,
            None,
        )
    }

    fn kinds(found: Vec<AuthSignal>) -> Vec<(&'static str, Option<String>)> {
        found
            .into_iter()
            .map(|item| (item.kind, item.name))
            .collect()
    }

    #[test]
    fn a_key_header_name_the_cli_cannot_carry_is_left_out() {
        let long = format!("x-{}-token", "a".repeat(60));
        let found = kinds(detect(&record(
            "/",
            &[("x~api-key", "1"), (long.as_str(), "1"), ("x-api-key", "1")],
            &[],
        )));
        assert_eq!(found, [("api_key_header", Some("x-api-key".into()))]);
    }

    #[test]
    fn requests_name_their_scheme_key_header_and_session_cookies() {
        let bearer = format!("Bearer {TOKEN}");
        let found = kinds(detect(&record(
            "/v1/items",
            &[
                ("Authorization", bearer.as_str()),
                ("X-API-Key", "k-123"),
                (
                    "Cookie",
                    "JSESSIONID=abc; _ga=GA1.2.3; XSRF-TOKEN=x; inside=1; jwt_id=eyJ.no; NID_AUT=z",
                ),
            ],
            &[],
        )));
        assert_eq!(
            found,
            [
                ("api_key_header", Some("x-api-key".into())),
                ("bearer_jwt", None),
                ("session_cookie", Some("JSESSIONID".into())),
                ("session_cookie", Some("jwt_id".into())),
            ]
        );
        for (value, expected) in [
            ("Basic dXNlcjpwYXNz", ("basic", None)),
            ("Bearer 3f2a9c8e1d", ("bearer", None)),
            ("Digest username=\"u\", realm=\"r\"", ("digest", None)),
            (
                "Negotiate YIIGhgYGKwYBBQUCoIIGejCCBnag",
                ("negotiate", None),
            ),
            ("NTLM TlRMTVNTUAABAAAAB4IIog==", ("ntlm", None)),
            (
                "AWS4-HMAC-SHA256 Credential=AKID/20261016/us-east-1/s3/aws4_request",
                ("aws_sigv4", None),
            ),
            (
                "Token 9944b09199c62bcf9418ad846dd0e4bbdfc6ee4b",
                ("scheme", Some("Token".to_string())),
            ),
            (TOKEN, ("bearer_jwt", None)),
        ] {
            assert_eq!(
                kinds(detect(&record("/", &[("Authorization", value)], &[]))),
                [expected.clone()],
                "{value}"
            );
        }
        // A vendor's own key or token header counts; a CSRF or CAPTCHA token
        // does not.
        for (name, expected) in [
            ("X-Airbnb-API-Key", Some("x-airbnb-api-key")),
            ("Phantom-Token", Some("phantom-token")),
            ("X-Amz-Security-Token", Some("x-amz-security-token")),
            ("X-CSRF-Token", None),
            ("X-XSRF-TOKEN", None),
            ("X-Recaptcha-Token", None),
        ] {
            assert_eq!(
                kinds(detect(&record("/", &[(name, "v")], &[]))),
                expected
                    .map(|name| ("api_key_header", Some(name.to_string())))
                    .into_iter()
                    .collect::<Vec<_>>(),
                "{name}"
            );
        }
        // An unknown first word may be the credential itself: no name leaves.
        assert_eq!(
            kinds(detect(&record(
                "/",
                &[("Authorization", "9f86d081884c7d659a2feaa0c55ad015")],
                &[]
            ))),
            [("scheme", None)]
        );
    }

    #[test]
    fn responses_name_their_challenge_and_the_sessions_they_set() {
        let jwt_cookie = format!("access={TOKEN}; Path=/; HttpOnly");
        let found = kinds(detect(&record(
            "/login",
            &[],
            &[
                ("WWW-Authenticate", "Basic realm=\"admin\""),
                ("WWW-Authenticate", "Negotiate"),
                ("Set-Cookie", "PHPSESSID=abc; path=/"),
                ("Set-Cookie", jwt_cookie.as_str()),
                ("Set-Cookie", "theme=dark; path=/"),
            ],
        )));
        assert_eq!(
            found,
            [
                ("basic", None),
                ("jwt_cookie", Some("access".into())),
                ("negotiate", None),
                ("session_cookie", Some("PHPSESSID".into())),
            ]
        );
    }

    // A run sends `api_key` to each site, and `client_id` beside `response_type`.
    #[test]
    fn a_name_that_was_only_guessed_is_no_way_to_sign_in() {
        let path = "/a?api_key=7-k7596b93b46a441e&response_type=7-k8f862fc6a454797&client_id=1";
        let challenge = [("www-authenticate", "Basic")];
        let mut row = record(path, &[], &challenge);
        assert_eq!(detect(&row).len(), 3);
        row.notes = vec![PARAMS_NOTE.to_string()];
        assert_eq!(kinds(detect(&row)), [("basic", None)]);
    }

    #[test]
    fn urls_name_oauth_oidc_saml_signed_urls_and_query_keys() {
        let detected = |path: &str| kinds(detect(&record(path, &[], &[])));
        assert_eq!(
            detected(
                "/oauth2/authorize?response_type=code&client_id=app&scope=openid%20profile&state=x"
            ),
            [("oauth2", None), ("oidc", None)]
        );
        assert_eq!(
            detected("/authorize?client_id=app&response_type=token&scope=read"),
            [("oauth2", None)]
        );
        assert_eq!(
            detected("/.well-known/openid-configuration"),
            [("oidc", None)]
        );
        assert_eq!(
            detected("/sso?SAMLRequest=fVJN&RelayState=x"),
            [("saml", None)]
        );
        assert_eq!(
            detected("/bucket/key?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Signature=abc"),
            [("aws_sigv4", None)]
        );
        assert_eq!(
            detected("/feed?access_token=abc&page=2"),
            [("query_key", Some("access_token".into()))]
        );
        assert!(
            detected("/search?q=client_id&response_type").is_empty(),
            "a value that names a parameter is not that parameter"
        );
        assert!(
            detected("/items?page=2&client_id=web").is_empty(),
            "a client id alone"
        );
    }

    #[test]
    fn cookie_names_are_reported_only_when_safe() {
        assert_eq!(cookie("sess id", "x"), None);
        assert_eq!(cookie(&"s".repeat(65), "x"), None);
        assert!(!session_cookie("csrf_session"));
        assert!(session_cookie("ASP.NET_SessionId"));
        assert!(session_cookie("connect.sid"));
        assert!(session_cookie("wordpress_logged_in_abc"));
        assert!(!session_cookie("consider"));
    }
}
