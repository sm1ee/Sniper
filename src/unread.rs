//! The hosts of a session whose TLS connections Sniper was to read and could
//! not. Each such connection is a CONNECT row, which HTTP history leaves out:
//! an app that refuses the certificate looked the same as one that sent nothing.

use std::{
    collections::{BTreeMap, HashMap},
    fmt, io,
    net::IpAddr,
};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::{
    model::{TrafficKind, TransactionRecord, DECRYPTED_TCP_NOTE},
    scope::host_without_port,
    store::host_without_default_port,
};

/// Fixed words, so that nothing a client sent is kept but the host it asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnreadReason {
    /// The client answered the certificate with a TLS alert about it.
    CertificateRefused,
    /// The client closed the connection before TLS was up.
    Closed,
    /// Nothing came until the time was up.
    Silent,
    /// TLS was up, and the client closed the connection at once: OkHttp looks at
    /// its pins only then.
    NoRequest,
    HandshakeFailed,
}

impl UnreadReason {
    pub fn of_handshake(error: &io::Error) -> Self {
        use rustls::{AlertDescription as Alert, Error};
        let tls = error.get_ref().and_then(|error| error.downcast_ref());
        match tls {
            Some(Error::AlertReceived(
                Alert::BadCertificate
                | Alert::UnsupportedCertificate
                | Alert::CertificateRevoked
                | Alert::CertificateExpired
                | Alert::CertificateUnknown
                | Alert::UnknownCA
                | Alert::AccessDenied,
            )) => Self::CertificateRefused,
            Some(_) => Self::HandshakeFailed,
            // What is no TLS error is the socket's: its end, or a reset.
            None => Self::Closed,
        }
    }
}

impl fmt::Display for UnreadReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::CertificateRefused => "the client refused Sniper's certificate",
            Self::Closed => "the client closed the connection",
            Self::Silent => "the client sent nothing",
            Self::NoRequest => "the client closed the connection without a request",
            Self::HandshakeFailed => "the handshake did not succeed",
        })
    }
}

/// What the CONNECT row of a connection that was not read keeps of it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnreadTls {
    /// As the Host column writes it. The name the client asked for, where it
    /// opened the tunnel to an address.
    pub host: String,
    pub reason: UnreadReason,
}

impl fmt::Display for UnreadTls {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "TLS handshake failed for {}: {}", self.host, self.reason)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UnreadHosts {
    /// Newest first.
    pub hosts: Vec<UnreadHost>,
    pub likely_cause: Option<LikelyCause>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UnreadHost {
    pub host: String,
    pub connections: usize,
    pub last_at: DateTime<Utc>,
    pub reason: UnreadReason,
}

/// One refusal reads the same for both. What else the device did tells them
/// apart, where it does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LikelyCause {
    CaNotTrusted,
    Pinned,
}

/// Kept up to date as rows come and go, so that asking for it walks only the
/// connections that failed. By the address of the client: a browser on this
/// machine that reads a host says nothing of the phone whose app refuses it.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct UnreadIndex(HashMap<Option<IpAddr>, HashMap<String, HostState>>);

/// By the sequence of the row, so that one that goes takes out itself alone.
#[derive(Debug, Default, PartialEq)]
struct HostState {
    /// The newest row that shows the host was read.
    read: Option<u64>,
    /// The connections since then that were not.
    unread: BTreeMap<u64, (DateTime<Utc>, UnreadReason)>,
}

#[derive(Clone, Copy)]
struct Failures {
    connections: usize,
    last_at: DateTime<Utc>,
    reason: UnreadReason,
}

impl HostState {
    fn failures(&self) -> Option<Failures> {
        let mut counted = self.unread.values().filter(|(_, reason)| {
            // A browser opens connections that it then does not use. Of a host
            // that is read, only a refusal says something.
            self.read.is_none() || *reason == UnreadReason::CertificateRefused
        });
        let &(last_at, reason) = counted.next()?;
        let mut all = Failures {
            connections: 1,
            last_at,
            reason,
        };
        for &(at, reason) in counted {
            all.connections += 1;
            all.last_at = all.last_at.max(at);
            // An app that was refused may close its next connection at once.
            if all.reason != UnreadReason::CertificateRefused {
                all.reason = reason;
            }
        }
        Some(all)
    }
}

impl UnreadIndex {
    pub fn of<'a>(records: impl IntoIterator<Item = &'a TransactionRecord>) -> Self {
        let mut index = Self::default();
        for record in records {
            index.note(record);
        }
        index
    }

    /// Takes in a row. A connection that was read ends what was wrong before it:
    /// the certificate has been installed since.
    pub fn note(&mut self, record: &TransactionRecord) {
        if let Some(UnreadTls { host, reason }) = &record.unread {
            let hosts = self.0.entry(record.client_address).or_default();
            let state = hosts.entry(host.clone()).or_default();
            let failure = (record.started_at, *reason);
            state.unread.insert(record.sequence, failure);
        } else if let Some(host) = host_read(record) {
            let hosts = self.0.entry(record.client_address).or_default();
            let state = hosts.entry(host).or_default();
            state.read = Some(record.sequence);
            state.unread.clear();
        }
    }

    /// Takes out the oldest row as it leaves the history. No row from before the
    /// newest that was read is left by the time that one goes.
    pub fn forget(&mut self, record: &TransactionRecord) {
        let host = match &record.unread {
            Some(unread) => Some(unread.host.clone()),
            None => host_read(record),
        };
        let Some(host) = host else { return };
        let Some(hosts) = self.0.get_mut(&record.client_address) else {
            return;
        };
        let Some(state) = hosts.get_mut(&host) else {
            return;
        };
        state.unread.remove(&record.sequence);
        state.read = state.read.filter(|read| *read != record.sequence);
        if state.read.is_none() && state.unread.is_empty() {
            hosts.remove(&host);
            if hosts.is_empty() {
                self.0.remove(&record.client_address);
            }
        }
    }

    /// `passed` says which hosts Sniper has been told to leave alone since.
    pub fn hosts(&self, passed: impl Fn(&str) -> bool) -> UnreadHosts {
        let mut merged: HashMap<&str, Failures> = HashMap::new();
        let mut causes = Vec::new();
        for (client, hosts) in &self.0 {
            let (mut refused, mut dropped) = (0, 0);
            for (host, state) in hosts {
                let Some(unread) = state.failures().filter(|_| !passed(host)) else {
                    continue;
                };
                match unread.reason {
                    UnreadReason::CertificateRefused => refused += 1,
                    UnreadReason::NoRequest => dropped += 1,
                    _ => {}
                }
                merged
                    .entry(host)
                    .and_modify(|all| {
                        all.connections += unread.connections;
                        if unread.last_at > all.last_at {
                            (all.last_at, all.reason) = (unread.last_at, unread.reason);
                        }
                    })
                    .or_insert(unread);
            }
            if refused + dropped > 0 {
                let reads = hosts.values().any(|state| state.read.is_some());
                causes.push(match client {
                    // The programs of this machine share an address, and each
                    // may have a certificate store of its own.
                    Some(address) if reads && !address.to_canonical().is_loopback() => {
                        Some(LikelyCause::Pinned)
                    }
                    _ if !reads && refused > 1 && dropped == 0 => Some(LikelyCause::CaNotTrusted),
                    _ => None,
                });
            }
        }
        let mut hosts: Vec<UnreadHost> = merged
            .into_iter()
            .map(|(host, unread)| UnreadHost {
                host: host.to_string(),
                connections: unread.connections,
                last_at: unread.last_at,
                reason: unread.reason,
            })
            .collect();
        hosts.sort_by(|a, b| b.last_at.cmp(&a.last_at).then_with(|| a.host.cmp(&b.host)));
        // One line stands over the whole list, so it has to hold for all of it.
        causes.dedup();
        UnreadHosts {
            hosts,
            likely_cause: if causes.len() == 1 { causes[0] } else { None },
        }
    }
}

/// The host whose TLS a row shows was read for a client, if it shows that.
fn host_read(record: &TransactionRecord) -> Option<String> {
    // What Sniper sent itself has no client.
    record.client_address?;
    let decrypted = match record.kind {
        TrafficKind::Http => matches!(record.scheme.as_str(), "https" | "wss"),
        TrafficKind::Tunnel => record.notes.iter().any(|note| note == DECRYPTED_TCP_NOTE),
    };
    decrypted.then(|| {
        let asked = record.request.headers.iter();
        let asked = asked.filter(|header| header.name.eq_ignore_ascii_case("host"));
        let asked = asked.map(|header| header.value.as_str()).next();
        let is_address = host_without_port(&record.host).parse::<IpAddr>().is_ok();
        shown_host(asked.filter(|_| is_address).unwrap_or(&record.host))
    })
}

/// A host the way the list and its rows compare it.
pub(crate) fn shown_host(host: &str) -> String {
    host_without_default_port(host, "https").to_ascii_lowercase()
}
