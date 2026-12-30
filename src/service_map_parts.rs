//! What the map takes from a row, taken once. A read of 100,000 rows spent most of
//! its time on the headers and the address of each, and again at every read while
//! traffic came. Rows share most of what they give, so it stands here in parts,
//! each one once, and a row has the numbers of its own (`RowNumbers`).
use std::{
    collections::HashMap,
    hash::Hash,
    net::IpAddr,
    sync::{
        atomic::{AtomicU32, Ordering::Relaxed},
        Arc,
    },
};

use crate::{
    model::TransactionRecord,
    service_map::{
        project_record_for_catalog, HeaderClue, HeaderLinkSource, RedirectTarget, ServiceMapRow,
    },
    service_map_auth::AuthSignal,
    service_map_clients::Client,
    service_map_libraries::{Detection, Kind},
    service_map_technology::{CatalogVersion, TechnologyObservation},
};

/// All that the map takes from a row but its path, its time and its ID. The fields
/// that change together stand together, or no two rows would share a part.
#[derive(Clone)]
pub(crate) struct RowParts {
    pub sent: Arc<Sent>,
    pub asked: Arc<Asked>,
    pub answered: Arc<Answered>,
    pub server: Arc<Server>,
    /// See `ServiceMapRow::unnamed`.
    pub unnamed: Arc<Vec<(&'static str, String)>>,
}

/// Where the row went, and who sent it.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct Sent {
    pub scope_host: String,
    pub origin: String,
    pub host: String,
    pub scheme: String,
    pub port: u16,
    pub method: String,
    pub operation: Option<String>,
    pub request_kind: &'static str,
    pub is_a_guess: bool,
    pub client: Option<Client>,
    pub client_address: Option<IpAddr>,
}

/// What it said of its page and of its user.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct Asked {
    pub header_links: Vec<HeaderLinkSource>,
    pub initiated: bool,
    pub auth: Vec<AuthSignal>,
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct Answered {
    pub status: Option<u16>,
    pub content_type: Option<String>,
    pub redirect: Option<RedirectTarget>,
    pub cors: Option<(String, bool)>,
    /// Those that its address and its headers name.
    pub libraries: Vec<Detection>,
    /// What its body can name, which the store reads apart.
    pub body_kind: Option<Kind>,
    pub omitted: Vec<String>,
}

/// What the server says of itself.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct Server {
    pub technology_clues: Vec<HeaderClue>,
    pub technology_observations: Option<Vec<TechnologyObservation>>,
}

impl From<ServiceMapRow> for RowParts {
    fn from(row: ServiceMapRow) -> Self {
        let body_kind = crate::service_map_libraries::kind(&row);
        Self {
            sent: Arc::new(Sent {
                scope_host: row.scope_host,
                origin: row.origin,
                host: row.host,
                scheme: row.scheme,
                port: row.port,
                method: row.method,
                operation: row.operation,
                request_kind: row.request_kind,
                is_a_guess: row.is_a_guess,
                client: row.client,
                client_address: row.client_address,
            }),
            asked: Arc::new(Asked {
                header_links: row.header_links,
                initiated: row.initiated,
                auth: row.auth,
            }),
            answered: Arc::new(Answered {
                status: row.status,
                content_type: row.content_type,
                redirect: row.redirect,
                cors: row.cors,
                libraries: row.libraries,
                body_kind,
                omitted: row.omitted,
            }),
            server: Arc::new(Server {
                technology_clues: row.technology_clues,
                technology_observations: row.technology_observations,
            }),
            unnamed: Arc::new(row.unnamed),
        }
    }
}

/// A row's numbers: which `MapParts` they are of (0 is none), then one for each
/// part. They stand in the row's summary, which every change of the row replaces.
/// Whoever has the `MapParts` is the only one who reads or writes them.
#[derive(Debug, Default)]
pub(crate) struct RowNumbers([AtomicU32; 6]);

/// The first number of a row that the map cannot show.
const NOT_SHOWN: u32 = u32::MAX;

pub(crate) struct MapParts {
    pub(crate) epoch: u32,
    /// How often a row was taken, with those that are gone or changed since.
    rows: usize,
    sent: Kept<Sent>,
    asked: Kept<Asked>,
    answered: Kept<Answered>,
    server: Kept<Server>,
    unnamed: Kept<Vec<(&'static str, String)>>,
}

impl Default for MapParts {
    fn default() -> Self {
        Self::new(1)
    }
}

impl MapParts {
    fn new(epoch: u32) -> Self {
        Self {
            epoch,
            rows: 0,
            sent: Kept::default(),
            asked: Kept::default(),
            answered: Kept::default(),
            server: Kept::default(),
            unnamed: Kept::default(),
        }
    }

    /// Starts anew once most of the rows it is made of are gone or changed: nothing
    /// counts who still has a part.
    pub(crate) fn trim(&mut self, retained: usize) {
        if self.rows > 2 * retained + SPARE_ROWS {
            *self = Self::new(self.epoch + 1);
        }
    }

    /// The parts of a row, or None where the map cannot show it.
    pub(crate) fn of(
        &mut self,
        record: &TransactionRecord,
        numbers: &RowNumbers,
        retained: usize,
        catalog: CatalogVersion,
    ) -> Option<RowParts> {
        let take = || project_record_for_catalog(record, String::new(), catalog).map(Into::into);
        // The window and the CLI ask for the second one, and only that is kept.
        if catalog != CatalogVersion::V2 {
            return take();
        }
        let numbers = &numbers.0;
        if numbers[0].load(Relaxed) == self.epoch {
            let [_, a, b, c, d, e] = numbers.each_ref().map(|number| number.load(Relaxed));
            return (a != NOT_SHOWN).then(|| RowParts {
                sent: self.sent.at(a),
                asked: self.asked.at(b),
                answered: self.answered.at(c),
                server: self.server.at(d),
                unnamed: self.unnamed.at(e),
            });
        }
        let mut row: Option<RowParts> = take();
        let kept = match &mut row {
            None => Some([NOT_SHOWN; 5]),
            Some(row) => {
                // Where rows share little, those past this are taken each time.
                let room = self.len() < SPARE_PARTS + retained / 10;
                (|| {
                    Some([
                        self.sent.number(&mut row.sent, room)?,
                        self.asked.number(&mut row.asked, room)?,
                        self.answered.number(&mut row.answered, room)?,
                        self.server.number(&mut row.server, room)?,
                        self.unnamed.number(&mut row.unnamed, room)?,
                    ])
                })()
            }
        };
        // Also one that found no room, or the parts of rows that are gone would
        // keep out those of the rows there are for good.
        self.rows += 1;
        if let Some(kept) = kept {
            for (number, value) in numbers.iter().zip([self.epoch].into_iter().chain(kept)) {
                number.store(value, Relaxed);
            }
        }
        row
    }

    #[cfg(test)]
    pub(crate) fn has(&self, numbers: &RowNumbers) -> bool {
        numbers.0[0].load(Relaxed) == self.epoch
    }

    fn len(&self) -> usize {
        self.sent.all.len()
            + self.asked.all.len()
            + self.answered.all.len()
            + self.server.all.len()
            + self.unnamed.all.len()
    }
}

/// Rows that changed or went before `MapParts` starts anew, however few there are.
const SPARE_ROWS: usize = if cfg!(test) { 64 } else { 4_096 };
/// Parts that a session of few rows can have beside one for ten rows.
const SPARE_PARTS: usize = if cfg!(test) { 48 } else { 1_024 };

/// Parts of one kind, by number.
struct Kept<T> {
    all: Vec<Arc<T>>,
    numbers: HashMap<Arc<T>, u32>,
}

impl<T> Default for Kept<T> {
    fn default() -> Self {
        Self {
            all: Vec::new(),
            numbers: HashMap::new(),
        }
    }
}

impl<T: Clone + Eq + Hash> Kept<T> {
    fn at(&self, number: u32) -> Arc<T> {
        Arc::clone(&self.all[number as usize])
    }

    /// The number of a part, which becomes the one that is kept. None for a new one
    /// that there is no room for.
    fn number(&mut self, part: &mut Arc<T>, room: bool) -> Option<u32> {
        if let Some(&number) = self.numbers.get(part) {
            *part = self.at(number);
            return Some(number);
        }
        if !room {
            return None;
        }
        let number = self.all.len() as u32;
        // A copy has no room to grow in, and what was taken has as much as it needs.
        *part = Arc::new(T::clone(part));
        self.all.push(Arc::clone(part));
        self.numbers.insert(Arc::clone(part), number);
        Some(number)
    }
}
