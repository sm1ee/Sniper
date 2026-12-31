//! The values of a body of XML: the text of each element and each attribute. The whole
//! body is read or nothing of it: what is not understood is left out with a sentence,
//! and no value is put where it does not stand.

use super::*;
use crate::recon_sources::entity_decode;

/// As deep as JSON is read.
const DEEPEST: usize = 128;
const NOT_UTF_8: &str = "it is not in UTF-8";
const NOT_WELL_FORMED: &str = "it is not well-formed";

/// Where a value stands, which says what of it XML wants written in another way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Place {
    Text,
    Cdata,
    Attribute,
}

impl Place {
    /// A text as it stands there. A line break, of which a parser can make a space, and
    /// what another encoding has in other bytes go in by their number.
    pub(super) fn written(self, text: &str) -> String {
        let written = |letter: char| {
            let named = match letter {
                '&' | '<' if self == Self::Cdata => return letter.to_string(),
                '&' => "&amp;".to_string(),
                '<' => "&lt;".to_string(),
                '>' => "&gt;".to_string(),
                '"' if self == Self::Attribute => "&quot;".to_string(),
                '\'' if self == Self::Attribute => "&apos;".to_string(),
                _ if letter.is_control() || !letter.is_ascii() => {
                    format!("&#{};", u32::from(letter))
                }
                _ => return letter.to_string(),
            };
            match self {
                Self::Cdata => format!("]]>{named}<![CDATA["),
                _ => named,
            }
        };
        text.chars().map(written).collect()
    }
}

/// What is read of a body.
pub(super) struct Xml {
    /// Named as those of JSON are, below what the document asks for. Nothing is tried in
    /// what is `Part::Raw`: the header of SOAP is for whoever hands the message on, and an
    /// attribute with a prefix is for the parser.
    pub found: Vec<Input>,
    /// The path that each is shown by, by where it stands.
    pub shown: HashMap<usize, String>,
    /// The name of its element, and in SOAP of the one in the body: `LoginRequest`.
    pub asks_for: String,
    /// None where it says something of its own. Then nobody knows what an entity is, and
    /// its values are read for what a report has to hide alone.
    pub dtd: Option<Dtd>,
}

/// Where a document has its DTD, or would have it.
#[derive(Clone)]
pub(super) struct Dtd {
    root: usize,
    name: String,
    /// The end of the DOCTYPE that is there.
    end: Option<usize>,
    /// Whether it declares something in the document itself.
    is_own: bool,
}

impl Dtd {
    /// Puts this into the DTD of a document. All its values stand behind that.
    pub(super) fn put(&self, body: &mut String, says: &str) {
        match self.end {
            Some(end) => body.insert_str(end - 1, &format!(" [{says}]")),
            None => body.insert_str(self.root, &format!("<!DOCTYPE {} [{says}]>", self.name)),
        }
    }
}

struct Element<'a> {
    /// Without its prefix, as all names here: each client has prefixes of its own.
    name: &'a str,
    within: Option<usize>,
}

struct Found<'a> {
    element: usize,
    attribute: Option<&'a str>,
    at: Range<usize>,
    place: Place,
}

fn local(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or_default()
}

/// The values of a body of XML. None where it is none, and the error is why nobody can
/// tell what stands where.
pub(super) fn read(request: &EditableRequest) -> Option<Result<Xml, &'static str>> {
    static ENCODING: LazyLock<Regex> = LazyLock::new(|| {
        let text = r#"(?i)(?:^\s*<\?xml[^>]*?\sencoding\s*=|;\s*charset=)\s*["']?([\w.:-]+)"#;
        Regex::new(text).expect("valid")
    });
    let kind = request.content_type().unwrap_or_default();
    let media = kind.split(';').next().unwrap_or_default();
    let media = media.trim().to_ascii_lowercase();
    let is_typed = media.ends_with("/xml") || media.ends_with("+xml");
    if request.body_encoding != BodyEncoding::Utf8 {
        return is_typed.then_some(Err(NOT_UTF_8));
    }
    let body = &*request.body;
    let begins = body.trim_start_matches('\u{feff}').trim_start();
    if !begins.starts_with("<?xml") && !(is_typed && begins.starts_with('<')) {
        return None;
    }
    // One of ASCII alone was read as it stands here, whatever it names: .NET writes
    // `utf-16` over what it sends in UTF-8.
    let named = [&*kind, begins].into_iter();
    let mut named = named.filter_map(|it| ENCODING.captures(it));
    if !body.is_ascii() && !named.all(|it| it[1].eq_ignore_ascii_case("utf-8")) {
        return Some(Err(NOT_UTF_8));
    }
    Some(values(body))
}

fn values(body: &str) -> Result<Xml, &'static str> {
    static REFERENCE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new("&(?:amp|lt|gt|quot|apos|#[0-9]+|#x[0-9A-Fa-f]+);").expect("valid")
    });
    let is_no_letter = |it: char| it.is_control() && !matches!(it, '\t' | '\r' | '\n');
    if body.contains(is_no_letter) {
        return Err(NOT_WELL_FORMED);
    }
    let (elements, all, dtd) = pieces(body)?;
    // An entity of a DTD can be anything.
    let is_read = |it: &Found| {
        let text = &body[it.at.clone()];
        dtd.is_own || it.place == Place::Cdata || !REFERENCE.replace_all(text, "").contains('&')
    };
    if !all.iter().all(is_read) {
        return Err(NOT_WELL_FORMED);
    }
    let value = |it: &Found| match it.place {
        Place::Cdata => body[it.at.clone()].to_string(),
        _ => entity_decode(&body[it.at.clone()]),
    };

    // Both namespaces of an envelope have the word.
    let is_soap = elements[0].name == "Envelope"
        && all.iter().any(|it| {
            let is_a_namespace = it.attribute.is_some_and(|it| it.starts_with("xmlns"));
            it.element == 0 && is_a_namespace && body[it.at.clone()].contains("soap")
        });
    let is_its_body = |it: &Element| is_soap && it.within == Some(0) && it.name == "Body";
    let soap_body = elements.iter().position(is_its_body);
    let asks_for = elements.iter().find(|it| it.within == soap_body);

    // `<param name="pin">4711</param>` and `<member><name>pin</name><value>4711</value>`.
    let mut labels = HashMap::new();
    for word in ["id", "key", "name"] {
        for it in &all {
            let element = &elements[it.element];
            let of = match it.attribute {
                Some(name) => Some(it.element).filter(|_| name.eq_ignore_ascii_case(word)),
                None => element
                    .within
                    .filter(|_| word != "id" && element.name.eq_ignore_ascii_case(word)),
            };
            // An ID tells which one it is of many.
            of.map(|of| labels.insert(of, (value(it), word != "id")));
        }
    }
    let mut xml = Xml {
        found: Vec::new(),
        shown: HashMap::new(),
        asks_for: asks_for.map_or("", |it| it.name).to_string(),
        dtd: Some(dtd).filter(|it| !it.is_own),
    };
    for it in &all {
        let mut chain: Vec<usize> =
            std::iter::successors(Some(it.element), |at| elements[*at].within).collect();
        chain.reverse();
        let is_beside = is_soap && soap_body.is_none_or(|body| !chain.contains(&body));
        if is_soap {
            chain.retain(|at| *at != 0 && Some(*at) != soap_body);
        }
        let mut parts: Vec<(String, String)> = Vec::new();
        let mut add = |sign: &str, name: &str, label: Option<&(String, bool)>| {
            let shown = match label {
                Some((label, true)) => format!("{sign}{name}[{label}]"),
                _ => format!("{sign}{name}"),
            };
            let said = label.map_or(name, |(label, _)| label);
            parts.push((shown, said.to_string()));
        };
        for at in &chain {
            let Element { name, within } = &elements[*at];
            let is_own = it.attribute.is_none() && *at == it.element;
            let is_a_value = name.eq_ignore_ascii_case("value");
            let of_which = within.filter(|_| is_a_value).or(is_own.then_some(*at));
            add("", name, of_which.and_then(|it| labels.get(&it)));
        }
        let mut part = match is_beside {
            true => Part::Raw,
            false => Part::Xml(it.place),
        };
        if let Some(name) = it.attribute {
            if name == "xmlns" || name.starts_with("xmlns:") {
                continue;
            }
            let of_which = name
                .eq_ignore_ascii_case("value")
                .then(|| labels.get(&it.element));
            add("@", local(name), of_which.flatten());
            if name.contains(':') {
                part = Part::Raw;
                parts.drain(..parts.len() - 1);
            }
        }
        let shown: Vec<_> = parts.iter().map(|(it, _)| &**it).collect();
        let shown: Vec<_> = shown.join("/").chars().collect();
        let shown = match shown.len() > LONGEST_NAME {
            // The end says more.
            true => ['…']
                .iter()
                .chain(&shown[shown.len() + 1 - LONGEST_NAME..])
                .collect(),
            false => shown.into_iter().collect(),
        };
        xml.shown.insert(it.at.start, shown);
        let from = usize::from(!is_beside && parts.len() > 1);
        let said: Vec<_> = parts[from..].iter().map(|(_, it)| &**it).collect();
        let input = Input {
            name: said.join("."),
            part,
            at: it.at.clone(),
            value: value(it),
        };
        // What hides a password in a report looks for it as it is written, too.
        let written = Input {
            part: Part::Raw,
            value: body[it.at.clone()].to_string(),
            ..input.clone()
        };
        let is_another = written.value != input.value;
        xml.found.push(input);
        xml.found.extend(is_another.then_some(written));
    }
    Ok(xml)
}

/// The elements of a document, what stands in them, and its DTD.
#[allow(clippy::type_complexity)]
fn pieces(body: &str) -> Result<(Vec<Element<'_>>, Vec<Found<'_>>, Dtd), &'static str> {
    // One right behind the other.
    static PIECE: LazyLock<Regex> = LazyLock::new(|| {
        let text = r#"(?sx)
            <!--.*?--> | <\?.*?\?>
            | (?P<doctype> <!DOCTYPE (?:[^"'\[\]<>]|"[^"]*"|'[^']*')*
                (?P<own> \[ (?: <!--.*?--> | "[^"]*" | '[^']*' | [^"'\]] )* \] \s* )? > )
            | <!\[CDATA\[ (?P<cdata>.*?) \]\]>
            | </ (?P<close>[^\s<>/"'=]+) \s* >
            | < (?P<open>[^\s<>/"'=!?&][^\s<>/"'=]*)
                (?P<attributes> (?: \s+ [^\s<>/"'=]+ \s*=\s* (?:"[^"<]*"|'[^'<]*') )* )
                \s* (?P<empty>/?) >
            | (?P<text>[^<]+)"#;
        Regex::new(text).expect("valid")
    });
    static ATTRIBUTE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"([^\s"'=]+)\s*=\s*(?:"([^"]*)"|'([^']*)')"#).expect("valid")
    });
    let (mut elements, mut all) = (Vec::new(), Vec::new());
    let mut dtd = Dtd {
        root: 0,
        name: String::new(),
        end: None,
        is_own: false,
    };
    let mut open: Vec<(usize, &str)> = Vec::new();
    let (mut end, mut opened_at) = (0, 0);
    for piece in PIECE.captures_iter(body) {
        let at = |name: &str| piece.name(name).map(|it| it.range());
        let whole = piece.get(0).map_or(0..0, |it| it.range());
        if whole.start != end {
            break;
        }
        end = whole.end;
        let within = open.last().copied();
        let mut add = |at, place| {
            let (element, _) = within.ok_or(NOT_WELL_FORMED)?;
            all.push(Found {
                element,
                attribute: None,
                at,
                place,
            });
            Ok::<_, &'static str>(())
        };
        if let Some(name) = at("open") {
            if within.is_none() && !elements.is_empty() {
                return Err(NOT_WELL_FORMED);
            }
            if open.len() == DEEPEST {
                return Err("it is nested too deep");
            }
            let (element, name) = (elements.len(), &body[name]);
            if element == 0 {
                (dtd.root, dtd.name) = (whole.start, name.to_string());
            }
            elements.push(Element {
                name: local(name),
                within: within.map(|(it, _)| it),
            });
            let its = at("attributes").unwrap_or_default();
            for found in ATTRIBUTE.captures_iter(&body[its.clone()]) {
                let value = found.get(2).or(found.get(3));
                if let (Some(name), Some(value)) = (found.get(1), value) {
                    all.push(Found {
                        element,
                        attribute: Some(name.as_str()),
                        at: its.start + value.start()..its.start + value.end(),
                        place: Place::Attribute,
                    });
                }
            }
            if at("empty").is_some_and(|it| it.is_empty()) {
                open.push((element, name));
                opened_at = end;
            }
        } else if let Some(name) = at("close") {
            // `<a></a>`, and `<a/>` has no place for a value.
            if whole.start == opened_at {
                add(opened_at..opened_at, Place::Text)?;
            }
            if open.pop().is_none_or(|(_, its)| its != &body[name]) {
                return Err(NOT_WELL_FORMED);
            }
        } else if let Some(cdata) = at("cdata") {
            add(cdata, Place::Cdata)?;
        } else if let Some(text) = at("text") {
            let its = body[text.clone()].trim_start_matches('\u{feff}');
            let start = text.end - its.trim_start().len();
            if !its.trim().is_empty() {
                add(start..start + its.trim().len(), Place::Text)?;
            }
        } else if at("doctype").is_some() {
            if dtd.end.replace(whole.end).is_some() || !elements.is_empty() {
                return Err(NOT_WELL_FORMED);
            }
            dtd.is_own = at("own").is_some();
        }
    }
    match end == body.len() && open.is_empty() && !elements.is_empty() {
        true => Ok((elements, all, dtd)),
        false => Err(NOT_WELL_FORMED),
    }
}

#[cfg(test)]
#[path = "xml_tests.rs"]
mod tests;
