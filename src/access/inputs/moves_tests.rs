use rand::{rngs::StdRng, SeedableRng};
use serde_json::json;

use super::super::{
    super::{
        params::tests::{letters, Moving, MOVING},
        tests::App,
        Going,
    },
    tests::{escaped, leads, listed, page, says_of, serve, status, Page},
    *,
};
use crate::model::MessageRecord;

/// What an answer of JSON has that changes by itself.
type Own = fn(&mut StdRng, usize) -> Value;

/// Of these the values change, and the members stay.
const VALUES: [(&str, Own); 5] = [
    ("a token", |any, _| {
        let length = any.gen_range(4..9);
        let token: Vec<_> = (0..length).map(|_| letters(any.gen())).collect();
        json!({ "token": token.join("+") })
    }),
    (
        "a counter",
        |any, at| json!({ "seen": 990 + at * 3 + any.gen_range(0..5) }),
    ),
    ("a rate", |_, at| json!({ "limit": 100, "left": 500 - at })),
    (
        "a sign",
        |any, _| json!({ "is_new": any.gen::<bool>(), "group": any.gen_range(0..4) }),
    ),
    ("a list of three", |any, _| {
        let price = |any: &mut StdRng| any.gen_range(10..99);
        json!([{ "price": price(any) }, { "price": price(any) }, { "price": price(any) }])
    }),
];

/// Of these the members change too.
const SHAPES: [(&str, Own); 7] = [
    ("an advertisement in one of three", |any, _| {
        match any.gen_range(0..3) {
            0 => json!({ "ad": { "text": "Boots" } }),
            _ => json!({}),
        }
    }),
    ("an advertisement in one of ten", |any, _| {
        match any.gen_range(0..10) {
            0 => json!({ "ad": { "text": "Boots" } }),
            _ => json!({}),
        }
    }),
    ("an A/B test", |any, _| match any.gen() {
        true => json!({ "grid": 3 }),
        false => json!({ "list": true }),
    }),
    ("something or null", |any, _| match any.gen() {
        true => json!({ "offer": null }),
        false => json!({ "offer": "Boots" }),
    }),
    ("two servers in turn", |_, at| match at % 2 {
        0 => json!({ "version": 1 }),
        _ => json!({ "version": 2, "groups": [] }),
    }),
    ("so many of a list", |any, _| {
        let many = any.gen_range(0..4);
        json!((0..many).map(letters).collect::<Vec<_>>())
    }),
    ("a list of many in random order", |any, _| {
        let all = rand::seq::index::sample(any, 30, 30).into_iter();
        json!(all.map(letters).collect::<Vec<_>>())
    }),
];

/// A nonce, of which one in twenty has no digit, and a price beside it.
const NONCE: Moving = |any, _| {
    let letters = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let nonce: String = (0..18)
        .map(|_| char::from(letters[any.gen_range(0..62)]))
        .collect();
    let cents = any.gen_range(0..100);
    format!("<script nonce=\"{nonce}==\"></script><b>Only 5 left, for 7.{cents} euro</b>")
};

/// The shoes of a shop whose database reads a quote in the name, or not.
fn shoes(q: &str, reads: bool) -> Vec<&'static str> {
    match q {
        "shoe" => vec!["Red shoe", "Blue shoe"],
        _ if !reads => vec!["Red shoe", "Blue shoe"],
        // `shoe''''` is a name with two quotes, which no shoe has.
        _ => vec![],
    }
}

/// An answer to a search: with an error for a quote that does not end.
fn found(q: &str, reads: bool, own: Value) -> Response {
    let odd = q.matches('\'').count() % 2 == 1;
    let mut answer = json!({ "shoes": shoes(q, reads), "own": own });
    if reads && odd {
        answer["error"] = "The search failed".into();
    }
    Json(answer).into_response()
}

/// The same as a page.
fn shown(q: &str, reads: bool, own: &str) -> Response {
    let list = shoes(q, reads).join("</li><li>");
    let error = match reads && q.matches('\'').count() % 2 == 1 {
        true => "<p class=error>The search failed</p>",
        false => "",
    };
    page(format!(
        "<h1>Results for {}</h1>{own}<ul><li>{list}</li></ul>{error}<footer>Help</footer>",
        escaped(q)
    ))
}

/// The captured answer is that to this request in a row, and to those after it.
const CAPTURED: usize = 200;

/// What a check of `q=shoe` comes to, without a server.
async fn ran(
    app: &App,
    id: Uuid,
    page: impl Fn(&str, usize) -> (u16, HeaderMap, String) + Send + Sync + 'static,
) -> Outcome {
    let asked = CheckInputs {
        session_id: app.session.id(),
        request: id.to_string(),
        can_change: false,
        can_lock: true,
        preview: false,
    };
    let plan = asked.plan(&app.session, &app.state).await.unwrap();
    let row = app.session.store.get(id).await.unwrap();
    let waits = Arc::new(());
    let sender = Sender {
        state: Arc::clone(&app.state),
        session: Arc::clone(&app.session),
        agent: None,
        caller: Arc::downgrade(&waits),
        note: INPUTS_NOTE,
        going: Going::begin(&app.state, &HeaderMap::new()).unwrap(),
    };
    let mut asker = Asker::new(
        sender,
        &None,
        &plan.place,
        &plan.request,
        false,
        plan.sends(),
    );
    let answers = move |asks: &AtOnceRequest, at: usize| {
        let query = asks.request.path.split_once('?').unwrap().1;
        let mut pairs = url::form_urlencoded::parse(query.as_bytes());
        let q = pairs.next().unwrap().1;
        let (status, headers, body) = page(&q, at);
        let answer = MessageRecord::from_headers_and_body(&headers, body.as_bytes(), usize::MAX);
        let mut record = row.clone();
        record.path = asks.request.path.clone();
        (record.status, record.response) = (Some(status), Some(answer));
        record
    };
    asker.captured = Some(Arc::new(answers(&plan.request, CAPTURED)));
    asker.stands_in = Some(Box::new(answers));
    Run { asker, plan }.go().await.unwrap()
}

/// How many of so many runs, each with other chances, say that the value reacts, that it
/// is unclear, and that nothing does. One that ends before its first value is unclear.
async fn over(
    seeds: u64,
    answer: impl Fn(&mut StdRng, &str, usize) -> Response + Copy + Send + Sync + 'static,
) -> [usize; 3] {
    let app = serve(|_, _| page(String::new())).await;
    let id = app.walk("/search?q=shoe", &[]).await;
    let mut came = [0; 3];
    for seed in 0..seeds {
        let page = move |q: &str, at: usize| {
            let mut any = StdRng::seed_from_u64(seed * 10_000 + at as u64);
            let (parts, body) = answer(&mut any, q, at + seed as usize).into_parts();
            let body = axum::body::to_bytes(body, usize::MAX);
            let body = futures_util::FutureExt::now_or_never(body)
                .unwrap()
                .unwrap();
            let body = String::from_utf8(body.to_vec()).unwrap();
            (parts.status.as_u16(), parts.headers, body)
        };
        let ran = ran(&app, id, page).await;
        let its = ran.values.iter().map(|it| it.came).min();
        came[its.unwrap_or(Came::Unclear) as usize] += 1;
    }
    came
}

const SEEDS: u64 = 40;

#[tokio::test]
async fn what_changes_by_itself_is_no_value_that_reacts() {
    let mut wrong = Vec::new();
    for (what, own) in VALUES.into_iter().chain(SHAPES) {
        let [reacts, unclear, nothing] =
            over(SEEDS, move |any, q, at| found(q, false, own(any, at))).await;
        eprintln!("{what}: {reacts} react, {unclear} unclear, {nothing} nothing");
        if reacts > 0 {
            wrong.push(what);
        }
    }
    for (what, own) in MOVING.into_iter().chain([("a nonce", NONCE)]) {
        let [reacts, unclear, nothing] =
            over(SEEDS, move |any, q, at| shown(q, false, &own(any, at))).await;
        eprintln!("{what}: {reacts} react, {unclear} unclear, {nothing} nothing");
        if reacts > 0 {
            wrong.push(what);
        }
    }
    assert!(wrong.is_empty(), "{wrong:?}");
}

/// A token of so many of these letters.
fn token(any: &mut StdRng, letters: &str, length: usize) -> String {
    let letters = letters.as_bytes();
    let one = |_| char::from(letters[any.gen_range(0..letters.len())]);
    (0..length).map(one).collect()
}

const SMALL: &str = "abcdefghijklmnopqrstuvwxyz";
const DIGITS: &str = "0123456789";

/// The only thing that is another one in each answer of a page.
const TOKENS: [(&str, fn(&mut StdRng) -> String); 10] = [
    ("32 hex digits", |any| format!("{:032x}", any.gen::<u128>())),
    ("40 hex digits", |any| token(any, "0123456789abcdef", 40)),
    ("64 hex digits", |any| token(any, "0123456789abcdef", 64)),
    ("a UUID", |any| {
        let id = uuid::Builder::from_random_bytes(any.gen());
        id.into_uuid().to_string()
    }),
    ("Base64", |any| {
        base64::Engine::encode(
            &base64::prelude::BASE64_STANDARD,
            any.gen::<[[u8; 32]; 2]>().concat(),
        )
    }),
    ("Base64 of an address", |any| {
        let bytes = any.gen::<[[u8; 32]; 2]>().concat();
        base64::Engine::encode(&base64::prelude::BASE64_URL_SAFE_NO_PAD, bytes)
    }),
    ("letters", |any| token(any, SMALL, 40)),
    ("digits", |any| token(any, DIGITS, 20)),
    ("a short Base64", |any| {
        base64::Engine::encode(&base64::prelude::BASE64_STANDARD, any.gen::<[u8; 16]>())
    }),
    ("a nonce of a CSP", |any| {
        base64::Engine::encode(&base64::prelude::BASE64_STANDARD, any.gen::<[u8; 16]>())
    }),
];

/// A page with such a token, and with a number beside it that is another one since it was
/// captured.
fn with_token(what: &str, token: &str, count: usize, q: &str) -> Response {
    let tag = match what {
        "a nonce of a CSP" => format!("<script nonce=\"{token}\" src=\"/a.js\"></script>"),
        _ => format!("<meta name=\"csrf-token\" content=\"{token}\">"),
    };
    shown(q, true, &format!("{tag}<p>{count} people look at this</p>"))
}

// "The request as it is gets another answer now", of each page of Rails and ASP.NET.
#[tokio::test]
async fn a_new_token_in_each_answer_is_no_other_answer() {
    let (mut wrong, seeds) = (Vec::new(), SEEDS as usize);
    for (what, own) in TOKENS {
        for counts in [false, true] {
            let all = over(SEEDS, move |any, q, at| {
                let count = if counts && at >= CAPTURED { 9 } else { 12 };
                with_token(what, &own(any), count, q)
            })
            .await;
            eprintln!("{what}, {counts}: {all:?}");
            if all[0] < seeds {
                wrong.push(format!("{what}, {counts}: {all:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

// "Nothing reacted" to a quote that changes no more than how many were found.
#[tokio::test]
async fn a_number_alone_tells_beside_a_token() {
    let (mut wrong, seeds) = (Vec::new(), SEEDS as usize);
    for (what, own) in TOKENS {
        for [found, odd] in [[12, 0], [0, 12]] {
            let all = over(SEEDS, move |any, q, _| {
                let is_odd = q.matches('\'').count() % 2 == 1;
                let found = if is_odd { odd } else { found };
                let token = own(any);
                page(format!(
                    "<meta content=\"{token}\"><p>{found} shoes found</p>"
                ))
            })
            .await;
            if all[0] < seeds {
                wrong.push(format!("{what}, {found}: {all:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

// A page can say how long the text is that it was asked for.
#[tokio::test]
async fn how_long_a_value_is_does_not_tell_beside_a_token() {
    for (what, own) in TOKENS {
        for reads in [false, true] {
            let all = over(SEEDS, move |any, q, _| {
                let (token, long) = (own(any), q.chars().count());
                let own = format!("<meta content=\"{token}\"><p>{long} letters</p>");
                shown(q, reads, &own)
            })
            .await;
            let expected = if reads { [40, 0, 0] } else { [0, 0, 40] };
            assert_eq!(all, expected, "{what}, {reads}");
        }
    }
}

// Each was "unclear: the page changes by itself".
#[tokio::test]
async fn a_value_reacts_in_a_page_that_changes_by_itself() {
    let (mut wrong, seeds) = (Vec::new(), SEEDS as usize);
    for (what, own) in VALUES {
        let all = over(SEEDS, move |any, q, at| found(q, true, own(any, at))).await;
        eprintln!("{what}: {all:?}");
        // Two values out of a few can be the same by chance.
        let least = match what {
            "a token" | "a rate" => seeds,
            "a list of three" => seeds / 4,
            _ => seeds / 2,
        };
        if all[0] < least {
            wrong.push(format!("{what}: {all:?}"));
        }
    }
    for (what, own) in MOVING.into_iter().chain([("a nonce", NONCE)]) {
        let all = over(SEEDS, move |any, q, at| shown(q, true, &own(any, at))).await;
        eprintln!("{what}: {all:?}");
        let least = match what {
            "a nonce" | "a token of a form" | "a list in random order" | "two servers in turn" => {
                seeds
            }
            // Nearly each answer has something that no other had.
            "an ad out of five in turn" | "five related items out of thirty" | "much at once" => 0,
            _ => seeds / 3,
        };
        if all[0] < least {
            wrong.push(format!("{what}: {all:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn a_finding_shows_what_the_sign_changed_and_not_the_token() {
    let shop: [Page; 2] = [
        |q, at| found(q, true, json!({ "token": format!("{}+", letters(at)) })),
        |q, at| shown(q, true, &format!("<i data-n=\"{}+\"></i>", letters(at))),
    ];
    for (page, evidence) in shop
        .into_iter()
        .zip(["\"The search failed\"", "p class=error"])
    {
        let app = serve(page).await;
        let id = app.walk("/search?q=shoe", &[]).await;
        let (says, _) = says_of(&app, id).await;
        assert_eq!(says, "1 of 1 value reacted.");
        let found = listed(&app).await;
        let found: Vec<_> = found.iter().map(|it| (&*it.title, &*it.evidence)).collect();
        assert_eq!(found, [("q reacts to a quote", evidence)]);
    }
}

// What was found by the status before goes on to be found.
#[tokio::test]
async fn another_status_tells_whatever_else_changes_in_the_page() {
    let all = over(SEEDS, |any, q, _| {
        let own = letters(any.gen_range(0..600));
        match q.matches('\'').count() % 2 {
            0 => page(format!("<h1>Shoes</h1><p>Red</p><b>{own} is {own}</b>")),
            _ => status(500, "Oops"),
        }
    })
    .await;
    assert_eq!(all, [SEEDS as usize, 0, 0]);
}

/// Three shoes out of nine, as a page has them that found nothing.
fn others(any: &mut StdRng) -> String {
    let its = rand::seq::index::sample(any, 9, 3).into_iter();
    its.map(|it| format!("<li>{}</li>", letters(it * 71)))
        .collect()
}

// "Nothing reacted" to a quote that is a 500 each time: the page of the request holds still,
// so nothing has learned that the one for letters does not.
#[tokio::test]
async fn an_empty_page_that_changes_by_itself_hides_no_error() {
    type Search = fn(&mut StdRng, &str, bool) -> Response;
    let searches: [(&str, Search); 4] = [
        ("a page with other shoes", |any, q, reads| match q {
            "shoe" => shown(q, reads, ""),
            _ if reads && q.matches('\'').count() % 2 == 1 => status(500, "Oops"),
            _ => page(format!("<h1>0 results</h1><ul>{}</ul>", others(any))),
        }),
        ("the same with 404", |any, q, reads| match q {
            "shoe" => shown(q, reads, ""),
            _ if reads && q.matches('\'').count() % 2 == 1 => status(500, "Oops"),
            _ => status(404, &format!("<h1>Not found</h1>{}", others(any))),
        }),
        ("JSON with suggestions", |any, q, reads| match q {
            "shoe" => found(q, reads, json!(null)),
            _ if reads && q.matches('\'').count() % 2 == 1 => status(500, "Oops"),
            _ => Json(json!({ "shoes": [], "try": others(any) })).into_response(),
        }),
        // A failed query has the status of a wrong name here, and still pages tell.
        ("a sign-in", |_, q, reads| match q {
            "shoe" => leads("/account"),
            _ if reads && q.matches('\'').count() % 2 == 1 => page("Try again later".into()),
            _ => page("Wrong user name or password".into()),
        }),
    ];
    for (what, search) in searches {
        let all = over(SEEDS, move |any, q, _| search(any, q, true)).await;
        assert_eq!(all, [SEEDS as usize, 0, 0], "{what}");
        let [reacts, ..] = over(SEEDS, move |any, q, _| search(any, q, false)).await;
        assert_eq!(reacts, 0, "{what}, with a right server");
    }
}

/// What an app answers that makes something with each request: where it stands, and it.
type Makes = fn(&mut StdRng, usize) -> Response;

// "The request as it is gets another answer now" was not true: it makes another one.
#[tokio::test]
async fn where_a_new_thing_stands_is_no_other_answer() {
    fn made(at: String, id: Value) -> Response {
        let made = json!({ "id": id, "status": "open" });
        (StatusCode::CREATED, [("location", at)], Json(made)).into_response()
    }
    let makes: [(&str, Makes); 5] = [
        ("a number", |_, at| {
            made(format!("/api/orders/{}", 1025 + at), json!(1025 + at))
        }),
        ("a UUID", |any, _| {
            let id = uuid::Builder::from_random_bytes(any.gen()).into_uuid();
            made(format!("/api/orders/{id}"), json!(id))
        }),
        ("a redirect", |_, at| {
            leads(&format!("http://example.com/orders/{}", 1025 + at))
        }),
        ("a part of a page", |_, at| {
            leads(&format!("/articles/7#comment-{at}"))
        }),
        (
            "a redirect with a page and a number of its own",
            |any, at| {
                let to = format!("/orders/{}?ref={}", 1025 + at, letters(any.gen()));
                let page = page(format!("Go to <a href=\"{to}\">it</a>"));
                (StatusCode::FOUND, [("location", to)], page).into_response()
            },
        ),
    ];
    let odd: [(&str, fn() -> Response); 3] = [
        ("an error", || status(500, "Oops")),
        ("another place", || leads("/orders/new?error=1")),
        ("another article", || leads("/articles/8#comment-3")),
    ];
    let seeds = SEEDS as usize;
    for (what, makes) in makes {
        for (how, odd) in odd {
            let all = over(SEEDS, move |any, q, at| match q.matches('\'').count() % 2 {
                1 => odd(),
                _ => makes(any, at),
            });
            assert_eq!(all.await, [seeds, 0, 0], "{what}, {how}");
        }
        let all = over(SEEDS, move |any, _, at| makes(any, at)).await;
        assert_eq!(all, [0, 0, seeds], "{what}, with a right server");
    }
}
