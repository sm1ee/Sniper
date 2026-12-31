//! Sign-ins that have a name: what signed a request in, by the place it was
//! sent to, and it goes to no other place. The values are in memory, in a file
//! of the session they were saved from and in the requests they are put on. An
//! answer about a sign-in, an error and a log have its name, its places and
//! the names of its headers.

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex as AsyncMutex, OnceCell};
use uuid::Uuid;

use crate::{
    access::plan::{only_reads, signs_out},
    agent::hidden::{looks_random, SHORTEST},
    model::{
        BodyEncoding, EditableRequest, HeaderRecord, MessageRecord, RequestTargetOverride,
        TransactionRecord,
    },
    scanner::percent_decode,
    service_map::request_kind,
    service_map_auth::{credentials, mask, names_a_session, signs_in},
    session::SessionContext,
    state::AppState,
    store::TransactionStore,
};

pub(crate) mod routes;

const FILE: &str = "sign-ins.json";
const LONGEST_NAME: usize = 80;
/// The values that a sign-in had before and that it still knows for its own: a
/// day of tokens that live a quarter of an hour.
const MOST_EARLIER: usize = 100;
const NOTHING_NEWER: &str = "Sign in again in that session's browser, then update.";

/// The error is a sentence for the person.
pub type Answer<T> = Result<T, String>;

/// What may be told of a sign-in.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SignInInfo {
    pub name: String,
    pub session_id: Uuid,
    pub saved_at: DateTime<Utc>,
    pub hosts: Vec<HostInfo>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HostInfo {
    /// `scheme://host[:port]`, as `place` gives it.
    pub host: String,
    /// The names of the headers.
    pub headers: Vec<String>,
    /// The number and the time of the request it was taken from.
    pub request: u64,
    pub captured_at: DateTime<Utc>,
}

/// Has the values, so it cannot be printed.
#[derive(Clone, Serialize, Deserialize)]
struct SignIn {
    name: String,
    saved_at: DateTime<Utc>,
    hosts: Vec<Host>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Host {
    /// Another one once somebody saved the name again for this host, as it can be
    /// of another account then.
    #[serde(skip, default = "Uuid::new_v4")]
    id: Uuid,
    host: String,
    headers: Vec<HeaderRecord>,
    request: u64,
    captured_at: DateTime<Utc>,
    /// The values that these replaced, the oldest first. A draft can still have
    /// one, and the server can still take it. They are of the same account: it
    /// was an Update, or a token beside them names it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    earlier: Vec<Pair>,
    /// Those of which nothing says that. Somebody saved the name again, and it can
    /// have been another account's. They are as secret.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    others: Vec<Pair>,
}

/// What a saved sign-in knows of a request to its place.
struct Known<'a> {
    name: &'a str,
    host: &'a Host,
    now: BTreeSet<Pair>,
    /// What says who sent the request.
    own: &'a BTreeSet<Pair>,
    /// The tokens of it that name the account and are not those of now.
    named: BTreeSet<&'a Pair>,
}

type Saved = BTreeMap<Uuid, Vec<SignIn>>;

/// How far the history of a session was read for newer values.
struct ReadTo {
    answers: (Uuid, u64),
    /// Those that it was compared with.
    captured_at: DateTime<Utc>,
    at: DateTime<Utc>,
}

/// The sign-ins of every session. A session is not loaded to know them.
pub struct SignIns {
    folder: PathBuf,
    saved: Arc<Mutex<Saved>>,
    /// The sessions whose file is there and could not be read. It may be whole,
    /// so nothing is written over it.
    unread: HashSet<Uuid>,
    /// Held while a file is written, so that what is in memory is what the
    /// file has.
    saving: Arc<AsyncMutex<()>>,
    /// By the name and the place. Held while one is read, so that requests that
    /// go out together wait for the newer value and read it once.
    followed: AsyncMutex<HashMap<(String, String), ReadTo>>,
}

impl SignIns {
    /// `folder` has a folder for each session, named by its id.
    pub fn load(folder: PathBuf, sessions: impl IntoIterator<Item = Uuid>) -> Self {
        let (mut saved, mut unread) = (Saved::new(), HashSet::new());
        for id in sessions {
            let path = folder.join(id.to_string()).join(FILE);
            match read(&path) {
                Ok(sign_ins) => saved.extend(sign_ins.map(|it| (id, it))),
                Err(error) => {
                    tracing::warn!(session_id = %id, ?error, "failed to read saved sign-ins");
                    unread.insert(id);
                }
            }
        }
        Self {
            folder,
            saved: Arc::new(Mutex::new(saved)),
            unread,
            saving: Arc::default(),
            followed: AsyncMutex::default(),
        }
    }

    pub fn list(&self) -> Vec<SignInInfo> {
        let saved = self.saved();
        let mut list: Vec<_> = each(&saved).map(|(id, it)| it.info(*id)).collect();
        list.sort_by(|a, b| a.name.cmp(&b.name));
        list
    }

    /// The names of the sign-ins that were saved for a place.
    pub fn names_for(&self, place: &str) -> Vec<String> {
        let fits = |it: &SignInInfo| it.hosts.iter().any(|host| host.host == place);
        let list = self.list().into_iter();
        list.filter(fits).map(|it| it.name).collect()
    }

    /// What signs in at a place under a name, for `put`. Nowhere else.
    pub fn headers(&self, name: &str, place: &str) -> Answer<Vec<HeaderRecord>> {
        let saved = self.saved();
        let (_, sign_in) = find(&saved, name)?;
        match sign_in.hosts.iter().find(|host| host.host == place) {
            Some(host) => Ok(host.headers.clone()),
            None => Err(sign_in.not_for(place)),
        }
    }

    /// Refuses a request that takes a saved value to a place it was not saved
    /// for, for what the agent sends. A value that a client of the session
    /// sends there too is no secret at that place. A short one is looked for in
    /// the headers `short_in` alone: where nobody is asked and nothing goes
    /// out, a refusal would tell the agent that a value it guessed is right.
    pub async fn check(
        &self,
        request: &EditableRequest,
        short_in: &[HeaderRecord],
        place: &str,
        session: &SessionContext,
    ) -> Answer<()> {
        let mut sent = Said::by(request);
        sent.pairs.retain(|(pair, _)| !is_short(pair));
        sent.pairs.extend(pairs(short_in));
        let strays: Vec<(Pair, String)> = {
            let saved = self.saved();
            let of = |(_, it)| {
                let it: &SignIn = it;
                it.hosts.iter().map(move |host| (it, host))
            };
            let here = each(&saved).flat_map(of).filter(|(_, it)| it.host == place);
            let here: Vec<_> = here.flat_map(|(_, it)| it.values()).collect();
            let is_here = |pair: &Pair| {
                let plain = |it: &Pair| alone(it).map(percent_decode);
                let same =
                    |it: &Pair| it == pair || plain(it).is_some_and(|it| Some(it) == plain(pair));
                here.iter().any(same)
            };
            let strays = |(it, host): (&SignIn, &Host)| {
                let mut strays = host.values();
                strays.retain(|pair| sent.has(pair) && !is_here(pair));
                let why = it.not_for(place);
                strays.into_iter().map(move |pair| (pair, why.clone()))
            };
            each(&saved).flat_map(of).flat_map(strays).collect()
        };
        for (pair, why) in strays {
            let sends = |record: &TransactionRecord| {
                !record.is_sent_by_sniper()
                    && place_of(record).is_ok_and(|it| it == place)
                    && Said::in_history(record).has(&pair)
            };
            // A request gets its row once Intercept has let it go.
            let is_held = |held: &EditableRequest| {
                place_at(&held.scheme, &held.host, None).is_ok_and(|it| it == place)
                    && Said::by(held).has(&pair)
            };
            if session.store.newest(sends).await.is_none()
                && !session.intercepts.any_held(is_held).await
            {
                return Err(why);
            }
        }
        Ok(())
    }

    /// The saved sign-in that a request to a place carries: the one with the
    /// most values, all of which the request has. None when two have as many.
    pub fn carried(&self, headers: &[HeaderRecord], place: &str) -> Option<String> {
        self.whose(headers, place, &[is_carried])
    }

    /// The same, also by a token that was renewed since, and for a request that
    /// has a part of the values and nothing else. For who sends the request as
    /// that account again and the card that says so, not for a finding or what
    /// the person sends: that an old token still works can be the point of it.
    pub(crate) fn had(&self, headers: &[HeaderRecord], place: &str) -> Option<String> {
        self.whose(headers, place, &[is_carried, was_carried])
    }

    /// Whose request it is, for who is not asked for it: also the sign-in that
    /// each value of the request is of, now or before an Update, or whose account
    /// its tokens name. A request that was changed to try a token names one too,
    /// so nothing may be renewed by this but a page that is only read.
    pub(crate) fn owner(&self, headers: &[HeaderRecord], place: &str) -> Option<String> {
        self.whose(headers, place, &[is_carried, was_carried, is_all_its_own])
    }

    /// As whom a check sends a request again: the sign-in that it had, or for one that
    /// only reads the one whose account its own token names. All else that says who sent it
    /// has to be what the sign-in has now, as it can say for whom an admin works. Nobody
    /// saved that token, so somebody can have made it to try it: in doubt it is None, and
    /// the request goes out as it is. Not for a check of the token itself.
    pub(crate) async fn goes_on_as(
        &self,
        request: &EditableRequest,
        place: &str,
        only_reads: bool,
        taken: &Taken<'_>,
    ) -> Option<String> {
        let headers = &request.headers;
        let had = self.had(headers, place);
        if had.is_some() || !only_reads {
            return had;
        }
        let name = self.owner(headers, place)?;
        let (own, host) = (
            identity(headers),
            self.with_host(&name, place, Host::clone)?,
        );
        let now = identity(&host.headers);
        for old in own.difference(&now) {
            // `renew` puts a value in the place of the one with its name.
            let is_renewed = now.iter().any(|it| it.0 == old.0);
            if !is_renewed || !taken.gave(place, old).await {
                return None;
            }
        }
        let mut renewed = request.clone();
        renew(&mut renewed.headers, &host.headers);
        let is_it = own.iter().any(is_session) && !is_renewed_in_part(headers, &renewed);
        is_it.then_some(name)
    }

    /// The same for the request of a finding that was written without a sign-in. That an
    /// old token still works can be what it is about, so its token has to be one that
    /// has ended since, and was the newest of its account when the request went out.
    pub(crate) async fn retested_as(
        &self,
        record: &TransactionRecord,
        place: &str,
        history: &TransactionStore,
    ) -> Option<String> {
        let request = record.editable_request();
        let carried = self.carried(&request.headers, place);
        if carried.is_some() || !only_reads(record) {
            return carried;
        }
        let taken = Taken::of(history);
        let name = self.goes_on_as(&request, place, true, &taken).await?;
        let now = self.with_host(&name, place, |host| identity(&host.headers))?;
        let mut old = identity(&request.headers);
        old.retain(|it| !now.contains(it) && account(it).is_some());
        let (sent, now) = (record.started_at, Utc::now());
        let had_ended =
            |at: DateTime<Utc>| old.iter().any(|it| ends(it).is_some_and(|it| it <= at));
        if !had_ended(now) || had_ended(sent) {
            return None;
        }
        let taken = taken.tokens().await;
        let mut before = taken
            .iter()
            .filter(|((at, _), first)| at == place && **first < sent);
        let is_newer = |it: &Pair| {
            let mut old = old.iter().filter(|old| account(old) == account(it));
            old.any(|old| ends(old) < ends(it))
        };
        if before.any(|((_, it), _)| is_newer(it)) {
            return None;
        }
        let first = |it: &Pair| taken.get(&(place.to_string(), it.clone())).copied();
        let since = old.iter().filter_map(first).min();
        let left = |it: &TransactionRecord| {
            it.started_at < sent
                && since.is_none_or(|since| since <= it.started_at)
                && signs_out(it)
                && place_of(it).is_ok_and(|it| it == place)
        };
        history.newest(left).await.is_none().then_some(name)
    }

    /// Whose a request is that a finding was made of, when `name` was the sign-in
    /// that it had: also by a session of it that was replaced since, and by a
    /// token of the account. The name tells it only for what was saved under it
    /// without a token, as it can be another account's by now.
    pub(crate) fn was(&self, name: &str, headers: &[HeaderRecord], place: &str) -> Option<String> {
        let is_named = |host: &Host| {
            let (own, now) = (identity(headers), identity(&host.headers));
            let is_no_account = subjects(&own).is_empty() && subjects(&now).is_empty();
            is_no_account && has_a_session_of(&host.others, &own, &now)
        };
        let by_values = self.whose(headers, place, &[is_carried, was_carried, had_its_session]);
        by_values.or_else(|| {
            let is_it = self.with_host(name, place, is_named) == Some(true);
            is_it.then(|| name.to_string())
        })
    }

    /// The one rule for whose a request to a place is, for the first of `ways`
    /// that tells it: of the sign-ins that it fits, the one that knows the most of
    /// the request's values, and none when two know as many. A request that has a
    /// session is not of a visitor who sends the key of the same app: a sign-in
    /// has to know a session that no other one does, or them all.
    fn whose(
        &self,
        headers: &[HeaderRecord],
        place: &str,
        ways: &[fn(&Known) -> bool],
    ) -> Option<String> {
        let own = identity(headers);
        let saved = self.saved();
        let here = each(&saved).flat_map(|(_, it)| it.hosts.iter().map(move |host| (it, host)));
        let here = here.filter(|(_, host)| host.host == place && !own.is_empty());
        let here: Vec<_> = here
            .map(|(it, host)| Known::of(&it.name, host, &own))
            .collect();
        let is_told = |it: &&Known| {
            let mut sessions = own.iter().filter(|one| is_session(one));
            let is_alone = |one| here.iter().filter(|it| it.knows(one)).count() == 1;
            sessions.clone().all(|one| it.knows(one))
                || sessions.any(|one| it.knows(one) && is_alone(one))
        };
        ways.iter().find_map(|way| {
            let fitting = here.iter().filter(|it| way(it)).filter(is_told);
            let count = |it: &Known| own.iter().filter(|one| it.knows(one)).count();
            let mut found: Vec<_> = fitting.map(|it| (count(it), it.name)).collect();
            found.sort();
            let (most, name) = found.pop()?;
            let is_one = found.last().is_none_or(|(it, _)| *it < most);
            is_one.then(|| name.to_string())
        })
    }

    /// What a name is now at a place, for who goes on with it for a while. It
    /// outlives an Update and another name.
    pub(crate) fn id(&self, name: &str, place: &str) -> Option<Uuid> {
        self.with_host(name, place, |host| host.id)
    }

    /// The name and the values that it has now, unless it was saved again.
    pub(crate) fn by_id(&self, id: Uuid) -> Option<(String, Vec<HeaderRecord>)> {
        let saved = self.saved();
        let mut sign_ins = saved.values().flatten();
        sign_ins.find_map(|it| {
            let host = it.hosts.iter().find(|host| host.id == id)?;
            Some((it.name.clone(), host.headers.clone()))
        })
    }

    /// Saves what signs `record` in, for the place it was sent to.
    pub async fn save(
        &self,
        session: Uuid,
        name: &str,
        record: &TransactionRecord,
    ) -> Answer<SignInInfo> {
        let name = checked(name)?;
        let host = Host::of(record, &record.request)?;
        let to_save = name.clone();
        self.change(session, move |saved| {
            let taken = |(id, it): (&Uuid, &SignIn)| *id != session && it.name == to_save;
            if each(saved).any(taken) {
                return Err(format!(
                    "Another session has a sign-in with the name {to_save}."
                ));
            }
            let mut sign_ins = saved.get(&session).cloned().unwrap_or_default();
            if let Some(same) = saved_as(saved, session, &to_save, &host) {
                return Err(format!("This is the same sign-in as {same}."));
            }
            let at = sign_ins.iter().position(|it| it.name == to_save);
            let sign_in = match at {
                Some(at) => &mut sign_ins[at],
                None => {
                    sign_ins.push(SignIn {
                        name: to_save.clone(),
                        saved_at: Utc::now(),
                        hosts: Vec::new(),
                    });
                    sign_ins.last_mut().expect("just added")
                }
            };
            sign_in.saved_at = Utc::now();
            let at = sign_in.hosts.iter().position(|it| it.host == host.host);
            let old = at.map(|at| sign_in.hosts.remove(at));
            sign_in.hosts.push(host.after(old.as_ref(), false));
            Ok(sign_ins)
        })
        .await?;
        self.info(&name)
    }

    /// The session a sign-in was saved from.
    pub fn session_of(&self, name: &str) -> Answer<Uuid> {
        Ok(self.info(name)?.session_id)
    }

    /// Takes newer values of a sign-in from `history`, that of the session it
    /// was saved from: for one place, or for all it has.
    pub async fn update(
        &self,
        name: &str,
        place: Option<&str>,
        history: &TransactionStore,
    ) -> Answer<SignInInfo> {
        let session = self.session_of(name)?;
        let hosts: Vec<Host> = {
            let saved = self.saved();
            let hosts = find(&saved, name)?.1.hosts.iter();
            let asked = |host: &&Host| place.is_none_or(|place| host.host == place);
            hosts.filter(asked).cloned().collect()
        };
        let mut newer = Vec::new();
        for old in hosts {
            let record = old.newer_in(history).await;
            // The newest one counts. An older one would sign in as somebody
            // who has left meanwhile.
            let new = record.and_then(|it| Host::of(&it, by_client(&it)).ok());
            newer.extend(new.map(|new| (old, new)));
        }
        self.replace(session, name, newer).await?;
        self.info(name)
    }

    /// The same for one place before something goes there, where nobody looks at
    /// what is taken: of the same account only, and in doubt nothing. Until a
    /// client has got another answer it costs no more than a look at a number.
    async fn follow(&self, name: &str, place: &str, history: &TransactionStore) {
        // An answer to a request from before that is waited for no longer.
        const SLOWEST: chrono::Duration = chrono::Duration::minutes(1);
        let answers = history.client_answers();
        let Some(captured_at) = self.with_host(name, place, |it| it.captured_at) else {
            return;
        };
        let mut followed = self.followed.lock().await;
        let read = followed.get(&(name.to_string(), place.to_string()));
        let read = read.filter(|it| it.answers.0 == answers.0 && it.captured_at == captured_at);
        if read.is_some_and(|it| it.answers == answers) {
            return;
        }
        let Some(old) = self.with_host(name, place, Host::clone) else {
            return;
        };
        let since = read.map_or(captured_at, |it| it.at - SLOWEST);
        let at = Utc::now();
        if old.names_its_account() {
            let mut refused = BTreeSet::new();
            let newer = loop {
                let is_it = |it: &TransactionRecord| {
                    it.started_at > since
                        && old.is_followed_by(it)
                        && identity(&by_client(it).headers).is_disjoint(&refused)
                };
                let found = history.newest(is_it).await;
                let newer = found.and_then(|it| Host::of(&it, by_client(&it)).ok());
                let Some(newer) = newer else { break None };
                let (new, so_far) = (identity(&newer.headers), refused.len());
                let new = &new - &identity(&old.headers);
                if new.is_empty() {
                    break None;
                }
                for token in new {
                    if old.saw_refused(&token, history).await {
                        refused.insert(token);
                    }
                }
                if refused.len() == so_far {
                    break Some(newer);
                }
            };
            if let Some(newer) = newer {
                let home = self.session_of(name);
                if let Ok(home) = home {
                    // What went wrong is in the log, and the old value stays.
                    let _ = self.replace(home, name, vec![(old, newer)]).await;
                }
            }
        }
        let read = ReadTo {
            answers,
            captured_at,
            at,
        };
        followed.insert((name.to_string(), place.to_string()), read);
    }

    fn with_host<T>(&self, name: &str, place: &str, get: impl Fn(&Host) -> T) -> Option<T> {
        let saved = self.saved();
        let mut hosts = find(&saved, name).ok()?.1.hosts.iter();
        hosts.find(|it| it.host == place).map(get)
    }

    /// Gives a sign-in newer values, each for the ones it was compared with. If
    /// the name was saved again meanwhile, it can be of another account.
    async fn replace(&self, session: Uuid, name: &str, mut newer: Vec<(Host, Host)>) -> Answer<()> {
        let to_update = name.to_string();
        self.change(session, move |saved| {
            newer.retain(|(_, host)| saved_as(saved, session, &to_update, host).is_none());
            if newer.is_empty() {
                return Err(NOTHING_NEWER.to_string());
            }
            let mut sign_ins = saved.get(&session).cloned().unwrap_or_default();
            for old in named(&mut sign_ins, &to_update)?.hosts.iter_mut() {
                let is_it =
                    |(was, _): &(Host, Host)| was.host == old.host && was.headers == old.headers;
                if let Some(at) = newer.iter().position(is_it) {
                    let id = old.id;
                    *old = newer.swap_remove(at).1.after(Some(old), true);
                    old.id = id;
                }
            }
            Ok(sign_ins)
        })
        .await
    }

    pub async fn rename(&self, name: &str, to: &str) -> Answer<SignInInfo> {
        let to = checked(to)?;
        let (from, new) = (name.to_string(), to.clone());
        self.change(self.session_of(name)?, move |saved| {
            let (session, _) = find(saved, &from)?;
            if from != new && find(saved, &new).is_ok() {
                return Err(format!("There is a sign-in with the name {new}."));
            }
            let mut sign_ins = saved[&session].clone();
            named(&mut sign_ins, &from)?.name = new;
            Ok(sign_ins)
        })
        .await?;
        self.info(&to)
    }

    pub async fn remove(&self, name: &str) -> Answer<()> {
        let from = name.to_string();
        self.change(self.session_of(name)?, move |saved| {
            let (session, _) = find(saved, &from)?;
            let mut sign_ins = saved[&session].clone();
            sign_ins.retain(|it| it.name != from);
            Ok(sign_ins)
        })
        .await
    }

    /// The session was deleted, and its file with it.
    pub async fn forget(&self, session: Uuid) {
        let _saving = self.saving.lock().await;
        self.saved().remove(&session);
    }

    /// The saved values that are `wanted`.
    pub fn values(&self, wanted: impl Fn(&str) -> bool) -> HashSet<String> {
        let values = RefCell::new(HashSet::new());
        let keep = |value: &str| {
            values.borrow_mut().insert(value.to_string());
            String::new()
        };
        for (_, sign_in) in each(&self.saved()) {
            for host in &sign_in.hosts {
                for header in &host.headers {
                    mask(&header.name, &header.value, &keep);
                }
                for (name, value) in host.earlier.iter().chain(&host.others) {
                    match name.strip_prefix(COOKIE) {
                        Some(name) => mask("cookie", &format!("{name}={value}"), &keep),
                        None => mask(name, value, &keep),
                    };
                }
            }
        }
        let mut values = values.into_inner();
        values.retain(|value: &String| wanted(value));
        values
    }

    fn saved(&self) -> MutexGuard<'_, Saved> {
        self.saved.lock().expect("sign-ins lock poisoned")
    }

    fn info(&self, name: &str) -> Answer<SignInInfo> {
        let saved = self.saved();
        let (session, sign_in) = find(&saved, name)?;
        Ok(sign_in.info(session))
    }

    /// Writes the sign-ins of a session as `to` gives them, and then has them
    /// in memory: all of it or nothing, also when the caller has left.
    async fn change(
        &self,
        session: Uuid,
        to: impl FnOnce(&Saved) -> Answer<Vec<SignIn>>,
    ) -> Answer<()> {
        if self.unread.contains(&session) {
            let why = "The sign-ins of this session could not be read. Start Sniper again.";
            return Err(why.to_string());
        }
        let saving = Arc::clone(&self.saving).lock_owned().await;
        let changed = to(&self.saved())?;
        let path = self.folder.join(session.to_string()).join(FILE);
        let saved = Arc::clone(&self.saved);
        let write = move || {
            let _saving = saving;
            // The session was deleted meanwhile, and gets no folder again.
            if !path.parent().is_some_and(Path::is_dir) {
                return Err("This session is gone.".to_string());
            }
            crate::session::write_json(&path, &changed).map_err(|error| {
                tracing::warn!(?error, "failed to keep a sign-in");
                "The sign-in could not be saved.".to_string()
            })?;
            let mut saved = saved.lock().expect("sign-ins lock poisoned");
            saved.insert(session, changed);
            Ok(())
        };
        let written = tokio::task::spawn_blocking(write).await;
        written.unwrap_or_else(|_| Err("The sign-in could not be saved.".to_string()))
    }
}

/// None when there is no file. One that is no list of sign-ins is moved aside:
/// the next save would write over the only copy.
fn read(path: &Path) -> anyhow::Result<Option<Vec<SignIn>>> {
    let bytes = match std::fs::read(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        bytes => bytes?,
    };
    let sign_ins = serde_json::from_slice(&bytes).ok();
    if sign_ins.is_none() {
        // The error of a parser can quote the text, so it is not told.
        tracing::warn!(path = %path.display(), "ignoring saved sign-ins that are no list of them");
        crate::session::move_corrupt_session_file_aside(path, "sign-ins")?;
    }
    Ok(sign_ins)
}

impl SignIn {
    fn not_for(&self, place: &str) -> String {
        let hosts: Vec<_> = self.hosts.iter().map(|it| it.host.as_str()).collect();
        let (name, hosts) = (&self.name, hosts.join(", "));
        format!("{name} was not saved for {place}, only for {hosts}.")
    }

    fn info(&self, session_id: Uuid) -> SignInInfo {
        let hosts = self.hosts.iter().map(|host| HostInfo {
            host: host.host.clone(),
            headers: host.headers.iter().map(|it| it.name.clone()).collect(),
            request: host.request,
            captured_at: host.captured_at,
        });
        SignInInfo {
            name: self.name.clone(),
            session_id,
            saved_at: self.saved_at,
            hosts: hosts.collect(),
        }
    }
}

impl Host {
    fn of(record: &TransactionRecord, sent: &MessageRecord) -> Answer<Self> {
        let headers = of(&sent.headers);
        if headers.is_empty() {
            return Err("This request has no cookie or sign-in header.".to_string());
        }
        Ok(Self {
            id: Uuid::new_v4(),
            host: place_of(record)?,
            headers,
            request: record.sequence,
            captured_at: record.started_at,
            earlier: Vec::new(),
            others: Vec::new(),
        })
    }

    /// In the place of `old`, whose values it knows.
    fn after(mut self, old: Option<&Host>, is_update: bool) -> Self {
        let Some(old) = old else {
            return self;
        };
        let (now, last) = (identity(&self.headers), identity(&old.headers));
        let who = subjects(&now);
        let is_same = who == subjects(&last) && (is_update || !who.is_empty());
        let earlier = old.earlier.iter().cloned().chain(last);
        let earlier = earlier.filter(|it| !now.contains(it));
        self.others = old.others.clone();
        match is_same {
            true => self.earlier = earlier.collect(),
            false => self.others.extend(earlier),
        }
        for values in [&mut self.earlier, &mut self.others] {
            values.drain(..values.len().saturating_sub(MOST_EARLIER));
        }
        self
    }

    /// Its values, and those the name had.
    fn values(&self) -> BTreeSet<Pair> {
        let mut values = identity(&self.headers);
        values.extend(self.earlier.iter().chain(&self.others).cloned());
        values
    }

    /// Whether a later request of a client signs in here in the same way. The
    /// numbers of History begin again when it was cleared, so the time tells
    /// what is later. A page to sign in on and what it loads are sent before
    /// there is a sign-in, with the cookie of any visitor. One whose sign-in was
    /// edited, or changed by a Replace rule, says nothing of the client's.
    // shortcut: a page or an API that answers visitors with 200 too is taken,
    // until a second Update after the person has signed in.
    fn is_renewed_by(&self, record: &TransactionRecord) -> bool {
        record.started_at > self.captured_at
            && record.response.is_some()
            && !record.is_sent_by_sniper()
            && !looks_signed_out(record)
            && !signs_in_on(path_of(&record.path))
            && !matches!(request_kind(record), "script" | "static")
            && place_of(record).is_ok_and(|place| place == self.host)
            && self.is_like(&by_client(record).headers)
            && identity(&by_client(record).headers) == identity(&record.request.headers)
    }

    /// The request that Update takes newer values from.
    async fn newer_in(&self, history: &TransactionStore) -> Option<TransactionRecord> {
        let is_it = |record: &TransactionRecord| {
            let new = identity(&by_client(record).headers);
            self.is_renewed_by(record) && !self.is_not_of(&new)
        };
        history.newest(is_it).await
    }

    /// Whether a token of other headers names somebody else than the one here of
    /// the same name does, or than all here where none has that name: an admin
    /// who acts as somebody sends a token of each.
    fn is_not_of(&self, own: &BTreeSet<Pair>) -> bool {
        let of = |it: &Pair| Some((it.0.clone(), subject(it)?));
        let saved: Vec<_> = identity(&self.headers).iter().filter_map(of).collect();
        let own: Vec<_> = own.iter().filter_map(of).collect();
        own.iter().any(|(name, who)| {
            let any = !saved.iter().any(|(it, _)| it == name);
            let mut these = saved.iter().filter(|(it, _)| any || it == name);
            !saved.is_empty() && !these.any(|(_, it)| it == who)
        })
    }

    /// Whether a token in it names the account, so that a newer one is known for
    /// the same.
    fn names_its_account(&self) -> bool {
        let own = identity(&self.headers);
        names_the_account(&own, &own)
    }

    /// Whether the server refused a token that had not ended, at an address where it took
    /// one of these. A page that is for everybody takes any that somebody signed to try it.
    async fn saw_refused(&self, token: &Pair, history: &TransactionStore) -> bool {
        let (end, mut own) = (ends(token), self.values());
        own.retain(|it| account(it).is_some());
        let answered = |it: &TransactionRecord| {
            let (sent, is_out) = (identity(&it.request.headers), looks_signed_out(it));
            let is_it = match is_out {
                true => sent.contains(token) && end.is_none_or(|end| it.started_at < end),
                false => it.status? < 400 && !sent.is_disjoint(&own),
            };
            let is_here = is_it && place_of(it).is_ok_and(|it| it == self.host);
            is_here.then(|| (is_out, (it.method.clone(), it.path.clone())))
        };
        let ids: Vec<_> = history.ids().await.into_iter().map(Some).collect();
        let all = history.read_without_bodies(&ids, answered).await;
        let (out, taken): (Vec<_>, Vec<_>) = all.into_iter().flatten().partition(|it| it.0);
        let taken: BTreeSet<_> = taken.into_iter().map(|it| it.1).collect();
        out.iter().any(|(_, at)| taken.contains(at))
    }

    /// Whether a later request of a client is of the same account: its tokens
    /// name it, and all else that says who sent it is there and the same: a
    /// token can be that of an app, whose cookie tells who uses it. A token from
    /// before the saved one does not count, though another window can send it
    /// later. Nor does one that somebody changed to try whether the signature is
    /// checked: it says the same under another one, something else under the same
    /// or none, or it was refused.
    fn is_followed_by(&self, record: &TransactionRecord) -> bool {
        if !self.is_renewed_by(record) || record.status.is_none_or(|it| it >= 400) {
            return false;
        }
        let old = identity(&self.headers);
        let new = identity(&by_client(record).headers);
        let signed = |it: &Pair| {
            let token = credentials(&it.1).1.trim_matches('"');
            token.rsplit('.').next().unwrap_or_default().to_string()
        };
        // What it had is no newer and no older one. Two cookies can have one name.
        // One that somebody made can end long after the real ones.
        let is_no_newer = |it: &Pair| {
            let was = old.iter().find(|(name, _)| *name == it.0);
            let is_changed = |was: &Pair| {
                let is_signed = !signed(was).is_empty();
                let is_forged = signed(it).is_empty() || signed(it) == signed(was);
                claims(it).is_some() && (claims(it) == claims(was) || is_signed && is_forged)
            };
            let is_older = |was: &Pair| ends(it) < ends(was) && made(it) <= made(was);
            let is_it = |was: &Pair| is_older(was) || is_changed(was);
            !old.contains(it) && was.is_some_and(is_it)
        };
        let has = |(name, _): &Pair| new.iter().any(|(it, _)| it == name);
        names_the_account(&new, &old) && old.iter().all(has) && !new.iter().any(is_no_newer)
    }

    /// Whether other headers sign in with the same credentials, by name. A
    /// cookie that no name tells of can come and go.
    fn is_like(&self, headers: &[HeaderRecord]) -> bool {
        let new = pairs(headers);
        let has = |(name, _): &Pair| new.iter().any(|((it, _), _)| it == name);
        let old = identity(&self.headers);
        let mut named = old.iter().filter(|(name, value)| {
            let cookie = name.strip_prefix(COOKIE);
            cookie.is_none_or(|name| names_a_session(name, value))
        });
        named.all(has) && old.iter().any(has)
    }
}

impl<'a> Known<'a> {
    fn of(name: &'a str, host: &'a Host, own: &'a BTreeSet<Pair>) -> Self {
        let now = identity(&host.headers);
        let is_named = |it: &&Pair| !now.contains(it) && names_one_of(it, &now);
        let named = own.iter().filter(is_named).collect();
        Self {
            name,
            host,
            named,
            now,
            own,
        }
    }

    fn knows(&self, it: &Pair) -> bool {
        self.now.contains(it) || self.host.earlier.contains(it) || self.named.contains(it)
    }

    /// Whether it is a value of now, or a token that a newer one of the same
    /// account replaced.
    fn has_had(&self, it: &Pair) -> bool {
        self.now.contains(it) || self.named.contains(it) && self.host.earlier.contains(it)
    }
}

/// The tokens that the clients of a session had from its servers.
pub(crate) struct Taken<'a> {
    history: &'a TransactionStore,
    /// When each that a server took came first, by the place.
    tokens: OnceCell<HashMap<(String, Pair), DateTime<Utc>>>,
    /// What `gave` found.
    given: AsyncMutex<HashMap<(String, Pair), bool>>,
}

impl<'a> Taken<'a> {
    pub(crate) fn of(history: &'a TransactionStore) -> Self {
        Self {
            history,
            tokens: OnceCell::new(),
            given: AsyncMutex::default(),
        }
    }

    /// Whether a client had a token from a server: an answer had it before it came first.
    /// Any program can send one that somebody signed to try it, and a page that is for
    /// everybody takes each. It comes out of no answer, but of one to a request that had it.
    async fn gave(&self, place: &str, token: &Pair) -> bool {
        // A server can have another time than this machine.
        const WRONG_BY: chrono::Duration = chrono::Duration::minutes(5);
        let at = (place.to_string(), token.clone());
        let Some(first) = self.tokens().await.get(&at).copied() else {
            return false;
        };
        let mut given = self.given.lock().await;
        if let Some(is_given) = given.get(&at) {
            return *is_given;
        }
        // It says when it was made, so few bodies are read.
        let since = made(token).map(|made| made.min(first) - WRONG_BY);
        let may_have = |it: &TransactionRecord| {
            let is_in_time = since.is_none_or(|since| since <= it.started_at);
            (it.response.is_some() && is_in_time && it.started_at <= first).then_some(it.id)
        };
        let ids: Vec<_> = self.history.ids().await.into_iter().map(Some).collect();
        let ids = self.history.read_without_bodies(&ids, may_have).await;
        let newest_first = ids.into_iter().flatten().rev().collect();
        let text = credentials(&token.1).1.trim_matches('"').to_string();
        let has_it = move |it: &TransactionRecord| {
            let answer = it.response.as_ref();
            let in_head = |it: &MessageRecord| it.headers.iter().any(|it| it.value.contains(&text));
            answer.is_some_and(|it| in_head(it) || it.text_or_bytes().contains(&text))
                && !Said::by(&it.editable_request()).text.contains(&text)
        };
        let ahead = |_, _, _: crate::store::ReadBodies| None::<()>;
        let read = self.history.visit_with_bodies(
            newest_first,
            false,
            ahead,
            move |found, _, _, _, read| {
                *found = *found || read().is_some_and(|it| has_it(&it));
            },
        );
        let is_given = read.await.is_some_and(|(found, _)| found);
        given.insert(at, is_given);
        is_given
    }

    /// Reads all of the history, once and only when it is asked for.
    async fn tokens(&self) -> &HashMap<(String, Pair), DateTime<Utc>> {
        let read = |record: &TransactionRecord| {
            let is_taken = !record.is_sent_by_sniper()
                && record.status.is_some_and(|it| it < 400)
                && !looks_signed_out(record);
            let mut own = is_taken.then(|| who(&by_client(record).headers))?;
            own.retain(|it| account(it).is_some());
            // A Replace rule can have made it.
            let sent = record.original_request.as_ref();
            let sent = sent.map(|_| who(&record.request.headers));
            own.retain(|it| sent.as_ref().is_none_or(|sent| sent.contains(it)));
            let place = (!own.is_empty()).then(|| place_of(record).ok())??;
            Some((place, own, record.started_at))
        };
        let all = async {
            let ids: Vec<_> = self.history.ids().await.into_iter().map(Some).collect();
            let found = self.history.read_without_bodies(&ids, read).await;
            let mut tokens = HashMap::new();
            for (place, own, at) in found.into_iter().flatten() {
                for token in own {
                    let first = tokens.entry((place.clone(), token)).or_insert(at);
                    *first = at.min(*first);
                }
            }
            tokens
        };
        self.tokens.get_or_init(|| all).await
    }
}

// The ways in which a sign-in fits a request, for `whose`.

fn is_carried(it: &Known) -> bool {
    it.now.is_subset(it.own)
}

fn was_carried(it: &Known) -> bool {
    let is_there = |now: &Pair| it.own.iter().any(|one| one.0 == now.0 && it.has_had(one));
    let is_a_part = it.own.iter().all(|one| it.has_had(one)) && it.own.iter().any(is_session);
    it.now.iter().all(is_there) || is_a_part
}

fn is_all_its_own(it: &Known) -> bool {
    // One of before says who it was by the token that was beside it.
    let names_somebody = !subjects(&it.now).is_empty();
    let had = |one: &Pair| names_somebody && it.host.earlier.contains(one);
    let is_its_own = |one: &Pair| it.now.contains(one) || it.named.contains(one) || had(one);
    it.own.iter().all(is_its_own)
}

fn had_its_session(it: &Known) -> bool {
    let had = || has_a_session_of(&it.host.earlier, it.own, &it.now);
    names_the_account(it.own, &it.now) || !it.host.is_not_of(it.own) && had()
}

/// Where a request is sent, as `scheme://host[:port]`: to its target, whatever
/// its `Host` header says.
pub fn place(request: &EditableRequest, target: Option<&RequestTargetOverride>) -> Answer<String> {
    place_at(&request.scheme, &request.host, target)
}

/// Where a request of History went.
pub fn place_of(record: &TransactionRecord) -> Answer<String> {
    place_at(&record.scheme, &record.host, None)
}

fn place_at(scheme: &str, host: &str, target: Option<&RequestTargetOverride>) -> Answer<String> {
    let scheme = match scheme {
        "ws" => "http",
        "wss" => "https",
        scheme => scheme,
    };
    // What else is in the request can be half typed, and says nothing here.
    let request = EditableRequest {
        scheme: scheme.to_string(),
        host: host.to_string(),
        method: "GET".to_string(),
        path: "/".to_string(),
        headers: Vec::new(),
        body: String::new(),
        body_encoding: BodyEncoding::Utf8,
        preview_truncated: false,
    };
    crate::proxy::goes_to(&request, target).map_err(|error| error.to_string())
}

/// What the client sent, whatever was made of it on its way.
fn by_client(record: &TransactionRecord) -> &MessageRecord {
    record.original_request.as_ref().unwrap_or(&record.request)
}

/// The headers that sign a request in. HTTP/2 lets a client split its cookies
/// over several headers; they are one here. `Cookie : a=1` goes out as it is
/// written, and many servers read it.
pub fn of(headers: &[HeaderRecord]) -> Vec<HeaderRecord> {
    let is_cookie = |header: &HeaderRecord| header.name.trim().eq_ignore_ascii_case("cookie");
    let mut found: Vec<HeaderRecord> = Vec::new();
    for header in headers {
        let value = header.value.trim();
        if value.is_empty() || !signs_in(&header.name, value) {
            continue;
        }
        match found.iter_mut().find(|it| is_cookie(it)) {
            Some(cookies) if is_cookie(header) => {
                cookies.value = format!("{}; {value}", cookies.value);
            }
            _ => found.push(header.clone()),
        }
    }
    found
}

/// Whether a request has anything that can sign it in. A cookie that counts
/// visits cannot, and any other one may.
pub fn may_sign_in(headers: &[HeaderRecord]) -> bool {
    let may = |((name, _), _): &(Pair, bool)| {
        let cookie = name.strip_prefix(COOKIE);
        cookie.is_none_or(|name| !name.is_empty() && !is_not_who(&name.to_ascii_lowercase()))
    };
    pairs(headers).iter().any(may)
}

/// What signs in at a place under a name, for a request that is about to go
/// there. A sign-in follows the browser of its session while that sends.
// shortcut: a session that is not in memory gets no traffic, and is not loaded
// to look for what came before. Update does that.
pub(crate) async fn newest(state: &AppState, name: &str, place: &str) -> Answer<Vec<HeaderRecord>> {
    let home = state.sign_ins.session_of(name)?;
    if let Some(home) = state.session_in_memory(home).await {
        state.sign_ins.follow(name, place, &home.store).await;
    }
    state.sign_ins.headers(name, place)
}

/// What a check says where a request looks signed out that went out as `name`: which one
/// Update would take. Nothing tells for sure that it is of the same account, so nothing
/// takes it by itself. One that another name has or had is not.
pub(crate) async fn newer_one(
    state: &AppState,
    session: &SessionContext,
    name: &str,
    place: &str,
) -> Option<String> {
    let home = state.sign_ins.session_of(name).ok()?;
    let its = match home == session.id() {
        true => "HTTP",
        false => "HTTP of its session",
    };
    let home = state.session_in_memory(home).await?;
    let old = state.sign_ins.with_host(name, place, Host::clone)?;
    let newer = old.newer_in(&home.store).await?;
    let new = identity(&by_client(&newer).headers);
    let has_ended = |it: &Pair| ends(it).is_some_and(|at| at <= Utc::now());
    let is_anothers = {
        let saved = state.sign_ins.saved();
        let others = each(&saved).filter(|(_, it)| it.name != name);
        let mut hosts = others.flat_map(|(_, it)| &it.hosts);
        hosts.any(|it| it.host == place && new.is_subset(&it.values()))
    };
    let is_help = new != identity(&old.headers) && !is_anothers && !new.iter().any(has_ended);
    let number = newer.sequence;
    is_help.then(|| {
        format!("{its} has a newer sign-in in #{number}: if it is {name}'s, update {name}")
    })
}

/// Gives a request the newest values of the sign-in whose own it has.
pub(crate) async fn renew_as(
    state: &AppState,
    name: &str,
    place: &str,
    headers: &mut [HeaderRecord],
) -> Answer<()> {
    let values = newest(state, name, place).await?;
    renew(headers, &values);
    Ok(())
}

/// The same for one request of several, which can go on for longer than a token
/// lives. `who` is the sign-in that it had when they began, by `SignIns::id`, as
/// a name can go to another account meanwhile. Once that is gone its own values
/// say whose it is, and it stays as it is when they do not.
pub(crate) async fn renewed(
    state: &AppState,
    who: Option<Uuid>,
    place: &str,
    request: &EditableRequest,
) -> EditableRequest {
    let mut request = request.clone();
    let Some(who) = who else {
        return request;
    };
    let sign_ins = &state.sign_ins;
    let had = || sign_ins.id(&sign_ins.had(&request.headers, place)?, place);
    let who = sign_ins.by_id(who).map(|_| who).or_else(had);
    let named = who.and_then(|who| Some((who, sign_ins.by_id(who)?.0)));
    if let Some((who, name)) = named {
        // The name can go to another account while this waits.
        let _ = newest(state, &name, place).await;
        if let Some((_, values)) = sign_ins.by_id(who) {
            renew(&mut request.headers, &values);
        }
    }
    request
}

/// Signs a request in with other headers, or out with none. The new ones stand
/// where the first old one stood, and the rest keeps its order.
pub fn put(headers: &mut Vec<HeaderRecord>, sign_in: &[HeaderRecord]) {
    let old = |header: &HeaderRecord| gives_way(header, sign_in);
    put_where(headers, old, sign_in.iter().cloned());
}

/// Gives a request the values that its sign-in has now, each in the place of
/// the old one. What else it says stays, as `put` does not let it: a cookie that
/// was changed to try it is what the request is about. So does a cookie against
/// forgery: a sign-in does not have the header that must say the same. So does one
/// that is a word there or here: `acting_user` says as whom an admin works. Of two
/// with one name either can be what is tried.
pub fn renew(headers: &mut [HeaderRecord], sign_in: &[HeaderRecord]) {
    let own = pairs(headers);
    let is_twice = |name: &str| own.iter().filter(|((it, _), _)| it == name).count() > 1;
    let is_a_word = |(name, value): &Pair| {
        let cookie = name.strip_prefix(COOKIE);
        cookie.is_some_and(|name| !is_secret(name, value))
    };
    let was_a_word = |name: &str| own.iter().any(|(it, _)| it.0 == name && is_a_word(it));
    let new = pairs(sign_in).into_iter().filter(|(_, is_who)| *is_who);
    let new = new.map(|(pair, _)| pair);
    let new = new.filter(|it| !is_twice(&it.0) && !is_a_word(it) && !was_a_word(&it.0));
    let new: BTreeMap<String, String> = new.collect();
    for header in headers {
        let name = header.name.trim().to_ascii_lowercase();
        if name != "cookie" {
            header.value = new.get(&name).unwrap_or(&header.value).clone();
            continue;
        }
        let cookies = header.value.split(';').map(|pair| {
            let name = pair.split('=').next().unwrap_or_default();
            match new.get(&format!("{COOKIE}{}", name.trim())) {
                Some(value) => format!("{name}={value}"),
                None => pair.to_string(),
            }
        });
        header.value = cookies.collect::<Vec<_>>().join(";");
    }
}

/// Whether a request still has a value that `renew` replaced in `old`: a link, a header
/// or a body can have to say the same, and an app that refuses the two says nothing then.
pub(crate) fn is_renewed_in_part(old: &[HeaderRecord], request: &EditableRequest) -> bool {
    let (old, now) = (identity(old), identity(&request.headers));
    let said = Said::by(request);
    old.difference(&now).any(|it| said.has(it))
}

/// The words that a token against forgery has in its name.
const AGAINST_FORGERY: [&str; 4] = ["csrf", "xsrf", "authenticity_token", "verificationtoken"];

/// Whether a text names such a token.
pub(crate) fn is_against_forgery(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    AGAINST_FORGERY.iter().any(|word| name.contains(word))
}

/// Signs a request in as an account, or out without a name, and gives it the
/// account's own header against forgery: a session has one of its own, and a
/// saved sign-in has none. The header comes with all that signs in beside it,
/// since a cookie often has to say the same. True when the request still has
/// such a token of whoever sent it before, which a server can refuse it for:
/// none asks for one before it gives something to read.
pub(crate) async fn put_as(
    state: &AppState,
    session: &SessionContext,
    request: &mut EditableRequest,
    name: Option<&str>,
    place: &str,
) -> Answer<bool> {
    let mut sign_in = match name {
        Some(name) => newest(state, name, place).await?,
        None => Vec::new(),
    };
    // `X-CSRF: 1` is the same for everybody.
    let tokens = request.headers.iter();
    let tokens = tokens.filter(|it| is_against_forgery(&it.name) && it.value.trim().len() >= 8);
    let tokens: Vec<String> = tokens.map(|it| it.name.trim().to_string()).collect();
    let mut is_left = !tokens.is_empty();
    if let Some(name) = name.filter(|_| is_left) {
        if let Some(own) = newest_with(state, session, name, &sign_in, place, &tokens).await {
            (sign_in, is_left) = (own, false);
        }
    }
    put(&mut request.headers, &sign_in);
    if matches!(&*request.method.to_ascii_uppercase(), "GET" | "HEAD") {
        return Ok(false);
    }
    let body = request.body_bytes();
    let rest = [&*request.path, &*String::from_utf8_lossy(&body)];
    Ok(is_left || rest.into_iter().any(is_against_forgery))
}

/// What signs an account in, and its headers with these names, as its client
/// sent them last: in this session, or in the one that it was saved from.
async fn newest_with(
    state: &AppState,
    session: &SessionContext,
    name: &str,
    sign_in: &[HeaderRecord],
    place: &str,
    tokens: &[String],
) -> Option<Vec<HeaderRecord>> {
    let has = |headers: &[HeaderRecord], token: &String| {
        let mut named = headers.iter();
        named.any(|it| it.name.trim().eq_ignore_ascii_case(token) && !it.value.trim().is_empty())
    };
    // An admin who acts as somebody sends the token of that one too, also beside
    // a cookie that names nobody.
    let named: Vec<_> = who(sign_in).iter().filter_map(subject).collect();
    let names_another = |headers: &[HeaderRecord]| {
        let own = who(headers);
        let mut subjects = own.iter().filter_map(subject);
        subjects.any(|it| !named.contains(&it))
    };
    // What Sniper sent as the account can have the token of another one.
    let is_its_own = |record: &TransactionRecord| {
        let headers = &by_client(record).headers;
        tokens.iter().all(|token| has(headers, token))
            && !names_another(headers)
            && !record.is_sent_by_sniper()
            && !looks_signed_out(record)
            && place_of(record).is_ok_and(|it| it == place)
            // One of a session that ended has the token of that session.
            && (names_the_account(&identity(headers), &identity(sign_in))
                || state.sign_ins.carried(headers, place).as_deref() == Some(name))
    };
    let mut newest = session.store.newest(is_its_own).await;
    let home = state.sign_ins.session_of(name).ok()?;
    if home != session.id() {
        if let Ok(home) = state.read_session_context_for_id(home).await {
            let there = home.store.newest(is_its_own).await;
            newest = newest
                .into_iter()
                .chain(there)
                .max_by_key(|it| it.started_at);
        }
    }
    let sent = &by_client(newest.as_ref()?).headers;
    let mut own = of(sent);
    // It can be from before the token was renewed.
    renew(&mut own, sign_in);
    let named = |it: &&HeaderRecord| {
        let mut tokens = tokens.iter();
        tokens.any(|token| it.name.trim().eq_ignore_ascii_case(token))
    };
    own.extend(sent.iter().filter(named).cloned());
    Some(own)
}

/// Whether a request says who sent it. Nearly every one of a browser has a
/// cookie, and one that counts visitors or keeps a theme says nobody.
pub(crate) fn says_who(headers: &[HeaderRecord]) -> bool {
    !who(headers).is_empty()
}

/// The credentials of a request that say who sent it.
pub(crate) fn who(headers: &[HeaderRecord]) -> BTreeSet<Pair> {
    let pairs = pairs(headers).into_iter().filter(|(_, who)| *who);
    pairs.map(|(pair, _)| pair).collect()
}

/// Whether a header goes when a request is signed in with others: it signs in,
/// or it has the name of one that does. `X-Session-Id: null` is what an app
/// sends there for nobody.
fn gives_way(header: &HeaderRecord, sign_in: &[HeaderRecord]) -> bool {
    let named = |new: &HeaderRecord| new.name.eq_ignore_ascii_case(&header.name);
    signs_in(&header.name, &header.value) || sign_in.iter().any(named)
}

fn put_where<T>(all: &mut Vec<T>, old: impl Fn(&T) -> bool, new: impl Iterator<Item = T>) {
    let at = all.iter().position(&old).unwrap_or(all.len());
    all.retain(|it| !old(it));
    all.splice(at..at, new);
}

/// `put` for the text of a request, of which all else stays as it is written:
/// the positions of the Fuzzer, line ends, a header that is half typed.
pub fn put_in_text(text: &str, sign_in: &[HeaderRecord]) -> String {
    let mut lines: Vec<String> = text.split_inclusive('\n').map(str::to_string).collect();
    let blank = lines.iter().skip(1).position(|line| line.trim().is_empty());
    let body = lines.split_off(blank.map_or(lines.len(), |at| at + 1));
    let end = match lines.first() {
        Some(line) if line.ends_with("\r\n") => "\r\n",
        _ => "\n",
    };
    // The last line can have no end.
    let open = lines.last_mut().filter(|line| !line.ends_with('\n'));
    let open = open.map(|line| line.push_str(end)).is_some();
    // A path with a colon in it is no header.
    let first = lines.iter().take(1).cloned().collect::<String>();
    lines.drain(..lines.len().min(1));
    let old = |line: &String| header_in(line).is_some_and(|it| gives_way(&it, sign_in));
    let new = sign_in.iter();
    let new = new.map(|header| format!("{}: {}{end}", header.name, header.value));
    put_where(&mut lines, old, new);
    let mut text = first + &lines.concat();
    if open {
        text.truncate(text.len() - end.len());
    }
    text + &body.concat()
}

/// A header's value with what signs in hidden, to print it.
pub fn hidden(name: &str, value: &str) -> String {
    mask(name, value, &|_| "<hidden>".to_string())
}

/// The same for the text of a request.
pub fn hidden_in_text(text: &str) -> String {
    let head = text.lines().skip(1);
    let head = head.take_while(|line| !line.trim().is_empty());
    let mut sign_in = of(&head.filter_map(header_in).collect::<Vec<_>>());
    for header in &mut sign_in {
        header.value = hidden(&header.name, &header.value);
    }
    put_in_text(text, &sign_in)
}

fn header_in(line: &str) -> Option<HeaderRecord> {
    let (name, value) = line.split_once(':')?;
    Some(HeaderRecord {
        name: name.trim().to_string(),
        value: value.trim().to_string(),
    })
}

/// Whether an answer says that nobody is signed in: 401, or a redirect to a
/// page to sign in on. A 403 is for somebody it knows.
pub fn looks_signed_out(record: &TransactionRecord) -> bool {
    let Some(status) = record.status else {
        return false;
    };
    if status == 401 {
        return true;
    }
    let headers = record.response.iter().flat_map(|it| &it.headers);
    let mut locations = headers.filter(|it| it.name.eq_ignore_ascii_case("location"));
    let Some(location) = locations.next().filter(|_| (300..400).contains(&status)) else {
        return false;
    };
    let from = place_of(record).ok();
    let Some(from) = from.and_then(|place| url::Url::parse(&place).ok()) else {
        return false;
    };
    let Ok(to) = from.join(location.value.trim()) else {
        return false;
    };
    let host = to.host_str().filter(|_| to.host_str() != from.host_str());
    if host.is_some_and(|host| host.split('.').next().is_some_and(is_login_word)) {
        return true;
    }
    // A word at the same place in both is of the app that lives there, or of the
    // page to sign in on itself.
    let own: Vec<_> = path_of(&record.path).split('/').collect();
    let mut words = to.path().split('/').enumerate();
    !is_way_back(to.path())
        && words.any(|(at, word)| is_login_word(word) && own.get(at) != Some(&word))
}

fn path_of(target: &str) -> &str {
    target.split(['?', '#']).next().unwrap_or_default()
}

/// Whether a path is of a page to sign in on. Whole apps live below `/auth` or
/// `/sso`, so such a word counts at the end alone.
pub(crate) fn signs_in_on(path: &str) -> bool {
    let end = path.split('/').rfind(|word| !word.is_empty());
    !is_way_back(path) && (path.split('/').any(says_login) || end.is_some_and(is_login_word))
}

fn is_way_back(path: &str) -> bool {
    path.split('/').any(|word| word == "callback")
}

fn is_login_word(word: &str) -> bool {
    let plain = word.split('.').next().unwrap_or_default();
    let plain = plain.to_ascii_lowercase().replace(['-', '_'], "");
    says_login(word)
        || matches!(
            plain.as_str(),
            "auth" | "authorize" | "authenticate" | "sso" | "saml" | "saml2"
        )
}

/// `userLogin.do` and `sign-in` do, and `catalog-index` does not.
fn says_login(word: &str) -> bool {
    let word = word.split('.').next().unwrap_or_default();
    let word = word.to_ascii_lowercase();
    let parts: Vec<_> = word.split(['-', '_']).collect();
    let has = |part: &&str| {
        ["login", "signin", "logon"]
            .iter()
            .any(|it| part.contains(it))
    };
    let is = |two: &[&str]| matches!(two, ["log" | "sign", "in" | "on"]);
    parts.iter().any(has) || parts.windows(2).any(is)
}

/// Cookies that count visits or spread the load. They change while the person
/// stays who they are.
// shortcut: the usual names only, extend it when a sign-in is not recognised.
const NOT_WHO: [&str; 22] = [
    "_ga",
    "_gid",
    "_gcl",
    "__utm",
    "_fbp",
    "_hj",
    "_clck",
    "_clsk",
    "_dd_s",
    "__cf",
    "cf_clearance",
    "awsalb",
    "incap_ses",
    "visid_incap",
    "ak_bmsc",
    "bm_",
    "datadome",
    "_abck",
    "_pk_",
    "_uet",
    "mp_",
    "wcs_bt",
];

/// The name of a cookie, in lower case.
fn is_not_who(name: &str) -> bool {
    NOT_WHO.iter().any(|start| name.starts_with(start))
}

/// In front of the name of a cookie, which a header can have too.
const COOKIE: &str = "cookie ";

/// A credential: its name and its value.
type Pair = (String, String);

/// Every credential of a request, and whether it says who sent it.
// shortcut: a cookie whose name and value both say nothing (`u=17`) does not
// count beside a credential that two accounts share. Add its name when one does.
fn pairs(headers: &[HeaderRecord]) -> Vec<(Pair, bool)> {
    let mut found = Vec::new();
    for header in of(headers) {
        let name = header.name.trim().to_ascii_lowercase();
        if name != "cookie" {
            found.push(((name, header.value.trim().to_string()), true));
            continue;
        }
        for pair in header.value.split(';') {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            let (name, value) = (name.trim(), value.trim());
            let lower = name.to_ascii_lowercase();
            let who = !value.is_empty()
                && !is_not_who(&lower)
                && !lower.contains("csrf")
                && !lower.contains("xsrf")
                && (is_secret(name, value) || names_a_user(&lower));
            found.push(((format!("{COOKIE}{name}"), value.to_string()), who));
        }
    }
    found
}

/// Whether a cookie has what signs in, and not only a word about the person.
fn is_secret(name: &str, value: &str) -> bool {
    names_a_session(name, value) || looks_random(value.trim_matches('"'))
}

/// The name of a cookie, in lower case.
fn names_a_user(name: &str) -> bool {
    let mut parts = name.split(|letter: char| !letter.is_ascii_alphanumeric());
    parts.any(|part| matches!(part, "user" | "userid" | "username" | "uid" | "account"))
}

/// The value that is looked for by itself, wherever it stands and whatever is
/// its name there. A short one can stand in a request for another reason, and
/// so can the address of the person.
fn alone((name, value): &Pair) -> Option<&str> {
    let cookie = name.strip_prefix(COOKIE);
    if cookie.is_some_and(|name| !is_secret(name, value)) {
        return None;
    }
    let value = credentials(value).1.trim_matches('"');
    (value.len() >= SHORTEST).then_some(value)
}

/// Whether who types many values can come upon this one. It is so for each that
/// the agent sees with a number that says nothing.
fn is_short((name, value): &Pair) -> bool {
    let cookie = name.strip_prefix(COOKIE);
    let cookie = cookie.map(|name| format!("{name}={value}"));
    let short = Cell::new(true);
    let measure = |hidden: &str| {
        short.set(hidden.len() < SHORTEST);
        String::new()
    };
    match cookie {
        Some(cookie) => mask("cookie", &cookie, &measure),
        None => mask(name, value, &measure),
    };
    short.get()
}

/// Whether headers sign in with a short value.
pub fn have_a_short_one(headers: &[HeaderRecord]) -> bool {
    identity(headers).iter().any(is_short)
}

/// What a request says: its credentials by their names, and all of it as text.
struct Said {
    pairs: Vec<(Pair, bool)>,
    text: String,
}

impl Said {
    fn by(request: &EditableRequest) -> Self {
        let body = request.try_body_bytes();
        let body = body.unwrap_or_else(|_| request.body.clone().into_bytes());
        let line = [&*request.method, &*request.host, &*request.path];
        Self::new(&line, &request.headers, &String::from_utf8_lossy(&body))
    }

    /// The bodies of History are on the disk, and are not read for this.
    fn in_history(record: &TransactionRecord) -> Self {
        Self::new(&[&record.path], &record.request.headers, "")
    }

    fn new(line: &[&str], headers: &[HeaderRecord], body: &str) -> Self {
        let headers_too = headers.iter().flat_map(|it| [&*it.name, &*it.value]);
        let mut text: Vec<_> = line
            .iter()
            .copied()
            .chain(headers_too)
            .chain([body])
            .collect();
        // A sequence and the Fuzzer encode what they put in a URL or a form.
        let decoded = percent_decode(&text.join("\n"));
        text.push(&decoded);
        Self {
            pairs: pairs(headers),
            text: text.join("\n"),
        }
    }

    /// Whether it has a credential, by its name or in any other place, as it is
    /// or percent-encoded. A cookie's own value is often encoded already.
    // shortcut: in another form (in Base64, cut in two, compressed, in UTF-16)
    // it is not found; see docs/integrations/agent-panel.md.
    fn has(&self, pair: &Pair) -> bool {
        let has = |value: &str| {
            let plain = percent_decode(value);
            self.text.contains(value) || plain.len() >= SHORTEST && self.text.contains(&plain)
        };
        self.pairs.iter().any(|(it, _)| it == pair) || alone(pair).is_some_and(has)
    }
}

/// What tells a sign-in from another one: the credentials that say who it is,
/// or all there are when none does.
fn identity(headers: &[HeaderRecord]) -> BTreeSet<Pair> {
    let pairs = pairs(headers);
    let none = !pairs.iter().any(|(_, who)| *who);
    let these = pairs.into_iter().filter(|(_, who)| *who || none);
    these.map(|(pair, _)| pair).collect()
}

/// Whether two requests are of one account, by what they carry alone.
pub(crate) fn is_same_account(one: &[HeaderRecord], other: &[HeaderRecord]) -> bool {
    let (one, other) = (identity(one), identity(other));
    one == other || names_the_account(&one, &other)
}

/// Whether a request is of a saved account though it lacks a value of it: a page
/// has no `Authorization`, and one from before a refresh has the token before.
/// Each token of it has to name that account, and the rest has to be the same.
/// An admin who acts as somebody sends a token of each, so one is compared with
/// the saved one of its name. In doubt it is not: whoever is taken for the owner
/// is not asked, and that would hide what they get of somebody else's.
fn names_the_account(own: &BTreeSet<Pair>, saved: &BTreeSet<Pair>) -> bool {
    let is_its_own = |it: &Pair| saved.contains(it) || names_one_of(it, saved);
    own.iter().any(|it| account(it).is_some()) && own.iter().all(is_its_own)
}

/// Whether a token names the account that the saved one of its name does, or
/// that any does where none has that name.
fn names_one_of(token: &Pair, saved: &BTreeSet<Pair>) -> bool {
    let Some(who) = account(token) else {
        return false;
    };
    let is_named = |it: &&Pair| it.0 == token.0;
    let any = !saved.iter().any(|it| is_named(&it));
    let mut these = saved.iter().filter(|it| any || is_named(it));
    these.any(|it| account(it).as_ref() == Some(&who))
}

/// Whether a request has a session of those from before. The key of an app or what
/// else stays the same tells nothing, unless the sign-in has no session at all.
fn has_a_session_of(before: &[Pair], own: &BTreeSet<Pair>, now: &BTreeSet<Pair>) -> bool {
    let any = !now.iter().any(is_session);
    let mut before = before.iter().filter(|it| any || is_session(it));
    before.any(|it| own.contains(it))
}

/// Whether a credential is of one session, as a token or its cookie is. The key
/// of an app and the cookie of a device are the same for each who signs in there.
fn is_session((name, value): &Pair) -> bool {
    let plain = name.strip_prefix(COOKIE).unwrap_or(name);
    name == "authorization" || names_a_session(plain, value)
}

/// What a JSON Web Token says of its account: all that a new one for the same
/// account has too. None when it names none.
fn account(pair: &Pair) -> Option<Claims> {
    let mut claims = claims(pair)?;
    for name in ["iat", "exp", "nbf", "auth_time", "jti"] {
        claims.remove(name);
    }
    let named = claims.get("sub").is_some_and(|sub| match sub {
        serde_json::Value::String(sub) => !sub.is_empty(),
        sub => sub.is_number(),
    });
    named.then_some(claims)
}

/// Whom a JSON Web Token names.
fn subject(pair: &Pair) -> Option<serde_json::Value> {
    claims(pair)?.remove("sub")
}

/// Whom the tokens of a request name.
pub(crate) fn subjects_of(headers: &[HeaderRecord]) -> BTreeSet<String> {
    subjects(&identity(headers))
}

fn subjects(pairs: &BTreeSet<Pair>) -> BTreeSet<String> {
    let subjects = pairs.iter().filter_map(subject);
    subjects.map(|it| it.to_string()).collect()
}

type Claims = serde_json::Map<String, serde_json::Value>;

/// What a JSON Web Token says.
fn claims((_, value): &Pair) -> Option<Claims> {
    let token = credentials(value).1.trim_matches('"');
    let parts: Vec<_> = token.split('.').collect();
    let [_, claims, _] = parts[..] else {
        return None;
    };
    let claims = URL_SAFE_NO_PAD.decode(claims).ok()?;
    serde_json::from_slice(&claims).ok()
}

/// When a JSON Web Token ends, if it does.
fn ends(token: &Pair) -> Option<DateTime<Utc>> {
    time_in(token, "exp")
}

/// When it was made, if it says so.
fn made(token: &Pair) -> Option<DateTime<Utc>> {
    time_in(token, "iat")
}

fn time_in(token: &Pair, claim: &str) -> Option<DateTime<Utc>> {
    let at = claims(token)?.get(claim)?.as_f64()?;
    DateTime::from_timestamp(at as i64, 0)
}

fn each(saved: &Saved) -> impl Iterator<Item = (&Uuid, &SignIn)> {
    let of = |(id, sign_ins)| {
        let sign_ins: &Vec<SignIn> = sign_ins;
        sign_ins.iter().map(move |it| (id, it))
    };
    saved.iter().flat_map(of)
}

fn find<'a>(saved: &'a Saved, name: &str) -> Answer<(Uuid, &'a SignIn)> {
    let mut all = each(saved);
    let found = all.find(|(_, sign_in)| sign_in.name == name);
    let (id, sign_in) = found.ok_or_else(|| no_such(name))?;
    Ok((*id, sign_in))
}

fn named<'a>(sign_ins: &'a mut [SignIn], name: &str) -> Answer<&'a mut SignIn> {
    let found = sign_ins.iter_mut().find(|it| it.name == name);
    found.ok_or_else(|| no_such(name))
}

fn no_such(name: &str) -> String {
    format!("There is no sign-in with the name {name}.")
}

/// The name that has the values of `new` already: at the same place, or at
/// another one under another name of the session, which can take this place.
fn saved_as(saved: &Saved, session: Uuid, name: &str, new: &Host) -> Option<String> {
    let values = identity(&new.headers);
    let same = |(id, sign_in): &(&Uuid, &SignIn)| {
        let other = **id == session && sign_in.name != name;
        let mut hosts = sign_in.hosts.iter();
        hosts.any(|it| (other || it.host == new.host) && identity(&it.headers) == values)
    };
    each(saved).find(same).map(|(_, it)| it.name.clone())
}

fn checked(name: &str) -> Answer<String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("A sign-in needs a name.".to_string());
    }
    if name.chars().count() > LONGEST_NAME || name.chars().any(char::is_control) {
        return Err(format!(
            "A name is one line of at most {LONGEST_NAME} characters."
        ));
    }
    Ok(name.to_string())
}

#[cfg(test)]
#[path = "sign_ins_tests.rs"]
mod tests;
