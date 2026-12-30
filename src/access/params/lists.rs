//! A value of the query that is a list of fields, as `expand=tags,uploader`. An app can take
//! other fields of the same answer there, such as `owner`, and nothing says so. One counts
//! only where the answer then has fields that neither the request as it is nor a made-up
//! name gives, each time, below that field or among the things that it names, and still has
//! the same rows. In doubt nothing is told.

use std::ops::Range;

use super::*;
use crate::{
    access::{around::denies, inputs::is_a_code_or_key},
    scanner::percent_decode,
};

/// How many lists of a request are looked at, and with how many names each.
const MOST_LISTS: usize = 3;
const MOST_TRIED: usize = 30;
/// How deep the fields of the answer are that are tried.
const DEEP: usize = 4;
/// How often a name has to do the same where the new fields stand under that very name.
const ROUNDS_OF_ITS_OWN: usize = 2;
/// The step of a way into the things of a list, and what stands for a key that is no name,
/// such as an ID or an address of somebody.
const EACH: &str = "[]";
const ANY: &str = "{}";

/// A list in the query, and the names that are tried in it.
#[derive(Debug)]
pub(super) struct List {
    name: String,
    /// Where one more goes in the path, and what stands before it: `,` or `&expand[]=`.
    end: usize,
    sign: String,
    names: Vec<String>,
    left_out: usize,
    /// A name of the query that no app has, with another value each time. It is one, as a
    /// page can have the names that it got as fields.
    beside: String,
}

/// The lists of a request that have a field of its answer in them. `values` are those of
/// its query that may change, and `others` the queries that this endpoint got before.
pub(super) fn lists(
    path: &str,
    values: &[(String, Range<usize>)],
    answer: &TransactionRecord,
    others: &[String],
) -> Vec<List> {
    let body = text(answer.response.as_ref()).filter(|it| it.len() <= LONGEST_READ);
    let Some(Ok(answer)) = body.map(|it| serde_json::from_str::<Value>(&it)) else {
        return Vec::new();
    };
    let fields = by_depth(&answer);
    let lists = values.iter().filter_map(|(name, at)| {
        let query = path.find('?')? + 1;
        let own = &path[path[..at.start].rfind(['?', '&'])? + 1..at.start];
        let (mut found, mut from) = (Vec::new(), query);
        let end = path.find('#').unwrap_or(path.len());
        for pair in path[query..end].split('&') {
            from += pair.len();
            found.extend(pair.strip_prefix(own).map(|value| (value, from)));
            from += 1;
        }
        let (last, end) = *found.last()?;
        let plain = |it: &str| percent_decode(&it.replace('+', " "));
        // `expand=a,b`, or `expand[]=a&expand[]=b`.
        let (items, sign): (Vec<_>, _) = match found.len() {
            1 => {
                let sign = [",", "%2C", "%2c"]
                    .into_iter()
                    .find(|it| last.contains(it))?;
                (last.split(sign).map(plain).collect(), sign.to_string())
            }
            _ => (
                found.iter().map(|it| plain(it.0)).collect(),
                format!("&{own}"),
            ),
        };
        if items.len() < 2
            || !items.iter().all(|it| is_a_word(it))
            || !items.iter().any(|it| fields.contains(it))
        {
            return None;
        }
        let mut known: HashSet<String> = items.into_iter().collect();
        for query in others {
            let pairs = url::form_urlencoded::parse(query.as_bytes());
            let values = pairs.filter(|(it, _)| it == name).map(|it| it.1);
            known.extend(
                values.flat_map(|it| it.split(',').map(str::to_string).collect::<Vec<_>>()),
            );
        }
        let is_new = |it: &&String| is_a_word(it) && !acts(it) && !known.contains(*it);
        let mut names: Vec<_> = fields.iter().filter(is_new).cloned().collect();
        let left_out = names.len().saturating_sub(MOST_TRIED);
        names.truncate(MOST_TRIED);
        (!names.is_empty()).then(|| List {
            name: name.clone(),
            end,
            sign,
            names,
            left_out,
            beside: random_name(),
        })
    });
    lists.take(MOST_LISTS).collect()
}

/// The names of the fields of an answer, the nearest to the top first.
fn by_depth(answer: &Value) -> Vec<String> {
    let (mut names, mut seen) = (Vec::new(), HashSet::new());
    let mut level = vec![answer];
    for _ in 0..DEEP {
        let mut next = Vec::new();
        while let Some(value) = level.pop() {
            match value {
                Value::Array(items) => level.extend(items.iter().rev()),
                Value::Object(members) => {
                    for (name, value) in members {
                        if seen.insert(name) {
                            names.push(name.clone());
                        }
                        next.push(value);
                    }
                }
                _ => {}
            }
        }
        next.reverse();
        level = next;
    }
    names
}

impl List {
    /// How many requests go out where no name does anything, and where eight do.
    pub(super) fn usual(&self) -> usize {
        2 + self.names.len()
    }

    pub(super) fn sends(&self) -> usize {
        let names = self.names.len();
        2 + 2 * names + names.min(NAMES_FOUND) * 2 * ROUNDS
    }

    pub(super) fn says(&self) -> String {
        let more = match self.left_out {
            0 => String::new(),
            more => format!(", {more} more are left out"),
        };
        let fields = count_of(self.names.len(), "field");
        format!("{}: also with {fields} of the answer{more}", self.name)
    }

    /// The request with these behind what the list has, at an address that nobody else asks
    /// for: a cache can keep what an account gets for it.
    fn with(&self, request: &AtOnceRequest, names: &[String]) -> AtOnceRequest {
        let mut asks = request.clone();
        let path = &mut asks.request.path;
        let end = path.find('#').unwrap_or(path.len());
        path.insert_str(end, &format!("&{}={}", self.beside, value()));
        let more = names.iter().map(|it| format!("{}{it}", self.sign));
        path.insert_str(self.end, &more.collect::<String>());
        asks
    }
}

// ── What an answer has ──

/// Each field by its way from the top, a line for each step: `data`, `[]`, `owner`, `id`.
#[derive(Default)]
struct Has {
    /// With the same way where `{}` stands for the names that were sent: a page can have
    /// what it was asked for as a field.
    ways: HashMap<String, String>,
    /// The plain values there, sorted.
    values: HashMap<String, Vec<String>>,
}

/// A step further, below what stands before it.
fn behind(way: &str, step: &str) -> String {
    match way {
        "" => step.to_string(),
        _ => format!("{way}\n{step}"),
    }
}

/// A name with `{}` in the place of what was sent, as `withOwner`.
fn without_sent(name: &str, sent: &[String]) -> String {
    let small = name.to_ascii_lowercase();
    let without = |it: String, sent: &String| it.replace(&sent.to_ascii_lowercase(), ANY);
    let without = sent.iter().fold(small.clone(), without);
    match without == small {
        true => name.to_string(),
        false => without,
    }
}

impl Has {
    fn add(&mut self, value: &Value, way: &str, plain: &str, sent: &[String]) {
        match value {
            Value::Object(members) => {
                for (name, value) in members {
                    let step = if is_a_word(name) { name } else { ANY };
                    let (way, plain) =
                        (behind(way, step), behind(plain, &without_sent(step, sent)));
                    self.add(value, &way, &plain, sent);
                    self.ways.insert(way, plain);
                }
            }
            Value::Array(items) => {
                let (way, plain) = (behind(way, EACH), behind(plain, EACH));
                for item in items {
                    self.add(item, &way, &plain, sent);
                }
                if !items.is_empty() {
                    self.ways.insert(way, plain);
                }
            }
            value => {
                let values = self.values.entry(way.to_string()).or_default();
                values.push(value.to_string());
            }
        }
    }
}

/// None for what is no JSON.
async fn read(answer: &Answer, sent: &[String]) -> Option<Has> {
    let (record, sent) = (Arc::clone(answer), sent.to_vec());
    // A long body takes a while to read.
    let read = move || {
        let body = text(record.response.as_ref())?;
        let answer = serde_json::from_str::<Value>(&body).ok()?;
        let mut has = Has::default();
        has.add(&answer, "", "", &sent);
        has.values.values_mut().for_each(|it| it.sort());
        Some(has)
    };
    tokio::task::spawn_blocking(read).await.ok().flatten()
}

/// A way and those that lead to it.
fn up_to(way: &str) -> impl Iterator<Item = &str> {
    let ends = way.match_indices('\n').map(|(at, _)| at);
    ends.chain([way.len()]).map(|end| &way[..end])
}

/// The way to the things of the list that a way leads through, or to those that each stand
/// under their ID.
fn rows_of(way: &str) -> Option<&str> {
    up_to(way).find(|it| matches!(it.rsplit('\n').next(), Some(EACH | ANY)))
}

fn has_step(way: &str, name: &str) -> bool {
    way.split('\n').any(|it| it == name)
}

/// Whether the first of two sorted lists has nothing that the second one lacks.
fn is_within(few: &[String], many: &[String]) -> bool {
    let mut many = many.iter();
    few.iter().all(|it| many.any(|other| other == it))
}

/// What the answers have to requests without a name that the app can know.
struct Known {
    ways: HashSet<String>,
    /// Where one of them had more than the ones before it. Nothing in there counts.
    odd: HashSet<String>,
    /// The values that were the same each time.
    steady: HashMap<String, Vec<String>>,
}

impl Known {
    fn of(base: Has) -> Self {
        Self {
            ways: base.ways.into_keys().collect(),
            odd: HashSet::new(),
            steady: base.values,
        }
    }

    fn learn(&mut self, has: Has) {
        let ways: Vec<_> = has.ways.into_iter().flat_map(|(a, b)| [a, b]).collect();
        let odd = |way: &String| {
            let first = up_to(way).find(|it| !self.ways.contains(*it));
            first.map(str::to_string)
        };
        let odd: Vec<_> = ways.iter().filter_map(odd).collect();
        self.odd.extend(odd);
        self.ways.extend(ways);
        self.steady
            .retain(|way, values| has.values.get(way) == Some(values));
    }

    /// Whether one of them had this way, or one with a made-up name for what was sent: that
    /// can be a field of the page anyway at one step and what it was asked for at the next.
    fn knows(&self, way: &str, plain: &str) -> bool {
        let mut known = vec![String::new()];
        for (own, plain) in way.split('\n').zip(plain.split('\n')) {
            let mut next = Vec::new();
            for before in &known {
                for step in [own, plain] {
                    let way = behind(before, step);
                    if self.odd.contains(&way) {
                        return true;
                    }
                    if self.ways.contains(&way) && !next.contains(&way) {
                        next.push(way);
                    }
                }
            }
            known = next;
        }
        !known.is_empty()
    }

    /// Where the answer has a field of this name.
    fn places<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> {
        let ways = self.ways.iter().map(String::as_str);
        ways.filter(move |it| it.rsplit('\n').next() == Some(name))
    }

    /// The new fields that came for this name: below the field itself, or else in a list of the
    /// things that the rows name there. What comes anywhere else can say what was asked for, or
    /// be of the page.
    fn news_of(&self, has: &Has, name: &str) -> HashSet<String> {
        let mut news = self.news(has);
        let places: HashSet<_> = self.places(name).collect();
        let is_below = |way: &String| up_to(way).any(|it| it != way && places.contains(it));
        if news.iter().any(is_below) {
            news.retain(is_below);
        } else {
            let lists = self.led_to(has, &places);
            news.retain(|way| rows_of(way).is_some_and(|it| lists.contains(it)));
        }
        news
    }

    /// The lists that now have each thing whose ID the rows have at these places, as
    /// `included` of JSON:API. One value can be the same by chance, and two are not.
    fn led_to<'a>(&self, has: &'a Has, places: &HashSet<&str>) -> HashSet<&'a str> {
        let own: HashSet<_> = places.iter().filter_map(|it| rows_of(it)).collect();
        let is_named =
            |way: &str| up_to(way).any(|it| places.contains(it) && rows_of(it).is_some());
        let is_an_id = |it: &&String| !matches!(&***it, "null" | "true" | "false");
        let named = self.steady.iter().filter(|(way, _)| is_named(way));
        let named = named.map(|(_, ids)| ids.iter().filter(is_an_id).collect::<HashSet<_>>());
        let named: Vec<_> = named.filter(|it| !it.is_empty()).collect();
        let mut led: HashMap<&str, HashMap<usize, usize>> = HashMap::new();
        for (way, now) in &has.values {
            let Some(rows) = rows_of(way).filter(|it| !own.contains(it)) else {
                continue;
            };
            let was = self.steady.get(way);
            // One that changes by itself, or a field further below.
            if was.is_none() && self.ways.contains(way)
                || way[rows.len()..].matches('\n').count() != 1
            {
                continue;
            }
            for (at, ids) in named.iter().enumerate() {
                let has_all = |it: &Vec<String>| ids.iter().all(|id| it.contains(id));
                if has_all(now) && !was.is_some_and(has_all) {
                    led.entry(rows).or_default().insert(at, ids.len());
                }
            }
        }
        let led = led.into_iter();
        let led = led.filter(|(_, ids)| ids.values().sum::<usize>() > 1);
        led.map(|(rows, _)| rows).collect()
    }

    /// The ways to the fields that only this answer has.
    fn news(&self, has: &Has) -> HashSet<String> {
        let ways = has.ways.iter();
        let news = ways.filter(|(way, plain)| !self.knows(way, plain));
        let is_a_field = |way: &&String| !way.ends_with(EACH) && !way.ends_with(ANY);
        let news = news.map(|it| it.0).filter(is_a_field);
        news.cloned().collect()
    }

    /// Whether an answer still has the same rows, by the values that are the same each
    /// time: a filter or an order gives other ones, and these can have other fields. What
    /// it has beside those with a field of this name can become more.
    fn has_the_rows(&self, has: &Has, name: &str) -> bool {
        let own: HashSet<_> = self.places(name).filter_map(rows_of).collect();
        let (mut all, mut gone) = (0, 0);
        for (way, was) in &self.steady {
            let Some(rows) = rows_of(way).filter(|_| !has_step(way, name)) else {
                continue;
            };
            all += 1;
            match has.values.get(way) {
                // The name of somebody can stand in the place of an ID.
                None => gone += 1,
                Some(now) if now == was => {}
                // A name that no row has can be one of a filter: the page can list these.
                Some(now) if !own.is_empty() && !own.contains(rows) && is_within(was, now) => {}
                Some(_) => return false,
            }
        }
        match all {
            0 => !self.ways.iter().any(|it| rows_of(it).is_some()),
            _ => gone * 2 <= all,
        }
    }
}

// ── The run ──

impl Run {
    pub(super) async fn look_in_lists(&mut self) -> Result<(), Ended> {
        let is_there = matches!(self.base.status, Some(200..=299));
        for list in std::mem::take(&mut self.plan.lists) {
            if is_there {
                self.look_in(&list).await?;
            }
        }
        Ok(())
    }

    /// Tries the names of one list: all at once where the app takes no notice of one that it
    /// does not know, and else each by itself.
    async fn look_in(&mut self, list: &List) -> Result<(), Ended> {
        let end = self.asker.sent + list.sends();
        let Some(base) = read(&self.base, &[]).await else {
            return Ok(());
        };
        let mut known = Known::of(base);
        if let Some(captured) = self.asker.captured.clone() {
            known.ways.extend(
                read(&captured, &[])
                    .await
                    .unwrap_or_default()
                    .ways
                    .into_keys(),
            );
        }
        let mut other = vec![made_up(&list.names[0])];
        let Some(mut answer) = self.ask_in(list, &other).await? else {
            return Ok(());
        };
        let ignores = answer.status == self.base.status;
        if !ignores {
            // It refuses a made-up one, so that shows nothing of the page.
            other.clear();
            match self.ask_in(list, &other).await? {
                Some(plain) if plain.status == self.base.status => answer = plain,
                _ => return Ok(()),
            }
        }
        let Some(has) = read(&answer, &other).await else {
            return Ok(());
        };
        known.learn(has);
        let mut left: Vec<Vec<String>> = match ignores {
            true => vec![list.names.clone()],
            false => list.names.iter().rev().map(|it| vec![it.clone()]).collect(),
        };
        while let Some(mut names) = left.pop() {
            let answer = self.ask_in(list, &names).await?;
            let answer = answer.filter(|it| it.status == self.base.status);
            let news = match &answer {
                Some(answer) => read(answer, &names).await,
                None => None,
            };
            let does = |it: &Has| names.iter().any(|name| !known.news_of(it, name).is_empty());
            let does = news.as_ref().is_some_and(does);
            match (&*names, answer) {
                ([name], Some(answer)) if does => {
                    if self.asker.sent + 2 * ROUNDS > end {
                        self.unanswered.0 += 1 + left.iter().map(Vec::len).sum::<usize>();
                        self.unanswered.1 = "enough others did something".to_string();
                        return Ok(());
                    }
                    let name = name.clone();
                    self.confirm_in(list, name, answer, &mut known, ignores)
                        .await?;
                }
                ([_], _) => {}
                // One that is refused hides what the others do.
                (_, answer) if does || answer.is_none() => {
                    let rest = names.split_off(names.len().div_ceil(2));
                    left.extend([rest, names]);
                }
                _ => {}
            }
        }
        Ok(())
    }

    async fn ask_in(&mut self, list: &List, names: &[String]) -> Result<Option<Answer>, Ended> {
        let asks = list.with(&self.asker.request, names);
        let answer = self.asker.send(&asks).await?;
        match answer.as_ref().is_some_and(|it| cache_of(it).1) {
            true => Err(ONE_ANSWER.to_string()),
            false => Ok(answer),
        }
    }

    /// Asks for one name again, each time with a request beside it that has none.
    async fn confirm_in(
        &mut self,
        list: &List,
        name: String,
        shown: Answer,
        known: &mut Known,
        ignores: bool,
    ) -> Result<(), Ended> {
        let says_no = |it: &Answer| denies(&text(it.response.as_ref()).unwrap_or_default());
        let Some(first) = read(&shown, std::slice::from_ref(&name)).await else {
            return Ok(());
        };
        if says_no(&shown) && !says_no(&self.base) {
            return Ok(());
        }
        // By chance no other field comes at the very name that was asked for.
        let of_its_own = known.news_of(&first, &name);
        let rounds = match of_its_own.iter().any(|it| has_step(it, &name)) {
            true => ROUNDS_OF_ITS_OWN,
            false => ROUNDS,
        };
        let mut seen = vec![first];
        let mut news = HashSet::new();
        for round in 0..rounds {
            // As in `confirm`: every second request can have another server.
            let turns = matches!(round, 1 | 4);
            for is_one in [!turns, turns] {
                let names = match is_one {
                    true => vec![name.clone()],
                    false if ignores => vec![made_up(&name)],
                    false => Vec::new(),
                };
                let Some(answer) = self.ask_in(list, &names).await? else {
                    self.is_unclear(&format!("{}={name}", list.name));
                    return Ok(());
                };
                if answer.status != self.base.status {
                    return Ok(());
                }
                match read(&answer, &names).await {
                    Some(has) if is_one => seen.push(has),
                    Some(has) => known.learn(has),
                    None => return Ok(()),
                }
            }
            let mut each = seen.iter().map(|it| known.news_of(it, &name));
            news = each.next().unwrap_or_default();
            for other in each {
                news.retain(|it| other.contains(it));
            }
            if news.is_empty() {
                return Ok(());
            }
        }
        if seen.iter().all(|it| known.has_the_rows(it, &name)) {
            let fields = in_words(&news, known);
            let name = format!("{}={name}", list.name);
            self.found.push((name, Does::Takes(fields), shown));
        }
        Ok(())
    }
}

/// `password_hash, totp_secret and 4 more fields`: first those with a name that the answer
/// has nowhere else, and of these the ones that can sign in.
fn in_words(news: &HashSet<String>, known: &Known) -> String {
    let last = |way: &str| way.rsplit('\n').next().unwrap_or_default().to_string();
    let others: HashSet<_> = known.ways.iter().map(|it| last(it)).collect();
    let names: BTreeSet<_> = news.iter().map(|it| last(it)).collect();
    let mut names: Vec<_> = names.into_iter().collect();
    names.sort_by_key(|it| {
        (
            others.contains(it),
            !is_secret(it, "") && !is_a_code_or_key(it),
        )
    });
    let more = names.split_off(names.len().min(2)).len();
    match more {
        0 => names.join(", "),
        _ => format!("{} and {}", names.join(", "), count_of(more, "more field")),
    }
}
