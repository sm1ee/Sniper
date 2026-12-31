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
    /// Other names of these, by their place in `found`.
    pub others: Vec<(usize, String)>,
    /// The path that each is shown by, by where it stands.
    pub shown: HashMap<usize, String>,
    /// Those of `arg0` and `arg1`, by where they stand: nobody gave them a name.
    pub unnamed: HashSet<usize>,
    /// The name of its element, and in SOAP of the one in the body: `LoginRequest`. That of
    /// the operation, where there is one with such values.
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

/// What names an element beside its own name: `<param name="pin">`, and what stands beside
/// it, `<name>pin</name><value>4711</value>` and `<key>pin</key><string>4711</string>`.
struct Label {
    /// The place of its word in `WORDS`.
    word: usize,
    text: String,
}

/// The first tells which one it is of many, and the others what it is.
const WORDS: [&str; 3] = ["id", "key", "name"];

fn word_of(name: &str) -> Option<usize> {
    WORDS.iter().position(|it| name.eq_ignore_ascii_case(it))
}

fn naming<'a>(labels: &[&'a Label]) -> Option<&'a Label> {
    labels.iter().copied().rfind(|it| it.word > 0)
}

fn is_a_value(name: &str) -> bool {
    name.eq_ignore_ascii_case("value")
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

    let upwards = |at: usize| std::iter::successors(Some(at), |at| elements[*at].within);
    let word_at = |at: &usize| word_of(elements[*at].name).filter(|it| *it > 0);
    // Those that an element has, and those that stand in it, with the element of each.
    let mut own: HashMap<usize, Vec<Label>> = HashMap::new();
    let mut within: HashMap<usize, Vec<(usize, Label)>> = HashMap::new();
    for it in &all {
        // What is longer is no name, and it would stand in that of each value below.
        let text: String = value(it).chars().take(LONGEST_NAME).collect();
        if text.is_empty() {
            continue;
        }
        let label = |word| Label { word, text };
        if let Some(name) = it.attribute {
            let its = own.entry(it.element).or_default();
            let word = word_of(name).filter(|it| its.iter().all(|its| its.word != *it));
            its.extend(word.map(label));
        } else if let Some((at, word)) =
            upwards(it.element).find_map(|at| Some((at, word_at(&at)?)))
        {
            // `<key><string>pin</string></key>` too.
            if let Some(of) = elements[at].within {
                within.entry(of).or_default().push((at, label(word)));
            }
        }
    }
    own.values_mut().for_each(|it| it.sort_by_key(|it| it.word));
    // The one in front of an element, or else the first one behind it.
    let beside = |at: usize| {
        let its = within.get(&elements[at].within?)?;
        let from = its.partition_point(|(key, _)| *key < at);
        its.get(from.saturating_sub(1)).map(|(_, it)| it)
    };
    // The last one says the most. A `<name>` is that of a value, or it is one itself.
    let labels = |at: usize| {
        let its = |at: usize| own.get(&at).into_iter().flatten();
        let Element { name, within } = elements[at];
        if is_a_value(name) {
            let of = within.into_iter().flat_map(its);
            return its(at).chain(of).chain(beside(at)).collect::<Vec<_>>();
        }
        let key = beside(at).filter(|it| WORDS[it.word] == "key" && word_at(&at).is_none());
        key.into_iter().chain(its(at)).collect()
    };
    let is_key = |it: Option<&Label>| it.is_some_and(|it| WORDS[it.word] == "key");
    let mut alike: HashMap<(Option<usize>, &str), Vec<usize>> = HashMap::new();
    for (at, Element { name, within }) in elements.iter().enumerate() {
        alike.entry((*within, name)).or_default().push(at);
    }
    // Whether all that an element has in it is called by the same word and a number.
    let mut counts: HashMap<usize, Option<(&str, u64)>> = HashMap::new();
    for Element { name, within } in &elements {
        let word = name.trim_end_matches(|it: char| it.is_ascii_digit());
        let its = name[word.len()..].parse().ok().map(|it| (word, it));
        let of = within.map(|of| counts.entry(of).or_insert(its));
        if let Some(last) = of {
            let goes_on = last
                .zip(its)
                .filter(|(last, its)| last.0 == its.0 && last.1 <= its.1);
            *last = goes_on.and(its);
        }
    }
    // A key can be that of a licence. So it is not shown, and which one it is of many is.
    let shown_as = |at: usize, label: Option<&Label>, is_keyed: bool| {
        let Element { name, within } = elements[at];
        let its = &alike[&(within, name)];
        match label.filter(|it| WORDS[it.word] == "name") {
            Some(label) => format!("{name}[{}]", label.text),
            None if is_keyed && its.len() > 1 => {
                format!("{name}[{}]", its.partition_point(|it| *it <= at))
            }
            None => name.to_string(),
        }
    };
    let mut xml = Xml {
        found: Vec::new(),
        others: Vec::new(),
        shown: HashMap::new(),
        unnamed: HashSet::new(),
        asks_for: asks_for.map_or("", |it| it.name).to_string(),
        dtd: Some(dtd).filter(|it| !it.is_own),
    };
    for it in &all {
        let mut chain: Vec<usize> = upwards(it.element).collect();
        chain.reverse();
        let is_beside = is_soap && soap_body.is_none_or(|body| !chain.contains(&body));
        if is_soap {
            chain.retain(|at| *at != 0 && Some(*at) != soap_body);
        }
        let mut part = match is_beside {
            true => Part::Raw,
            false => Part::Xml(it.place),
        };
        let is_a_namespace = |it: &str| it == "xmlns" || it.starts_with("xmlns:");
        if it.attribute.is_some_and(is_a_namespace) {
            continue;
        }
        // What it is called by, and all that can be its name.
        let attribute = it.attribute.map(local);
        let own_name = attribute.unwrap_or(elements[it.element].name);
        let mut its = labels(it.element);
        its.retain(|_| attribute.is_none_or(is_a_value));
        let label = naming(&its);
        let is_only_a_value = is_a_value(own_name) && label.is_none();
        let (mut shown, mut said) = (Vec::new(), Vec::new());
        for (depth, at) in chain.iter().enumerate() {
            let name = elements[*at].name;
            let mut its = labels(*at);
            // `<entry><key>…</key><value>`: the one of many is the entry.
            let next = chain.get(depth + 1);
            let next = next.filter(|at| is_a_value(elements[**at].name));
            let is_keyed = is_key(next.and_then(|at| naming(&labels(*at))));
            if *at == it.element {
                if attribute.is_none() {
                    break;
                }
                its.retain(|_| !is_a_value(own_name) && word_of(own_name).is_none());
                shown.push(shown_as(*at, None, is_key(label)));
            } else {
                let label = naming(&its);
                let is_its_own = is_key(label) && !is_a_value(name);
                shown.push(shown_as(*at, label, is_keyed || is_its_own));
            }
            if depth > 0 || is_beside || is_only_a_value {
                said.push(name);
            }
            said.extend(its.iter().map(|it| &*it.text));
        }
        let is_named = label.filter(|it| WORDS[it.word] == "name");
        shown.push(match (attribute, is_named) {
            (Some(name), Some(label)) => format!("@{name}[{}]", label.text),
            (Some(name), None) => format!("@{name}"),
            (None, _) => shown_as(it.element, label, is_key(label) && !is_a_value(own_name)),
        });
        if it.attribute.is_some_and(|it| it.contains(':')) {
            part = Part::Raw;
            shown.drain(..shown.len() - 1);
            said.clear();
        }
        let of = elements[it.element].within;
        let is_counted = of.is_some_and(|of| counts[&of].is_some());
        // The arguments of XML-RPC stand in their order, below the name of the method.
        let is_an_argument = elements[0].name == "methodCall" && of != Some(0);
        let is_nameless = attribute.is_none() && label.is_none() && !is_beside;
        if is_nameless && (is_counted || is_an_argument) {
            if is_counted && xml.unnamed.is_empty() {
                xml.asks_for = of.map_or("", |of| elements[of].name).to_string();
            }
            xml.unnamed.insert(it.at.start);
        }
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
        let name = |its: &str| [&*said, &[its]].concat().join(".");
        let own = label.map_or(own_name, |it| &*it.text);
        // `<param><name>pin</name>4711</param>`.
        let inner = within.get(&it.element).filter(|_| attribute.is_none());
        let inner = inner.and_then(|it| it.last()).map(|(_, it)| it);
        let others = its.into_iter().chain(inner).map(|it| &*it.text);
        let others = others.chain([own_name]);
        let others = others.filter(|it| *it != own);
        let place = xml.found.len();
        xml.others.extend(others.map(|it| (place, name(it))));
        xml.found.push(Input {
            name: name(own),
            part,
            at: it.at.clone(),
            value: value(it),
        });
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
