//! A parser of XML that could not open what the DOCTYPE of the request names, and says so.
//! libxml2 has the same words for a document that is not there, and a page can quote them,
//! so only a message with the very address that was sent counts.

use std::sync::LazyLock;

use regex::Regex;

use super::{is_binary_body, make_finding, truncate_evidence, ScannerFinding, Severity};
use crate::{model::TransactionRecord, recon_sources::entity_decode};

pub(super) const TITLE: &str = "XML parser tries to open an external entity";

pub(super) fn finding(record: &TransactionRecord) -> Option<ScannerFinding> {
    static NAMED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"<!(?:DOCTYPE|ENTITY)\s[^<>\[]*?\s(?:SYSTEM|PUBLIC\s+(?:"[^"]*"|'[^']*'))\s+(?:"([^"]+)"|'([^']+)')"#,
        )
        .expect("valid declaration")
    });
    let sent = &record.request.body_preview;
    let mut named = NAMED.captures_iter(sent).peekable();
    let response = record.response.as_ref().filter(|it| !is_binary_body(it))?;
    named.peek()?;
    // As a page and as JSON write it.
    let says = entity_decode(&response.body_preview).replace('\\', "");
    let message = named.take(20).find_map(|it| {
        let address = it.get(1).or(it.get(2))?.as_str();
        let path = address.strip_prefix("file://").unwrap_or(address);
        let messages = [
            // libxml2, .NET and Java.
            format!("failed to load external entity \"{address}\""),
            format!("opening external entity '{address}'"),
            format!("opening external DTD '{address}'"),
            format!("{path} (No such file or directory)"),
        ];
        let mut messages = messages.into_iter();
        messages.find(|it| says.contains(it) && !sent.contains(it))
    })?;
    Some(make_finding(
        record,
        Severity::Medium,
        "error",
        TITLE,
        "The parser read the DOCTYPE of the request: its error names the address in it. An entity \
         of a file that is there, or of an address at your OAST server, shows whether it opens \
         others too (XXE), and Check inputs tries both. A parser that may open none can say the \
         same."
            .to_string(),
        truncate_evidence(&message, 160),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scanner::{failures::tests::record, scan_transaction, ScannerConfig};

    fn found(sent: &str, status: u16, kind: &str, body: &str) -> Vec<String> {
        let mut record = record(status, "/orders", kind, body);
        record.method = "POST".to_string();
        record.request.body_preview = sent.to_string();
        let found = scan_transaction(&record, &ScannerConfig::default());
        let found = found.into_iter().filter(|it| it.title == TITLE);
        found.map(|it| it.evidence).collect()
    }

    const FILE: &str = "<!DOCTYPE a [<!ENTITY x SYSTEM \"file:///k1/none\">]><a><b>&x;</b></a>";
    const LIBXML: &str = "failed to load external entity \"file:///k1/none\"";

    // Each as its parser wrote it, xmllint of libxml2 2.9.13 and OpenJDK 21, or as it
    // stands in System.Private.Xml of .NET 10.
    #[test]
    fn a_parser_that_names_the_address_of_an_entity_is_told() {
        let dtd =
            "<?xml version=\"1.0\"?><!DOCTYPE a PUBLIC \"-//A\" 'http://127.0.0.1:1/a.dtd'><a/>";
        for (sent, status, kind, body, evidence) in [
            (
                FILE,
                200,
                "text/html",
                "<br />\n<b>Warning</b>:  simplexml_load_string(): I/O warning : failed to load \
                 external entity &quot;file:///k1/none&quot; in <b>/srv/a.php</b> on line <b>3</b>",
                LIBXML,
            ),
            (
                FILE,
                500,
                "application/json",
                r#"{"error":"I/O warning : failed to load external entity \"file:\/\/\/k1\/none\""}"#,
                LIBXML,
            ),
            (
                FILE,
                400,
                "text/plain",
                "java.io.FileNotFoundException: /k1/none (No such file or directory)",
                "/k1/none (No such file or directory)",
            ),
            (
                FILE,
                500,
                "text/plain",
                "System.Xml.XmlException: An error has occurred while opening external entity \
                 'file:///k1/none': Could not find file '/k1/none'.",
                "opening external entity 'file:///k1/none'",
            ),
            (
                dtd,
                500,
                "text/html",
                "An error has occurred while opening external DTD &#39;http://127.0.0.1:1/a.dtd&#39;: \
                 Connection refused",
                "opening external DTD 'http://127.0.0.1:1/a.dtd'",
            ),
        ] {
            assert_eq!(found(sent, status, kind, body), [evidence], "{body}");
        }
    }

    #[test]
    fn no_other_message_is_one_of_an_entity() {
        let quoted = format!("<a>{FILE} gives {LIBXML}</a>");
        for (sent, status, body) in [
            // A document that is not there, beside an entity with another address.
            (FILE, 500, "failed to load external entity \"/srv/orders.xml\""),
            ("<a><b>1</b></a>", 500, LIBXML),
            // It read no address, or may open none.
            (FILE, 400, "DOCTYPE is disallowed when the feature \"http://apache.org/xml/features/disallow-doctype-decl\" set to true."),
            (FILE, 400, "For security reasons DTD is prohibited in this XML document."),
            (FILE, 400, "External Entity: Failed to read external document 'none', because 'file' access is not allowed due to restriction set by the accessExternalDTD property."),
            (FILE, 400, "parser error : Entity 'x' not defined"),
            // What was sent comes back.
            (FILE, 200, FILE),
            (&quoted, 200, &quoted),
        ] {
            assert!(found(sent, status, "text/plain", body).is_empty(), "{body}");
        }
    }
}
