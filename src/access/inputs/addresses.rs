//! Whether the server calls an address that a value names. Each value that can
//! be an address gets one of its own at the OAST server of the session, and a
//! call that comes there says which request made it. The answer counts for
//! nothing: a page that shows the address, or leads to it, makes no call of the
//! server, and Sniper follows no redirect.

use std::{sync::atomic::Ordering, time::Duration};

use super::*;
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
        // `imageUrl`
        static HUMP: LazyLock<Regex> =
            LazyLock::new(|| Regex::new("([a-z0-9])([A-Z])").expect("valid"));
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
        let name = self.name.rsplit('.').next().unwrap_or_default();
        let name = HUMP.replace_all(name, "$1 $2").to_ascii_lowercase();
        let mut words = name.split(|it: char| !it.is_ascii_alphabetic());
        match words.any(|it| WORDS.contains(&it)) {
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

    /// The requests that carry an address: one for each form, and the one that
    /// nothing should read.
    pub(super) fn address_sends(&self) -> usize {
        let forms: usize = self.can_be_addresses().map(|(_, forms)| forms.len()).sum();
        match self.oast {
            Ok(_) if forms > 0 => forms + 1,
            _ => 0,
        }
    }

    /// Which values go out as an address too, and where that leads, or why they
    /// do not.
    pub(crate) fn addresses(&self) -> Option<String> {
        let names: Vec<_> = self.can_be_addresses().map(|(it, _)| &*it.name).collect();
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

/// An address that went out, for the value with this name.
struct Went {
    name: String,
    /// The value as it was sent.
    value: String,
    payload: OwnPayload,
    request: Option<Uuid>,
}

impl Run {
    /// How the values react that the server takes for an address. It comes after
    /// all else, since a write can keep the address, and then the page is
    /// another one. The error is why no more went out, or why nobody waits.
    pub(super) async fn addresses(&mut self) -> (Vec<(String, Judged)>, Result<(), Ended>) {
        let (since, mut went) = (Utc::now(), Vec::new());
        let ended = self.send_addresses(&mut went).await;
        let (Some(beside), true) = (went.first(), went.len() > 1) else {
            return (Vec::new(), ended);
        };
        let cut_off = self.wait().await;
        let any = self.call(&beside.payload).await.map(|(kind, _)| kind);
        let oast = &self.asker.sender.session.oast;
        // Then nobody knows whether something was called.
        let is_deaf = oast.last_failure().await.is_some() || oast.payload_domain().await.is_err();
        let mut found: Vec<(String, Option<Kind>, Judged)> = Vec::new();
        for it in &went[1..] {
            let listed = found.iter().position(|(name, ..)| *name == it.name);
            let Some((kind, call)) = self.call(&it.payload).await else {
                if is_deaf && listed.is_none() {
                    let why = "the OAST server could not be asked for callbacks";
                    found.push((it.name.clone(), None, Judged::Unclear(why.to_string())));
                }
                continue;
            };
            if listed.is_some_and(|at| found[at].1 >= Some(kind)) {
                continue;
            }
            let judged = if any >= Some(kind) {
                Judged::Unclear("something calls each address that it sees".to_string())
            } else if self.was_opened_here(&it.payload, since).await {
                Judged::Unclear("this machine opened its address through Sniper".to_string())
            } else if let Some(found) = self.called(it, kind, &call).await {
                match cut_off {
                    // The call for what no app reads can still come.
                    Err(_) => Judged::Unclear(NOT_SURE.to_string()),
                    Ok(()) => found,
                }
            } else {
                continue;
            };
            match listed {
                Some(at) => (found[at].1, found[at].2) = (Some(kind), judged),
                None => found.push((it.name.clone(), Some(kind), judged)),
            }
        }
        let found = found.into_iter().map(|(name, _, judged)| (name, judged));
        (found.collect(), cut_off.and(ended))
    }

    /// First one in places that no app reads: a filter that calls each address
    /// it sees calls that one too.
    async fn send_addresses(&mut self, went: &mut Vec<Went>) -> Result<(), Ended> {
        if self.plan.address_sends() == 0 {
            return Ok(());
        }
        let request = self.plan.request.clone();
        let payload = self.payload().await?;
        let asks = beside(&request, &payload);
        self.send_address("", "", payload, &asks, went).await?;
        for input in self.plan.inputs.clone() {
            for form in input.address_forms() {
                let payload = self.payload().await?;
                let value = match form {
                    Form::Url(start) => format!("{start}{}", payload.address),
                    Form::Host => payload.host.clone(),
                };
                let asks = input.only(&request, &value);
                let sent = self.send_address(&input.name, &value, payload, &asks, went);
                sent.await?;
            }
        }
        Ok(())
    }

    async fn payload(&self) -> Result<OwnPayload, Ended> {
        let payload = own_payload(&self.asker.sender.session.oast).await;
        payload.ok_or_else(|| "OAST was turned off".to_string())
    }

    /// Whatever comes of it: a server that waits for the address gives no answer
    /// and has called it.
    async fn send_address(
        &mut self,
        name: &str,
        value: &str,
        payload: OwnPayload,
        asks: &AtOnceRequest,
        went: &mut Vec<Went>,
    ) -> Result<(), Ended> {
        self.asker.last = None;
        let sent = self.asker.send(asks).await;
        went.push(Went {
            name: name.to_string(),
            value: value.to_string(),
            payload,
            request: self.asker.last,
        });
        sent.map(drop)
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

    async fn called(&self, went: &Went, kind: Kind, call: &OastCallback) -> Option<Judged> {
        let (severity, title, why) = match kind {
            Kind::Http => (
                Severity::High,
                "Server requests an address from the request",
                "The server opens the address in the value. It can be led to one that only it \
                 reaches, such as an internal host (server-side request forgery, SSRF).",
            ),
            Kind::Dns => (
                Severity::Low,
                "Server looks up a host from the request",
                "Nothing asked for the address over HTTP. A proxy, a filter or a mail check looks \
                 up a host too, so this alone is no request of the server.",
            ),
        };
        let title = format!("{title}: {}", went.name);
        let (protocol, at) = (
            call.protocol.trim().to_ascii_uppercase(),
            call.received_at.format("%H:%M:%S UTC"),
        );
        let says = format!("{title} ({protocol} callback at {at})");
        let store = &self.asker.sender.session.store;
        let shown_by = store.shared(went.request?).await?;
        let mut finding = self.finding(title, severity, &says, why, &went.value, &shown_by);
        finding.detail = format!("{says}, from {}. {why}", call.remote_addr);
        Some(Judged::Reacts(Box::new(Found {
            says,
            finding,
            shown_by,
            control: None,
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
mod tests;
