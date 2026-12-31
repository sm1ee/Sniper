//! The pages that Guess parameters is run over, each with what must come out.
//! Each is asked in twenty runs, which know other names and have other chances.

use futures_util::{stream, StreamExt};
use rand::seq::index::sample;

use super::*;

const RUNS: usize = 20;
/// Of these, how many have to say the first sentence of a page.
const USUAL: usize = 12;
/// The same for a page that is another one for ten requests: a run can see that or not.
const USUAL_OF_TEN: usize = 5;

/// What one request of a run asks a page for.
struct Look<'a> {
    asked: Asked<'a>,
    part: Part,
    /// The names that the page may know in this run.
    names: &'a [String],
    any: StdRng,
    run: usize,
}

impl Look<'_> {
    fn has(&self, name: usize) -> Option<String> {
        self.asked.has(&self.names[name])
    }

    /// The names that it knows and got, with their values.
    fn known(&self) -> Vec<(String, String)> {
        let names = self.names.iter();
        names
            .filter_map(|it| Some((it.clone(), self.asked.has(it)?)))
            .collect()
    }

    /// Its address, and all that it was sent.
    fn own(&self) -> String {
        self.asked.uri.to_string()
    }

    fn sent(&self) -> Vec<(String, String)> {
        match self.part {
            Part::Query => {
                let query = self.asked.uri.query().unwrap_or_default();
                let pairs = url::form_urlencoded::parse(query.as_bytes());
                pairs.into_owned().collect()
            }
            Part::Headers => {
                let text = |it: &axum::http::HeaderValue| it.to_str().unwrap().to_string();
                let headers = self.asked.headers.iter();
                headers.map(|(a, b)| (a.to_string(), text(b))).collect()
            }
        }
    }

    /// The first request that gets a page of its own, in each run another one.
    fn turns(&self) -> usize {
        2 + self.run * 2
    }
}

type Answers = fn(&mut Look) -> Reply;

/// The shoes with a line for each name that the page knows and got.
fn shop(look: &Look, more: &str) -> String {
    let lines = (0..look.names.len()).filter(|it| look.has(*it).is_some());
    let lines: String = lines
        .map(|it| format!("<li>{}</li>", letters(it + 100)))
        .collect();
    format!(
        "<title>Shop</title><h1>Shoes</h1><p>All that we have</p>{more}<ul><li>Red shoe</li>\
         <li>Blue shoe</li>{lines}</ul><p>Prices in euro</p><footer>Help</footer>"
    )
}

/// The same page, whatever it was sent.
fn plain(more: &str) -> String {
    let shop = "<title>Shop</title><h1>Shoes</h1><p>All that we have</p><ul><li>Red shoe</li>\
                <li>Blue shoe</li></ul><p>Prices in euro</p><footer>Help</footer>";
    format!("{shop}{more}")
}

fn with_status(status: u16, body: &str) -> Reply {
    Reply {
        status,
        ..body.to_string().into()
    }
}

fn leads_to(address: &str) -> Reply {
    let mut reply = with_status(302, "");
    reply.headers.insert("location", address.parse().unwrap());
    reply
}

/// The names that are known, handed on in a link.
fn link(look: &Look) -> String {
    let known = look.known().into_iter();
    let known: String = known.map(|(a, b)| format!("&amp;{a}={b}")).collect();
    format!("<a href=\"/join?a=1{known}\">Join</a>")
}

fn canonical(own: &str) -> String {
    let own = own.replace('&', "&amp;");
    format!("<link rel=canonical href=\"{own}\">")
}

/// A JSON answer that names its own address, and the filters that it knows.
fn api(look: &Look, own: &str) -> Reply {
    let known = look.known().into_iter();
    let filter: serde_json::Map<_, _> = known.map(|(a, b)| (a, b.into())).collect();
    let body = json!({ "links": { "self": own }, "items": ["Red", "Blue"], "filter": filter });
    body.to_string().into()
}

/// What a page that is asked to shows of what it was sent.
fn dump(sent: &[(String, String)]) -> String {
    let lines = sent.iter().map(|(a, b)| format!("    [{a}] => {b}\n"));
    format!("<pre>Array\n(\n{})</pre>", lines.collect::<String>())
}

/// A filter in front that answers in the place of the page, for good or for ten
/// requests.
fn blocked(look: &Look, is_for_good: bool) -> bool {
    let (at, from) = (look.asked.at, look.turns());
    at >= from && (is_for_good || at < from + 10)
}

const ROBOT: &str = "<h1>Are you a robot?</h1><p>Please wait</p>";

const NOTHING: &str = "Nothing found.";
const NOT_THERE: &str = "Each request got 404, so nothing can be said.";
const ONE: &str = "1 name found.";
const MOVED: &str = "Nothing found. What the page changes by itself was left out.";
const ONE_MOVED: &str = "1 name found. What the page changes by itself was left out.";
const TOGETHER: &str = "Nothing found. Some names may change the answer only together.";
const EACH: &str = "Stopped: each unknown name changes the answer.";
const CUT: &str = "Stopped after * of * names: all that was counted went out.*";
const FAILS: &str = "Stopped*: the request as it is answers 502.*";
const MOVES_ALL: &str = "Stopped*: the page changes by itself.*";
const BY_STATUS: &str = "*Only the status was compared: the page changes by itself.";
const UNLIKE: &str = "Stopped*: the request as it is gets another page now.*";
const REFUSED: &str = "Stopped*: the request as it is answers 403 now.*";
const REFUSED_FIRST: &str = "Stopped: the page changes by itself.";
const ENOUGH: &str = "Stopped*: the server answers 429.*";

/// What is said of a page: `says` has the usual sentence first, and the others
/// that chance can lead to.
struct Model {
    what: &'static str,
    part: Part,
    /// How many names it may know, and how many of these, from the first, are to
    /// be found.
    knows: usize,
    finds: usize,
    came: Came,
    answers: Answers,
    most: usize,
    says: &'static [&'static str],
}

const fn query(
    what: &'static str,
    (knows, finds): (usize, usize),
    most: usize,
    says: &'static [&'static str],
    answers: Answers,
) -> Model {
    Model {
        what,
        part: Part::Query,
        knows,
        finds,
        came: Came::Changes,
        answers,
        // Two for the flags with each value.
        most: most + 4,
        says,
    }
}

/// One where the values of the names come back.
const fn back(
    what: &'static str,
    count: usize,
    most: usize,
    says: &'static [&'static str],
    answers: Answers,
) -> Model {
    let came = Came::ComesBack;
    Model {
        came,
        ..query(what, (count, count), most, says, answers)
    }
}

const fn headers(
    what: &'static str,
    (knows, finds): (usize, usize),
    most: usize,
    says: &'static [&'static str],
    answers: Answers,
) -> Model {
    Model {
        part: Part::Headers,
        ..query(what, (knows, finds), most, says, answers)
    }
}

const MODELS: &[Model] = &[
    // ── What names do ──
    query("ignores all", (0, 0), 12, &[NOTHING], |it| {
        shop(it, "").into()
    }),
    query("counts what is on", (0, 0), 12, &[NOTHING], |it| {
        let is_on = |(_, value): &(String, String)| matches!(&**value, "1" | "true");
        let on = it.sent().into_iter().filter(is_on).count();
        plain(&format!("<p>{on} filters</p>")).into()
    }),
    query(
        "all that it was sent in JSON",
        (0, 0),
        12,
        &[NOTHING],
        |it| {
            let sent: serde_json::Map<_, _> =
                it.sent().into_iter().map(|(a, b)| (a, b.into())).collect();
            json!({ "args": sent, "items": ["Red", "Blue"] })
                .to_string()
                .into()
        },
    ),
    query("one name", (1, 1), 40, &[ONE], |it| shop(it, "").into()),
    query("two names", (2, 2), 65, &["2 names found."], |it| {
        shop(it, "").into()
    }),
    query("five names", (5, 5), 135, &["5 names found."], |it| {
        shop(it, "").into()
    }),
    query("two names together", (2, 0), 40, &[TOGETHER], |it| {
        let both = it.has(0).is_some() && it.has(1).is_some();
        let more = if both { "<p>None in that time</p>" } else { "" };
        plain(more).into()
    }),
    query(
        "two names together, and one alone",
        (3, 1),
        65,
        &["1 name found. Some names may change the answer only together."],
        |it| {
            let both = it.has(1).is_some() && it.has(2).is_some();
            let more = if both { "<p>None in that time</p>" } else { "" };
            let one = it.has(0).map_or("", |_| "<p>Old boot</p>");
            plain(&format!("{more}{one}")).into()
        },
    ),
    query(
        "a name that is refused",
        (2, 2),
        65,
        &["2 names found."],
        |it| match it.has(0) {
            Some(_) => with_status(400, "No such format"),
            None => shop(it, "").into(),
        },
    ),
    query(
        "a name that breaks the page",
        (1, 1),
        40,
        &[ONE],
        |it| match it.has(0) {
            Some(_) => with_status(502, "Bad gateway"),
            None => shop(it, "").into(),
        },
    ),
    query(
        "one of two servers knows the name",
        (1, 0),
        60,
        &[
            NOTHING,
            "Nothing found. 1 name unclear: its answers do not agree.",
        ],
        |it| match it.asked.at % 2 {
            0 => shop(it, "").into(),
            _ => plain("").into(),
        },
    ),
    query(
        "not there without a name",
        (1, 1),
        40,
        &[ONE],
        |it| match it.has(0) {
            Some(_) => shop(it, "").into(),
            None => with_status(404, "<h1>Not found</h1>"),
        },
    ),
    query("not there at all", (0, 0), 12, &[NOT_THERE], |_| {
        with_status(404, "<h1>Not found</h1>")
    }),
    // ── What a page changes by itself ──
    query("a clock", (1, 1), 60, &[ONE], |it| {
        let at = it.asked.at;
        let time = format!("<p>2026-01-02T10:{:02}:{:02}Z</p>", at / 60 % 60, at % 60);
        shop(it, &time).into()
    }),
    query("a random ID", (1, 1), 60, &[ONE], |it| {
        let id = Uuid::from_u128(it.any.gen());
        shop(it, &format!("<!-- {id} -->")).into()
    }),
    query("a counter", (1, 1), 60, &[ONE_MOVED], |it| {
        let count = 990 + it.asked.at * 3;
        shop(it, &format!("<p>{count} people look at this</p>")).into()
    }),
    query("an ad", (1, 1), 60, &[ONE_MOVED, ONE], |it| {
        let ads = ["Boots", "Laces", "Socks", "Polish", "Belts"];
        let ad = ads.choose(&mut it.any).unwrap();
        shop(it, &format!("<aside><b>{ad}</b> for less</aside>")).into()
    }),
    query("a token of a form", (1, 1), 60, &[ONE], |it| {
        let token: u128 = it.any.gen();
        shop(it, &format!("<input name=csrf value={token:032x}>")).into()
    }),
    query(
        "two looks by chance",
        (1, 1),
        120,
        &[ONE_MOVED, ONE, MOVES_ALL],
        |it| {
            let look = version(it.any.gen());
            shop(it, &look).into()
        },
    ),
    query(
        "a banner in one of ten",
        (0, 0),
        60,
        &[NOTHING, MOVED],
        |it| {
            let is_there = it.any.gen_bool(0.1);
            shop(it, if is_there { "<h2>Winter sale</h2>" } else { "" }).into()
        },
    ),
    query(
        "a banner in one of ten, and a name",
        (1, 1),
        90,
        &[ONE_MOVED, ONE],
        |it| {
            let is_there = it.any.gen_bool(0.1);
            shop(it, if is_there { "<h2>Winter sale</h2>" } else { "" }).into()
        },
    ),
    query(
        "a 502 in one of fifty",
        (0, 0),
        40,
        &[NOTHING, FAILS, MOVES_ALL],
        |it| match it.any.gen_bool(0.02) {
            true => with_status(502, "Bad gateway"),
            false => shop(it, "").into(),
        },
    ),
    query(
        "a 502 in one of fifty, and a name",
        (1, 1),
        80,
        &[
            ONE,
            ONE_MOVED,
            FAILS,
            MOVES_ALL,
            "Nothing found. 1 name unclear: its answers do not agree.",
        ],
        |it| match it.any.gen_bool(0.02) {
            true => with_status(502, "Bad gateway"),
            false => shop(it, "").into(),
        },
    ),
    // ── A page that shows what it was sent ──
    back("its address whole, and a link", 1, 60, &[ONE], |it| {
        plain(&format!("{}{}", canonical(&it.own()), link(it))).into()
    }),
    back(
        "its address whole, and five names in a link",
        5,
        130,
        &["5 names found."],
        |it| plain(&format!("{}{}", canonical(&it.own()), link(it))).into(),
    ),
    back("five names in a link", 5, 130, &["5 names found."], |it| {
        plain(&link(it)).into()
    }),
    back("its address twice, and a link", 1, 60, &[ONE], |it| {
        let own = canonical(&it.own());
        plain(&format!("{own}{own}{}", link(it))).into()
    }),
    query("its address whole", (1, 1), 60, &[ONE], |it| {
        shop(it, &canonical(&it.own())).into()
    }),
    query("its address escaped", (1, 1), 60, &[ONE], |it| {
        let own: String = url::form_urlencoded::byte_serialize(it.own().as_bytes()).collect();
        shop(it, &format!("<a href=\"/login?next={own}\">Sign in</a>")).into()
    }),
    query("its address escaped twice", (1, 1), 60, &[ONE], |it| {
        let own: String = url::form_urlencoded::byte_serialize(it.own().as_bytes()).collect();
        let own = own.replace('%', "%25");
        shop(it, &format!("<a href=\"/login?next={own}\">Sign in</a>")).into()
    }),
    // As Django writes it in a script.
    query("its address in a script", (1, 1), 60, &[ONE], |it| {
        let own = it.own().replace('&', "\\u0026").replace('=', "\\u003D");
        let own = own.replace('-', "\\u002D");
        shop(it, &format!("<script>var own = '{own}'</script>")).into()
    }),
    query("its address in upper case", (1, 1), 60, &[ONE], |it| {
        shop(it, &canonical(&it.own().to_uppercase())).into()
    }),
    query("its address cut", (1, 1), 236, &[ONE, CUT], |it| {
        let (own, end) = (it.own(), 60 + it.run * 7);
        shop(it, &format!("<i>{}…</i>", &own[..own.len().min(end)])).into()
    }),
    query("its address sorted", (1, 1), 60, &[ONE], |it| {
        let mut sent = it.sent();
        sent.sort();
        let sent: Vec<_> = sent.iter().map(|(a, b)| format!("{a}={b}")).collect();
        shop(it, &canonical(&format!("/search?{}", sent.join("&")))).into()
    }),
    back("its address in JSON, and a filter", 1, 60, &[ONE], |it| {
        api(it, &it.own())
    }),
    back(
        "its address in JSON, and three filters",
        3,
        100,
        &["3 names found."],
        |it| api(it, &it.own()),
    ),
    query("the last three values", (1, 1), 90, &[ONE], |it| {
        let sent = it.sent();
        let last = sent.iter().rev().take(3).map(|it| &*it.1);
        let last: Vec<_> = last.collect();
        shop(it, &format!("<i>{}</i>", last.join(", "))).into()
    }),
    query("the last ten values", (1, 1), 90, &[EACH], |it| {
        let sent = it.sent();
        let last = sent.iter().rev().take(10).map(|it| &*it.1);
        let last: Vec<_> = last.collect();
        shop(it, &format!("<i>{}</i>", last.join(", "))).into()
    }),
    query(
        "the names without their values",
        (1, 0),
        20,
        &[EACH],
        |it| {
            let sent: Vec<_> = it.sent().into_iter().map(|it| it.0).collect();
            shop(it, &format!("<i>{}</i>", sent.join(", "))).into()
        },
    ),
    query("how many names there are", (1, 0), 20, &[EACH], |it| {
        shop(it, &format!("<i>{} filters</i>", it.asked.names())).into()
    }),
    // ── A name that shows what a page was sent ──
    query("one that shows all", (1, 1), 60, &[ONE], |it| {
        plain(&it.has(0).map_or(String::new(), |_| dump(&it.sent()))).into()
    }),
    query("one that shows all as JSON", (1, 1), 60, &[ONE], |it| {
        let sent: serde_json::Map<_, _> =
            it.sent().into_iter().map(|(a, b)| (a, b.into())).collect();
        let mut answer = json!({ "items": ["Red", "Blue"] });
        if it.has(0).is_some() {
            answer["debug"] = sent.into();
        }
        answer.to_string().into()
    }),
    query("one that shows four others", (5, 1), 80, &[ONE], |it| {
        plain(&it.has(0).map_or(String::new(), |_| dump(&it.known()[1..]))).into()
    }),
    query("one that shows the last three", (1, 1), 60, &[ONE], |it| {
        let sent = it.sent();
        let last = &sent[sent.len().saturating_sub(3)..];
        plain(&it.has(0).map_or(String::new(), |_| dump(last))).into()
    }),
    // ── A server that takes less ──
    back(
        "2,048 bytes, and an error with the address",
        1,
        100,
        &[ONE],
        |it| match it.own() {
            own if own.len() > 2_048 => {
                let own = own.replace('&', "&amp;");
                with_status(
                    414,
                    &format!("<h1>Too long</h1><p>Requested URL: {own}</p>"),
                )
            }
            _ => plain(&link(it)).into(),
        },
    ),
    back(
        "2,048 bytes, and an error with the address as JSON",
        1,
        100,
        &[ONE],
        |it| match it.own() {
            own if own.len() > 2_048 => with_status(
                400,
                &json!({ "error": "Too long", "path": own }).to_string(),
            ),
            _ => api(it, "/items"),
        },
    ),
    query("2,048 bytes", (1, 1), 100, &[ONE], |it| {
        match it.own().len() > 2_048 {
            true => with_status(414, "Too long"),
            false => shop(it, "").into(),
        }
    }),
    query("20 names", (1, 1), 236, &[ONE], |it| {
        match it.asked.names() > 20 {
            true => with_status(400, "Too many"),
            false => shop(it, "").into(),
        }
    }),
    query("200 names", (1, 1), 100, &[ONE], |it| {
        match it.asked.names() > 200 {
            true => with_status(400, "Too many"),
            false => shop(it, "").into(),
        }
    }),
    headers("1,000 bytes of headers", (1, 1), 60, &[ONE], |it| {
        let sent = it.sent();
        let bytes: usize = sent.iter().map(|(a, b)| a.len() + b.len()).sum();
        match bytes > 1_000 {
            true => with_status(431, "Too many"),
            false => shop(it, "").into(),
        }
    }),
    headers(
        "1,000 bytes of headers, and an error that shows them",
        (1, 1),
        60,
        &[ONE],
        |it| {
            let sent = it.sent();
            let bytes: usize = sent.iter().map(|(a, b)| a.len() + b.len()).sum();
            match bytes > 1_000 {
                true => with_status(431, &format!("Too many: {sent:?}")),
                false => shop(it, "").into(),
            }
        },
    ),
    // ── Headers ──
    headers("ignores all headers", (0, 0), 8, &[NOTHING], |it| {
        shop(it, "").into()
    }),
    headers("its headers as JSON", (0, 0), 8, &[NOTHING], |it| {
        let sent: serde_json::Map<_, _> =
            it.sent().into_iter().map(|(a, b)| (a, b.into())).collect();
        json!({ "headers": sent }).to_string().into()
    }),
    headers(
        "its headers as JSON, behind nginx",
        (0, 0),
        8,
        &[NOTHING],
        |it| {
            let sent = it.sent().into_iter().filter(|it| !it.0.contains('_'));
            let sent: serde_json::Map<_, _> = sent.map(|(a, b)| (a, b.into())).collect();
            json!({ "headers": sent }).to_string().into()
        },
    ),
    headers(
        "its headers in a table, behind nginx",
        (1, 0),
        20,
        &[EACH],
        |it| {
            let sent = it.sent().into_iter().filter(|it| !it.0.contains('_'));
            let sent = sent.map(|(a, b)| format!("<tr><td>{a}</td><td>{b}</td></tr>"));
            shop(it, &format!("<table>{}</table>", sent.collect::<String>())).into()
        },
    ),
    headers("a header that changes the page", (1, 1), 40, &[ONE], |it| {
        shop(it, "").into()
    }),
    Model {
        came: Came::ComesBack,
        ..headers("a host in a link", (1, 1), 40, &[ONE], |it| {
            let host = it.has(0).unwrap_or("example.com".to_string());
            plain(&format!("<script src=//{host}/a.js></script>")).into()
        })
    },
    // ── What stands in front ──
    query(
        "it leads to its address with a slash",
        (1, 1),
        60,
        &[ONE],
        |it| {
            let own = it.own().replace("/search", "/search/");
            match it.has(0) {
                Some(_) => leads_to("/old"),
                None => leads_to(&own),
            }
        },
    ),
    query(
        "another page for good",
        (1, 1),
        90,
        &[UNLIKE, ONE, ONE_MOVED, BY_STATUS],
        |it| match blocked(it, true) {
            true => with_status(200, ROBOT),
            false => shop(it, "").into(),
        },
    ),
    query(
        "another page for ten requests",
        (1, 1),
        90,
        &[ONE, ONE_MOVED, UNLIKE, BY_STATUS],
        |it| match blocked(it, false) {
            true => with_status(200, ROBOT),
            false => shop(it, "").into(),
        },
    ),
    query(
        "another JSON for good",
        (1, 1),
        90,
        &[UNLIKE, ONE, ONE_MOVED, BY_STATUS],
        |it| {
            let known: Vec<_> = it.known().into_iter().map(|it| it.0).collect();
            let page = json!({ "items": ["Red", "Blue"], "page": 1, "more": known });
            match blocked(it, true) {
                true => json!({ "error": "Too many requests" }).to_string().into(),
                false => page.to_string().into(),
            }
        },
    ),
    query(
        "a 403 for good",
        (1, 1),
        90,
        &[REFUSED, ONE, ONE_MOVED, REFUSED_FIRST],
        |it| match blocked(it, true) {
            true => with_status(403, ROBOT),
            false => shop(it, "").into(),
        },
    ),
    query(
        "a 403 for ten requests",
        (1, 1),
        90,
        &[ONE, ONE_MOVED, REFUSED, REFUSED_FIRST],
        |it| match blocked(it, false) {
            true => with_status(403, ROBOT),
            false => shop(it, "").into(),
        },
    ),
    query(
        "it says to wait",
        (1, 1),
        90,
        &[ENOUGH, ONE],
        |it| match blocked(it, true) {
            true => {
                let mut reply = with_status(429, "Slow down");
                reply.headers.insert("retry-after", "5".parse().unwrap());
                reply
            }
            false => shop(it, "").into(),
        },
    ),
    query(
        "another page for good, and a counter",
        (1, 1),
        90,
        &[UNLIKE, ONE_MOVED, BY_STATUS],
        |it| match blocked(it, true) {
            true => with_status(200, ROBOT),
            false => {
                let count = 990 + it.asked.at * 3;
                shop(it, &format!("<p>{count} people look at this</p>")).into()
            }
        },
    ),
];

/// Whether a sentence is this one, where `*` stands for anything.
fn is_said(pattern: &str, says: &str) -> bool {
    let parts: Vec<_> = pattern.split('*').map(regex::escape).collect();
    Regex::new(&format!("^{}$", parts.join(".*")))
        .unwrap()
        .is_match(says)
}

/// The names that a page knows in one run. Those that act beside each other have to go
/// out in one request, as the first ones of the list do.
fn names(model: &Model, run: usize) -> Vec<String> {
    let mut any = StdRng::seed_from_u64(run as u64);
    let all: Vec<_> = super::super::listed(model.part)
        .filter(|it| *it != "q")
        .collect();
    let among = if model.what.contains("together") || model.knows > model.finds {
        all.len().min(150)
    } else {
        all.len()
    };
    let drawn = sample(&mut any, among, model.knows).into_iter();
    drawn.map(|it| all[it].to_string()).collect()
}

/// What is wrong with one run, and how many requests it took.
async fn run(app: Arc<App>, id: Uuid, model: &'static Model, run: usize) -> (usize, String, bool) {
    let known = names(model, run);
    let page = {
        let known = known.clone();
        move |asked: Asked| {
            let any = StdRng::seed_from_u64((run * 10_000 + asked.at) as u64);
            let (part, names) = (model.part, &*known);
            (model.answers)(&mut Look {
                asked,
                part,
                names,
                any,
                run,
            })
        }
    };
    let ran = run_without_a_server(&app, id, model.part, page).await;
    let is_right = |it: &Guessed| {
        // `trace=1` is a flag.
        let name = it.name.split('=').next().unwrap_or_default().to_string();
        match it.came {
            Came::Unclear => known.contains(&name),
            came => known[..model.finds].contains(&name) && came == model.came,
        }
    };
    let is_fine = ran.values.iter().all(is_right)
        && ran.sent <= model.most
        && model.says.iter().any(|it| is_said(it, &ran.says))
        // Bodies were compared up to there.
        && !is_said("Stopped* now.*Only the status*", &ran.says);
    let is_usual = is_said(model.says[0], &ran.says);
    let wrong = match is_fine {
        true => String::new(),
        false => {
            let told: Vec<_> = ran.values.iter().map(|it| &*it.says).take(5).collect();
            format!(
                "run {run}, {known:?}: {} requests: {} {told:?}",
                ran.sent, ran.says
            )
        }
    };
    (ran.sent, wrong, is_usual)
}

#[tokio::test(flavor = "multi_thread")]
async fn each_page_has_the_result_that_it_must_have() {
    let app = Arc::new(serve(|_| page(SHOES)).await);
    let id = app.walk("/search?q=shoe", &[]).await;
    let runs = MODELS
        .iter()
        .flat_map(|it| (0..RUNS).map(move |at| (it, at)));
    // Each on a thread, or they take a minute together.
    let runs = runs.map(|(model, at)| tokio::spawn(run(Arc::clone(&app), id, model, at)));
    let mut runs = stream::iter(runs).buffered(16);
    let mut wrong = Vec::new();
    for model in MODELS {
        let runs: Vec<_> = runs.by_ref().take(RUNS).collect().await;
        let runs: Vec<_> = runs.into_iter().map(|it| it.unwrap()).collect();
        let sent: Vec<_> = runs.iter().map(|it| it.0).collect();
        let usual = runs.iter().filter(|it| it.2).count();
        let most = sent.iter().max().unwrap();
        eprintln!(
            "{}: {usual} as usual, {} requests, at most {most}",
            model.what,
            sent.iter().sum::<usize>() / RUNS
        );
        let least = match model.what.ends_with("for ten requests") {
            true => USUAL_OF_TEN,
            false => USUAL,
        };
        if usual < least {
            wrong.push(format!(
                "{}: only {usual} say {}",
                model.what, model.says[0]
            ));
        }
        let told = runs.into_iter().map(|it| it.1).filter(|it| !it.is_empty());
        let told: Vec<_> = told.collect();
        if !told.is_empty() {
            wrong.push(format!("{}: {} wrong: {}", model.what, told.len(), told[0]));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

// ── A value of the query that is a list ──

/// The rows of a list of files, each with what a list in the query asks for.
struct Files {
    /// The numbers of the rows that are there.
    rows: Vec<usize>,
    /// The names in the list.
    asked: Vec<String>,
}

impl Files {
    fn of(look: &Look, name: &str) -> Self {
        let sent = look.sent().into_iter().filter(|it| it.0 == name);
        let asked = sent.flat_map(|it| it.1.split(',').map(str::to_string).collect::<Vec<_>>());
        Self {
            rows: (1..=3).collect(),
            asked: asked.collect(),
        }
    }

    fn has(&self, name: &str) -> bool {
        self.asked.iter().any(|it| it == name)
    }

    /// Whether a name is asked for that the app does not know.
    fn is_odd(&self, known: &[&str]) -> bool {
        self.asked.iter().any(|it| !known.contains(&&**it))
    }

    /// The answer, where `row` puts more in each row.
    fn answer(&self, row: impl FnMut(usize, &mut Value)) -> Value {
        let mut row = row;
        let rows = self.rows.iter().map(|at| {
            let mut file =
                json!({ "id": at, "name": letters(*at), "size": at * 100, "owner": 40 + at });
            if self.has("tags") {
                file["tags"] = json!([letters(at + 50)]);
            }
            if self.has("uploader") {
                file["uploader"] =
                    json!({ "id": 40 + at, "email": format!("{}@example.com", letters(*at)) });
            }
            row(*at, &mut file);
            file
        });
        json!({ "data": rows.collect::<Vec<_>>(), "total": self.rows.len() })
    }
}

/// All that the app knows of a user.
fn user(at: usize) -> Value {
    json!({
        "id": 40 + at, "email": "ada@example.com", "password_hash": "scrypt$1", "phone": "1",
        "totp_secret": "A", "role": "admin",
    })
}

fn of(answer: Value) -> Reply {
    answer.to_string().into()
}

fn owned(at: usize, row: &mut Value) {
    row["owner"] = user(at);
}

/// Files of the kinds that are asked for, and what `mark` makes of each kind.
fn by_kind(files: &Files, mark: impl Fn(usize, bool) -> Value) -> Value {
    let all = [
        json!({ "id": 1, "title": "Beach", "kind": "image", "bytes": 100 }),
        json!({ "id": 2, "title": "Launch", "kind": "video", "bytes": 900 }),
        json!({ "id": 3, "title": "Talk", "kind": "audio", "bytes": 300, "artist": "Ada" }),
        json!({ "id": 4, "title": "Contract", "kind": "document", "bytes": 50, "pages": 12 }),
    ];
    let kind = |it: &Value| it["kind"].as_str().unwrap().to_string();
    let marks = all
        .iter()
        .map(|it| (kind(it), mark(1, files.has(&kind(it)))));
    let marks: serde_json::Map<_, _> = marks.collect();
    let rows: Vec<_> = all.iter().filter(|it| files.has(&kind(it))).collect();
    json!({ "items": rows, "facets": marks })
}

const FILES: [&str; 3] = ["tags", "uploader", "owner"];
/// Those that it takes, and those of its rows that lead to nothing.
const PLAIN: [&str; 6] = ["tags", "uploader", "owner", "id", "name", "size"];
const EXPAND: &str = "/files?expand=tags,uploader";
const OWNER: &str = "expand also takes owner: password_hash, totp_secret and 4 more fields";
const NO_LIST: &str = "";

/// What must be told of a list, or nothing.
struct ListModel {
    what: &'static str,
    path: &'static str,
    told: &'static str,
    /// The most requests that have more in the list than the captured one.
    most: usize,
    answers: Answers,
}

const fn list(
    what: &'static str,
    path: &'static str,
    told: &'static str,
    most: usize,
    answers: Answers,
) -> ListModel {
    ListModel {
        what,
        path,
        told,
        most,
        answers,
    }
}

const LISTS: &[ListModel] = &[
    // ── What takes another field ──
    list("it refuses the others", EXPAND, OWNER, 12, |it| {
        let files = Files::of(it, "expand");
        if files.is_odd(&FILES) {
            return with_status(400, "{\"error\":\"Nothing to expand\"}");
        }
        of(files.answer(|at, row| {
            if files.has("owner") {
                owned(at, row);
            }
        }))
    }),
    list(
        "it takes no notice of the others",
        EXPAND,
        OWNER,
        14,
        |it| {
            let files = Files::of(it, "expand");
            of(files.answer(|at, row| {
                if files.has("owner") {
                    owned(at, row);
                }
            }))
        },
    ),
    list(
        "the comma is escaped",
        "/files?expand=tags%2Cuploader&page=1",
        OWNER,
        14,
        |it| {
            let files = Files::of(it, "expand");
            of(files.answer(|at, row| {
                if files.has("owner") {
                    owned(at, row);
                }
            }))
        },
    ),
    // As Stripe has it.
    list(
        "each has the name of the list",
        "/files?expand[]=tags&expand[]=uploader&page=1",
        "expand[] also takes owner: password_hash, totp_secret and 4 more fields",
        12,
        |it| {
            let files = Files::of(it, "expand[]");
            if files.is_odd(&FILES) {
                return with_status(400, "{\"error\":\"Nothing to expand\"}");
            }
            of(files.answer(|at, row| {
                if files.has("owner") {
                    owned(at, row);
                }
            }))
        },
    ),
    // What is asked for stands beside the rows, and each has what the others lack.
    list(
        "JSON:API",
        "/files?include=tags,uploader",
        "include also takes owner: password_hash, totp_secret and 1 more field",
        22,
        |it| {
            let files = Files::of(it, "include");
            let rows = files.rows.iter().map(|at| {
                let owner = json!({ "data": { "type": "people", "id": 40 + at } });
                let to = json!({ "owner": owner, "uploader": owner, "tags": { "data": [] } });
                json!({ "type": "files", "id": at, "attributes": { "name": letters(*at) }, "relationships": to })
            });
            let mut beside =
                vec![json!({ "type": "tags", "id": 9, "attributes": { "name": "red" } })];
            if files.has("owner") {
                let its = json!({ "email": "a", "password_hash": "b", "totp_secret": "c" });
                for at in &files.rows {
                    let its = json!({ "type": "people", "id": 40 + at, "attributes": its });
                    beside.push(its);
                }
            }
            of(json!({ "data": rows.collect::<Vec<_>>(), "included": beside }))
        },
    ),
    list(
        "one thing and no list",
        "/files/7?expand=tags,uploader",
        OWNER,
        14,
        |it| {
            let files = Files::of(it, "expand");
            let mut one = files.answer(|_, _| {})["data"][0].take();
            if files.has("owner") {
                owned(1, &mut one);
            }
            of(one)
        },
    ),
    list("some rows have no owner", EXPAND, OWNER, 14, |it| {
        let files = Files::of(it, "expand");
        of(files.answer(|at, row| match (at, files.has("owner")) {
            (2, _) => row["owner"] = Value::Null,
            (_, true) => owned(at, row),
            _ => {}
        }))
    }),
    list(
        "a count that changes in each row",
        EXPAND,
        OWNER,
        14,
        |it| {
            let files = Files::of(it, "expand");
            let count = it.asked.at;
            of(files.answer(|at, row| {
                row["views"] = (count * 3 + at).into();
                if files.has("owner") {
                    owned(at, row);
                }
            }))
        },
    ),
    list(
        "a field that is there now and then",
        EXPAND,
        OWNER,
        50,
        |it| {
            let files = Files::of(it, "expand");
            let is_there = it.any.gen_bool(0.4);
            of(files.answer(|at, row| {
                if is_there {
                    row["note"] = json!({ "text": "Paid" });
                }
                if files.has("owner") {
                    owned(at, row);
                }
            }))
        },
    ),
    list(
        "a cache that goes by the address",
        EXPAND,
        OWNER,
        14,
        |it| {
            let files = Files::of(it, "expand");
            let mut reply = of(files.answer(|at, row| {
                if files.has("owner") {
                    owned(at, row);
                }
            }));
            // It has the captured address since its first answer to it.
            let says = match it.own() == EXPAND && it.asked.at > 1 {
                true => "HIT",
                false => "MISS",
            };
            reply.headers.insert("x-cache", says.parse().unwrap());
            reply
        },
    ),
    list(
        "JSON:API, and all rows have one owner",
        "/files?include=tags,uploader",
        "include also takes owner: password_hash, totp_secret and 3 more fields",
        22,
        |it| {
            let files = Files::of(it, "include");
            let rows = files.rows.iter().map(|at| {
                let owner = json!({ "data": { "type": "people", "id": "41" } });
                let to = json!({ "owner": owner, "tags": { "data": [] } });
                json!({ "type": "files", "id": letters(*at), "relationships": to })
            });
            let mut answer = json!({ "data": rows.collect::<Vec<_>>() });
            if files.has("owner") {
                let its = json!({ "password_hash": "b", "totp_secret": "c" });
                let one = json!({ "type": "people", "id": "41", "attributes": its });
                answer["included"] = json!([one]);
            }
            of(answer)
        },
    ),
    // As Rails apps have it.
    list(
        "the owners stand in a list of their own",
        EXPAND,
        "expand also takes owner: password_hash, totp_secret and 4 more fields",
        22,
        |it| {
            let files = Files::of(it, "expand");
            let mut answer = files.answer(|_, _| {});
            if files.has("owner") {
                let owners: Vec<_> = files.rows.iter().map(|at| user(*at)).collect();
                answer["users"] = owners.into();
            }
            of(answer)
        },
    ),
    // It answers what was asked for before, and no address of these was.
    list(
        "a cache that goes by the address, and it refuses the others",
        EXPAND,
        OWNER,
        12,
        |it| {
            let files = Files::of(it, "expand");
            if files.is_odd(&FILES) {
                return with_status(400, "{\"error\":\"Nothing to expand\"}");
            }
            let mut reply = of(files.answer(|at, row| {
                if files.has("owner") {
                    owned(at, row);
                }
            }));
            let is_kept = it.own().ends_with(",owner") && it.asked.at > 8;
            let says = if is_kept { "HIT" } else { "MISS" };
            reply.headers.insert("x-cache", says.parse().unwrap());
            reply
        },
    ),
    // ── What does not ──
    list("it takes no notice of any", EXPAND, NO_LIST, 2, |it| {
        of(Files::of(it, "expand").answer(|_, _| {}))
    }),
    list(
        "it refuses each",
        EXPAND,
        NO_LIST,
        9,
        |it| match Files::of(it, "expand").asked.len() {
            2 => of(Files::of(it, "expand").answer(|_, _| {})),
            _ => with_status(
                400,
                "{\"error\":{\"code\":\"bad_expand\",\"field\":\"expand\"}}",
            ),
        },
    ),
    list("it says what it was asked for", EXPAND, NO_LIST, 2, |it| {
        let files = Files::of(it, "expand");
        let mut answer = files.answer(|_, _| {});
        answer["query"] = json!({ "expand": files.asked, "url": it.own() });
        of(answer)
    }),
    list(
        "what it was asked for are fields",
        EXPAND,
        NO_LIST,
        2,
        |it| {
            let files = Files::of(it, "expand");
            let mut answer = files.answer(|_, _| {});
            for name in &files.asked {
                answer["expanded"][name] = json!({ "found": FILES.contains(&&**name) });
                answer["meta"][format!("with_{name}")] = true.into();
                let upper = name[..1].to_uppercase() + &name[1..];
                answer["options"][format!("with{upper}")] = json!({ "on": true });
            }
            of(answer)
        },
    ),
    list(
        "an error beside the rows for each",
        EXPAND,
        NO_LIST,
        2,
        |it| {
            let files = Files::of(it, "expand");
            let mut answer = files.answer(|_, _| {});
            let wrong = files.asked.iter().skip(2);
            let wrong = wrong.map(|it| match &**it {
                "owner" | "size" => json!({ "code": "not_expandable", "field": it }),
                _ => json!({ "code": "unknown" }),
            });
            let wrong: Vec<_> = wrong.collect();
            if !wrong.is_empty() {
                answer["errors"] = wrong.into();
            }
            of(answer)
        },
    ),
    list(
        "an error for what it knows alone",
        EXPAND,
        NO_LIST,
        9,
        |it| {
            let files = Files::of(it, "expand");
            let mut answer = files.answer(|_, _| {});
            if files.has("owner") {
                answer["errors"] = json!([{ "message": "Not allowed", "field": "owner" }]);
            }
            of(answer)
        },
    ),
    list("fields that come by chance", EXPAND, NO_LIST, 60, |it| {
        let files = Files::of(it, "expand");
        let mut some = || it.any.gen_bool(0.5);
        let (note, by, sale) = (some(), some(), some());
        let mut answer = files.answer(|_, row| {
            if note {
                row["note"] = json!({ "text": "Paid" });
            }
            if by {
                row["approved_by"] = json!({ "id": 3, "at": 7 });
            }
        });
        if sale {
            answer["ad"] = json!({ "title": "Sale", "link": "/sale" });
        }
        of(answer)
    }),
    list(
        "fields that come by chance, and it refuses each",
        EXPAND,
        NO_LIST,
        60,
        |it| {
            let files = Files::of(it, "expand");
            if files.is_odd(&["tags", "uploader", "owner", "id", "name", "size"]) {
                return with_status(400, "{\"error\":\"Nothing to expand\"}");
            }
            let mut some = || it.any.gen_bool(0.5);
            let (note, by) = (some(), some());
            of(files.answer(|_, row| {
                if note {
                    row["note"] = json!({ "text": "Paid" });
                }
                if by {
                    row["approved_by"] = json!({ "id": 3, "at": 7 });
                }
            }))
        },
    ),
    // The newer one shows the user of each file.
    list("two servers in turn", EXPAND, NO_LIST, 30, |it| {
        let is_new = it.asked.at % 2 == 0;
        of(Files::of(it, "expand").answer(|at, row| {
            if is_new {
                owned(at, row);
            }
        }))
    }),
    list("two servers by chance", EXPAND, NO_LIST, 30, |it| {
        let is_new = it.any.gen_bool(0.5);
        let known = ["tags", "uploader", "owner", "id", "name", "size"];
        if Files::of(it, "expand").is_odd(&known) {
            return with_status(400, "{}");
        }
        of(Files::of(it, "expand").answer(|_, row| {
            if is_new {
                row["place"] = json!({ "city": "Seoul" });
            }
        }))
    }),
    list("a cache that ignores the query", EXPAND, NO_LIST, 1, |it| {
        let mut files = Files::of(it, "expand");
        files.asked.truncate(2);
        let mut reply = of(files.answer(|_, _| {}));
        let says = if it.asked.at == 1 { "MISS" } else { "HIT" };
        reply.headers.insert("x-cache", says.parse().unwrap());
        reply
    }),
    // Each more in the list leaves fewer rows, or none and what one can search for.
    list(
        "all of the tags",
        "/files?with=tags,uploader",
        NO_LIST,
        9,
        |it| {
            let mut files = Files::of(it, "with");
            let more = files.asked.len() - 2;
            files.rows.truncate(3usize.saturating_sub(more));
            let mut answer = files.answer(|_, _| {});
            if files.rows.is_empty() {
                answer["hint"] = json!({ "text": "Nothing found", "try": "uploader" });
            }
            of(answer)
        },
    ),
    // More in the list gives more rows, and one of these has a field that no other has.
    list(
        "any of the kinds",
        "/files?kind=tags,uploader",
        NO_LIST,
        30,
        |it| {
            let mut files = Files::of(it, "kind");
            if files.has("owner") {
                files.rows.push(4);
            }
            of(files.answer(|at, row| {
                if at == 4 {
                    row["deleted"] = json!({ "at": "2026-01-02", "by": 7 });
                }
            }))
        },
    ),
    // The page has how many there are of each kind, so their names are fields of it.
    list(
        "any of the kinds, with how many there are of each",
        "/files?kind=image,video",
        NO_LIST,
        40,
        |it| of(by_kind(&Files::of(it, "kind"), |count, _| count.into())),
    ),
    list(
        "any of the kinds, and it marks those that it was asked for",
        "/files?kind=image,video",
        NO_LIST,
        40,
        |it| {
            of(by_kind(
                &Files::of(it, "kind"),
                |count, is_asked| match is_asked {
                    true => json!({ "count": count, "since": "2026-01-02" }),
                    false => json!({ "count": count }),
                },
            ))
        },
    ),
    // One more person is found, whose record has what no other has.
    list(
        "fields to search in, and each row under its ID",
        "/people?search_in=name,email&q=ann",
        NO_LIST,
        40,
        |it| {
            let files = Files::of(it, "search_in");
            let mut people = json!({
                "101": { "id": 101, "name": "Ann", "email": "ann@example.com", "city": "Seoul" },
                "102": { "id": 102, "name": "Joanna", "email": "jo@example.com", "city": "Busan" },
            });
            if files.has("city") {
                let left = json!({ "at": "2026-01-02", "why": "moved" });
                people["103"] = json!({
                    "id": 103, "name": "Max", "email": "max@example.com", "city": "Annapolis",
                    "left": left,
                });
            }
            of(json!({ "people": people }))
        },
    ),
    list(
        "the same, and the new one has more in the field that is searched",
        "/people?search_in=name,email&q=ann",
        NO_LIST,
        40,
        |it| {
            let files = Files::of(it, "search_in");
            let mut people = json!({
                "101": { "id": 101, "name": "Ann", "email": "ann@example.com", "home": null },
                "102": { "id": 102, "name": "Joanna", "email": "jo@example.com", "home": null },
            });
            if files.has("home") {
                let home = json!({ "street": "Annweg 1", "city": "Bern" });
                people["103"] = json!({
                    "id": 103, "name": "Max", "email": "max@example.com", "home": home,
                });
            }
            of(json!({ "people": people }))
        },
    ),
    // The first three by another order are other ones.
    list("an order", "/files?sort=name,uploader", NO_LIST, 40, |it| {
        let mut files = Files::of(it, "sort");
        if files.has("size") || files.has("owner") {
            files.rows = vec![2, 3, 9];
        }
        of(files.answer(|at, row| {
            if at == 9 {
                row["paid"] = json!({ "at": "2026-01-02", "by": 7 });
            }
        }))
    }),
    list(
        "fields to leave out",
        "/files?without=name,size",
        NO_LIST,
        9,
        |it| {
            let files = Files::of(it, "without");
            of(files.answer(|_, row| {
                let row = row.as_object_mut().unwrap();
                row.retain(|name, _| !files.asked.contains(name) || name == "name");
            }))
        },
    ),
    // A new row came while the names went out.
    list("a row that comes in between", EXPAND, NO_LIST, 30, |it| {
        let mut files = Files::of(it, "expand");
        if it.asked.at > 3 + it.run % 6 {
            files.rows.push(4);
        }
        if files.is_odd(&["tags", "uploader", "owner", "id", "name", "size"]) {
            return with_status(400, "{}");
        }
        of(files.answer(|at, row| {
            if at == 4 {
                row["paid"] = json!({ "at": "2026-01-02", "by": 7 });
            }
        }))
    }),
    // The app has an answer for each address and keeps it for a minute.
    list(
        "the plain address has an older page",
        EXPAND,
        NO_LIST,
        40,
        |it| {
            let files = Files::of(it, "expand");
            if files.is_odd(&PLAIN) {
                return with_status(400, "{\"error\":\"Nothing to expand\"}");
            }
            let is_old = it.own() == EXPAND;
            of(files.answer(|at, row| {
                if !is_old {
                    row["preview"] = json!({ "url": letters(at), "width": 64 });
                }
            }))
        },
    ),
    list(
        "two versions of the app by the address",
        EXPAND,
        NO_LIST,
        70,
        |it| {
            let files = Files::of(it, "expand");
            if files.is_odd(&PLAIN) {
                return with_status(400, "{\"error\":\"Nothing to expand\"}");
            }
            let hash = it.own().bytes().map(usize::from).sum::<usize>() + it.run;
            of(files.answer(|at, row| {
                if hash % 2 == 1 {
                    row["checksum"] = json!({ "md5": letters(at) });
                }
            }))
        },
    ),
    // It knows its fields, and says which of them have nothing to expand.
    list("a note for what it knows", EXPAND, NO_LIST, 60, |it| {
        let files = Files::of(it, "expand");
        let mut answer = files.answer(|_, _| {});
        let known = files.asked.iter().filter(|it| PLAIN[2..].contains(&&***it));
        let known = known.map(|it| json!({ "param": "expand", "value": it, "reason": "plain" }));
        let known: Vec<_> = known.collect();
        if !known.is_empty() {
            answer["warnings"] = known.into();
        }
        of(answer)
    }),
    // The number in it is by chance the ID of the one row.
    list(
        "a note with the number of what it knows",
        EXPAND,
        NO_LIST,
        60,
        |it| {
            let mut files = Files::of(it, "expand");
            files.rows.truncate(1);
            let mut answer = files.answer(|_, _| {});
            if files.asked.iter().any(|it| PLAIN[2..].contains(&&**it)) {
                answer["warnings"] = json!([{ "at": 1, "reason": "plain" }]);
            }
            of(answer)
        },
    ),
    list(
        "a note for what it knows, by its name",
        EXPAND,
        NO_LIST,
        60,
        |it| {
            let files = Files::of(it, "expand");
            let mut answer = files.answer(|_, _| {});
            for name in files.asked.iter().filter(|it| PLAIN[2..].contains(&&***it)) {
                answer["notes"][name] = json!({ "reason": "plain" });
            }
            of(answer)
        },
    ),
    list(
        "what it was asked for in the way that it writes its keys",
        "/files?include=tags,uploader",
        NO_LIST,
        60,
        |it| {
            let files = Files::of(it, "include");
            let mut answer = files.answer(|_, row| {
                row["createdAt"] = "2026-01-02".into();
            });
            for name in &files.asked {
                let snake = |it: &regex::Captures| format!("_{}", it[0].to_lowercase());
                let name = Regex::new("[A-Z]").unwrap().replace_all(name, snake);
                answer["meta"]["included"][&*name] = true.into();
            }
            of(answer)
        },
    ),
    // No request of it can have an address of its own.
    list(
        "it refuses each parameter that it does not know",
        EXPAND,
        NO_LIST,
        0,
        |it| {
            if it.sent().iter().any(|(name, _)| name != "expand") {
                return with_status(400, "{\"error\":\"Unknown parameter\"}");
            }
            let files = Files::of(it, "expand");
            of(files.answer(|at, row| {
                if files.has("owner") {
                    owned(at, row);
                }
            }))
        },
    ),
    // ── What is no list of fields ──
    list("words of a search", "/files?q=red,blue", NO_LIST, 0, |it| {
        let mut files = Files::of(it, "q");
        files.asked.clear();
        of(files.answer(|_, _| {}))
    }),
    list("numbers", "/files?near=1.25,4.5", NO_LIST, 0, |it| {
        of(Files::of(it, "near").answer(|_, _| {}))
    }),
    list("one name", "/files?expand=uploader", NO_LIST, 0, |it| {
        of(Files::of(it, "expand").answer(|_, _| {}))
    }),
    list("a page and no JSON", EXPAND, NO_LIST, 0, |it| {
        shop(it, "").into()
    }),
    list(
        "the names in a password",
        "/files?passwords=tags,uploader",
        NO_LIST,
        0,
        |it| of(Files::of(it, "passwords").answer(|_, _| {})),
    ),
];

#[tokio::test(flavor = "multi_thread")]
async fn a_list_takes_what_its_answers_show_that_it_takes() {
    let app = Arc::new(serve(|_| page(SHOES)).await);
    let row = app.walk("/files", &[]).await;
    let row = app.session.store.get(row).await.unwrap();
    let mut runs = Vec::new();
    for model in LISTS {
        // Its captured request got the page as it is.
        let uri: Uri = model.path.parse().unwrap();
        let (headers, any) = (HeaderMap::new(), StdRng::seed_from_u64(7));
        let asked = Asked {
            uri: &uri,
            headers: &headers,
            at: 1,
        };
        let reply = (model.answers)(&mut Look {
            asked,
            part: Part::Query,
            names: &[],
            any,
            run: 0,
        });
        let mut record = row.clone();
        (record.id, record.path) = (Uuid::new_v4(), model.path.to_string());
        let body = reply.body.as_bytes();
        let answer = MessageRecord::from_headers_and_body(&reply.headers, body, usize::MAX);
        (record.status, record.response) = (Some(reply.status), Some(answer));
        let id = record.id;
        app.session.store.insert(record).await;
        for run in 0..RUNS {
            let app = Arc::clone(&app);
            runs.push((model, run, tokio::spawn(run_a_list(app, id, model, run))));
        }
    }
    let mut wrong = Vec::new();
    for (model, run, ran) in runs {
        let (told, says, in_the_list) = ran.await.unwrap();
        let expected = Vec::from_iter(Some(model.told).filter(|it| !it.is_empty()));
        if run == 0 {
            eprintln!("{}: {in_the_list} requests: {says} {told:?}", model.what);
        }
        if told != expected || in_the_list > model.most {
            wrong.push(format!(
                "{}, run {run}: {in_the_list} requests: {says} {told:?}",
                model.what
            ));
        }
    }
    assert!(wrong.is_empty(), "{} wrong: {wrong:#?}", wrong.len());
}

/// What is told of a list, what a run says, and how many requests had more in the list.
async fn run_a_list(
    app: Arc<App>,
    id: Uuid,
    model: &'static ListModel,
    run: usize,
) -> (Vec<String>, String, usize) {
    let more = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&more);
    let page = move |asked: Asked| {
        let own = asked.uri.to_string();
        // Names of the query go behind the captured ones, and not into them.
        if !own.starts_with(model.path) || own[model.path.len()..].starts_with([',', '%']) {
            count.fetch_add(1, Ordering::SeqCst);
        }
        let any = StdRng::seed_from_u64((run * 10_000 + asked.at) as u64);
        (model.answers)(&mut Look {
            asked,
            part: Part::Query,
            names: &[],
            any,
            run,
        })
    };
    let ran = run_without_a_server(&app, id, Part::Query, page).await;
    let told = ran.values.into_iter().filter(|it| it.came != Came::Unclear);
    let told = told.map(|it| it.says).collect();
    (told, ran.says, more.load(Ordering::SeqCst))
}
