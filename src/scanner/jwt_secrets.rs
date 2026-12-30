//! Whether a JWT is signed with a secret anybody knows: the example of a
//! documentation, a default to be changed, or a plain word. The list is
//! `jwt_secrets.txt`; trying it is all done here, and nothing is sent.

use std::{
    collections::{hash_map::RandomState, HashMap, HashSet},
    hash::BuildHasher,
    sync::{LazyLock, Mutex},
};

use base64::{
    alphabet,
    engine::{general_purpose::NO_PAD, GeneralPurpose},
    Engine as _,
};
use rsa::sha2::{digest::core_api::BlockSizeUser, Digest, Sha256, Sha384, Sha512};
use tokio::sync::{Semaphore, SemaphorePermit};

use super::{decode_jwt_part, jwt_tokens, make_finding, ScannerFinding, Severity};
use crate::{
    access::change::says_an_error,
    model::{MessageRecord, TransactionRecord},
    sign_ins::looks_signed_out,
};

/// Hosts, algorithms, keys and issuers one session remembers. Past it all are
/// forgotten, and tried again as they come.
const REMEMBERED_MAX: usize = 4096;

struct Secret {
    text: &'static str,
    /// The key is the text read as Base64, as Spring and JJWT keep theirs.
    base64: bool,
    key: Vec<u8>,
}

static SECRETS: LazyLock<Vec<Secret>> = LazyLock::new(|| {
    // JJWT and the JDK read "secret" as Base64 too: they pass over what is no
    // letter of it, and either keep the last letters or drop an unfinished four.
    let lenient = GeneralPurpose::new(
        &alphabet::STANDARD,
        NO_PAD.with_decode_allow_trailing_bits(true),
    );
    let mut seen = HashSet::new();
    let mut secrets = Vec::new();
    let texts = include_str!("jwt_secrets.txt")
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'));
    for text in std::iter::once("").chain(texts) {
        let letters: String = text
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/'))
            .collect();
        let whole = &letters[..letters.len() - letters.len() % 4];
        let read = [&letters, whole].map(|letters| lenient.decode(letters).unwrap_or_default());
        let as_text = (false, text.as_bytes().to_vec());
        for (base64, key) in std::iter::once(as_text).chain(read.map(|key| (true, key))) {
            if (!base64 || !key.is_empty()) && seen.insert(key.clone()) {
                secrets.push(Secret { text, base64, key });
            }
        }
    }
    secrets
});

/// HMAC as RFC 2104 has it, over the hashes that are here already.
fn hmac<D: Digest + BlockSizeUser>(key: &[u8], message: &[u8]) -> Vec<u8> {
    let mut block = if key.len() > D::block_size() {
        D::digest(key).to_vec()
    } else {
        key.to_vec()
    };
    block.resize(D::block_size(), 0);
    let pad = |with: u8| block.iter().map(|byte| byte ^ with).collect::<Vec<u8>>();
    let inner = D::new()
        .chain_update(pad(0x36))
        .chain_update(message)
        .finalize();
    D::new()
        .chain_update(pad(0x5c))
        .chain_update(inner)
        .finalize()
        .to_vec()
}

struct Token<'a> {
    alg: String,
    /// The key it names and who issued it, as JSON.
    of: [String; 2],
    signed: &'a str,
    signature: Vec<u8>,
    /// The one that jwt.io shows, and every guide after it.
    is_example: bool,
}

impl<'a> Token<'a> {
    fn read(token: &'a str) -> Option<Self> {
        let (signed, signature) = token.rsplit_once('.')?;
        let (header, payload) = signed.split_once('.')?;
        let json = |part| serde_json::from_str::<serde_json::Value>(&decode_jwt_part(part)?).ok();
        let (header, payload) = (json(header)?, json(payload)?);
        let signature = signature.trim_end_matches('=');
        let signature = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(signature)
            .ok()?;
        let alg = header["alg"].as_str()?;
        let length = match alg {
            "HS256" => 32,
            "HS384" => 48,
            "HS512" => 64,
            _ => return None,
        };
        (signature.len() == length).then(|| Self {
            alg: alg.to_string(),
            of: [header["kid"].to_string(), payload["iss"].to_string()],
            signed,
            signature,
            is_example: payload["sub"] == "1234567890" && payload["name"] == "John Doe",
        })
    }

    fn is_signed_with(&self, secret: &Secret) -> bool {
        let sign = match self.alg.as_str() {
            "HS256" => hmac::<Sha256>,
            "HS384" => hmac::<Sha384>,
            _ => hmac::<Sha512>,
        };
        sign(&secret.key, self.signed.as_bytes()) == self.signature
    }
}

/// What was tried for a session: each host, algorithm, key and issuer once.
#[derive(Default)]
pub(crate) struct Tried {
    hasher: RandomState,
    secrets: Mutex<HashMap<u64, Option<&'static Secret>>>,
}

impl Tried {
    fn secret(&self, host: &str, token: &Token) -> Option<&'static Secret> {
        let who = self.hasher.hash_one((host, &token.alg, &token.of));
        let known = self.secrets.lock().unwrap().get(&who).copied();
        if let Some(known) = known {
            // Looked at again, so that a cleared finding comes back.
            return known.filter(|secret| token.is_signed_with(secret));
        }
        let found = SECRETS.iter().find(|secret| token.is_signed_with(secret));
        let mut secrets = self.secrets.lock().unwrap();
        if secrets.len() >= REMEMBERED_MAX {
            secrets.clear();
        }
        secrets.insert(who, found);
        found
    }

    pub(crate) fn findings(&self, record: &TransactionRecord) -> Vec<ScannerFinding> {
        let (request, response) = messages(record);
        // Whoever tests a server signs one so, and only an answer without an error
        // shows that it was taken. An error can repeat it. One that the server gave
        // out was in the answer that did.
        let failed = matches!(record.status, Some(400..))
            || looks_signed_out(record)
            || says_an_error(record);
        let sent = jwt_tokens(Some(sent(record)).filter(|_| failed), None);
        let is_refused = |token: &str| sent.iter().any(|(_, it)| it == token);
        jwt_tokens(request, response)
            .iter()
            .filter(|(_, token)| !is_refused(token))
            .filter_map(|(source, token)| {
                let token = Token::read(token).filter(|token| !token.is_example)?;
                let secret = self.secret(&record.host, &token)?;
                Some(finding(record, source, &token.alg, secret))
            })
            .collect()
    }
}

fn sent(record: &TransactionRecord) -> &MessageRecord {
    record.original_request.as_ref().unwrap_or(&record.request)
}

/// The messages as the client and the server wrote them. Of what Sniper sent
/// itself only the answer: its request can carry a token that the person
/// signed, and the server's is what counts.
fn messages(record: &TransactionRecord) -> (Option<&MessageRecord>, Option<&MessageRecord>) {
    let response = record
        .original_response
        .as_ref()
        .or(record.response.as_ref());
    (
        (!record.is_sent_by_sniper()).then(|| sent(record)),
        response.filter(|_| !super::response_is_snipers_own(record)),
    )
}

/// Whether the record is worth a closer look: a token's header is JSON, and
/// that is how `{"` begins in Base64.
pub(crate) fn may_have_a_token(record: &TransactionRecord) -> bool {
    let (request, response) = messages(record);
    let in_headers = |message: &MessageRecord| {
        message
            .headers
            .iter()
            .any(|header| header.value.contains("eyJ"))
    };
    request.is_some_and(in_headers)
        || response
            .is_some_and(|response| in_headers(response) || response.body_preview.contains("eyJ"))
}

/// Trying the list takes a blocking thread for a moment. Two at a time are
/// enough: a record that finds no permit is skipped, and Rescan covers it.
pub(crate) fn try_permit() -> Option<SemaphorePermit<'static>> {
    static PERMITS: Semaphore = Semaphore::const_new(2);
    PERMITS.try_acquire().ok()
}

fn finding(record: &TransactionRecord, source: &str, alg: &str, secret: &Secret) -> ScannerFinding {
    let (named, evidence) = match secret.text {
        "" => (
            "an empty secret".to_string(),
            "Signed with an empty secret".to_string(),
        ),
        text => (
            format!("the secret \"{text}\", which is a published example or a plain word"),
            format!("Signed with \"{text}\""),
        ),
    };
    let read = if secret.base64 {
        " The key is that text read as Base64."
    } else {
        ""
    };
    make_finding(
        record,
        Severity::High,
        "jwt",
        "JWT signed with a known secret",
        format!(
            "The {alg} signature of the JWT token in {source} was made with {named}.{read} \
             Anyone who knows it can sign a token with claims of their own; Tools > JWT signs one."
        ),
        evidence,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use serde_json::json;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    fn token(header: &str, payload: &str, key: &[u8]) -> String {
        let signed = [header, payload].map(|part| URL_SAFE_NO_PAD.encode(part));
        let signed = signed.join(".");
        let signature = if header.contains("HS512") {
            hmac::<Sha512>(key, signed.as_bytes())
        } else if header.contains("HS384") {
            hmac::<Sha384>(key, signed.as_bytes())
        } else {
            hmac::<Sha256>(key, signed.as_bytes())
        };
        format!("{signed}.{}", URL_SAFE_NO_PAD.encode(signature))
    }

    const HS256: &str = r#"{"alg":"HS256","typ":"JWT"}"#;

    fn secret_of(tried: &Tried, token: &str) -> Option<(&'static str, bool)> {
        let token = Token::read(token)?;
        tried
            .secret("example.com", &token)
            .map(|secret| (secret.text, secret.base64))
    }

    #[test]
    fn hmac_gives_what_rfc_4231_gives() {
        let data = b"what do ya want for nothing?";
        assert_eq!(
            hex(&hmac::<Sha256>(b"Jefe", data)),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        assert!(hex(&hmac::<Sha384>(b"Jefe", data)).starts_with("af45d2e376484031617f78d2b58a6b1b"));
        assert!(hex(&hmac::<Sha512>(b"Jefe", data)).starts_with("164b7a7bfcf819e2e395fbe73b56e0a3"));
        // A key longer than a block is hashed first.
        let long = hmac::<Sha256>(
            &[0xaa; 131],
            b"Test Using Larger Than Block-Size Key - Hash Key First",
        );
        assert!(hex(&long).starts_with("60e431591ee0b67f0d8a26aacbf5b77f"));
    }

    #[test]
    fn a_secret_is_found_as_text_as_base64_and_empty() {
        for (header, key, found) in [
            (
                HS256,
                &b"your-256-bit-secret"[..],
                ("your-256-bit-secret", false),
            ),
            (r#"{"alg":"HS384"}"#, b"changeme", ("changeme", false)),
            (r#"{"alg":"HS512"}"#, b"", ("", false)),
            // "secret" as Java reads it, with and without its last two letters.
            (HS256, b"\xb1\xe7\x2b\x7a", ("secret", true)),
            (HS256, b"\xb1\xe7\x2b", ("secret", true)),
        ] {
            let token = token(header, r#"{"sub":"7"}"#, key);
            assert_eq!(secret_of(&Tried::default(), &token), Some(found));
        }
        let unknown = token(
            HS256,
            r#"{"sub":"7"}"#,
            b"nobody could have guessed this one",
        );
        assert_eq!(secret_of(&Tried::default(), &unknown), None);
        for header in [r#"{"alg":"none"}"#, r#"{"alg":"RS256"}"#] {
            let token = token(header, r#"{"sub":"7"}"#, b"secret");
            assert_eq!(secret_of(&Tried::default(), &token), None, "{header}");
        }
    }

    #[test]
    fn the_list_is_tried_once_for_a_host_an_algorithm_a_key_and_an_issuer() {
        let tried = Tried::default();
        let of = |kid: &str, iss: &str, sub: &str, key: &[u8]| {
            token(
                &format!(r#"{{"alg":"HS256","kid":"{kid}"}}"#),
                &format!(r#"{{"iss":"{iss}","sub":"{sub}"}}"#),
                key,
            )
        };
        let found = Some(("secret", false));
        assert_eq!(secret_of(&tried, &of("1", "a", "7", b"secret")), found);
        assert_eq!(secret_of(&tried, &of("1", "a", "8", b"secret")), found);
        // Its secret is known, and this token does not have it.
        assert_eq!(secret_of(&tried, &of("1", "a", "8", b"changeme")), None);
        assert_eq!(tried.secrets.lock().unwrap().len(), 1);
        assert_eq!(secret_of(&tried, &of("2", "a", "7", b"unheard of")), None);
        assert_eq!(secret_of(&tried, &of("2", "b", "7", b"secret")), found);
        assert_eq!(tried.secrets.lock().unwrap().len(), 3);

        for kid in 0..REMEMBERED_MAX as u64 {
            tried.secrets.lock().unwrap().insert(kid, None);
        }
        assert_eq!(secret_of(&tried, &of("3", "a", "7", b"secret")), found);
        assert_eq!(tried.secrets.lock().unwrap().len(), 1);
    }

    /// A request with a token and what it was answered.
    fn record(token: &str, answer: &str, notes: &[&str]) -> TransactionRecord {
        let message = |headers: serde_json::Value, body: &str| -> MessageRecord {
            let kind = "application/json";
            let message = json!({ "headers": headers, "body_preview": body, "content_type": kind });
            serde_json::from_value(message).unwrap()
        };
        let sent = json!([{ "name": "Authorization", "value": format!("Bearer {token}") }]);
        TransactionRecord::http(
            chrono::Utc::now(),
            "GET".into(),
            "https".into(),
            "example.com".into(),
            "/me".into(),
            Some(200),
            1,
            message(sent, ""),
            Some(message(json!([]), answer)),
            notes.iter().map(|note| note.to_string()).collect(),
            None,
            None,
        )
    }

    fn known(findings: &[ScannerFinding]) -> Vec<&str> {
        let known = findings
            .iter()
            .filter(|it| it.title == "JWT signed with a known secret");
        known.map(|finding| finding.evidence.as_str()).collect()
    }

    #[test]
    fn a_rescan_lists_a_host_and_a_secret_once() {
        let of = |sub: &str, key: &[u8]| {
            let claims = format!(r#"{{"sub":"{sub}","exp":1}}"#);
            token(HS256, &claims, key)
        };
        let mut config = super::super::ScannerConfig::default();
        let scan = |config: &super::super::ScannerConfig| {
            let mut rescan = super::super::Rescan::new(config.clone());
            for (token, answer) in [
                (of("7", b"changeme"), String::new()),
                (of("8", b"changeme"), String::new()),
                (
                    String::new(),
                    format!(r#"{{"token":"{}"}}"#, of("9", b"changeme")),
                ),
            ] {
                rescan.scan(&record(&token, &answer, &[]));
            }
            rescan.finish().0
        };
        let findings = scan(&config);
        assert_eq!(known(&findings), ["Signed with \"changeme\""]);
        assert_eq!(findings[0].severity, Severity::High);
        config.rules.insert("jwt".to_string(), false);
        assert!(scan(&config).is_empty());
    }

    // The page of jwt.io has it, and each guide that shows a token. It signs
    // nobody in, and the host's own tokens are still tried.
    #[test]
    fn the_example_token_of_jwt_io_says_nothing_of_the_host() {
        let example = r#"{"sub":"1234567890","name":"John Doe","iat":1516239022}"#;
        let example = token(HS256, example, b"your-256-bit-secret");
        let own = token(HS256, r#"{"sub":"1234567890","name":"A"}"#, b"secret");
        let tried = Tried::default();
        assert_eq!(
            known(&tried.findings(&record(&example, "{}", &[]))),
            Vec::<&str>::new()
        );
        assert_eq!(
            known(&tried.findings(&record(&own, "{}", &[]))),
            ["Signed with \"secret\""]
        );
    }

    // The person signs a token by hand and sends it: that says nothing of the
    // server, and what the server answers does.
    #[test]
    fn a_token_that_sniper_sent_says_nothing_of_the_host() {
        let mine = token(HS256, "{}", b"secret");
        let theirs = format!(r#"{{"access_token":"{}"}}"#, token(HS256, "{}", b""));
        let sent = [crate::model::REPLAY_NOTE];
        for (record, found) in [
            (record(&mine, "{}", &[]), vec!["Signed with \"secret\""]),
            (record(&mine, "{}", &sent), vec![]),
            (
                record(&mine, &theirs, &sent),
                vec!["Signed with an empty secret"],
            ),
        ] {
            assert_eq!(known(&Tried::default().findings(&record)), found);
            assert_eq!(may_have_a_token(&record), !found.is_empty());
        }
    }

    #[test]
    fn a_token_that_the_server_refused_says_nothing_of_the_host() {
        let forged = token(HS256, r#"{"sub":"7"}"#, b"");
        let with = |token: &str| format!(r#"{{"token":"{token}"}}"#);
        let (repeated, given) = (with(&forged), with(&token(HS256, r#"{"sub":"8"}"#, b"")));
        let empty = vec!["Signed with an empty secret"];
        let mut wrong = Vec::new();
        for (status, answer, found) in [
            (200, "{}", empty.clone()),
            (200, r#"{"id":7,"error":null}"#, empty.clone()),
            (401, "{}", vec![]),
            (403, "{}", vec![]),
            (401, &repeated, vec![]),
            (401, &given, empty),
            // A refusal in other forms, and what says nothing of the token.
            (400, r#"{"error":"invalid_token"}"#, vec![]),
            (419, "{}", vec![]),
            (404, "{}", vec![]),
            (200, r#"{"ok":false,"error":"invalid token"}"#, vec![]),
            (
                200,
                r#"{"errors":[{"message":"Not signed in"}],"data":null}"#,
                vec![],
            ),
            (200, r#"[{"errors":[{"message":"Not signed in"}]}]"#, vec![]),
        ] {
            let mut record = record(&forged, answer, &[]);
            record.status = Some(status);
            let findings = Tried::default().findings(&record);
            if known(&findings) != found {
                wrong.push(format!("{status} {answer}"));
            }
            record.notes = vec![crate::model::REPLAY_NOTE.into()];
            let findings = Tried::default().findings(&record);
            let of_the_answer = answer == given;
            assert_eq!(known(&findings).len(), usize::from(of_the_answer));
        }
        assert!(wrong.is_empty(), "{wrong:?}");
    }

    // An example, a default or a word. A provider's key would be neither.
    #[test]
    fn the_list_holds_no_key_of_a_provider() {
        for secret in SECRETS.iter() {
            for start in [
                "sk-", "sk_", "ghp_", "gho_", "xox", "AKIA", "AIza", "glpat-",
            ] {
                assert!(!secret.text.starts_with(start), "{}", secret.text);
            }
        }
    }
}
