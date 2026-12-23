//! A page of a Chrome-like browser as lines of text: what its accessibility
//! tree says, with a mark on what can be used.

use std::collections::HashMap;

use serde_json::Value;

use crate::agent::hidden::CUT;

/// Ends what stands for the text of a password field.
pub const CHARACTERS: &str = "characters)";
/// Characters of one text.
const TEXT: usize = 500;
/// Levels of indent, so that a deep page keeps its text.
const LEVELS: usize = 6;
/// Nodes that are followed one inside the other. A page can have more than the
/// stack of a thread does.
const DEEPEST: usize = 400;
/// How far up a script may have put the click handler of a text.
const AROUND: usize = 4;

/// The accessibility nodes of one frame, and the element that holds it. The
/// page itself has none.
pub struct Frame {
    pub owner: Option<u64>,
    pub nodes: Vec<Value>,
}

/// What only the document knows of an element.
#[derive(Default)]
struct Element {
    parent: Option<u64>,
    tag: String,
    password: bool,
    leads_to: Option<String>,
    clickable: bool,
}

/// `frames` begins with the page itself. `snapshot` is what
/// `DOMSnapshot.captureSnapshot` answers.
pub fn text(frames: &[Frame], snapshot: &Value) -> String {
    let writer = Writer {
        frames,
        elements: elements(snapshot),
    };
    let mut lines = Vec::new();
    if let Some(page) = frames.first() {
        writer.frame(page, 0, 0, &mut lines);
    }
    lines.join("\n")
}

struct Writer<'a> {
    frames: &'a [Frame],
    elements: HashMap<u64, Element>,
}

/// The nodes of a frame by the name its tree gives them.
type Nodes<'a> = HashMap<&'a str, &'a Value>;

/// Where a node is printed.
#[derive(Clone, Copy)]
struct At<'a> {
    level: usize,
    /// How many nodes it is in, printed or not.
    depth: usize,
    /// What the line above says already, so that a text need not repeat it.
    said: &'a str,
    /// Whether that line can be used itself, so a text in it needs no mark.
    used: bool,
}

impl Writer<'_> {
    fn frame(&self, frame: &Frame, level: usize, depth: usize, lines: &mut Vec<String>) {
        let nodes: Nodes = frame
            .nodes
            .iter()
            .filter_map(|node| Some((node["nodeId"].as_str()?, node)))
            .collect();
        // The tree begins with its root.
        if let Some(root) = frame.nodes.first() {
            let at = At {
                level,
                depth,
                said: "",
                used: false,
            };
            self.children(root, &nodes, at, lines);
        }
    }

    fn children(&self, node: &Value, nodes: &Nodes, mut at: At, lines: &mut Vec<String>) {
        at.depth += 1;
        if at.depth > DEEPEST {
            let cut = "  ".repeat(at.level.min(LEVELS)) + "[deeper parts are not shown]";
            if lines.last() != Some(&cut) {
                lines.push(cut);
            }
            return;
        }
        for child in node["childIds"].as_array().into_iter().flatten() {
            if let Some(child) = child.as_str().and_then(|id| nodes.get(id)) {
                self.node(child, nodes, at, lines);
            }
        }
    }

    fn node(&self, node: &Value, nodes: &Nodes, at: At, lines: &mut Vec<String>) {
        let role = node["role"]["value"].as_str().unwrap_or_default();
        let name = folded(node["name"]["value"].as_str().unwrap_or_default());
        if node["ignored"] == true || matches!(role, "" | "LineBreak" | "ListMarker") {
            return self.children(node, nodes, at, lines);
        }
        if role == "InlineTextBox" {
            return;
        }
        let id = node["backendDOMNodeId"].as_u64();
        if role == "StaticText" {
            if !name.is_empty() && name != at.said {
                let parent = id.and_then(|id| self.elements.get(&id)?.parent);
                let mark = parent.filter(|parent| !at.used && self.clicked(*parent));
                lines.push(line(at.level, "text", &name, mark));
            }
            return;
        }
        let element = id.and_then(|id| self.elements.get(&id));
        let interactive = INTERACTIVE.contains(&role)
            // A closed list shows no choice that a click could reach.
            && element.is_none_or(|element| element.tag != "OPTION");
        let focusable = property(node, "focusable").is_some_and(|value| *value == true);
        let clicked = matches!(role, "image" | "generic" | "none")
            && !at.used
            && id.is_some_and(|id| self.clicked(id));
        let mark = id.filter(|_| interactive || focusable || clicked);
        // One without a role of its own. Its paragraphs say nothing of it.
        let editor =
            matches!(role, "generic" | "none") && focusable && property(node, "editable").is_some();
        let role = if editor { "textbox" } else { role };
        if matches!(role, "generic" | "none" | "LabelText" | "MenuListPopup") && name.is_empty() {
            let before = lines.len();
            self.children(node, nodes, at, lines);
            // Such as an icon that a script made into a button.
            if lines.len() == before && mark.is_some() {
                lines.push(line(at.level, role, "", mark));
            }
            return;
        }

        let printed = if role == "Iframe" { "iframe" } else { role };
        let mut text = line(at.level, printed, &name, mark);
        let password = element.is_some_and(|element| element.password);
        let value = match &node["value"]["value"] {
            Value::String(text) => text.clone(),
            Value::Number(number) => number.to_string(),
            _ => String::new(),
        };
        let holds = folded(&value);
        // What an editor holds are the lines inside it.
        let field = FIELDS.contains(&role) && !editor;
        if password {
            text += &format!(" = ({} {CHARACTERS}", value.chars().count());
        } else if field {
            text += &format!(" = {}", quoted(&holds));
        }
        for (state, words) in STATES {
            let value = property(node, state);
            let on = value.is_some_and(|value| *value == true || *value == "true");
            match value {
                Some(_) if on => text += &format!(" {words}"),
                Some(value) if value == "mixed" => text += &format!(" partly {words}"),
                Some(value) if state == "expanded" && *value == false => text += " collapsed",
                _ => {}
            }
        }
        let leads_to = mark.and_then(|id| {
            self.around(id)
                .find_map(|(_, element)| element.leads_to.as_deref())
        });
        if let Some(url) = leads_to {
            text += &format!(" {url}");
        }

        if role == "Iframe" {
            let held = self
                .frames
                .iter()
                .find(|frame| id.is_some() && frame.owner == id);
            let Some(frame) = held else {
                lines.push(format!("{text} (another site, not shown)"));
                return;
            };
            lines.push(text);
            return self.frame(frame, at.level + 1, at.depth, lines);
        }
        lines.push(text);
        let inside = At {
            level: at.level + 1,
            depth: at.depth,
            said: if field { &holds } else { &name },
            used: at.used || interactive,
        };
        self.children(node, nodes, inside, lines);
    }

    /// An element and the ones it is in.
    fn around(&self, id: u64) -> impl Iterator<Item = (u64, &Element)> {
        let of = |id: u64| Some((id, self.elements.get(&id)?));
        std::iter::successors(of(id), move |(_, element)| of(element.parent?))
    }

    /// Whether a click there is for a script of the page. A handler on the
    /// whole page says nothing of one part of it.
    fn clicked(&self, id: u64) -> bool {
        self.around(id).take(AROUND).any(|(_, element)| {
            element.clickable && !matches!(element.tag.as_str(), "HTML" | "BODY" | "#document")
        })
    }
}

const INTERACTIVE: &[&str] = &[
    "button",
    "link",
    "textbox",
    "searchbox",
    "combobox",
    "listbox",
    "option",
    "checkbox",
    "radio",
    "switch",
    "slider",
    "spinbutton",
    "tab",
    "menuitem",
    "menuitemcheckbox",
    "menuitemradio",
    "treeitem",
    "gridcell",
    "Date",
    "DateTime",
    "InputTime",
    "ColorWell",
    "DisclosureTriangle",
];

const FIELDS: &[&str] = &[
    "textbox",
    "searchbox",
    "combobox",
    "slider",
    "spinbutton",
    "Date",
    "DateTime",
    "InputTime",
    "ColorWell",
];

const STATES: [(&str, &str); 6] = [
    ("checked", "checked"),
    ("expanded", "expanded"),
    ("selected", "selected"),
    ("disabled", "disabled"),
    ("required", "required"),
    ("invalid", "invalid"),
];

fn property<'a>(node: &'a Value, name: &str) -> Option<&'a Value> {
    let mut properties = node["properties"].as_array()?.iter();
    let property = properties.find(|property| property["name"] == name)?;
    Some(&property["value"]["value"])
}

fn line(level: usize, role: &str, name: &str, mark: Option<u64>) -> String {
    let mut line = "  ".repeat(level.min(LEVELS)) + role;
    if !name.is_empty() {
        line += &format!(" {}", quoted(name));
    }
    if let Some(mark) = mark {
        line += &format!(" @{mark}");
    }
    line
}

/// In quotes, so that nothing a page writes is taken for a line or a mark.
fn quoted(text: &str) -> String {
    Value::from(text).to_string()
}

/// One line of it.
pub fn words(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// One line of it, and no more than is worth reading.
pub fn folded(text: &str) -> String {
    let text = words(text);
    match text.char_indices().nth(TEXT) {
        Some((end, _)) => format!("{}{CUT}", &text[..end]),
        None => text,
    }
}

fn elements(snapshot: &Value) -> HashMap<u64, Element> {
    let strings = &snapshot["strings"];
    let string = |index: &Value| strings[index.as_u64().unwrap_or(u64::MAX) as usize].as_str();
    let mut elements = HashMap::new();
    for document in snapshot["documents"].as_array().into_iter().flatten() {
        let nodes = &document["nodes"];
        let ids: Vec<Option<u64>> = nodes["backendNodeId"]
            .as_array()
            .into_iter()
            .flatten()
            .map(Value::as_u64)
            .collect();
        let base = string(&document["baseURL"]).and_then(|url| url::Url::parse(url).ok());
        for (at, id) in ids.iter().enumerate() {
            let Some(id) = *id else { continue };
            let parent = nodes["parentIndex"][at].as_u64();
            let mut element = Element {
                parent: parent.and_then(|parent| *ids.get(parent as usize)?),
                tag: string(&nodes["nodeName"][at])
                    .unwrap_or_default()
                    .to_ascii_uppercase(),
                ..Element::default()
            };
            let attributes = nodes["attributes"][at].as_array();
            let mut names = attributes.into_iter().flatten().step_by(2);
            let has_href = names.any(|name| string(name) == Some("href"));
            for pair in attributes.into_iter().flat_map(|all| all.chunks_exact(2)) {
                let value = string(&pair[1]).unwrap_or_default();
                match (element.tag.as_str(), string(&pair[0])) {
                    ("INPUT", Some("type")) => {
                        element.password = value.eq_ignore_ascii_case("password")
                    }
                    // The older name for it in a drawing, which counts only alone.
                    ("A", Some("xlink:href")) if has_href => {}
                    ("A" | "AREA", Some("href" | "xlink:href")) => {
                        let url = url::Url::options().base_url(base.as_ref()).parse(value);
                        element.leads_to = url
                            .ok()
                            .filter(|url| matches!(url.scheme(), "http" | "https"))
                            .map(String::from);
                    }
                    _ => {}
                }
            }
            elements.insert(id, element);
        }
        for at in nodes["isClickable"]["index"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let id = at.as_u64().and_then(|at| *ids.get(at as usize)?);
            if let Some(element) = id.and_then(|id| elements.get_mut(&id)) {
                element.clickable = true;
            }
        }
    }
    elements
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// A document of `(id, parent's id, tag, attributes, clickable)`.
    type Made<'a> = (u64, u64, &'a str, &'a [(&'a str, &'a str)], bool);

    fn snapshot(base: &str, made: &[Made]) -> Value {
        let mut strings = vec![base.to_string()];
        let mut string = |text: &str| {
            strings.push(text.to_string());
            strings.len() - 1
        };
        let place = |id: u64| made.iter().position(|node| node.0 == id);
        let names: Vec<_> = made.iter().map(|node| string(node.2)).collect();
        let attributes: Vec<Vec<_>> = made
            .iter()
            .map(|node| {
                let pairs = node.3.iter().flat_map(|(name, value)| [*name, *value]);
                pairs.map(&mut string).collect()
            })
            .collect();
        json!({
            "documents": [{ "baseURL": 0, "nodes": {
                "backendNodeId": made.iter().map(|node| node.0).collect::<Vec<_>>(),
                "parentIndex": made.iter()
                    .map(|node| place(node.1).map_or(-1, |at| at as i64)).collect::<Vec<_>>(),
                "nodeName": names,
                "attributes": attributes,
                "isClickable": { "index": made.iter().enumerate()
                    .filter(|(_, node)| node.4).map(|(at, _)| at).collect::<Vec<_>>() },
            } }],
            "strings": strings,
        })
    }

    /// A node of the tree, its number standing for both of its ids.
    fn node(id: u64, role: &str, name: &str, children: &[u64], more: Value) -> Value {
        let mut node = json!({
            "nodeId": id.to_string(),
            "backendDOMNodeId": id,
            "ignored": false,
            "role": { "type": "role", "value": role },
            "name": { "type": "computedString", "value": name },
            "childIds": children.iter().map(u64::to_string).collect::<Vec<_>>(),
        });
        for (key, value) in more.as_object().into_iter().flatten() {
            node[key] = value.clone();
        }
        node
    }

    fn states(states: &[(&str, Value)]) -> Value {
        json!({ "properties": states.iter()
            .map(|(name, value)| json!({ "name": name, "value": { "value": value } }))
            .collect::<Vec<_>>() })
    }

    #[test]
    fn a_page_is_its_roles_names_and_marks_in_order() {
        let nodes = vec![
            node(1, "RootWebArea", "Shop", &[2, 90], json!({})),
            node(2, "none", "", &[3, 5, 10, 20], json!({ "ignored": true })),
            node(3, "heading", "Your  orders\n today", &[4], json!({})),
            node(4, "StaticText", "Your orders today", &[], json!({})),
            node(5, "navigation", "", &[6, 8], json!({})),
            node(6, "link", "Orders", &[7], json!({})),
            node(7, "StaticText", "Orders", &[], json!({})),
            node(8, "link", "Menu", &[], json!({})),
            node(10, "form", "", &[11, 12, 13, 14, 15, 16], json!({})),
            node(
                11,
                "textbox",
                "E-mail",
                &[91],
                json!({
                    "value": { "value": "a \"b\"" },
                    "properties": [{ "name": "required", "value": { "value": true } },
                        { "name": "invalid", "value": { "value": "true" } }],
                }),
            ),
            node(
                12,
                "textbox",
                "Password",
                &[92],
                json!({ "value": { "value": "••••" } }),
            ),
            node(
                13,
                "checkbox",
                "Stay",
                &[],
                states(&[("checked", json!("true"))]),
            ),
            node(
                14,
                "checkbox",
                "All",
                &[],
                states(&[("checked", json!("mixed"))]),
            ),
            node(
                15,
                "checkbox",
                "None",
                &[],
                states(&[("checked", json!("false"))]),
            ),
            node(
                16,
                "combobox",
                "Country",
                &[17],
                json!({ "value": { "value": "KR" },
                "properties": [{ "name": "expanded", "value": { "value": false } }] }),
            ),
            node(17, "MenuListPopup", "", &[18], json!({})),
            node(
                18,
                "option",
                "KR",
                &[],
                states(&[("selected", json!(true)), ("focusable", json!(false))]),
            ),
            node(20, "generic", "", &[21, 23, 24, 26], json!({})),
            node(21, "StaticText", "Show \"@6\"\nmore", &[22], json!({})),
            node(22, "InlineTextBox", "Show", &[], json!({})),
            node(
                23,
                "generic",
                "",
                &[],
                states(&[("focusable", json!(true))]),
            ),
            node(
                24,
                "generic",
                "",
                &[25],
                states(&[("focusable", json!(true))]),
            ),
            node(25, "StaticText", "Plain", &[], json!({})),
            node(
                26,
                "button",
                "Save",
                &[27],
                states(&[("disabled", json!(true))]),
            ),
            node(27, "StaticText", "Save now", &[], json!({})),
            node(90, "StaticText", "Only the page listens", &[], json!({})),
            node(91, "StaticText", "a \"b\"", &[], json!({})),
            node(92, "StaticText", "••••", &[], json!({})),
        ];
        let snapshot = snapshot(
            "https://shop.example.com/a/",
            &[
                (1, 0, "BODY", &[], true),
                (6, 1, "A", &[("href", "../orders?x=1")], true),
                (8, 1, "A", &[("href", "javascript:void(0)")], true),
                (12, 1, "INPUT", &[("type", "Password")], true),
                (18, 16, "OPTION", &[], false),
                (19, 1, "DIV", &[], true),
                (20, 19, "SPAN", &[], false),
                (21, 20, "#text", &[], false),
                (28, 1, "P", &[], false),
                (25, 28, "#text", &[], false),
                (26, 1, "BUTTON", &[], true),
                (27, 26, "#text", &[], false),
                (90, 1, "#text", &[], false),
            ],
        );
        let page = Frame { owner: None, nodes };
        assert_eq!(
            text(&[page], &snapshot),
            r#"heading "Your orders today"
navigation
  link "Orders" @6 https://shop.example.com/orders?x=1
  link "Menu" @8
form
  textbox "E-mail" @11 = "a \"b\"" required invalid
  textbox "Password" @12 = (4 characters)
  checkbox "Stay" @13 checked
  checkbox "All" @14 partly checked
  checkbox "None" @15
  combobox "Country" @16 = "KR" collapsed
    option "KR" selected
text "Show \"@6\" more" @20
generic @23
text "Plain"
button "Save" @26 disabled
  text "Save now"
text "Only the page listens""#
        );
    }

    #[test]
    fn where_a_link_leads_is_told_of_all_that_is_in_it() {
        let nodes = vec![
            node(1, "RootWebArea", "", &[2, 8, 9, 10], json!({})),
            node(2, "link", "Offer", &[7], json!({})),
            node(7, "button", "More", &[], json!({})),
            node(8, "link", "Chart", &[], json!({})),
            node(9, "link", "Pie", &[], json!({})),
            node(10, "link", "Bar", &[], json!({})),
        ];
        // A link of a drawing can have its address under an older name.
        let (new, old) = (("href", "/new"), ("xlink:href", "/old"));
        let snapshot = snapshot(
            "https://shop.example.com/",
            &[
                (1, 0, "BODY", &[], false),
                (2, 1, "A", &[("href", "/offer")], false),
                (3, 2, "DIV", &[], false),
                (4, 3, "DIV", &[], false),
                (5, 4, "DIV", &[], false),
                (6, 5, "DIV", &[], false),
                (7, 6, "BUTTON", &[], false),
                (8, 1, "a", &[old], false),
                (9, 1, "a", &[old, new], false),
                (10, 1, "a", &[new, old], false),
            ],
        );
        assert_eq!(
            text(&[Frame { owner: None, nodes }], &snapshot),
            r#"link "Offer" @2 https://shop.example.com/offer
  button "More" @7 https://shop.example.com/offer
link "Chart" @8 https://shop.example.com/old
link "Pie" @9 https://shop.example.com/new
link "Bar" @10 https://shop.example.com/new"#
        );
    }

    #[test]
    fn a_frame_is_shown_where_it_is_and_another_sites_is_only_named() {
        let page = Frame {
            owner: None,
            nodes: vec![
                node(1, "RootWebArea", "", &[2, 3], json!({})),
                node(2, "Iframe", "Address", &[], json!({})),
                node(3, "Iframe", "Card", &[], json!({})),
            ],
        };
        // Its tree counts from 1 again.
        let inner = Frame {
            owner: Some(2),
            nodes: vec![
                node(1, "RootWebArea", "", &[7], json!({})),
                node(7, "button", "Next", &[], json!({})),
            ],
        };
        assert_eq!(
            text(&[page, inner], &json!({})),
            "iframe \"Address\"\n  button \"Next\" @7\niframe \"Card\" (another site, not shown)"
        );
    }

    #[test]
    fn what_a_field_holds_can_be_a_number_and_an_editor_is_a_field() {
        let number = |value: f64| json!({ "value": { "type": "number", "value": value } });
        let editor = states(&[("focusable", json!(true)), ("editable", json!("richtext"))]);
        let nodes = vec![
            node(1, "RootWebArea", "", &[2, 4, 5], json!({})),
            node(
                2,
                "spinbutton",
                "Quantity",
                &[3],
                json!({ "value": { "value": 5 } }),
            ),
            node(3, "StaticText", "5", &[], json!({})),
            node(4, "slider", "Volume", &[], number(0.5)),
            // Without a role, as Quill makes it.
            node(5, "generic", "", &[6], editor),
            node(6, "paragraph", "", &[7], json!({})),
            node(7, "LineBreak", "\n", &[], json!({})),
        ];
        assert_eq!(
            text(&[Frame { owner: None, nodes }], &json!({})),
            "spinbutton \"Quantity\" @2 = \"5\"\nslider \"Volume\" @4 = \"0.5\"\n\
             textbox @5\n  paragraph"
        );
    }

    /// A page can be made so deep that following it all ends the process.
    #[test]
    fn a_page_is_followed_only_so_deep() {
        let nodes = |from: u64, last: Value| {
            let mut nodes: Vec<_> = (from..from + 300)
                .map(|id| node(id, "list", "", &[id + 1], json!({})))
                .collect();
            nodes.push(last);
            nodes
        };
        let page = Frame {
            owner: None,
            nodes: nodes(1, node(301, "Iframe", "", &[], json!({}))),
        };
        let inner = Frame {
            owner: Some(301),
            nodes: nodes(401, node(701, "StaticText", "Deep", &[], json!({}))),
        };
        let text = text(&[page, inner], &json!({}));
        assert!(text.ends_with("[deeper parts are not shown]"), "{text}");
    }

    #[test]
    fn a_long_text_is_cut_and_a_deep_page_stays_readable() {
        let mut nodes = vec![node(1, "RootWebArea", "", &[2], json!({}))];
        nodes.extend((2..12).map(|id| node(id, "list", "", &[id + 1], json!({}))));
        nodes.push(node(
            12,
            "StaticText",
            &"가".repeat(TEXT + 1),
            &[],
            json!({}),
        ));
        let text = text(&[Frame { owner: None, nodes }], &json!({}));
        let last = text.lines().last().unwrap();
        assert_eq!(
            last,
            format!("{}text \"{}{CUT}\"", "  ".repeat(LEVELS), "가".repeat(TEXT))
        );
    }
}
