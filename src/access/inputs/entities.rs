//! Whether the parser of a body of XML opens what an entity of a DOCTYPE names (XXE). An
//! entity of a harmless file stands in the place of one value whose text comes back, and
//! one of an address at the OAST server is in the document. The proof is the text of
//! that file, or a call over HTTP that an entity which nothing uses does not bring.

use super::{
    xml::{Dtd, Place},
    *,
};

/// The most values that an entity of its own goes into, to see which one comes back.
const PLACES: usize = 5;
/// Files that every system has, that end, and that nobody writes by reading them.
const FILES: [(&str, &str); 2] = [
    ("etc/passwd", "/etc/passwd"),
    ("C:/Windows/win.ini", "win.ini"),
];
/// The first DOCTYPE, and the request as it is behind one that is refused.
const FIRST: usize = 2;
pub(super) const OPENS: &str = "Server opens external entities of XML (XXE)";

/// Where the address of an entity stands.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Way {
    /// Declared, and in no place: no parser opens that, and a filter that reads the DTD, or
    /// looks for addresses in the text, does.
    Unused,
    Value,
    /// The DTD itself.
    Parameter,
}

impl Way {
    pub(super) const ALL: [Self; 3] = [Self::Unused, Self::Value, Self::Parameter];
}

/// What an entity can stand in for.
#[derive(Clone)]
pub(super) struct Entities {
    dtd: Dtd,
    /// Text alone: no entity from outside may stand in an attribute.
    pub places: Vec<Input>,
}

/// What came of them.
#[derive(Default)]
pub(super) struct Came {
    pub found: Option<(String, Judged)>,
    /// What is worth to know of the parser, and no fault.
    pub says: Option<String>,
    /// Whether the server takes a DOCTYPE and gave no file, so that addresses go out.
    pub goes_on: bool,
}

/// An entity with this address, by its name.
fn external(name: &str, address: &str) -> String {
    format!("<!ENTITY {name} SYSTEM \"{address}\">")
}

impl Entities {
    pub(super) fn of(dtd: Dtd, inputs: &[Input], captured: &TransactionRecord) -> Self {
        let is_text =
            |it: &&Input| matches!(it.part, Part::Xml(place) if place != Place::Attribute);
        let mut places: Vec<_> = inputs.iter().filter(is_text).cloned().collect();
        let page = text(captured.response.as_ref()).unwrap_or_default();
        places.sort_by_key(|it| it.value.len() < 2 || !page.contains(&it.value));
        places.truncate(PLACES);
        Self { dtd, places }
    }

    /// The most requests that open a file, or look for the value that does.
    fn sends(&self) -> usize {
        let files = if self.places.is_empty() {
            0
        } else {
            FILES.len() + 2
        };
        FIRST + self.places.len().max(1) + files
    }

    /// The request with a DTD that says this, and its entity with this name in a value.
    fn put(&self, request: &AtOnceRequest, dtd: &str, at: Option<(&Input, &str)>) -> AtOnceRequest {
        let mut asks = request.clone();
        let body = &mut asks.request.body;
        if let Some((input, name)) = at {
            let Range { mut start, mut end } = input.at;
            if input.part == Part::Xml(Place::Cdata) {
                (start, end) = (start - "<![CDATA[".len(), end + "]]>".len());
            }
            body.replace_range(start..end, &format!("&{name};"));
        }
        // In front of all values, so it moves none of them.
        self.dtd.put(body, dtd);
        asks.request.normalize_content_length();
        asks
    }

    /// The request with this address in its DTD, and what that says.
    pub(super) fn asks_for(
        &self,
        request: &AtOnceRequest,
        way: Way,
        address: &str,
    ) -> (String, AtOnceRequest) {
        let name = &*short();
        let entity = external(name, address);
        let (dtd, place) = match way {
            Way::Unused => (entity, None),
            Way::Value => (entity, self.places.first()),
            Way::Parameter => {
                let entity = external(&format!("% {name}"), address);
                (format!("{entity} %{name};"), None)
            }
        };
        let asks = self.put(request, &dtd, place.map(|it| (it, name)));
        (dtd, asks)
    }
}

impl Plan {
    pub(super) fn entity_sends(&self) -> usize {
        self.entities.as_ref().map_or(0, Entities::sends)
    }

    /// How many go out where nothing comes of them.
    pub(super) fn usual_entity_sends(&self) -> usize {
        self.entities.as_ref().map_or(0, |it| 1 + it.places.len())
    }

    pub(super) fn entity_addresses(&self) -> usize {
        let is_any = self.entities.is_some() && self.oast.is_ok();
        if is_any {
            Way::ALL.len()
        } else {
            0
        }
    }

    pub(super) fn tries_entities(&self) -> Option<String> {
        let places = &self.entities.as_ref()?.places;
        let names: Vec<_> = places.iter().map(|it| &*it.name).collect();
        let says = "also as an entity of a DOCTYPE, up to /etc/passwd or win.ini";
        (!names.is_empty()).then(|| format!("{}: {says}", names.join(", ")))
    }
}

impl Run {
    pub(super) async fn entities(&mut self, base: &Answer, came: &mut Came) -> Result<(), Ended> {
        let Some(entities) = self.plan.entities.clone() else {
            return Ok(());
        };
        (self.asker.doubt, self.asker.once, self.asker.refused) = (None, None, None);
        let request = self.plan.request.clone();
        // One letter by its number: an answer with the request in it has the number.
        let (name, one, two) = (short(), short(), short());
        let (dtd, word) = (
            format!("<!ENTITY {name} \"{one}&#122;{two}\">"),
            format!("{one}z{two}"),
        );
        let asks = entities.put(&request, &dtd, None);
        let Some(first) = self.asker.send(&asks).await? else {
            let why = self.asker.unclear();
            came.says = Some(format!("Nothing can be said of a DOCTYPE: {why}"));
            return Ok(());
        };
        let is_alike = self.asker.alike(base, &first, &echo(&[&dtd])).await;
        let is_taken = is_alike == Some(true);
        if !is_taken {
            self.asker.look_between().await?;
        }
        let mut comes_back = None;
        let mut places: Vec<_> = entities.places.iter().map(Some).collect();
        if places.is_empty() && !is_taken {
            places.push(None);
        }
        for (at, place) in places.into_iter().enumerate() {
            if self.asker.silent > 1 {
                break;
            }
            let asks = entities.put(&request, &dtd, place.map(|it| (it, &*name)));
            let Some(answer) = self.asker.send(&asks).await? else {
                continue;
            };
            let page = text(answer.response.as_ref()).unwrap_or_default();
            if page.contains(&word) {
                comes_back = place;
                break;
            }
            // Whatever stands in the values, it gets the same answer.
            let is_other = at == 0 && is_alike == Some(false);
            if is_other && self.asker.is_same(&first, &answer, base).await {
                came.says = Some("The server refuses a DOCTYPE".to_string());
                return Ok(());
            }
        }
        came.goes_on = true;
        let Some(place) = comes_back else {
            return Ok(());
        };
        for (file, known_as) in FILES {
            if self.asker.silent > 1 {
                break;
            }
            let asks = |file: &str| {
                let dtd = external(&name, &format!("file:///{file}"));
                entities.put(&request, &dtd, Some((place, &name)))
            };
            let attack = asks(file);
            let Some((answer, shown)) = self.system_file(&attack).await? else {
                continue;
            };
            came.goes_on = false;
            let once = format!("An entity of {known_as} gave {shown} once");
            let once = |why: &str| {
                let judged = Judged::Once(format!("{once}: {why}"), Arc::clone(&answer));
                Some((place.name.clone(), judged))
            };
            came.found = once(NOT_SURE);
            // A page about the file has its text, whatever folder it is in.
            if self
                .system_file(&asks(&format!("{one}/{file}")))
                .await?
                .is_some()
            {
                came.found = None;
                return Ok(());
            }
            if self.system_file(&attack).await?.is_none() {
                came.found = once(&self.asker.unclear());
                return Ok(());
            }
            let says = format!(
                "{OPENS}: {known_as} in the place of {} gives {shown}",
                place.name
            );
            let why =
                "Whoever sends the request can read what the app can read: its settings, its \
                       keys and its source code too. The server can also be led to an address that \
                       only it reaches.";
            let shows = shown.split('/').next().unwrap_or_default().to_string();
            let title = OPENS.to_string();
            let found = Found {
                finding: self.finding(title, Severity::High, &says, why, &shown, &answer),
                says,
                shown_by: answer,
                control: Some((base.id, Shows::Text(shows))),
                leads_to: None,
            };
            came.found = Some((place.name.clone(), Judged::Reacts(Box::new(found))));
            return Ok(());
        }
        came.says = Some(
            "The server puts in what a DOCTYPE declares, but no file that an entity names".into(),
        );
        Ok(())
    }
}

#[cfg(test)]
#[path = "entities_tests.rs"]
mod tests;
