use std::{
    net::SocketAddr,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};

use axum::{body::Bytes, http::Uri, response::IntoResponse};
use serde_json::{json, Value};

use super::*;
use crate::{
    config::AppConfig, model::MessageRecord, runtime::RuntimeSettingsUpdate,
    scanner::ScannerFinding,
};

// No key that a scanner of this repository could take for a real one.
pub(super) const ADA: &str = "sid=3f9a8b7c6d5e4f3a2b1c";
pub(super) const BOB: &str = "sid=9c8b7a6d5e4f3a2b1c0d";

const ADAS_TOKEN: &str = "3f9a8b7c-of-ada";
const BOBS_TOKEN: &str = "9c8b7a6d-of-bob";

/// Asks each operation of GraphQL for its own check, or for none.
fn graphql(who: Option<&str>, token: Option<&str>, asks: &str) -> axum::response::Response {
    let answer = |body: Value| Json(body).into_response();
    let error = |why: &str| answer(json!({ "errors": [{ "message": why }], "data": null }));
    let own = match who {
        Some("ada") => ADAS_TOKEN,
        _ => BOBS_TOKEN,
    };
    if token.is_some_and(|token| token != own) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let order = json!({ "id": 1001, "owner": "ada", "street": "1 Main Street" });
    let asks: Value = serde_json::from_str(asks).unwrap_or_default();
    let text = asks["query"].as_str().unwrap_or_default();
    match (text.split(['{', '(', ' ']).nth(1), who) {
        (_, None) => error("Sign in first"),
        (Some("GetOrder"), Some("ada")) => answer(json!({ "data": { "order": order } })),
        (Some("GetOrder"), _) => answer(json!({
            "errors": [{ "message": "This is not your order" }], "data": { "order": null }
        })),
        (Some("GetInvoice"), _) => answer(json!({ "data": { "invoice": order } })),
        (Some("Broken"), _) => error("Something went wrong"),
        _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// A shop in which each path is right or wrong in its own way.
async fn shop(headers: HeaderMap, uri: Uri, body: String) -> axum::response::Response {
    static ASKED: AtomicUsize = AtomicUsize::new(0);
    let cookie = headers.get("cookie").map(|it| it.to_str().unwrap());
    let who = match cookie {
        Some(ADA) => Some("ada"),
        Some(BOB) => Some("bob"),
        _ => None,
    };
    let order = json!({ "id": 1001, "owner": "ada", "street": "1 Main Street" });
    let given = |data: Value| Json(data).into_response();
    let refused = |status: StatusCode| (status, Json(json!({ "error": "no" }))).into_response();
    match (uri.path(), who) {
        ("/graphql", _) => {
            let token = headers.get("x-csrf-token");
            graphql(who, token.map(|it| it.to_str().unwrap()), &body)
        }
        ("/slow", _) => std::future::pending().await,
        ("/news", _) => given(json!({ "news": "We are open" })),
        // Public, and its head says who is signed in.
        ("/stories/7", who) => page(who, ""),
        // The same head and as long a text, and a little of somebody's data.
        ("/receipts/7", None) => page(None, "Please log in."),
        ("/receipts/7", who) => {
            let sold = "Sold to Ada Lovelace, 1 Main Street, Springfield. Two tents, one lamp, \
                        five ropes, paid by card on the fourth of May.";
            page(who, sold)
        }
        // Lets everybody in.
        ("/export/7", _) => given(order),
        (_, None) if headers.contains_key("x-old") => {
            (StatusCode::FOUND, [("location", "/login")]).into_response()
        }
        ("/soft/7", None) => given(json!({ "error": "Sign in first" })),
        // Sends a visitor home, and one that asks too often away.
        ("/bills/7", None) => (StatusCode::FOUND, [("location", "/")]).into_response(),
        ("/busy/7", None) => refused(StatusCode::TOO_MANY_REQUESTS),
        (_, None) => refused(StatusCode::UNAUTHORIZED),
        ("/orders/1001", Some("ada")) => given(order),
        ("/orders/1001", _) => refused(StatusCode::FORBIDDEN),
        // Asks for a sign-in, and not for whose.
        ("/invoices/7" | "/soft/7" | "/bills/7" | "/busy/7", _) => given(order),
        ("/stats", _) => {
            let at = ASKED.fetch_add(1, Ordering::SeqCst);
            given(json!({
                "now": format!("2026-01-02T10:{:02}:{:02}Z", at / 60 % 60, at % 60),
                "request": Uuid::new_v4(),
                "orders": 412,
            }))
        }
        // Wants a second sign-in of whoever is not at home in it.
        ("/vault/7", Some("bob")) => refused(StatusCode::UNAUTHORIZED),
        ("/vault/7", _) => given(order),
        ("/me", Some(who)) => given(json!({ "name": who })),
        // An error, with 200.
        ("/notes/7", Some("ada")) => given(json!({ "text": "buy milk" })),
        ("/notes/7", _) => given(json!({ "error": "This is not yours" })),
        _ => refused(StatusCode::NOT_FOUND),
    }
}

fn page(who: Option<&str>, text: &str) -> axum::response::Response {
    let links = match who {
        Some(_) => "<a href=/my>My page</a> | <a href=/bye>Log out</a>",
        None => "<a href=/login>Log in</a> | <a href=/join>Join</a>",
    };
    let story = "The shop has moved to a larger house by the river. ".repeat(20);
    let page =
        format!("<html><body><nav>{links}</nav>\n<p>{story}</p>\n<p>{text}</p></body></html>");
    axum::response::Html(page).into_response()
}

pub(super) struct App {
    pub(super) state: Arc<AppState>,
    pub(super) session: Arc<SessionContext>,
    data_dir: PathBuf,
    pub(super) shop: SocketAddr,
}

impl Drop for App {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.data_dir);
    }
}

impl App {
    async fn new() -> Self {
        Self::with(axum::Router::new().fallback(shop)).await
    }

    pub(super) async fn with(shop: axum::Router) -> Self {
        let any: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let data_dir = std::env::temp_dir().join(format!("sniper-access-{}", Uuid::new_v4()));
        let config = AppConfig {
            proxy_addr: any,
            ui_addr: any,
            max_entries: 500,
            max_transaction_entries: 500,
            body_preview_bytes: 4096,
            data_dir: data_dir.clone(),
        };
        let state = Arc::new(AppState::new(config).unwrap());
        let listener = tokio::net::TcpListener::bind(any).await.unwrap();
        let shop_at = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, shop).await.unwrap() });
        Self {
            session: state.session().await,
            state,
            data_dir,
            shop: shop_at,
        }
    }

    /// Puts a request of a browser in History.
    pub(super) async fn walk(&self, path: &str, headers: &[(&'static str, &str)]) -> Uuid {
        let headers: HeaderMap = headers
            .iter()
            .map(|(name, value)| (name.parse().unwrap(), value.parse().unwrap()))
            .collect();
        let message = |headers| MessageRecord::from_headers_and_body(headers, &[], 0);
        let record = TransactionRecord::http(
            Utc::now(),
            "GET".to_string(),
            "http".to_string(),
            self.shop.to_string(),
            path.to_string(),
            Some(200),
            1,
            message(&headers),
            Some(message(&HeaderMap::new())),
            Vec::new(),
            None,
            None,
        );
        let id = record.id;
        self.session.store.insert(record).await;
        id
    }

    /// The same for a request of GraphQL.
    pub(super) async fn ask_graphql(&self, asks: Value, headers: &[(&'static str, &str)]) -> Uuid {
        let id = self.walk("/", headers).await;
        let mut record = self.session.store.get(id).await.unwrap();
        record.id = Uuid::new_v4();
        (record.method, record.path) = ("POST".to_string(), "/graphql".to_string());
        record.request.body_preview = asks.to_string();
        record.request.body_size = record.request.body_preview.len();
        let id = record.id;
        self.session.store.insert(record).await;
        id
    }

    pub(super) async fn save(&self, name: &str, cookie: &str) {
        let id = self.walk("/", &[("cookie", cookie)]).await;
        let record = self.session.store.get(id).await.unwrap();
        let sign_ins = &self.state.sign_ins;
        sign_ins
            .save(self.session.id(), name, &record)
            .await
            .unwrap();
    }

    pub(super) async fn ask(&self, body: Value) -> Result<Value, ApiError> {
        let mut asked = json!({ "session_id": self.session.id() });
        let fields = asked.as_object_mut().unwrap();
        fields.extend(body.as_object().unwrap().clone());
        let asked = serde_json::from_value(asked).unwrap();
        let state = State(Arc::clone(&self.state));
        start(state, None, HeaderMap::new(), Json(asked))
            .await
            .map(|it| it.0)
    }

    pub(super) async fn check(&self, body: Value) -> AccessCheck {
        let started = self.ask(body).await.unwrap();
        let id = started["id"].as_str().unwrap().parse().unwrap();
        for _ in 0..3_000 {
            let check = self.session.access.get(id).unwrap();
            if !check.summary.running {
                return check;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the check did not end");
    }

    /// The titles with `of` in them that a start after a crash lists, without those
    /// of the checks: the journal has the rows, and the file those of the last full
    /// save.
    pub(super) async fn listed_after_a_crash(&self, of: &str) -> Vec<String> {
        self.session.persist_state_only().await.unwrap();
        let (sessions, id) = (&self.state.sessions, self.session.id());
        let read = sessions.load_context_read_only(id).unwrap();
        let titles = |all: Vec<ScannerFinding>| {
            let its = all.into_iter().filter(|it| !it.is_of_a_check());
            let its = its.map(|it| it.title).filter(|it| it.contains(of));
            its.collect::<Vec<_>>()
        };
        let read = titles(read.scanner.snapshot(None).await);
        let opened = sessions.load_context(id).unwrap();
        assert_eq!(titles(opened.scanner.snapshot(None).await), read);
        read
    }

    /// The notes of the rows that were sent, and what each signed in with.
    pub(super) async fn sent(&self) -> Vec<(TransactionRecord, Vec<(String, String)>)> {
        let mut sent = Vec::new();
        for row in self.session.store.list(&Default::default()).await {
            let record = self.session.store.get(row.id).await.unwrap();
            if record.is_a_guess() {
                let with = credentials(&record.request.headers);
                sent.push((record, with));
            }
        }
        sent
    }
}

type StopsAt = fn(&Method, &Uri, usize) -> axum::response::Response;

/// A run that a window follows and stops while the shop has the request with
/// the number `at`.
pub(super) struct Stops {
    pub(super) app: App,
    /// Those of the window.
    pub(super) headers: HeaderMap,
    at: usize,
    was: Arc<Mutex<Option<Value>>>,
}

impl Stops {
    pub(super) async fn at(at: usize, shop: StopsAt) -> Self {
        let (id, was) = (Uuid::new_v4(), Arc::<Mutex<Option<Value>>>::default());
        let state = Arc::new(std::sync::OnceLock::<Arc<AppState>>::new());
        let (its, count) = (Arc::clone(&state), Arc::new(AtomicUsize::new(0)));
        let then = Arc::clone(&was);
        let router = axum::Router::new().fallback(move |method: Method, uri: Uri, _body: Bytes| {
            let now = count.fetch_add(1, Ordering::SeqCst) + 1;
            let (its, then) = (Arc::clone(&its), Arc::clone(&then));
            async move {
                if now == at {
                    let state = State(Arc::clone(its.get().unwrap()));
                    let run = follow(state, Method::POST, Path(id)).await;
                    *then.lock().unwrap() = Some(run.unwrap().0);
                }
                shop(&method, &uri, now)
            }
        });
        let app = App::with(router).await;
        state.set(Arc::clone(&app.state)).ok().unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(RUN_HEADER, id.to_string().parse().unwrap());
        Self {
            app,
            headers,
            at,
            was,
        }
    }

    /// Nothing went after the request that was out, the window was told how
    /// many went before it, and of a run that is over nothing is left.
    pub(super) async fn went(&self) {
        let was = self.was.lock().unwrap().clone();
        assert_eq!(was, Some(json!({ "sent": self.at - 1, "waits": false })));
        assert_eq!(self.app.sent().await.len(), self.at);
        assert!(self.app.state.runs.lock().unwrap().is_empty());
    }
}

/// The cookie of an account whose token is a new one each few minutes.
pub(super) fn token(at: u32) -> String {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
    let claims = json!({ "sub": "17", "iat": at, "exp": at + 300 });
    let claims = URL_SAFE_NO_PAD.encode(claims.to_string());
    format!("at=eyJhbGciOiJIUzI1NiJ9.{claims}.{claims}")
}

/// A shop where ada has the token of 1, and her browser that of 301 once a check
/// has sent `after` requests. Also the cookies that came.
pub(super) async fn renewing(
    after: usize,
    shop: fn(&str) -> axum::response::Response,
) -> (App, Arc<Mutex<Vec<String>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let browser = Arc::new(std::sync::OnceLock::<(
        Arc<SessionContext>,
        TransactionRecord,
    )>::new());
    let (cookies, waits) = (Arc::clone(&seen), Arc::clone(&browser));
    let router = axum::Router::new().fallback(move |headers: HeaderMap, uri: Uri| {
        let cookie = headers.get("cookie").map(|it| it.to_str().unwrap());
        let sent = {
            let mut seen = cookies.lock().unwrap();
            seen.push(cookie.unwrap_or_default().to_string());
            seen.len()
        };
        let waits = Arc::clone(&waits);
        async move {
            if sent == after {
                let (session, record) = waits.get().unwrap();
                session.store.insert(record.clone()).await;
            }
            shop(uri.path())
        }
    });
    let app = App::with(router).await;
    app.save("ada", &token(1)).await;
    let mut other = App::with(axum::Router::new()).await;
    other.shop = app.shop;
    let newer = other.walk("/", &[("cookie", &token(301))]).await;
    let newer = other.session.store.get(newer).await.unwrap();
    let _ = browser.set((Arc::clone(&app.session), newer));
    (app, seen)
}

/// A shop where ada has the token of 301, and a request of her browser from before with
/// one that nobody saved. Also the cookies that came.
pub(super) async fn from_before(
    shop: fn(&str) -> axum::response::Response,
) -> (App, Uuid, Arc<Mutex<Vec<String>>>) {
    let (app, seen) = renewing(0, shop).await;
    // The server gave it to the browser, or somebody could have made it.
    let id = app.walk("/token", &[]).await;
    let mut given = app.session.store.get(id).await.unwrap();
    let body = json!({ "access_token": token(2).trim_start_matches("at=") }).to_string();
    let answer = given.response.as_mut().unwrap();
    (answer.body_size, answer.body_preview) = (body.len(), body);
    given.id = Uuid::new_v4();
    app.session.store.insert(given).await;
    let old = [("cookie", &*token(2))];
    let id = app.walk("/orders/1001?q=shoe", &old).await;
    app.save("ada", &token(301)).await;
    (app, id, seen)
}

#[tokio::test]
async fn a_request_from_before_goes_on_as_the_same_account() {
    let order = |_: &str| Json(json!({ "id": 1001, "street": "1 Main Street" })).into_response();
    let (app, id, seen) = from_before(order).await;
    let check = app.check(json!({ "requests": [id], "signed_out": true }));
    assert_eq!(check.await.rows[0].owner.as_deref(), Some("ada"));
    let new = token(301);
    assert_eq!(*seen.lock().unwrap(), [new.clone(), String::new(), new]);
}

/// A shop where the sign-in of ada has ended, a request with it, and a newer one that
/// nothing takes by itself, as it has one more cookie. Then what a check says.
pub(super) async fn with_a_newer_one() -> (App, Uuid, String) {
    let (app, _) = renewing(0, |_| StatusCode::UNAUTHORIZED.into_response()).await;
    let old = [("cookie", &*token(1))];
    let id = app.walk("/orders/1001?q=shoe", &old).await;
    let now = token(Utc::now().timestamp() as u32);
    let now = format!("{now}; pg_sid=5c6b7a8d9e0f1a2b3c4d5e6f");
    let newer = app.walk("/", &[("cookie", &now)]).await;
    let number = app.session.store.get(newer).await.unwrap().sequence;
    let says = format!(
        "Looks signed out. HTTP has a newer sign-in in #{number}: if it is ada's, update ada"
    );
    (app, id, says)
}

#[tokio::test]
async fn a_check_that_ends_signed_out_names_the_newer_sign_in() {
    let (app, id, says) = with_a_newer_one().await;
    let ask = || app.check(json!({ "requests": [id], "signed_out": true }));
    assert_eq!(ask().await.rows[0].not_judged.as_ref(), Some(&says));
    // Update does what it says.
    let sign_ins = &app.state.sign_ins;
    let updated = sign_ins.update("ada", None, &app.session.store).await;
    let taken = updated.unwrap().hosts[0].request;
    assert!(says.contains(&format!("#{taken}:")), "{says} {taken}");
    assert_eq!(ask().await.rows[0].not_judged.as_deref(), Some(SIGNED_OUT));
    // One that has ended too is no help.
    let ended = format!("{}; pg_sid=6d7c8b9a0f1e2d3c4b5a6f7e", token(301));
    app.walk("/", &[("cookie", &ended)]).await;
    assert_eq!(ask().await.rows[0].not_judged.as_deref(), Some(SIGNED_OUT));
}

#[tokio::test]
async fn the_owner_is_asked_with_the_token_that_the_browser_has_by_now() {
    let order = |_: &str| Json(json!({ "id": 1001, "street": "1 Main Street" })).into_response();
    let (app, seen) = renewing(1, order).await;
    let id = app.walk("/orders/1001", &[("cookie", &token(1))]).await;
    app.check(json!({ "requests": [id], "signed_out": true }))
        .await;
    assert_eq!(*seen.lock().unwrap(), [token(1), String::new(), token(301)]);
}

// Several endpoints are asked at the same time, and wait for each other.
#[tokio::test]
async fn a_request_that_waits_its_turn_gets_the_token_of_then() {
    let order = |_: &str| Json(json!({ "id": 1001, "street": "1 Main Street" })).into_response();
    let (app, seen) = renewing(1, order).await;
    let mut ids = Vec::new();
    for path in ["/orders/1001", "/invoices/1001"] {
        ids.push(app.walk(path, &[("cookie", &token(1))]).await);
    }
    let delay = json!({ "min_ms": 300, "max_ms": 300 });
    app.check(json!({ "requests": ids, "signed_out": true, "delay": delay }))
        .await;
    let mut seen = seen.lock().unwrap().clone();
    seen.retain(|it| !it.is_empty());
    let new = token(301);
    assert_eq!(seen, [token(1), new.clone(), new.clone(), new]);
}

// Nothing in a session cookie tells whose it is, so only the person can say so.
#[tokio::test]
async fn a_check_goes_on_with_what_the_person_updated_and_with_nobody_else() {
    let (old, new) = ("sid=3f9a8b7c6d5e4f3a2b1c", "sid=9c8b7a6f5e4d3c2b1a0f");
    for is_update in [true, false] {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let shared = Arc::new(tokio::sync::OnceCell::<Arc<App>>::new());
        let done = Arc::new(tokio::sync::OnceCell::new());
        let (cookies, waits) = (Arc::clone(&seen), Arc::clone(&shared));
        let router = axum::Router::new().fallback(move |headers: HeaderMap| {
            let cookie = headers.get("cookie").map(|it| it.to_str().unwrap());
            let cookie = cookie.unwrap_or_default().to_string();
            cookies.lock().unwrap().push(cookie);
            let (waits, done) = (Arc::clone(&waits), Arc::clone(&done));
            async move {
                // The first ones wait for it, so what comes later is after it.
                let app = waits.get().unwrap();
                done.get_or_init(|| async {
                    if is_update {
                        app.walk("/", &[("cookie", new)]).await;
                        let (sign_ins, store) = (&app.state.sign_ins, &app.session.store);
                        sign_ins.update("ada", None, store).await.unwrap();
                    } else {
                        app.save("ada", new).await;
                    }
                })
                .await;
                Json(json!({ "id": 1001, "street": "1 Main Street" }))
            }
        });
        let app = Arc::new(App::with(router).await);
        assert!(shared.set(Arc::clone(&app)).is_ok());
        app.save("ada", old).await;
        let mut ids = Vec::new();
        for at in 0..6 {
            let path = format!("/orders/{at}/{}", ["a", "b", "c", "d", "e", "f"][at]);
            ids.push(app.walk(&path, &[("cookie", old)]).await);
        }
        app.check(json!({ "requests": ids, "signed_out": true }))
            .await;
        let mut seen = seen.lock().unwrap().split_off(AT_ONCE);
        seen.retain(|it| !it.is_empty());
        let expected = if is_update { new } else { old };
        assert!(seen.len() >= 6, "{seen:?}");
        assert!(seen.iter().all(|it| it == expected), "{is_update} {seen:?}");
    }
}

// The column has the name that was asked for, whoever has that name by now.
#[tokio::test]
async fn an_account_is_asked_as_who_it_was_when_the_check_began() {
    let eve = "sid=5e6f7a8b9c0d1e2f3a4b";
    for is_renamed in [true, false] {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let shared = Arc::new(tokio::sync::OnceCell::<Arc<App>>::new());
        let (cookies, waits) = (Arc::clone(&seen), Arc::clone(&shared));
        let router = axum::Router::new().fallback(move |headers: HeaderMap| {
            let cookie = headers.get("cookie").map(|it| it.to_str().unwrap());
            let is_first = {
                let mut cookies = cookies.lock().unwrap();
                cookies.push(cookie.unwrap_or_default().to_string());
                cookies.len() == 1
            };
            let waits = Arc::clone(&waits);
            async move {
                let app = waits.get().unwrap();
                if is_first && is_renamed {
                    app.state.sign_ins.rename("bob", "robert").await.unwrap();
                }
                if is_first {
                    app.save("bob", eve).await;
                }
                Json(json!({ "id": 1001, "street": "1 Main Street" }))
            }
        });
        let app = Arc::new(App::with(router).await);
        assert!(shared.set(Arc::clone(&app)).is_ok());
        app.save("ada", ADA).await;
        app.save("bob", BOB).await;
        let id = app.walk("/orders/1001", &[("cookie", ADA)]).await;
        let check = app.check(json!({ "requests": [id], "as": ["bob"] })).await;
        let bob = &check.rows[0].accounts["bob"];
        let why = "bob was saved again or removed".to_string();
        let expected = match is_renamed {
            true => (vec![ADA, BOB, ADA], (Some(Verdict::Same), None)),
            false => (vec![ADA, ADA], (Some(Verdict::Unclear), Some(why))),
        };
        assert_eq!(*seen.lock().unwrap(), expected.0);
        assert_eq!((bob.verdict, bob.why.clone()), expected.1);
    }
}

fn verdicts(check: &AccessCheck) -> Vec<(&str, Option<Verdict>, Option<Verdict>, bool)> {
    let rows = check.rows.iter().map(|row| {
        let of = |it: Option<&AccessAnswer>| it.and_then(|it| it.verdict);
        let nobody = of(row.signed_out.as_ref());
        (
            &*row.path,
            of(row.accounts.get("bob")),
            nobody,
            row.stands_out,
        )
    });
    rows.collect()
}

#[tokio::test]
async fn the_answers_that_others_get_too_stand_out() {
    use Verdict::*;
    let app = App::new().await;
    app.save("ada", ADA).await;
    app.save("bob", BOB).await;
    let mut ids = Vec::new();
    let paths = [
        "/orders/1001",
        "/invoices/7",
        "/export/7",
        "/me",
        "/news",
        "/stats",
        "/notes/7",
        "/soft/7",
        "/stories/7",
        "/receipts/7",
        "/bills/7",
        "/busy/7",
    ];
    for path in paths {
        ids.push(
            app.walk(path, &[("cookie", ADA), ("if-none-match", "\"1\"")])
                .await,
        );
    }
    let check = app
        .check(json!({ "requests": ids, "as": ["bob"], "signed_out": true }))
        .await;
    let expected = vec![
        ("/invoices/7", Some(Same), Some(Refused), true),
        ("/stats", Some(Same), Some(Refused), true),
        ("/soft/7", Some(Same), Some(Different), true),
        ("/receipts/7", Some(Same), Some(Different), true),
        ("/bills/7", Some(Same), Some(Unclear), true),
        ("/orders/1001", Some(Refused), Some(Refused), false),
        ("/export/7", Some(Same), Some(Same), false),
        ("/me", Some(Different), Some(Refused), false),
        ("/news", Some(Same), Some(Same), false),
        ("/notes/7", Some(Different), Some(Refused), false),
        ("/stories/7", Some(Same), Some(Unclear), false),
        ("/busy/7", Some(Same), Some(Unclear), false),
    ];
    assert_eq!(verdicts(&check), expected);
    let summary = &check.summary;
    assert_eq!((summary.endpoints, summary.stand_out), (12, 5));
    assert_eq!((summary.planned, summary.sent), (48, 48));
    assert!(!summary.stopped && summary.ended.is_empty());
    assert!(check
        .rows
        .iter()
        .all(|row| row.owner.as_deref() == Some("ada")));

    // Each went out as who it says, and is no sign that the site has its path.
    let sent = app.sent().await;
    let count = |cookie: Option<&str>| {
        let with: Vec<_> = cookie
            .iter()
            .map(|it| ("cookie".to_string(), it.to_string()))
            .collect();
        sent.iter().filter(|(_, sent)| *sent == with).count()
    };
    assert_eq!(
        (count(Some(ADA)), count(Some(BOB)), count(None)),
        (24, 12, 12)
    );
    assert!(sent
        .iter()
        .all(|(it, _)| it.is_a_guess() && it.is_sent_by_sniper()));
    let conditional = |it: &TransactionRecord| it.request.header_value("if-none-match").is_some();
    assert!(!sent.iter().any(|(it, _)| conditional(it)));
    let given = &check.rows[0].accounts["bob"];
    let given =
        |it: &TransactionRecord| Some(it.id) == given.request && Some(it.sequence) == given.number;
    assert!(sent.iter().any(|(it, with)| given(it) && with[0].1 == BOB));

    // Its own rows do not stand for an endpoint when it is run again.
    let all: Vec<_> = app.session.store.list(&Default::default()).await;
    let all: Vec<_> = all.iter().map(|it| it.id).collect();
    let plan = Plan::of(&app.session, &app.state.sign_ins, &all).await;
    for endpoint in &plan.endpoints {
        let record = app.session.store.get(endpoint.request).await.unwrap();
        assert!(!record.is_sent_by_sniper(), "{}", record.path);
    }
}

#[tokio::test]
async fn each_operation_of_graphql_is_asked_as_the_others() {
    use Verdict::*;
    let app = App::new().await;
    app.save("ada", ADA).await;
    app.save("bob", BOB).await;
    let query = |name: &str, id: u32| {
        let text = format!("query {name}($id: ID!) {{ order(id: $id) {{ id }} }}");
        json!({ "query": text, "variables": { "id": id } })
    };
    let mut ids = Vec::new();
    for (name, id) in [
        ("GetOrder", 1000),
        ("GetOrder", 1001),
        ("GetInvoice", 7),
        ("Broken", 1),
    ] {
        ids.push(app.ask_graphql(query(name, id), &[("cookie", ADA)]).await);
    }
    let hash = json!({ "extensions": { "persistedQuery": { "sha256Hash": "9f86d0818" } } });
    for asks in [
        json!({ "query": "mutation PayOrder { pay }" }),
        json!([query("GetOrder", 1001), { "query": "mutation PayOrder { pay }" }]),
        hash,
    ] {
        ids.push(app.ask_graphql(asks, &[("cookie", ADA)]).await);
    }
    let body = json!({ "requests": ids, "as": ["bob"], "signed_out": true });
    let check = app.check(body).await;
    let rows = check.rows.iter().map(|row| {
        let bob = row.accounts.get("bob");
        let why = bob
            .and_then(|it| it.why.as_deref())
            .or(row.not_judged.as_deref());
        (
            row.operation.as_deref().unwrap(),
            bob.and_then(|it| it.verdict),
            why,
            row.stands_out,
        )
    });
    let rows: Vec<_> = rows.collect();
    let expected = [
        ("query GetInvoice", Some(Same), None, true),
        (
            "query GetOrder",
            Some(Refused),
            Some("This is not your order"),
            false,
        ),
        // Two equal errors are not the same data.
        ("query Broken", None, Some("The owner gets an error"), false),
    ];
    assert_eq!(rows, expected);
    let nobody = check.rows[1].signed_out.as_ref().unwrap();
    assert_eq!(
        (nobody.verdict, nobody.why.as_deref()),
        (Some(Refused), Some("Sign in first"))
    );
    let left_out = [
        (LeftOut::Duplicate, 1),
        (LeftOut::Mutation, 2),
        (LeftOut::NoText, 1),
    ];
    assert_eq!(check.summary.left_out, BTreeMap::from(left_out));
    // The owner twice and each of the others once, and nothing but queries.
    let sent = app.sent().await;
    assert_eq!(sent.len(), 9);
    assert!(sent
        .iter()
        .all(|(it, _)| it.graphql.as_ref().unwrap().does == crate::graphql::Kind::Query));

    // An older version reads this file too, and knows no such reason.
    let kept = json!(app.session.access.snapshot());
    assert_eq!(
        kept[0]["left_out"],
        json!({ "duplicate": 1, "mutation": 2, "method": 1 })
    );
}

#[tokio::test]
async fn an_account_is_asked_with_its_own_token_or_nothing_is_said_of_its_refusal() {
    let app = App::new().await;
    app.save("ada", ADA).await;
    app.save("bob", BOB).await;
    let asks = json!({ "query": "query GetInvoice { invoice { id } }" });
    let owners = [("cookie", ADA), ("x-csrf-token", ADAS_TOKEN)];
    let id = app.ask_graphql(asks, &owners).await;
    let body = json!({ "requests": [id], "as": ["bob"] });
    let check = app.check(body.clone()).await;
    let bob = &check.rows[0].accounts["bob"];
    let why = (bob.verdict, bob.status, bob.why.as_deref());
    assert_eq!(why, (Some(Verdict::Unclear), Some(403), Some(OWNERS_TOKEN)));

    app.walk("/me", &[("cookie", BOB), ("x-csrf-token", BOBS_TOKEN)])
        .await;
    let check = app.check(body).await;
    assert_eq!(check.rows[0].accounts["bob"].verdict, Some(Verdict::Same));
}

#[tokio::test]
async fn the_request_of_one_account_does_not_stand_for_that_of_another() {
    let app = App::new().await;
    app.save("bob", BOB).await;
    let ids = [
        app.walk("/orders/1001", &[("cookie", ADA)]).await,
        // Bob signed in later, and saw his own.
        app.walk("/orders/2002", &[("cookie", BOB)]).await,
        app.walk("/orders/2003", &[("cookie", BOB)]).await,
    ];
    let check = app.check(json!({ "requests": ids, "as": ["bob"], "signed_out": true }));
    let check = check.await;
    assert_eq!(
        check.summary.left_out,
        BTreeMap::from([(LeftOut::Duplicate, 1)])
    );
    let row = check.rows.iter().find(|row| row.path == "/orders/1001");
    let row = row.expect("the request of ada");
    assert_eq!(row.owner, None);
    assert_eq!(row.accounts["bob"].verdict, Some(Verdict::Refused));
}

#[tokio::test]
async fn nothing_goes_out_before_it_is_asked_for() {
    let app = App::new().await;
    app.save("bob", BOB).await;
    let mut ids = vec![
        app.walk("/orders/1001", &[("cookie", ADA)]).await,
        app.walk("/orders/1002", &[("cookie", ADA)]).await,
        app.walk("/logout", &[("cookie", ADA)]).await,
        app.walk("/news", &[]).await,
        Uuid::new_v4(),
    ];
    let preview = app.ask(json!({ "requests": ids, "signed_out": true, "preview": true }));
    let preview: AccessPreview = serde_json::from_value(preview.await.unwrap()).unwrap();
    assert_eq!(
        (preview.chosen, preview.endpoints, preview.planned),
        (5, 1, 3)
    );
    // One that could be asked for too.
    assert_eq!(preview.accounts, ["bob"]);
    assert_eq!(preview.hosts, [format!("http://{}", app.shop)]);
    let left_out = [
        (LeftOut::Duplicate, 1),
        (LeftOut::SignsOut, 1),
        (LeftOut::NoSignIn, 1),
        (LeftOut::Gone, 1),
    ];
    assert_eq!(preview.left_out, BTreeMap::from(left_out));

    let why = |answer: Result<Value, ApiError>| answer.unwrap_err();
    let bad = StatusCode::BAD_REQUEST;
    let none = app.ask(json!({ "requests": ids, "as": [] })).await;
    assert_eq!(
        why(none),
        (bad, "Choose an account, or signed out.".to_string())
    );
    let eve = app.ask(json!({ "requests": ids, "as": ["eve"] })).await;
    assert_eq!(
        why(eve),
        (bad, "There is no sign-in with the name eve.".to_string())
    );
    let nothing = ids.split_off(2);
    let nothing = app
        .ask(json!({ "requests": nothing, "signed_out": true }))
        .await;
    let (status, text) = why(nothing);
    assert_eq!(status, bad);
    assert!(
        text.starts_with("There is nothing to check: left out "),
        "{text}"
    );
    // By its number too, which is the first after the one that was saved.
    let by_number = json!({ "requests": ["#2"], "signed_out": true, "preview": true });
    assert_eq!(app.ask(by_number).await.unwrap()["endpoints"], 1);
    let gone = app
        .ask(json!({ "requests": ["999"], "signed_out": true }))
        .await;
    assert_eq!(
        why(gone),
        (bad, "History does not have request 999.".to_string())
    );
    assert!(app.sent().await.is_empty() && app.session.access.list().is_empty());
}

// A check of a host leaves out what Sniper guessed. Whoever points at one of
// them asks for it.
#[tokio::test]
async fn a_guess_that_is_chosen_by_itself_goes_out() {
    let app = App::new().await;
    let seen = app.walk("/orders/1001", &[("cookie", ADA)]).await;
    let mut guess = app.session.store.get(seen).await.unwrap();
    (guess.id, guess.path, guess.status) = (Uuid::new_v4(), "/admin/users".into(), Some(403));
    guess.notes = vec![crate::model::ACCESS_NOTE.to_string()];
    let id = guess.id;
    app.session.store.insert(guess).await;
    let guessed = BTreeMap::from([(LeftOut::Guess, 1)]);
    for (requests, path, left_out) in [
        (vec![seen, id], "/orders/1001", guessed),
        (vec![id], "/admin/users", BTreeMap::new()),
    ] {
        let asked = json!({ "requests": requests, "signed_out": true });
        let check = app.check(asked).await;
        assert_eq!(check.summary.left_out, left_out);
        let paths: Vec<_> = check.rows.iter().map(|row| &*row.path).collect();
        assert_eq!(paths, [path]);
    }
}

#[tokio::test]
async fn nothing_goes_out_where_nobody_else_is_asked() {
    let app = App::new().await;
    app.save("ada", ADA).await;
    app.save("bob", BOB).await;
    let here = app.walk("/me", &[("cookie", ADA)]).await;
    // Bob is saved for no other host.
    let mut elsewhere = app.session.store.get(here).await.unwrap();
    elsewhere.id = Uuid::new_v4();
    elsewhere.host = "other.example.com".to_string();
    let ids = [here, elsewhere.id];
    app.session.store.insert(elsewhere).await;
    let count = |body: Value| {
        let mut body = body;
        body["requests"] = json!(ids);
        body["preview"] = json!(true);
        app.ask(body)
    };
    let bob = count(json!({ "as": ["bob"] })).await.unwrap();
    let left_out = json!({ "no_other_account": 1 });
    assert_eq!((&bob["planned"], &bob["left_out"]), (&json!(3), &left_out));
    let hosts = json!([format!("http://{}", app.shop)]);
    assert_eq!(bob["hosts"], hosts);
    // Signed out is somebody else everywhere, and the dialog has not asked yet.
    let both = count(json!({ "as": ["bob"], "signed_out": true }))
        .await
        .unwrap();
    assert_eq!(
        (&both["endpoints"], &both["planned"]),
        (&json!(2), &json!(7))
    );
    let nobody = count(json!({})).await.unwrap();
    assert_eq!(nobody["endpoints"], 2);
    // The one whose requests they are.
    let (status, why) = count(json!({ "as": ["ada"] })).await.unwrap_err();
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        why,
        "There is nothing to check: left out 2 without another account."
    );
}

#[tokio::test]
async fn an_owner_who_gets_nothing_is_no_measure() {
    let app = App::new().await;
    app.save("bob", BOB).await;
    let old = [("cookie", "sid=0a1b2c3d4e5f6a7b8c9d"), ("x-old", "1")];
    let ids = [
        app.walk("/invoices/7", &old).await,
        app.walk("/slow", &[("cookie", ADA)]).await,
        app.walk("/gone", &[("cookie", ADA)]).await,
    ];
    let check = app.check(json!({ "requests": ids, "as": ["bob"], "signed_out": true }));
    let check = check.await;
    let why = |at: usize| check.rows[at].not_judged.as_deref().unwrap();
    assert_eq!(why(0), "Looks signed out");
    assert_eq!(why(2), "The owner gets 404");
    assert!(why(1).to_lowercase().contains("timed out"), "{}", why(1));
    // Nobody else is asked then.
    assert_eq!((check.summary.sent, check.summary.failed), (2, 1));
    let log = app.session.event_log.list(Some(1)).await;
    assert_eq!(
        log[0].message,
        "2 of 3 requests sent, 1 failed, 0 of 3 endpoints stand out, 3 not judged"
    );
    assert_eq!(check.summary.stand_out, 0);
    assert!(check
        .rows
        .iter()
        .all(|row| row.accounts.is_empty() && row.signed_out.is_none()));
}

#[tokio::test]
async fn an_account_that_is_signed_out_is_named() {
    let app = App::new().await;
    app.save("bob", "sid=0a1b2c3d4e5f6a7b8c9d").await;
    let ids = [
        app.walk("/invoices/7", &[("cookie", ADA)]).await,
        app.walk("/me", &[("cookie", ADA)]).await,
        // Whoever asks is given this one.
        app.walk("/news", &[("cookie", ADA)]).await,
        app.walk("/soft/7", &[("cookie", ADA)]).await,
        app.walk("/stories/7", &[("cookie", ADA)]).await,
    ];
    for signed_out in [false, true] {
        let asked = match signed_out {
            true => &ids[..],
            false => &ids[..3],
        };
        let check =
            app.check(json!({ "requests": asked, "as": ["bob"], "signed_out": signed_out }));
        let check = check.await;
        assert_eq!(check.summary.ended, ["bob"], "{signed_out}");
        let row = check.rows.iter().find(|row| row.path == "/invoices/7");
        let row = row.unwrap();
        assert_eq!(row.accounts["bob"].verdict, Some(Verdict::Refused));
        assert_eq!(row.signed_out.is_some(), signed_out);
    }
}

/// A colleague is given nearly all of a workspace, and the two rows that somebody of
/// another one is given stood between 31.
#[test]
fn what_an_account_is_seldom_given_comes_first() {
    let id = Uuid::new_v4;
    let rows = |accounts: &[&str], rows: &[(u64, &[&str])]| {
        let mut check: AccessCheck = serde_json::from_value(json!({
            "id": id(), "started_at": Utc::now(), "running": true, "stopped": false,
            "accounts": accounts, "signed_out": true, "chosen": 9, "left_out": {},
            "endpoints": 9, "planned": 9, "sent": 9, "stand_out": 0, "ended": [], "rows": [],
        }))
        .unwrap();
        for (number, given) in rows {
            let answer = |is_given: bool| {
                let verdict = if is_given { "same" } else { "refused" };
                json!({ "verdict": verdict, "status": 200, "response_bytes": 9 })
            };
            // A page that signed out gives too: everybody has it, and it stands out nowhere.
            let is_public = given.contains(&"nobody");
            let its = accounts.iter().map(|it| {
                let is_given = is_public || given.contains(it);
                (it.to_string(), answer(is_given))
            });
            let mut row = json!({
                "method": "GET", "host": "http://shop.example.com", "path": "/", "request": id(),
                "number": number, "stands_out": !is_public && !given.is_empty(),
                "accounts": its.collect::<serde_json::Map<_, _>>(),
                "signed_out": answer(is_public),
            });
            if given.contains(&"cache") {
                row["cache"] = answer(true);
            }
            check.add(serde_json::from_value(row).unwrap());
        }
        check.rows.iter().map(|it| it.number).collect::<Vec<_>>()
    };
    let all: &[(u64, &[&str])] = &[
        (1, &["omar"]),
        (2, &["nobody"]),
        (3, &["omar"]),
        (4, &["omar", "eve"]),
        (5, &[]),
        (6, &["nobody"]),
        (7, &["omar"]),
        (8, &["eve"]),
    ];
    assert_eq!(rows(&["omar", "eve"], all), [4, 8, 1, 3, 7, 2, 5, 6]);
    // One account says nothing of how often others are given the same.
    let one = all
        .iter()
        .map(|(number, its)| (*number, &its[..its.len().min(1)]));
    let one: Vec<_> = one.filter(|(_, its)| its != &["eve"]).collect();
    assert_eq!(rows(&["omar"], &one), [1, 3, 4, 7, 2, 5, 6]);
    // What a cache gives to anybody is given by itself.
    let cached = [&one[..], &[(9, &["cache"][..])]].concat();
    assert_eq!(rows(&["omar"], &cached), [9, 1, 3, 4, 7, 2, 5, 6]);
}

#[tokio::test]
async fn an_account_that_one_page_turns_away_is_not_signed_out() {
    let app = App::new().await;
    app.save("bob", BOB).await;
    let ids = [
        app.walk("/vault/7", &[("cookie", ADA)]).await,
        app.walk("/news", &[("cookie", ADA)]).await,
        app.walk("/me", &[("cookie", ADA)]).await,
    ];
    for signed_out in [false, true] {
        let check = app.check(json!({ "requests": ids, "as": ["bob"], "signed_out": signed_out }));
        assert!(check.await.summary.ended.is_empty(), "{signed_out}");
    }
}

#[tokio::test]
async fn a_rule_that_changes_the_sign_in_says_nothing_of_the_account() {
    let app = App::new().await;
    app.save("bob", BOB).await;
    let rule = json!({
        "id": Uuid::new_v4(), "enabled": true, "description": "", "scope": "request",
        "target": "header_value", "search": BOB, "replace": ADA, "regex": false,
        "case_sensitive": true,
    });
    let rules = vec![serde_json::from_value(rule).unwrap()];
    app.session.match_replace.replace_all(rules).await;
    let id = app.walk("/orders/1001", &[("cookie", ADA)]).await;
    let check = app.check(json!({ "requests": [id], "as": ["bob"] })).await;
    let answer = &check.rows[0].accounts["bob"];
    assert_eq!(answer.verdict, Some(Verdict::Unclear));
    assert_eq!(
        answer.why.as_deref(),
        Some("A Replace rule changed the sign-in")
    );
    assert!(!check.rows[0].stands_out);
}

#[tokio::test]
async fn a_rule_that_changes_the_host_sends_no_sign_in_there() {
    let app = App::new().await;
    app.save("bob", BOB).await;
    let shop = app.shop.to_string();
    let id = app
        .walk("/invoices/7", &[("host", &shop), ("cookie", ADA)])
        .await;
    let rule = json!({
        "id": Uuid::new_v4(), "enabled": true, "description": "", "scope": "request",
        "target": "header_value", "search": "127.0.0.1", "replace": "localhost", "regex": false,
        "case_sensitive": true,
    });
    let rules = vec![serde_json::from_value(rule).unwrap()];
    app.session.match_replace.replace_all(rules).await;
    let check = app.check(json!({ "requests": [id], "as": ["bob"], "signed_out": true }));
    let check = check.await;
    let why = check.rows[0].not_judged.as_deref().unwrap_or_default();
    assert!(why.contains("would change the host"), "{why:?}");
    assert_eq!(check.summary.sent, 0);
    assert!(app.sent().await.is_empty());
}

#[tokio::test]
async fn a_stop_leaves_what_is_done() {
    let app = App::new().await;
    let mut ids = vec![app.walk("/news", &[("cookie", ADA)]).await];
    for path in ["/slow", "/slow/a", "/slow/b"] {
        ids.push(app.walk(path, &[("cookie", ADA)]).await);
    }
    let delay = json!({ "min_ms": 100, "max_ms": 100 });
    let body = json!({ "requests": ids, "signed_out": true, "delay": delay });
    let started = app.ask(body.clone()).await.unwrap();
    let id: Uuid = started["id"].as_str().unwrap().parse().unwrap();
    assert!(app.session.access.is_running());
    assert_eq!(app.session.activity().await.0, ["access"]);
    let (status, _) = app.ask(body).await.unwrap_err();
    assert_eq!(status, StatusCode::CONFLICT);
    while app.session.access.get(id).unwrap().rows.is_empty() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let state = State(Arc::clone(&app.state));
    let session_id = app.session.id();
    let stopped = stop(state, Path(id), Json(SessionQuery { session_id })).await;
    let stopped = stopped.unwrap().0;
    assert!(stopped.summary.stopped && !stopped.summary.running);
    assert_eq!(stopped.rows.len(), 1, "{:?}", stopped.rows);
    assert!(!app.session.access.is_running() && !app.session.access.stop(None).await);
    // The one that was out then has a row in History too.
    let deadline = Instant::now() + Duration::from_secs(30);
    while !app.sent().await.iter().any(|(it, _)| it.path == "/slow") {
        assert!(Instant::now() < deadline, "no row for /slow");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(stopped.summary.sent, app.sent().await.len());
    let log = app.session.event_log.list(Some(1)).await;
    assert_eq!(
        (&*log[0].source, &*log[0].title),
        ("access", "Access check stopped")
    );
}

#[tokio::test]
async fn a_restart_keeps_the_checks_and_sends_nothing() {
    let app = App::new().await;
    let id = app.walk("/news", &[("cookie", ADA)]).await;
    let check = app
        .check(json!({ "requests": [id], "signed_out": true }))
        .await;
    let mut kept = app.session.access.snapshot();
    let mut running = check.clone();
    running.summary.id = Uuid::new_v4();
    running.summary.running = true;
    running.summary.finished_at = None;
    kept.push(running);
    let kept: Vec<AccessCheck> = serde_json::from_value(json!(kept)).unwrap();
    let store = AccessStore::from_snapshot(kept);
    let list = store.list();
    assert!(list[0].stopped && !list[0].running && list[0].finished_at.is_some());
    assert!(!list[1].stopped);
    assert_eq!(json!(store.get(list[1].id)), json!(Some(check)));
}

// Each save writes the rows of every check of the session again.
#[tokio::test]
async fn rows_that_come_fast_do_not_each_ask_for_a_save() {
    let app = App::new().await;
    let mut ids = Vec::new();
    for at in 0..30 {
        ids.push(app.walk(&format!("/{at}x"), &[("cookie", ADA)]).await);
    }
    let delay = json!({ "min_ms": 100, "max_ms": 100 });
    let body = json!({ "requests": ids, "signed_out": true, "delay": delay });
    app.ask(body).await.unwrap();
    let kept = app.session.storage_dir().join("state.json");
    let read = || {
        let state: Value = serde_json::from_slice(&std::fs::read(&kept).ok()?).ok()?;
        Some(state["access_checks"][0]["rows"].as_array()?.len())
    };
    let mut saved = Vec::new();
    while app.session.access.is_running() {
        saved.extend(read().filter(|rows| *rows > 0));
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    saved.dedup();
    assert!(saved.len() <= 1, "{saved:?}");
    while app.session.state_persist_pending() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(read(), Some(30));
}

#[tokio::test]
async fn old_checks_go_when_the_rows_are_too_many() {
    let app = App::new().await;
    let id = app.walk("/news", &[("cookie", ADA)]).await;
    let body = json!({ "requests": [id], "signed_out": true });
    let one = app.check(body.clone()).await;
    let with = |rows: usize| {
        let mut check = one.clone();
        check.summary.id = Uuid::new_v4();
        check.rows = vec![check.rows[0].clone(); rows];
        check
    };
    let old = vec![with(10), with(MOST_ROWS - 100), with(99)];
    let ids: Vec<_> = old.iter().map(|it| it.summary.id).collect();
    *app.session.access.checks.lock().unwrap() = old;
    let new = app.check(body).await.summary.id;
    let list: Vec<_> = app.session.access.list().iter().map(|it| it.id).collect();
    assert_eq!(list, [new, ids[2], ids[1]]);
}

#[tokio::test]
async fn scope_holds_for_what_is_sent() {
    let app = App::new().await;
    let id = app.walk("/news", &[("cookie", ADA)]).await;
    let scope = RuntimeSettingsUpdate {
        scope_patterns: Some(vec!["shop.example.com".to_string()]),
        ..Default::default()
    };
    app.session.runtime.update(scope).await.unwrap();
    let (_, why) = app
        .ask(json!({ "requests": [id], "signed_out": true }))
        .await
        .unwrap_err();
    assert_eq!(why, "There is nothing to check: left out 1 outside Scope.");
}

#[test]
fn a_refusal_in_a_sentence_ends_once() {
    let refusal = "a.example.com is out of scope. Sniper blocked the request.";
    assert_eq!(
        with_why("Not sent", refusal),
        format!("Not sent: {refusal}")
    );
    assert_eq!(
        with_why("Stopped", "it timed out"),
        "Stopped: it timed out."
    );
}
