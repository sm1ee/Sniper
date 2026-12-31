//! Whether the server calls an address that a value names. Each value that can
//! be an address gets one of its own at the OAST server of the session, and a
//! call that comes there says which request made it. The answer counts for
//! nothing: a page that shows the address, or leads to it, makes no call of the
//! server, and Sniper follows no redirect.

use std::{sync::atomic::Ordering, time::Duration};

use super::{
    entities::{Way, OPENS},
    *,
};
use crate::{
    model::HeaderRecord,
    oast::{own_payload, poll_session, OastCallback, OwnPayload},
};

/// How often it asks the OAST server for the calls after the last request, and
/// how long it waits before each time.
const POLLS: usize = 5;
const PAUSE: Duration = Duration::from_millis(if cfg!(test) { 40 } else { 2_000 });
/// For a server that takes long to answer all of these.
const LONGEST_WAIT: Duration = Duration::from_secs(if cfg!(test) { 30 } else { 12 });

/// The words in a name that say that its value is an address.
const WORDS: [&str; 26] = [
    "url",
    "uri",
    "link",
    "href",
    "src",
    "image",
    "img",
    "avatar",
    "logo",
    "icon",
    "callback",
    "webhook",
    "hook",
    "feed",
    "rss",
    "host",
    "hostname",
    "domain",
    "proxy",
    "dest",
    "destination",
    "endpoint",
    "server",
    "site",
    "target",
    "remote",
];

/// How an address is written in a value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Form {
    /// With what stands in front of the host.
    Url(&'static str),
    Host,
}

impl Input {
    /// The forms of an address that go out in place of the value, none where it
    /// can be no address.
    pub(super) fn address_forms(&self) -> &'static [Form] {
        static HOST: LazyLock<Regex> = LazyLock::new(|| {
            let host = r"localhost|\d{1,3}(?:\.\d{1,3}){3}|(?:[a-z0-9_-]+\.)+[a-z]{2,}";
            Regex::new(&format!(r"(?i)^(?:{host})(?::\d{{1,5}})?(?:/\S*)?$")).expect("valid")
        });
        if self.part == Part::Path {
            return &[];
        }
        let value = self.value.trim().to_ascii_lowercase();
        if let Some((_, form)) = [
            ("http://", &[Form::Url("http://")]),
            ("https://", &[Form::Url("https://")]),
            ("//", &[Form::Url("//")]),
        ]
        .into_iter()
        .find(|(start, _)| value.starts_with(start))
        {
            return form;
        }
        // `image=a.png` looks like a host too, so the name comes first.
        match self.words().any(|it| WORDS.contains(&&*it)) {
            true => &[Form::Url("https://"), Form::Host],
            false if HOST.is_match(&value) => &[Form::Host],
            false => &[],
        }
    }
}

impl Plan {
    fn can_be_addresses(&self) -> impl Iterator<Item = (&Input, &'static [Form])> {
        let all = self.inputs.iter().map(|it| (it, it.address_forms()));
        all.filter(|(_, forms)| !forms.is_empty())
    }

    /// Where an address goes, each time behind the one that nothing should call.
    fn stands(&self, with_entities: bool) -> Vec<Stands> {
        if self.oast.is_err() {
            return Vec::new();
        }
        let of = |(it, forms): (&Input, &'static [Form])| {
            let it = it.clone();
            forms
                .iter()
                .map(move |form| Stands::Value(it.clone(), *form))
        };
        let values: Vec<_> = self.can_be_addresses().flat_map(of).collect();
        let first = (!values.is_empty()).then_some(Stands::Beside);
        let entities = self.entities.iter().filter(|_| with_entities);
        let entities = entities.flat_map(|_| Way::ALL.map(Stands::Entity));
        first.into_iter().chain(values).chain(entities).collect()
    }

    /// The requests that carry an address, where nothing calls one.
    pub(super) fn usual_address_sends(&self) -> usize {
        self.stands(true).len()
    }

    /// The most of them: what was called goes out again, in the form that was.
    pub(super) fn address_sends(&self) -> usize {
        let all = self.stands(true);
        let firsts = all.iter().filter(|it| it.is_the_first()).count();
        let is_any = |it: &Stands| all.contains(it);
        let values = self.can_be_addresses().count();
        let again = firsts
            + if is_any(&Stands::Beside) { values } else { 0 }
            + usize::from(is_any(&Stands::Entity(Way::Value)));
        all.len() + (ROUNDS - 1) * again
    }

    /// Which values go out as an address too, and where that leads, or why they
    /// do not.
    pub(crate) fn addresses(&self) -> Option<String> {
        let names = self.can_be_addresses().map(|(it, _)| &*it.name);
        let names: Vec<_> = names
            .chain(self.entities.as_ref().map(|_| "an entity of a DOCTYPE"))
            .collect();
        let names = Some(names.join(", ")).filter(|it| !it.is_empty())?;
        Some(match &self.oast {
            Ok(domain) => format!(
                "{names}: also with an address at the OAST server {domain}, and 10 seconds for its callbacks"
            ),
            Err(why) => format!("{names}: not tried with an address, as {why}"),
        })
    }
}

/// How the server of an address was called. A look-up says less.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Dns,
    Http,
}

impl Kind {
    fn of(call: &OastCallback) -> Option<Self> {
        match call.protocol.trim().to_ascii_lowercase() {
            it if it.starts_with("http") => Some(Self::Http),
            it if it.starts_with("dns") => Some(Self::Dns),
            _ => None,
        }
    }
}

/// Where an address stands.
#[derive(Clone, PartialEq)]
enum Stands {
    /// In a parameter and a header that no app has.
    Beside,
    Value(Input, Form),
    /// In a DOCTYPE.
    Entity(Way),
}

impl Stands {
    /// Whether nothing should call it, which the ones behind it are held to.
    fn is_the_first(&self) -> bool {
        matches!(self, Self::Beside | Self::Entity(Way::Unused))
    }

    /// Whether both say something of the same value, or of the parser.
    fn is_like(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Value(one, _), Self::Value(two, _)) => one.name == two.name,
            (one, two) => one.is_an_entity() && two.is_an_entity(),
        }
    }

    fn is_an_entity(&self) -> bool {
        matches!(self, Self::Entity(_))
    }
}

/// An address that went out.
struct Went {
    stands: Stands,
    round: usize,
    /// The value as it was sent.
    value: String,
    payload: OwnPayload,
    request: Option<Uuid>,
}

/// One that was called in the first round.
struct Called {
    /// Its place among those that went out.
    at: usize,
    kind: Kind,
    call: OastCallback,
    /// Why that says nothing.
    why: Option<&'static str>,
}

/// The row of such a finding is no request that Check inputs takes.
pub(crate) const LOOK_AGAIN: &str = "To look again, use Check inputs on request ";
const ONCE: &str = "something called its address once and not again";
const NOT_ASKED: &str = "the OAST server could not be asked for callbacks";

impl Run {
    /// How the values react that the server takes for an address. It comes after
    /// all else, since a write can keep the address, and then the page is
    /// another one. The error is why no more went out, or why nobody waits.
    /// `with_entities` is whether those of a DOCTYPE go out too.
    pub(super) async fn addresses(
        &mut self,
        with_entities: bool,
    ) -> (Vec<(String, Judged)>, Result<(), Ended>) {
        let (since, mut went) = (Utc::now(), Vec::new());
        let (mut ended, mut called) = (Ok(()), Vec::new());
        let mut next = self.plan.stands(with_entities);
        // A filter can call each address that it sees when its turn comes, and by chance the
        // one that counts comes first. So that has to come three times, and the other never.
        for round in 0..ROUNDS {
            ended = self.send_addresses(next, round, &mut went).await;
            if went.iter().all(|it| it.stands.is_the_first()) {
                return (Vec::new(), ended);
            }
            ended = self.wait().await.and(ended);
            called = self.called(&went, since).await;
            let again = called.iter().filter(|it| it.why.is_none());
            let again: Vec<_> = again.map(|it| went[it.at].stands.clone()).collect();
            let firsts = [Stands::Beside, Stands::Entity(Way::Unused)].into_iter();
            let is_needed = |it: &Stands| {
                again
                    .iter()
                    .any(|of| of.is_an_entity() == it.is_an_entity())
            };
            next = firsts.filter(is_needed).chain(again.clone()).collect();
            if ended.is_err() || again.is_empty() {
                break;
            }
        }
        let mut found = Vec::new();
        for it in &called {
            let of = &went[it.at];
            let why = match it.why {
                // The call for what nothing should read can still come, or that for this one.
                Some(ONCE) | None if ended.is_err() => Some(NOT_SURE),
                why => why,
            };
            let row = self
                .asker
                .sender
                .session
                .store
                .shared(of.request.unwrap_or_default());
            let judged = match why {
                Some(ONCE) => match row.await {
                    Some(row) => Judged::Once(ONCE.to_string(), row),
                    None => Judged::Unclear(ONCE.to_string()),
                },
                Some(why) => Judged::Unclear(why.to_string()),
                None => match self.shows(of, it).await {
                    Some(found) => found,
                    None => continue,
                },
            };
            found.push((self.name_of(&of.stands), judged));
        }
        if self.is_deaf().await {
            // Then nobody knows whether something was called.
            for it in went.iter().filter(|it| !it.stands.is_the_first()) {
                let name = self.name_of(&it.stands);
                if found.iter().all(|(of, _)| *of != name) {
                    found.push((name, Judged::Unclear(NOT_ASKED.to_string())));
                }
            }
        }
        (found, ended)
    }

    async fn is_deaf(&self) -> bool {
        let oast = &self.asker.sender.session.oast;
        oast.last_failure().await.is_some() || oast.payload_domain().await.is_err()
    }

    /// The value that a result is told of.
    fn name_of(&self, stands: &Stands) -> String {
        let places = self.plan.entities.iter().flat_map(|it| &it.places);
        let its = match stands {
            Stands::Value(it, _) => Some(it),
            _ => places.chain(&self.plan.inputs).next(),
        };
        its.map_or_else(String::new, |it| it.name.clone())
    }

    /// Those that were called: for each value the one that says the most.
    async fn called(&self, went: &[Went], since: chrono::DateTime<Utc>) -> Vec<Called> {
        let mut calls = Vec::new();
        for it in went {
            calls.push(self.call(&it.payload).await);
        }
        let kinds: Vec<_> = calls.iter().map(|it| it.as_ref().map(|it| it.0)).collect();
        let last = went.last().map_or(0, |it| it.round);
        let mut found: Vec<Called> = Vec::new();
        for (at, call) in calls.into_iter().enumerate() {
            let its = &went[at].stands;
            let Some((kind, call)) = call.filter(|_| went[at].round == 0 && !its.is_the_first())
            else {
                continue;
            };
            let listed = found.iter().position(|of| went[of.at].stands.is_like(its));
            if listed.is_some_and(|of| found[of].kind >= kind) {
                continue;
            }
            let others = || went.iter().zip(&kinds);
            let is_a_filter = others().any(|(of, called)| {
                let is_its = of.stands.is_an_entity() == its.is_an_entity();
                of.stands.is_the_first() && is_its && *called >= Some(kind)
            });
            let is_missing = (1..=last).any(|round| {
                let is_again = |(of, called): (&Went, &Option<Kind>)| {
                    of.round == round && of.stands == *its && *called >= Some(kind)
                };
                !others().any(is_again)
            });
            let mut why = is_a_filter.then_some("something calls each address that it sees");
            if why.is_none() && self.was_opened_here(&went[at].payload, since).await {
                why = Some("this machine opened its address through Sniper");
            }
            if why.is_none() && is_missing {
                let went_again = others().any(|(of, _)| of.round > 0 && of.stands == *its);
                why = Some(match self.is_deaf().await {
                    true => NOT_ASKED,
                    false if went_again => ONCE,
                    // It came behind its round.
                    false => NOT_SURE,
                });
            }
            let one = Called {
                at,
                kind,
                call,
                why,
            };
            match listed {
                Some(of) => found[of] = one,
                None => found.push(one),
            }
        }
        found
    }

    /// The first one stands where no app and no parser reads it: a filter that calls each
    /// address it sees calls that one too.
    async fn send_addresses(
        &mut self,
        all: Vec<Stands>,
        round: usize,
        went: &mut Vec<Went>,
    ) -> Result<(), Ended> {
        let request = self.plan.request.clone();
        for stands in all {
            let payload = self.payload().await?;
            let (value, asks) = match &stands {
                Stands::Beside => (String::new(), beside(&request, &payload)),
                Stands::Value(input, form) => {
                    let value = match form {
                        Form::Url(start) => format!("{start}{}", payload.address),
                        Form::Host => payload.host.clone(),
                    };
                    let asks = input.only(&request, &value);
                    (value, asks)
                }
                Stands::Entity(way) => {
                    let Some(entities) = &self.plan.entities else {
                        continue;
                    };
                    let address = format!("http://{}", payload.address);
                    entities.asks_for(&request, *way, &address)
                }
            };
            self.asker.last = None;
            // Whatever comes of it: a server that waits for the address gives no answer and
            // has called it.
            let sent = self.asker.send(&asks).await;
            went.push(Went {
                stands,
                round,
                value,
                payload,
                request: self.asker.last,
            });
            sent?;
        }
        Ok(())
    }

    async fn payload(&self) -> Result<OwnPayload, Ended> {
        let payload = own_payload(&self.asker.sender.session.oast).await;
        payload.ok_or_else(|| "OAST was turned off".to_string())
    }

    /// Asks the OAST server itself: the poller of Sniper looks at the active
    /// session alone, and as often as the settings say.
    async fn wait(&self) -> Result<(), Ended> {
        let sender = &self.asker.sender;
        sender.going.progress.waits.store(true, Ordering::Relaxed);
        let client = crate::oast::client();
        let heard = async {
            for _ in 0..POLLS {
                tokio::time::sleep(PAUSE).await;
                let (session, client) = (Arc::clone(&sender.session), client.clone());
                // A task, as it has to end: Interactsh gives each call once.
                let polled = tokio::spawn(async move { poll_session(&session, &client).await });
                let _ = polled.await;
            }
        };
        let stopped = async {
            loop {
                if let Some(why) = sender.is_over() {
                    return why;
                }
                tokio::time::sleep(PAUSE.min(Duration::from_millis(250))).await;
            }
        };
        tokio::select! {
            why = stopped => Err(why),
            _ = tokio::time::timeout(LONGEST_WAIT, heard) => Ok(()),
        }
    }

    /// The first call of the strongest kind that a payload brought.
    async fn call(&self, payload: &OwnPayload) -> Option<(Kind, OastCallback)> {
        let calls = self.asker.sender.session.oast.calls_of(payload).await;
        let calls = calls
            .into_iter()
            .filter_map(|it| Some((Kind::of(&it)?, it)));
        calls.min_by_key(|(kind, call)| (std::cmp::Reverse(*kind), call.received_at))
    }

    /// Whether a browser or another client of Sniper asked for the address, as
    /// one does that shows the page: that call comes from here, and the server
    /// under test often has the same address on the way out.
    async fn was_opened_here(&self, payload: &OwnPayload, since: chrono::DateTime<Utc>) -> bool {
        let (state, session) = (&self.asker.sender.state, &self.asker.sender.session);
        let is_it = |row: &TransactionRecord| row.started_at >= since && payload.is_at(&row.host);
        // A browser at the port of Sniper writes into the active session.
        let active = state.session().await;
        session.store.newest(is_it).await.is_some() || active.store.newest(is_it).await.is_some()
    }

    async fn shows(&self, went: &Went, called: &Called) -> Option<Judged> {
        let (kind, call, is_an_entity) = (called.kind, &called.call, went.stands.is_an_entity());
        let (severity, title, why) = match kind {
            Kind::Http if is_an_entity => (
                Severity::High,
                OPENS,
                "Whoever sends the request can lead the server to an address that only it reaches, \
                 and often read its files too.",
            ),
            Kind::Http => (
                Severity::High,
                "Server requests an address from the request",
                "The server opens the address in the value. It can be led to one that only it \
                 reaches, such as an internal host (server-side request forgery, SSRF).",
            ),
            Kind::Dns => (
                Severity::Low,
                match is_an_entity {
                    // A parser that refuses each address of its own net looks it up first.
                    true => "Server looks up a host from an entity of XML",
                    false => "Server looks up a host from the request",
                },
                "Nothing asked for the address over HTTP. A proxy, a filter or a mail check looks \
                 up a host too, so this alone is no request of the server.",
            ),
        };
        let title = match &went.stands {
            Stands::Value(it, _) => format!("{title}: {}", it.name),
            _ => title.to_string(),
        };
        let (protocol, at) = (
            call.protocol.trim().to_ascii_uppercase(),
            call.received_at.format("%H:%M:%S UTC"),
        );
        let says = format!("{title} ({protocol} callback at {at})");
        let store = &self.asker.sender.session.store;
        let shown_by = store.shared(went.request?).await?;
        let mut finding = self.finding(title, severity, &says, why, &went.value, &shown_by);
        finding.detail = format!("{says}, from {}. {why}", call.remote_addr);
        if is_an_entity {
            finding.detail += &format!(
                " {LOOK_AGAIN}{} in HTTP: this one has a DOCTYPE of its own.",
                self.plan.number
            );
        }
        Some(Judged::Reacts(Box::new(Found {
            says,
            finding,
            shown_by,
            control: None,
            leads_to: None,
        })))
    }
}

/// The request with an address in a parameter and in a header that no app has.
fn beside(request: &AtOnceRequest, payload: &OwnPayload) -> AtOnceRequest {
    let (mut asks, name) = (request.clone(), random_name());
    let address = format!("https://{}", payload.address);
    let path = &mut asks.request.path;
    let end = path.find('#').unwrap_or(path.len());
    let mark = if path[..end].contains('?') { '&' } else { '?' };
    let value = percent_encode(&address, |it| it.is_ascii_alphanumeric());
    path.insert_str(end, &format!("{mark}{name}={value}"));
    asks.request.headers.push(HeaderRecord {
        name: format!("x-{name}"),
        value: address,
    });
    asks
}

#[cfg(test)]
#[path = "addresses_tests.rs"]
pub(super) mod tests;
