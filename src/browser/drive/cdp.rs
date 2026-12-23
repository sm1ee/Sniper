//! Chrome, Edge, Brave and Chromium, through the DevTools port that Sniper had
//! them open.

use std::{collections::HashSet, time::Duration};

use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::{
    net::TcpStream,
    time::{sleep, timeout_at, Instant},
};
use tokio_tungstenite::{
    client_async_with_config,
    tungstenite::{protocol::WebSocketConfig, Error, Message},
    WebSocketStream,
};

use super::{
    dialog_note, leads_away, may_read, origin, tree, went_on, Drive, Outcome, Page, Round, Step,
    Tab, A_FILE, CHANGED, FROM_A_FORM, IN_A_FRAME, NOT_KEPT, NOT_READ, NOT_THEIRS, NO_TAB, SLOW,
};

/// How long the page has for one call.
const CALL: Duration = Duration::from_secs(15);
/// How long a page may take to become quiet after a step.
const QUIET: Duration = Duration::from_secs(10);
/// How long a text that is waited for may take.
const SHOWN: Duration = Duration::from_secs(15);
/// The tree of a large page is one message.
const MESSAGE: usize = 64 << 20;

const GONE: &str = "The tab is gone.";
const TOO_LARGE: &str = "This page is too large to be read here.";
const NO_ANSWER: &str = "The browser does not answer.";
const NOT_COME: &str =
    "The page has not come yet: the site is slow, or Intercept holds its request. Read the page \
     again later.";
const NO_ANSWER_YET: &str =
    "A request of the page has no answer yet: the site is slow, or Intercept holds it. Do not \
     repeat the step. Read the page again later.";

pub async fn go(endpoint: &str, drive: &mut Drive, round: Round<'_>) -> Result<Outcome, String> {
    let browser = Browser::at(endpoint)?;
    let tabs = browser.tabs().await?;
    let there = |id: &String| tabs.iter().any(|tab| tab.id == *id);
    drive.own.retain(there);
    drive.tab = drive.tab.take().filter(there);
    drive.before = drive.before.take().filter(there);
    if round.opened {
        // The empty tab of the window that Sniper opened for the agent.
        let empty = |tab: &&Target| origin(&tab.url).is_none();
        if let Some(tab) = tabs.iter().find(empty) {
            drive.own.insert(tab.id.clone());
            drive.tab = Some(tab.id.clone());
        }
    }
    if let Some(number) = round.tab {
        drive.tab = Some(numbered(drive, &tabs, number)?);
    }
    if drive.tab.is_none() && !matches!(round.steps.first(), Some(Step::Goto { .. })) {
        drive.tab = tabs.first().map(|tab| tab.id.clone());
    }
    let mut driver = Driver {
        seen: tabs.into_iter().map(|tab| tab.id).collect(),
        uses: round.steps.iter().any(Step::uses),
        browser,
        drive,
        wire: None,
        left: false,
        acted: false,
        notes: Vec::new(),
    };
    let mut outcome = Outcome::default();
    for step in round.steps {
        if let Err(why) = driver.step(step, &round).await {
            outcome.failed = Some(driver.told(why));
            break;
        }
        outcome.done += 1;
        outcome.with_person = *step == Step::HandOver;
    }
    if let Some(wire) = &mut driver.wire {
        // What it was given for is done.
        wire.accept.clear();
    }
    driver.drive.page = match outcome.with_person {
        true => None,
        false => Some(match driver.read().await.map_err(|why| driver.told(why)) {
            Ok(page) => page,
            // What was done stays done, so it is told.
            Err(why) if outcome.done > 0 || outcome.failed.is_some() => {
                Page::not_shown(&why, driver.listed().await.unwrap_or_default())
            }
            Err(why) => return Err(why),
        }),
    };
    driver.take_notes();
    outcome.notes = driver.notes;
    Ok(outcome)
}

/// The tab that the last answer gave this number.
fn numbered(drive: &Drive, tabs: &[Target], number: usize) -> Result<String, String> {
    let tab = drive.page.as_ref().and_then(|page| page.tab(number));
    let Tab { id, .. } = tab.ok_or(format!("There is no tab {number} in the last answer."))?;
    match tabs.iter().any(|tab| tab.id == *id) {
        true => Ok(id.clone()),
        false => Err(format!("Tab {number} is closed.")),
    }
}

/// A tab in the browser's own list.
#[derive(Deserialize)]
struct Target {
    id: String,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    url: String,
}

struct Browser {
    client: reqwest::Client,
    /// `127.0.0.1` and the port. It is for nobody outside of here.
    address: String,
}

impl Browser {
    fn at(endpoint: &str) -> Result<Self, String> {
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(CALL)
            .build()
            .map_err(|_| NO_ANSWER)?;
        let address = endpoint.trim_start_matches("http://").to_string();
        Ok(Self { client, address })
    }

    async fn ask(&self, method: reqwest::Method, path: &str) -> Result<reqwest::Response, String> {
        let request = self
            .client
            .request(method, format!("http://{}{path}", self.address));
        // The error itself names the address.
        let answer = request.send().await.and_then(|it| it.error_for_status());
        answer.map_err(|_| NO_ANSWER.to_string())
    }

    /// The one the person used last comes first.
    async fn tabs(&self) -> Result<Vec<Target>, String> {
        let list = self.ask(reqwest::Method::GET, "/json/list").await?;
        let list: Vec<Target> = list.json().await.map_err(|_| NO_ANSWER)?;
        let pages = list.into_iter().filter(|target| target.kind == "page");
        Ok(pages.collect())
    }

    async fn new_tab(&self) -> Result<String, String> {
        let tab = self
            .ask(reqwest::Method::PUT, "/json/new?about:blank")
            .await?;
        let tab: Target = tab.json().await.map_err(|_| NO_ANSWER)?;
        Ok(tab.id)
    }

    async fn attach(&self, id: &str) -> Result<Wire, String> {
        let stream = TcpStream::connect(&self.address).await;
        let stream = stream.map_err(|_| NO_ANSWER)?;
        let mut limits = WebSocketConfig::default();
        limits.max_message_size = Some(MESSAGE);
        limits.max_frame_size = Some(MESSAGE);
        let url = format!("ws://{}/devtools/page/{id}", self.address);
        let opened = client_async_with_config(url, stream, Some(limits)).await;
        let (socket, _) = opened.map_err(|_| NO_ANSWER)?;
        Ok(Wire {
            socket,
            calls: 0,
            main: String::new(),
            accept: Vec::new(),
            acted: false,
            own: false,
            asks: false,
            wants_file: false,
            notes: Vec::new(),
            loading: HashSet::new(),
            opened_tab: false,
        })
    }
}

/// A connection to one tab.
struct Wire {
    socket: WebSocketStream<TcpStream>,
    calls: u64,
    /// The frame of the page itself.
    main: String,
    /// The sites whose dialogs are answered with OK.
    accept: Vec<String>,
    /// Whether the round has done something.
    acted: bool,
    /// Whether the agent opened the tab.
    own: bool,
    /// Whether a dialog is open that is left to the person.
    asks: bool,
    /// Whether the page has asked for a file.
    wants_file: bool,
    /// What its dialogs said.
    notes: Vec<String>,
    /// Requests that began since the step and are not answered yet.
    loading: HashSet<String>,
    opened_tab: bool,
}

impl Wire {
    async fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.call_within(CALL, method, params).await
    }

    async fn call_within(
        &mut self,
        limit: Duration,
        method: &str,
        params: Value,
    ) -> Result<Value, String> {
        let id = self.send(method, params).await?;
        let until = Instant::now() + limit;
        loop {
            let mut message = timeout_at(until, self.next()).await.map_err(|_| SLOW)??;
            if message["id"] != id {
                continue;
            }
            return match message["error"]["message"].as_str() {
                Some(error) => Err(tree::folded(error)),
                None => Ok(message["result"].take()),
            };
        }
    }

    async fn send(&mut self, method: &str, params: Value) -> Result<u64, String> {
        if self.asks {
            return Err(SLOW.to_string());
        }
        self.calls += 1;
        let call = json!({ "id": self.calls, "method": method, "params": params });
        let sent = self.socket.send(Message::text(call.to_string())).await;
        sent.map(|()| self.calls).map_err(|_| GONE.to_string())
    }

    /// The next message, once what it means for the round is done.
    async fn next(&mut self) -> Result<Value, String> {
        loop {
            let message = match self.socket.next().await {
                Some(Ok(Message::Text(text))) => text,
                Some(Ok(message)) if !message.is_close() => continue,
                Some(Err(Error::Capacity(_))) => return Err(TOO_LARGE.to_string()),
                _ => return Err(GONE.to_string()),
            };
            let message = serde_json::from_str(&message)
                .or_else(|_| serde_json::from_str::<Value>(&mended(&message)))
                .map_err(|_| "The page gave an answer that cannot be read.")?;
            let params = &message["params"];
            let request = || params["requestId"].as_str().unwrap_or_default().to_string();
            match message["method"].as_str() {
                Some("Page.javascriptDialogOpening") => self.dialog(params).await?,
                Some("Page.windowOpen") => self.opened_tab = true,
                Some("Page.fileChooserOpened") => self.wants_file = true,
                Some("Page.downloadWillBegin") => {
                    let name = params["suggestedFilename"].as_str().unwrap_or_default();
                    self.notes
                        .push(format!("A download began: “{}”.", tree::folded(name)));
                }
                Some("Network.requestWillBeSent") => match params["type"].as_str() {
                    // The page is left, and what it asked for with it. The end of a
                    // frame's own request may be told to that frame alone.
                    Some("Document") if params["frameId"] == *self.main => {
                        self.loading = HashSet::from([request()]);
                    }
                    Some("XHR" | "Fetch") => {
                        self.loading.insert(request());
                    }
                    _ => {}
                },
                Some("Network.loadingFinished" | "Network.loadingFailed") => {
                    self.loading.remove(&request());
                }
                Some("Inspector.targetCrashed") => return Err("The page crashed.".to_string()),
                _ => {}
            }
            return Ok(message);
        }
    }

    /// Answers a dialog at once: the page does nothing else until then. One that
    /// no step can have brought up is a question to the person.
    async fn dialog(&mut self, dialog: &Value) -> Result<(), String> {
        let said = tree::folded(dialog["message"].as_str().unwrap_or_default());
        let kind = dialog["type"].as_str().unwrap_or_default();
        if !(self.acted || (self.own && kind == "alert")) {
            self.asks = true;
            return Err(SLOW.to_string());
        }
        let site = origin(dialog["url"].as_str().unwrap_or_default());
        let allowed = site.is_some_and(|site| self.accept.contains(&site));
        let accept = allowed || matches!(kind, "alert" | "beforeunload");
        self.notes.push(dialog_note(kind, &said, accept));
        let mut answer = json!({ "accept": accept });
        if dialog["defaultPrompt"].is_string() {
            answer["promptText"] = dialog["defaultPrompt"].clone();
        }
        self.send("Page.handleJavaScriptDialog", answer).await?;
        Ok(())
    }

    /// Lets time go by, and answers what the page asks meanwhile.
    async fn pause(&mut self, time: Duration) -> Result<(), String> {
        let until = Instant::now() + time;
        while let Ok(message) = timeout_at(until, self.next()).await {
            message?;
        }
        Ok(())
    }

    /// Where the fixed functions below run: in the document of a frame, beside
    /// its own scripts. What those made of the functions of the DOM counts for
    /// nothing there.
    async fn world(&mut self, frame: &str) -> Result<Value, String> {
        let call = json!({ "frameId": frame, "worldName": "sniper" });
        let mut world = self.call("Page.createIsolatedWorld", call).await?;
        Ok(world["executionContextId"].take())
    }

    /// What a fixed expression comes to: its value, or the element that it is.
    /// Nothing that the agent wrote goes in it.
    async fn evaluate(&mut self, limit: Duration, expression: &str) -> Result<Value, String> {
        let world = self.world(&self.main.clone()).await?;
        let call = json!({
            "expression": expression, "contextId": world, "awaitPromise": true,
        });
        let mut answer = self.call_within(limit, "Runtime.evaluate", call).await?;
        Ok(answer["result"].take())
    }

    /// The element of a mark. It is to be had only in a world of its own frame.
    async fn element(&mut self, target: u64) -> Result<Value, String> {
        let mut why = String::new();
        for frame in self.own_frames().await? {
            let world = self.world(&frame).await?;
            let node = json!({ "backendNodeId": target, "executionContextId": world });
            match self.call("DOM.resolveNode", node).await {
                Ok(mut node) => return Ok(node["object"]["objectId"].take()),
                Err(error) if [SLOW, GONE].contains(&&*error) => return Err(error),
                Err(error) => why = error,
            }
        }
        Err(gone(target, why))
    }

    /// Runs one of the fixed functions below on the element of a mark, and gives
    /// the text it returns.
    async fn run(&mut self, target: u64, function: &str, given: Value) -> Result<String, String> {
        let answer = self.run_for(target, function, given, true).await?;
        let text = answer["value"].as_str();
        text.map(str::to_string)
            .ok_or(format!("@{target} cannot be used."))
    }

    /// The same for one that can also return an element.
    async fn run_for(
        &mut self,
        target: u64,
        function: &str,
        given: Value,
        by_value: bool,
    ) -> Result<Value, String> {
        let element = self.element(target).await?;
        let call = json!({
            "functionDeclaration": function,
            "objectId": element,
            "arguments": given.as_array().into_iter().flatten()
                .map(|value| json!({ "value": value })).collect::<Vec<_>>(),
            "returnByValue": by_value,
        });
        let mut answer = self.call("Runtime.callFunctionOn", call).await?;
        Ok(answer["result"].take())
    }

    /// The middle of what is on the screen of an element.
    async fn point(&mut self, target: u64) -> Result<(f64, f64), String> {
        let node = json!({ "backendNodeId": target });
        let shown = self.call("DOM.scrollIntoViewIfNeeded", node.clone()).await;
        shown.map_err(|error| gone(target, error))?;
        let quads = self.call("DOM.getContentQuads", node).await;
        let quads = quads.map_err(|error| gone(target, error))?;
        let mut quads = quads["quads"].as_array().into_iter().flatten();
        quads
            .find_map(middle)
            .ok_or(format!("@{target} has no place on the page."))
    }

    /// The frames of the page's own site, the page itself first.
    async fn own_frames(&mut self) -> Result<Vec<String>, String> {
        let tree = self.call("Page.getFrameTree", json!({})).await?;
        let frames = shown_frames(&tree["frameTree"]).into_iter();
        Ok(frames.map(|(id, _)| id).collect())
    }

    /// The element that takes a click for `target`, and where. A box that a site
    /// draws itself lies hidden, or has no size, and its label takes the click.
    async fn place(&mut self, target: u64) -> Result<(u64, (f64, f64)), String> {
        let at = match self.point(target).await {
            Ok(at) => self.reaches(target, target, at).await.map(|()| at),
            Err(why) => Err(why),
        };
        let why = match at {
            Ok(at) => return Ok((target, at)),
            Err(why) if [SLOW, IN_A_FRAME].contains(&&*why) => return Err(why),
            Err(why) => why,
        };
        let label = self.run_for(target, LABEL, json!([]), false).await?;
        if label["objectId"].is_null() {
            return Err(why);
        }
        let label = json!({ "objectId": label["objectId"] });
        let label = self.call("DOM.describeNode", label).await?;
        let label = label["node"]["backendNodeId"].as_u64().ok_or(&*why)?;
        let at = self.point(label).await.map_err(|_| why)?;
        self.reaches(target, label, at).await?;
        Ok((label, at))
    }

    /// Refuses a click for `target` that `element` would not get.
    async fn reaches(&mut self, target: u64, element: u64, at: (f64, f64)) -> Result<(), String> {
        let why = self.run(element, COVERED, json!([at.0, at.1])).await?;
        if !why.is_empty() {
            return Err(format!("@{target} {}.", tree::folded(&why)));
        }
        // The browser itself sees into a closed shadow root too. It counts from
        // the top of the page, in whole numbers.
        let sizes = self.call("Page.getLayoutMetrics", json!({})).await?;
        let from = |name: &str| sizes["cssLayoutViewport"][name].as_f64().unwrap_or(0.0);
        let (x, y) = (at.0 + from("pageX"), at.1 + from("pageY"));
        let place = json!({ "x": x.round() as i64, "y": y.round() as i64 });
        let hit = self.call("DOM.getNodeForLocation", place).await?;
        let node = json!({ "backendNodeId": hit["backendNodeId"] });
        let node = self.call("DOM.describeNode", node).await?;
        let own = self.own_frames().await?;
        let inside = hit["frameId"]
            .as_str()
            .is_some_and(|id| !own.iter().any(|own| own == id));
        match inside || has_another_frame(&node["node"], &own) {
            true => Err(IN_A_FRAME.to_string()),
            false => Ok(()),
        }
    }

    /// Refuses a key that a frame of another site would get.
    async fn keys_stay(&mut self) -> Result<(), String> {
        let focused = self.evaluate(CALL, FOCUSED).await?;
        let Some(element) = focused["objectId"].as_str() else {
            return Ok(());
        };
        let call = json!({ "objectId": element });
        let mut node = self.call("DOM.describeNode", call).await?;
        // For what has the focus in a closed shadow root, a document gives the
        // element that has the root.
        let mut roots = node["node"]["shadowRoots"].as_array().into_iter().flatten();
        if roots.any(|root| root["shadowRootType"] == "closed") {
            let call = json!({ "objectId": element, "depth": -1, "pierce": true });
            node = self.call("DOM.describeNode", call).await?;
        }
        match has_another_frame(&node["node"], &self.own_frames().await?) {
            true => Err(IN_A_FRAME.to_string()),
            false => Ok(()),
        }
    }

    /// Refuses a click or a key for `element` that would open another site than
    /// the card has. What is in the target, or around it, can be a link too.
    async fn stays_on(&mut self, element: &Value, origins: &[String]) -> Result<(), String> {
        let Some(element) = element["objectId"].as_str() else {
            return Ok(());
        };
        let call = json!({
            "functionDeclaration": LEADS_TO, "objectId": element, "returnByValue": true,
        });
        let answer = self.call("Runtime.callFunctionOn", call).await?;
        // A page can make the function fail.
        let to = answer["result"]["value"].as_str();
        let to = to.ok_or("It cannot be told where this leads. Use goto.")?;
        match origin(to).is_some_and(|site| !origins.contains(&site)) {
            true => Err(leads_away(to)),
            false => Ok(()),
        }
    }

    /// Sends what the mouse or the keys do. A page can close itself upon it, which
    /// `settle` sees.
    async fn input(&mut self, method: &str, event: Value) -> Result<(), String> {
        match self.call(method, event).await {
            Err(why) if why != GONE => Err(why),
            _ => Ok(()),
        }
    }

    async fn mouse(&mut self, kind: &str, (x, y): (f64, f64), more: Value) -> Result<(), String> {
        let mut event = json!({ "type": kind, "x": x, "y": y });
        for (key, value) in more.as_object().into_iter().flatten() {
            event[key] = value.clone();
        }
        self.input("Input.dispatchMouseEvent", event).await
    }

    async fn press(&mut self, name: &str) -> Result<(), String> {
        let Some((_, key, code, text, command)) = KEYS.iter().find(|(known, ..)| *known == name)
        else {
            return Err(format!("There is no key {name}."));
        };
        self.keys_stay().await?;
        let mut event = json!({
            "type": if text.is_empty() { "rawKeyDown" } else { "keyDown" },
            "key": key, "code": name, "windowsVirtualKeyCode": code, "text": text,
        });
        // On macOS the system turns these keys into commands, not the page.
        if cfg!(target_os = "macos") && !command.is_empty() {
            event["commands"] = json!([command]);
        }
        self.input("Input.dispatchKeyEvent", event).await?;
        let up = json!({
            "type": "keyUp", "key": key, "code": name, "windowsVirtualKeyCode": code,
        });
        self.input("Input.dispatchKeyEvent", up).await
    }
}

/// Name, value, number, text, and the command it is on macOS.
type Key = (&'static str, &'static str, u32, &'static str, &'static str);
const KEYS: &[Key] = &[
    ("Enter", "Enter", 13, "\r", ""),
    ("Tab", "Tab", 9, "", ""),
    ("Escape", "Escape", 27, "", ""),
    ("Backspace", "Backspace", 8, "", "deleteBackward"),
    ("Delete", "Delete", 46, "", "deleteForward"),
    ("Space", " ", 32, " ", ""),
    ("ArrowUp", "ArrowUp", 38, "", "moveUp"),
    ("ArrowDown", "ArrowDown", 40, "", "moveDown"),
    ("ArrowLeft", "ArrowLeft", 37, "", "moveLeft"),
    ("ArrowRight", "ArrowRight", 39, "", "moveRight"),
    ("Home", "Home", 36, "", "scrollToBeginningOfDocument"),
    ("End", "End", 35, "", "scrollToEndOfDocument"),
    ("PageUp", "PageUp", 33, "", "scrollPageUp"),
    ("PageDown", "PageDown", 34, "", "scrollPageDown"),
];

fn gone(target: u64, error: String) -> String {
    match error.as_str() {
        SLOW => error,
        "Element is not focusable" => format!("@{target} takes no keys."),
        _ => format!("@{target} is no longer to be seen on the page. Read it again."),
    }
}

/// The middle of a quad (four corners, x and y of each) that has an area.
fn middle(quad: &Value) -> Option<(f64, f64)> {
    let numbers: Vec<f64> = quad.as_array()?.iter().filter_map(Value::as_f64).collect();
    let corners: Vec<(f64, f64)> = numbers.chunks_exact(2).map(|at| (at[0], at[1])).collect();
    let next = corners.iter().cycle().skip(1);
    let area: f64 = corners
        .iter()
        .zip(next)
        .map(|(a, b)| (a.0 * b.1 - b.0 * a.1) / 2.0)
        .sum();
    let count = corners.len() as f64;
    let sum = corners
        .iter()
        .fold((0.0, 0.0), |sum, at| (sum.0 + at.0, sum.1 + at.1));
    (area.abs() >= 1.0).then(|| (sum.0 / count, sum.1 / count))
}

/// JSON in which the half of a letter that stands alone is told as such. A page
/// can cut an emoji in two, and all that is told with it would be lost.
fn mended(json: &str) -> String {
    let unit = |text: &str| u16::from_str_radix(text.strip_prefix("\\u")?.get(..4)?, 16).ok();
    let mut mended = String::with_capacity(json.len());
    let mut rest = json;
    while let Some(at) = rest.find('\\') {
        mended += &rest[..at];
        rest = &rest[at..];
        let next = rest.get(6..).and_then(unit);
        let (told, length) = match (unit(rest), next) {
            (Some(0xD800..=0xDBFF), Some(0xDC00..=0xDFFF)) => (rest.get(..12), 12),
            (Some(0xD800..=0xDFFF), _) => (Some("\\ufffd"), 6),
            _ => (rest.get(..2), 2),
        };
        // One that ends in the middle is no JSON in any case.
        let (Some(told), Some(after)) = (told, rest.get(length..)) else {
            break;
        };
        mended += told;
        rest = after;
    }
    mended + rest
}

struct Driver<'a> {
    browser: Browser,
    drive: &'a mut Drive,
    wire: Option<Wire>,
    /// Whether a step has led away from the page that was read, or could have.
    left: bool,
    /// Whether a step has done something, so that a dialog can be of its making.
    acted: bool,
    /// The tabs that were there, so that a new one is known.
    seen: HashSet<String>,
    /// Whether a step uses the mouse or the keys.
    uses: bool,
    notes: Vec<String>,
}

impl Driver<'_> {
    async fn step(&mut self, step: &Step, round: &Round<'_>) -> Result<(), String> {
        let origins = round.origins;
        let read = self.drive.page.clone().unwrap_or_default();
        let still_there = !self.left;
        self.acted |= step.acts() || matches!(step, Step::Goto { .. } | Step::Close);
        self.left |= self.acted || matches!(step, Step::Tab { .. });
        if let Some(wire) = &mut self.wire {
            wire.acted = self.acted;
            wire.accept.clear();
        }
        match step {
            Step::Goto { url } => return self.goto(url, origins).await,
            Step::Tab { number } => {
                let tabs = self.browser.tabs().await?;
                let id = numbered(self.drive, &tabs, *number)?;
                return self.switch(id).await;
            }
            Step::Close => return self.close().await,
            _ => {}
        }
        let (document, url) = self.document().await?;
        if step.acts() && !origin(&url).is_some_and(|origin| origins.contains(&origin)) {
            return Err(went_on(&url));
        }
        let of_the_read = step.target().is_some() || (step.acts() && still_there);
        if of_the_read && read.document != document {
            return Err(CHANGED.to_string());
        }
        if let Some(target) = step.target().filter(|_| step.acts()) {
            // A script can give an element another name, and it stays the same
            // element.
            let now = self.page().await?.and_then(|now| now.marked(target));
            let as_read = now.zip(read.marked(target));
            if !as_read.is_some_and(|(now, before)| now.is_as(&before)) {
                return Err(CHANGED.to_string());
            }
        }
        let wire = self.wire().await?;
        if step.accepts() {
            wire.accept = origins.to_vec();
        }
        // A wait is for what the step before it asked for.
        if !matches!(step, Step::Wait { .. }) {
            wire.loading.clear();
        }
        match step {
            Step::Back => return self.back(origins).await,
            Step::Reload => {
                let history = wire.call("Page.getNavigationHistory", json!({})).await?;
                let current = history["currentIndex"].as_u64().unwrap_or_default() as usize;
                if history["entries"][current]["transitionType"] == "form_submit" {
                    return Err(FROM_A_FORM.to_string());
                }
                wire.call("Page.reload", json!({})).await?;
            }
            Step::Click { target, .. } => {
                let (element, at) = wire.place(*target).await?;
                wire.mouse("mouseMoved", at, json!({})).await?;
                // What came up under the mouse would take the click.
                wire.reaches(*target, element, at).await?;
                let under = wire.run_for(element, UNDER, json!([at.0, at.1]), false);
                let under = under.await?;
                wire.stays_on(&under, origins).await?;
                let button = json!({ "button": "left", "clickCount": 1 });
                wire.mouse("mousePressed", at, button.clone()).await?;
                wire.mouse("mouseReleased", at, button).await?;
            }
            Step::Type { target, text } => {
                match wire.run(*target, FILL, json!([text])).await?.as_str() {
                    "set" => {}
                    "type" if text.is_empty() => wire.press("Delete").await?,
                    "type" => {
                        wire.keys_stay().await?;
                        wire.input("Input.insertText", json!({ "text": text }))
                            .await?;
                    }
                    why => return Err(format!("@{target} {why}.")),
                }
            }
            Step::Select { target, text } => {
                let why = wire.run(*target, SELECT, json!([text])).await?;
                if !why.is_empty() {
                    return Err(format!("@{target} {why}."));
                }
            }
            Step::Press { key, target, .. } => {
                if let Some(target) = target {
                    let node = json!({ "backendNodeId": target });
                    let focused = wire.call("DOM.focus", node).await;
                    focused.map_err(|error| gone(*target, error))?;
                }
                // They are a click on a link, or on a button in one.
                if ["Enter", "Space"].contains(key) {
                    let focused = wire.evaluate(CALL, FOCUSED).await?;
                    wire.stays_on(&focused, origins).await?;
                }
                wire.press(key).await?;
            }
            Step::Hover { target } => {
                let at = wire.point(*target).await?;
                wire.mouse("mouseMoved", at, json!({})).await?;
            }
            Step::Scroll {
                target: Some(target),
                ..
            } => {
                wire.point(*target).await?;
            }
            Step::Scroll { up, .. } => {
                let sizes = wire.call("Page.getLayoutMetrics", json!({})).await?;
                let size = |name: &str| sizes["cssVisualViewport"][name].as_f64().unwrap_or(600.0);
                let (width, height) = (size("clientWidth"), size("clientHeight"));
                let by = if *up { -0.8 } else { 0.8 } * height;
                let wheel = json!({ "deltaX": 0, "deltaY": by });
                wire.mouse("mouseWheel", (width / 2.0, height / 2.0), wheel)
                    .await?;
            }
            Step::Wait { text: Some(text) } => return self.wait(text, round).await,
            Step::HandOver => {
                // The person looks for it now.
                wire.call("Page.bringToFront", json!({})).await?;
                return Ok(());
            }
            Step::Wait { text: None } | Step::Goto { .. } | Step::Tab { .. } | Step::Close => {}
        }
        self.settle().await
    }

    async fn goto(&mut self, url: &str, origins: &[String]) -> Result<(), String> {
        if !origin(url).is_some_and(|origin| origins.contains(&origin)) {
            return Err(went_on(url));
        }
        // The person's tabs stay where they are.
        let own = self.drive.tab.as_ref();
        if !own.is_some_and(|tab| self.drive.own.contains(tab)) {
            let id = self.browser.new_tab().await?;
            self.seen.insert(id.clone());
            self.drive.own.insert(id.clone());
            self.switch(id).await?;
        }
        let wire = self.wire().await?;
        wire.loading.clear();
        let opened = wire.call("Page.navigate", json!({ "url": url })).await?;
        let why = opened["errorText"].as_str().filter(|why| !why.is_empty());
        if let Some(why) = why.filter(|_| opened["isDownload"] != true) {
            return Err(format!("It did not open: {why}."));
        }
        self.settle().await
    }

    async fn back(&mut self, origins: &[String]) -> Result<(), String> {
        let wire = self.wire().await?;
        let history = wire.call("Page.getNavigationHistory", json!({})).await?;
        let current = history["currentIndex"].as_u64().unwrap_or_default() as usize;
        let before = current.checked_sub(1).map(|at| &history["entries"][at]);
        let Some(before) = before else {
            return Err("There is no page before this one.".to_string());
        };
        let url = before["url"].as_str().unwrap_or_default();
        if !origin(url).is_some_and(|origin| origins.contains(&origin)) {
            return Err("The page before this one is of another site. Use goto.".to_string());
        }
        let entry = json!({ "entryId": before["id"] });
        wire.call("Page.navigateToHistoryEntry", entry).await?;
        self.settle().await
    }

    async fn close(&mut self) -> Result<(), String> {
        let id = self.drive.tab.clone().unwrap_or_default();
        if !self.drive.own.contains(&id) {
            return Err(NOT_THEIRS.to_string());
        }
        match self.wire().await {
            // A page can ask before it is left. The end of the connection says that
            // the tab is closed.
            Ok(wire) => {
                wire.send("Page.close", json!({})).await?;
                let _ = wire.pause(Duration::from_secs(1)).await;
            }
            // A dialog holds the page up, and not the browser.
            Err(_) => {
                let close = format!("/json/close/{id}");
                self.browser.ask(reqwest::Method::GET, &close).await?;
                sleep(Duration::from_millis(300)).await;
            }
        }
        self.take_notes();
        self.wire = None;
        self.drive.own.remove(&id);
        self.drive.tab = None;
        Ok(())
    }

    /// Makes another tab the one in use.
    async fn switch(&mut self, id: String) -> Result<(), String> {
        self.take_notes();
        self.wire = None;
        self.drive.tab = Some(id);
        self.wire().await?;
        Ok(())
    }

    /// The connection to the tab in use.
    async fn wire(&mut self) -> Result<&mut Wire, String> {
        if self.wire.is_none() {
            let Some(id) = &self.drive.tab else {
                return Err(NO_TAB.to_string());
            };
            let mut wire = self.browser.attach(id).await?;
            (wire.acted, wire.own) = (self.acted, self.drive.own.contains(id));
            // A dialog that came up with nobody connected holds this up, and Chrome
            // does not tell of it.
            wire.call_within(CALL / 3, "Page.enable", json!({})).await?;
            let tree = wire.call("Page.getFrameTree", json!({})).await?;
            let main = tree["frameTree"]["frame"]["id"].as_str();
            wire.main = main.unwrap_or_default().to_string();
            wire.call("Network.enable", json!({})).await?;
            if self.uses {
                // A tab behind another one takes no mouse and no keys.
                let shown = wire.evaluate(CALL, "document.visibilityState").await?;
                if shown["value"] == "hidden" {
                    wire.call("Page.bringToFront", json!({})).await?;
                }
                // A page in a window behind others is told nothing of its focus.
                let on = json!({ "enabled": true });
                wire.call("Emulation.setFocusEmulationEnabled", on.clone())
                    .await?;
                // The window that asks for a file would stay open on the screen.
                wire.call("Page.setInterceptFileChooserDialog", on).await?;
            }
            self.wire = Some(wire);
        }
        Ok(self.wire.as_mut().expect("it was just set"))
    }

    /// Waits until the page shows a text. It answers yes or no, so it holds to
    /// the pages that the agent may read.
    async fn wait(&mut self, text: &str, round: &Round<'_>) -> Result<(), String> {
        let known = round.known(self.drive.page.as_ref());
        let words = |text: &str| tree::words(text).to_lowercase();
        let wanted = words(text);
        let until = Instant::now() + SHOWN;
        while Instant::now() < until {
            // It has what is in frames and web components too.
            let page = match self.page().await {
                Err(why) if [SLOW, TOO_LARGE].contains(&&*why) => return Err(why),
                page => page.ok().flatten(),
            };
            // The page of a new tab is on its way.
            let page = page.filter(|page| !matches!(&*page.url, "" | ":" | "about:blank"));
            if let Some(page) = page {
                if !may_read(&page.url, &known, round.closed) {
                    return Err(NOT_READ.to_string());
                }
                if words(&page.text).contains(&wanted) {
                    return Ok(());
                }
                // In one piece where it runs through several elements.
                let wire = self.wire().await?;
                let shown = wire.evaluate(CALL, "document.body?.innerText").await;
                let shown = shown.is_ok_and(|shown| {
                    words(shown["value"].as_str().unwrap_or_default()).contains(&wanted)
                });
                if shown && self.document().await?.0 == page.document {
                    return Ok(());
                }
            }
            let wire = self.wire().await?;
            wire.pause(Duration::from_millis(300)).await?;
        }
        let seconds = SHOWN.as_secs();
        Err(format!(
            "The page did not show “{text}” within {seconds} seconds."
        ))
    }

    /// Chrome answers nothing about a page from the request for the next one
    /// until that is there, as if a dialog were open.
    fn told(&self, why: String) -> String {
        let waits = |wire: &Wire| !wire.asks && !wire.loading.is_empty();
        match why.as_str() {
            SLOW if self.wire.as_ref().is_some_and(waits) => NOT_COME.to_string(),
            _ => why,
        }
    }

    fn take_notes(&mut self) {
        let notes = self.wire.iter_mut().flat_map(|wire| wire.notes.drain(..));
        self.notes.extend(notes);
    }

    /// The id and the URL of the document that the tab shows.
    async fn document(&mut self) -> Result<(String, String), String> {
        let tree = self.frames().await?;
        Ok(document_of(&tree["frame"]))
    }

    async fn frames(&mut self) -> Result<Value, String> {
        let wire = self.wire().await?;
        let mut tree = wire.call("Page.getFrameTree", json!({})).await?;
        Ok(tree["frameTree"].take())
    }

    /// Waits until the page is quiet, and follows it into a tab it opened.
    async fn settle(&mut self) -> Result<(), String> {
        match self.follow().await {
            Err(why) if why == GONE => {}
            settled => return settled,
        }
        // Such as a sign-in that is done. So is the step.
        self.take_notes();
        self.notes.push("The tab closed itself.".to_string());
        self.wire = None;
        self.drive.tab = self.drive.before.take();
        Ok(())
    }

    async fn follow(&mut self) -> Result<(), String> {
        let wire = self.wire().await?;
        quiet(wire).await?;
        if std::mem::take(&mut wire.wants_file) {
            return Err(A_FILE.to_string());
        }
        if !std::mem::take(&mut wire.opened_tab) {
            return Ok(());
        }
        for _ in 0..10 {
            let wire = self.wire().await?;
            let targets = wire.call("Target.getTargets", json!({})).await?;
            // The person can open a tab at any time, and that one is theirs.
            let new = targets["targetInfos"].as_array().into_iter().flatten();
            let new = new
                .filter(|it| {
                    it["type"] == "page" && it["openerId"].as_str() == self.drive.tab.as_deref()
                })
                .filter_map(|it| it["targetId"].as_str())
                .find(|id| !self.seen.contains(*id));
            if let Some(id) = new {
                self.seen.insert(id.to_string());
                self.drive.own.insert(id.to_string());
                self.drive.before = self.drive.tab.clone();
                self.take_notes();
                let told = self.notes.len();
                self.notes.push("It opened in a new tab.".to_string());
                let arrived = self.arrives(id).await;
                let there = |tab: &Target| tab.id == id;
                if arrived.is_err() && !self.browser.tabs().await?.iter().any(there) {
                    self.take_notes();
                    self.notes[told] = NOT_KEPT.to_string();
                    self.wire = None;
                    self.drive.tab = self.drive.before.take();
                    return Ok(());
                }
                return match arrived {
                    // The click is done. What holds the tab up is told in place of
                    // its page.
                    Err(why) if why == SLOW => Ok(()),
                    arrived => arrived,
                };
            }
            sleep(Duration::from_millis(100)).await;
        }
        self.notes.push(NOT_KEPT.to_string());
        Ok(())
    }

    /// Goes to a new tab and waits for its first page. The request for it was
    /// sent before this connection was there, and until it is answered the tab
    /// shows an empty page that is as quiet as one can be.
    async fn arrives(&mut self, id: &str) -> Result<(), String> {
        self.switch(id.to_string()).await?;
        let until = Instant::now() + QUIET;
        while origin(&self.document().await?.1).is_none() {
            let tabs = self.browser.tabs().await?;
            let stays = |tab: &Target| tab.id == id && tab.url == "about:blank";
            if tabs.iter().any(stays) {
                break;
            }
            if Instant::now() >= until {
                self.notes.push("It is still loading.".to_string());
                break;
            }
            let wire = self.wire().await?;
            wire.pause(Duration::from_millis(200)).await?;
        }
        quiet(self.wire().await?).await
    }

    async fn read(&mut self) -> Result<Page, String> {
        let tabs = self.browser.tabs().await?;
        let there = |id: &String| tabs.iter().any(|tab| tab.id == *id);
        if !self.drive.tab.as_ref().is_some_and(there) {
            self.take_notes();
            self.wire = None;
            let before = self.drive.before.take().filter(there);
            let own = tabs.iter().find(|tab| self.drive.own.contains(&tab.id));
            let other = || own.or(tabs.first()).map(|tab| tab.id.clone());
            self.drive.tab = before.or_else(other);
        }
        if self.drive.tab.is_none() {
            return Ok(Page::not_shown(NO_TAB, Vec::new()));
        }
        let mut page = self.page().await;
        for _ in 0..2 {
            // A page that is on its way elsewhere is read where it arrives.
            match &page {
                Ok(Some(_)) => break,
                Err(why) if [SLOW, TOO_LARGE].contains(&&**why) => break,
                _ => {}
            }
            if page.is_err() {
                self.take_notes();
                self.wire = None;
            }
            sleep(Duration::from_millis(300)).await;
            page = self.page().await;
        }
        let page = page?.ok_or("The page keeps changing. Wait, then read it again.")?;
        let tabs = self.listed().await?;
        let title = tabs.iter().find(|tab| tab.current);
        Ok(Page {
            title: title.map_or(String::new(), |tab| tab.title.clone()),
            tabs,
            ..page
        })
    }

    /// The tabs as an answer lists them.
    async fn listed(&self) -> Result<Vec<Tab>, String> {
        let tabs = self.browser.tabs().await?.into_iter().enumerate();
        let current = self.drive.tab.as_ref();
        Ok(tabs
            .map(|(at, tab)| Tab {
                number: at + 1,
                title: tree::folded(&tab.title),
                current: current == Some(&tab.id),
                url: tab.url,
                id: tab.id,
            })
            .collect())
    }

    /// The page as text. None when it was left for another one meanwhile.
    async fn page(&mut self) -> Result<Option<Page>, String> {
        let shown = self.frames().await?;
        let (document, url) = document_of(&shown["frame"]);
        let wire = self.wire().await?;
        let mut frames = Vec::new();
        for (id, owned) in shown_frames(&shown) {
            let owner = match owned {
                true => {
                    let held = wire
                        .call("DOM.getFrameOwner", json!({ "frameId": id }))
                        .await;
                    // A frame can go at any time. The page stays.
                    let Ok(held) = held else { continue };
                    held["backendNodeId"].as_u64()
                }
                false => None,
            };
            let call = json!({ "frameId": id });
            let nodes = match wire.call("Accessibility.getFullAXTree", call).await {
                Ok(mut tree) => tree["nodes"].take(),
                Err(why) if owned && why != TOO_LARGE => continue,
                Err(why) => return Err(why),
            };
            let Value::Array(nodes) = nodes else { continue };
            frames.push(tree::Frame { owner, nodes });
        }
        let call = json!({ "computedStyles": [] });
        let snapshot = wire.call("DOMSnapshot.captureSnapshot", call).await?;
        let text = tree::text(&frames, &snapshot);
        let same = self.document().await?.0 == document;
        Ok(same.then(|| Page {
            url,
            text,
            document,
            ..Page::default()
        }))
    }
}

/// The id and the URL of the document in a frame.
fn document_of(frame: &Value) -> (String, String) {
    let text = |name: &str| frame[name].as_str().unwrap_or_default();
    (
        text("loaderId").to_string(),
        text("url").to_string() + text("urlFragment"),
    )
}

/// The frames of the page's own site, the page itself first. The others are
/// sites of their own, which nobody allowed the agent to use.
fn shown_frames(tree: &Value) -> Vec<(String, bool)> {
    let site = origin(&document_of(&tree["frame"]).1);
    let mut frames = Vec::new();
    let mut next = vec![(tree, false)];
    while let Some((tree, owned)) = next.pop() {
        let (_, url) = document_of(&tree["frame"]);
        // One without an address of its own has what the page wrote in it.
        let own = url.is_empty() || url.starts_with("about:") || origin(&url) == site;
        if owned && !own {
            continue;
        }
        let id = tree["frame"]["id"].as_str().unwrap_or_default();
        frames.push((id.to_string(), owned));
        let children = tree["childFrames"].as_array();
        next.extend(children.into_iter().flatten().map(|child| (child, true)));
    }
    frames
}

/// Whether a node, as `DOM.describeNode` gives it, is a frame that is not one of
/// `own`, or has one in it.
fn has_another_frame(node: &Value, own: &[String]) -> bool {
    let inside = [&node["shadowRoots"], &node["children"]].into_iter();
    let mut inside = inside.filter_map(Value::as_array).flatten();
    node["frameId"]
        .as_str()
        .is_some_and(|id| !own.iter().any(|own| own == id))
        || inside.any(|node| has_another_frame(node, own))
}

/// Waits until the page has loaded, asks for nothing and stays as it is. One that
/// has opened a tab is not waited for: a dialog that comes up there before the
/// connection does can be answered by nobody but the person.
async fn quiet(wire: &mut Wire) -> Result<(), String> {
    let until = Instant::now() + QUIET;
    wire.pause(Duration::from_millis(150)).await?;
    while Instant::now() < until && !wire.opened_tab {
        if !wire.loading.is_empty() {
            wire.pause(Duration::from_millis(100)).await?;
            continue;
        }
        let left = until - Instant::now();
        match wire.evaluate(left, STILL).await {
            Ok(still) if still["value"] == true && wire.loading.is_empty() => break,
            Ok(_) => {}
            // The page was left for another one. That one is waited for.
            Err(_) => wire.pause(Duration::from_millis(100)).await?,
        }
    }
    let late = Instant::now() >= until && !wire.loading.is_empty();
    if late && !wire.notes.iter().any(|note| note == NO_ANSWER_YET) {
        wire.notes.push(NO_ANSWER_YET.to_string());
    }
    Ok(())
}

/// Whether the page has loaded and nothing in it changes or moves for a while.
const STILL: &str = r#"new Promise((done) => {
  if (document.readyState !== "complete") return void setTimeout(done, 100, false);
  let timer;
  const end = (still) => {
    watch.disconnect();
    clearTimeout(timer);
    clearTimeout(limit);
    done(still);
  };
  // Such as a menu that slides in. What turns without an end is not waited for.
  const moves = () =>
    document.getAnimations().some((it) => {
      const left = it.effect?.getComputedTiming().endTime - it.currentTime;
      return it.playState === "running" && left < 3000;
    });
  const again = () => {
    clearTimeout(timer);
    timer = setTimeout(() => (moves() ? again() : end(true)), 400);
  };
  const watch = new MutationObserver(again);
  const limit = setTimeout(end, 2000, false);
  watch.observe(document, { subtree: true, childList: true, attributes: true, characterData: true });
  again();
})"#;

/// Why a click at this place would not reach the element, "" if it does. The
/// place is in the page, so it is followed into the frames.
const COVERED: &str = r#"function (x, y) {
  const wanted = this.nodeType === 1 ? this : this.parentElement;
  const chain = [wanted];
  for (let frame; (frame = chain[0].ownerDocument.defaultView?.frameElement); ) chain.unshift(frame);
  // What a web component was given is where its slot is.
  const holds = (outer, inner) => {
    for (let at = inner; at; at = at.assignedSlot || at.parentNode || at.host) if (at === outer) return true;
    return false;
  };
  const used = wanted.closest("label,a,button,input,select,textarea");
  if ((used?.control || used)?.matches(":disabled")) return "is disabled";
  const elsewhere = "is not where a click can reach it: use press with Enter or Space instead";
  let hit;
  for (const element of chain) {
    const page = element.ownerDocument;
    hit = page.elementFromPoint(x, y);
    for (let inner; (inner = hit?.shadowRoot?.elementFromPoint(x, y)) && inner !== hit; ) hit = inner;
    if (!hit) return elsewhere;
    // A label takes a click for its box, but not one on a link that is in it.
    const taker = hit.closest("label,a,button,input,select,textarea");
    if (holds(element, hit)) {
      if (element.tagName === "LABEL" && ![element, element.control].includes(taker)) return elsewhere;
    } else if (taker?.tagName !== "LABEL" || taker.control !== element) {
      if (holds(hit, element)) {
        // What is around it has the click, unless the element lets it through or is
        // in a closed part of that one.
        let at = element;
        while (at && at !== hit) at = at.getRootNode().host;
        const lets = page.defaultView.getComputedStyle(element).pointerEvents === "none";
        if (!at && !lets) return elsewhere;
      } else {
        const whole = hit === page.body || hit === page.documentElement;
        const says = hit.getAttribute("aria-label") || (whole ? "" : hit.innerText) || hit.id || "";
        const short = says.trim().replace(/^([^]{100})[^]+/, "$1…");
        return "is covered by " + hit.tagName.toLowerCase() + (says ? " “" + short + "”" : "");
      }
    }
    const box = element.getBoundingClientRect();
    x -= box.left + element.clientLeft;
    y -= box.top + element.clientTop;
  }
  // It is in the element, and has the click for itself.
  const shut = hit.tagName === "EMBED" || (hit.contentWindow && !hit.contentDocument);
  return shut ? "is covered by a frame of another site" : "";
}"#;

/// The label of a box that is on or off.
const LABEL: &str = r#"function () {
  return ["checkbox", "radio"].includes(this.type) ? this.labels[0] : null;
}"#;

/// What has the keys. A frame of another site does not say what in it has them.
const FOCUSED: &str = r#"(() => {
  let at = document.activeElement;
  for (let inner; (inner = at?.shadowRoot?.activeElement || at?.contentDocument?.activeElement); ) at = inner;
  return at;
})()"#;

/// The innermost element at this place of the page.
const UNDER: &str = r#"function (x, y) {
  let page = this.ownerDocument;
  for (let frame; (frame = page.defaultView?.frameElement); ) page = frame.ownerDocument;
  let hit;
  for (; page; page = hit?.contentDocument) {
    if (hit) {
      const box = hit.getBoundingClientRect();
      x -= box.left + hit.clientLeft;
      y -= box.top + hit.clientTop;
    }
    hit = page.elementFromPoint(x, y);
    for (let inner; (inner = hit?.shadowRoot?.elementFromPoint(x, y)) && inner !== hit; ) hit = inner;
  }
  return hit;
}"#;

/// Where the link leads that an element is, or is in. "" for none.
/// shortcut: one in a closed shadow root is not seen, look there with
/// `DOM.describeNode` once a site is found that has its links in one.
const LEADS_TO: &str = r#"function () {
  // A form has its fields in place of parts of its own that have their names.
  const part = (of, name, at) => Reflect.get(of.prototype, name, at);
  for (let at = this; at; ) {
    if (["A", "AREA"].includes(part(Element, "tagName", at).toUpperCase())) {
      // A link of a drawing can have its address under an older name.
      const to = at.getAttribute("href") ?? at.getAttributeNS("http://www.w3.org/1999/xlink", "href");
      if (to !== null) return URL.canParse(to, at.baseURI) ? new URL(to, at.baseURI).href : "";
    }
    // What a web component was given is where its slot is.
    const around = part(Element, "assignedSlot", at) || part(Node, "parentElement", at);
    at = around || Node.prototype.getRootNode.call(at).host;
  }
  return "";
}"#;

/// Makes a field ready for a text that is typed, or sets the ones that a person
/// picks a value for. Answers "type", "set", or why not.
const FILL: &str = r#"function (text) {
  const input = this.tagName === "INPUT";
  const other = ["checkbox", "radio", "file", "button", "submit", "reset", "image"];
  if (!(input || this.tagName === "TEXTAREA" || this.isContentEditable)) return "is no text field";
  if (input && other.includes(this.type)) return "is no text field";
  if (this.disabled || this.readOnly) return "cannot be changed now";
  this.focus();
  const picked = ["date", "time", "month", "week", "datetime-local", "color", "range"];
  if (input && picked.includes(this.type)) {
    const view = this.ownerDocument.defaultView;
    // The setter of the page's own script would not see a change.
    Object.getOwnPropertyDescriptor(view.HTMLInputElement.prototype, "value").set.call(this, text);
    if (text && !this.value) return "takes a " + this.type + ", and this is none";
    for (const name of ["input", "change"]) this.dispatchEvent(new view.Event(name, { bubbles: true }));
    return "set";
  }
  if (this.select) this.select();
  else this.ownerDocument.getSelection().selectAllChildren(this);
  return "type";
}"#;

/// Picks a choice by its value or its label. Answers why not, or "".
const SELECT: &str = r#"function (wanted) {
  if (this.tagName !== "SELECT") return "is no list of this kind: click it, then click the choice";
  if (this.disabled) return "cannot be changed now";
  const options = [...this.options];
  const option =
    options.find((option) => option.value === wanted) ||
    options.find((option) => option.label.trim() === wanted.trim());
  if (!option) return "does not have this choice";
  // Or the group that it is in.
  if (option.matches(":disabled")) return "does not offer this choice now";
  option.selected = true;
  const view = this.ownerDocument.defaultView;
  for (const name of ["input", "change"]) this.dispatchEvent(new view.Event(name, { bubbles: true }));
  return "";
}"#;

#[cfg(test)]
mod tests {
    use super::{
        super::devtools::{Brings, Browser, Devtools},
        *,
    };

    const SHOP: &str = "https://shop.example.com/";

    async fn shop() -> Devtools {
        Devtools::start(Browser::sign_in(SHOP)).await
    }

    async fn round(shop: &Devtools, drive: &mut Drive, steps: &[Step]) -> Result<Outcome, String> {
        let round = Round {
            steps,
            origins: &["https://shop.example.com".to_string()],
            ..Round::default()
        };
        go(&format!("http://127.0.0.1:{}", shop.port), drive, round).await
    }

    fn click(accept: bool) -> Step {
        Step::Click { target: 21, accept }
    }

    fn goto(url: &str) -> Step {
        Step::Goto {
            url: url.to_string(),
        }
    }

    #[tokio::test]
    async fn a_page_is_read_and_a_click_ends_in_the_middle_of_its_target() {
        let (shop, mut drive) = (shop().await, Drive::default());
        assert_eq!(round(&shop, &mut drive, &[]).await, Ok(Outcome::default()));
        let page = drive.page.clone().unwrap();
        assert_eq!(
            page.text,
            "button \"Sign in\" @21\ntextbox \"Name\" @7 = \"\""
        );
        assert_eq!(
            (page.url.as_str(), page.title.as_str()),
            (SHOP, "Title of T1")
        );
        assert_eq!(page.tabs.len(), 1);
        assert!(page.tabs[0].current);
        assert!(shop.asked("Page.bringToFront").is_empty());

        let outcome = round(&shop, &mut drive, &[click(false)]).await.unwrap();
        assert_eq!((outcome.done, outcome.failed), (1, None));
        let mouse = shop.asked("Input.dispatchMouseEvent");
        let kinds: Vec<_> = mouse.iter().map(|event| &event["type"]).collect();
        assert_eq!(kinds, ["mouseMoved", "mousePressed", "mouseReleased"]);
        assert_eq!(
            (&mouse[1]["x"], &mouse[1]["y"]),
            (&json!(60.0), &json!(40.0))
        );
        assert_eq!(mouse[1]["button"], "left");
    }

    #[tokio::test]
    async fn an_element_in_a_frame_of_the_same_site_is_used_as_any_other() {
        let (shop, mut drive) = (shop().await, Drive::default());
        shop.with(|browser| browser.framed = true);
        round(&shop, &mut drive, &[]).await.unwrap();
        let outcome = round(&shop, &mut drive, &[click(false)]).await.unwrap();
        assert_eq!((outcome.done, outcome.failed), (1, None));
    }

    #[tokio::test]
    async fn half_an_emoji_does_not_hide_the_page() {
        let (shop, mut drive) = (shop().await, Drive::default());
        shop.with(|browser| browser.nodes[1]["name"]["value"] = json!("a \\ud83d 😀 HALF"));
        round(&shop, &mut drive, &[]).await.unwrap();
        let text = drive.page.unwrap().text;
        assert!(text.contains("\"a \\\\ud83d 😀 \u{fffd}\" @21"), "{text}");
        assert_eq!(
            mended(r#"{"a":"\ud83d\ude00\ude00\ud83d\\ud83d\n"}"#),
            r#"{"a":"\ud83d\ude00\ufffd\ufffd\\ud83d\n"}"#
        );
        assert_eq!(mended(r"\ud83d\"), r"\ufffd\");
    }

    #[tokio::test]
    async fn text_is_typed_and_a_key_is_pressed() {
        let (shop, mut drive) = (shop().await, Drive::default());
        round(&shop, &mut drive, &[]).await.unwrap();
        let steps = [
            Step::Type {
                target: 7,
                text: "a \"b\"".to_string(),
            },
            Step::Press {
                key: "Enter",
                target: None,
                accept: false,
            },
            Step::Type {
                target: 7,
                text: String::new(),
            },
            Step::Scroll {
                target: None,
                up: true,
            },
        ];
        let outcome = round(&shop, &mut drive, &steps).await.unwrap();
        assert_eq!((outcome.done, outcome.failed), (4, None));
        assert_eq!(
            shop.asked("Input.insertText"),
            [json!({ "text": "a \"b\"" })]
        );
        let keys = shop.asked("Input.dispatchKeyEvent");
        assert_eq!(
            (&keys[0]["key"], &keys[0]["text"]),
            (&json!("Enter"), &json!("\r"))
        );
        assert_eq!(keys[0]["type"], "keyDown");
        assert_eq!(keys[1]["type"], "keyUp");
        assert_eq!(
            (&keys[2]["key"], &keys[2]["type"]),
            (&json!("Delete"), &json!("rawKeyDown"))
        );
        let wheel = shop.asked("Input.dispatchMouseEvent").pop().unwrap();
        assert_eq!(
            (&wheel["type"], &wheel["deltaY"]),
            (&json!("mouseWheel"), &json!(-400.0))
        );
    }

    #[tokio::test]
    async fn a_round_stops_where_the_page_is_not_the_one_that_was_read() {
        let (shop, mut drive) = (shop().await, Drive::default());
        round(&shop, &mut drive, &[]).await.unwrap();
        shop.with(|browser| browser.lead("T1", SHOP));
        let outcome = round(&shop, &mut drive, &[click(false)]).await.unwrap();
        assert_eq!(
            (outcome.done, outcome.failed.as_deref()),
            (0, Some(CHANGED))
        );
        assert!(shop.asked("Input.dispatchMouseEvent").is_empty());

        // The page it shows then is the one read last.
        shop.with(|browser| browser.click = Some(Brings::Page("https://pay.example.com/a")));
        let outcome = round(&shop, &mut drive, &[click(false), Step::Reload]).await;
        let outcome = outcome.unwrap();
        assert_eq!(outcome.done, 1);
        let why = "The page went on to https://pay.example.com. Look at it, then go on.";
        assert_eq!(outcome.failed.as_deref(), Some(why));
        assert!(shop.asked("Page.reload").is_empty());
        assert_eq!(drive.page.unwrap().url, "https://pay.example.com/a");
    }

    #[tokio::test]
    async fn a_key_is_for_the_page_that_was_read() {
        let (shop, mut drive) = (shop().await, Drive::default());
        let enter = Step::Press {
            key: "Enter",
            target: None,
            accept: false,
        };
        round(&shop, &mut drive, &[]).await.unwrap();
        // Another page of the same site.
        shop.with(|browser| browser.lead("T1", SHOP));
        let scroll = Step::Scroll {
            target: None,
            up: false,
        };
        let steps = [scroll, enter.clone()];
        let outcome = round(&shop, &mut drive, &steps).await.unwrap();
        assert_eq!(
            (outcome.done, outcome.failed.as_deref()),
            (1, Some(CHANGED))
        );
        assert!(shop.asked("Input.dispatchKeyEvent").is_empty());
        // Where the round itself leads to, it goes on.
        shop.with(|browser| browser.click = Some(Brings::Page(SHOP)));
        for first in [click(false), goto(SHOP)] {
            let outcome = round(&shop, &mut drive, &[first, enter.clone()]).await;
            let outcome = outcome.unwrap();
            assert_eq!((outcome.done, outcome.failed), (2, None));
        }
    }

    #[tokio::test]
    async fn an_element_with_another_name_is_not_the_one_on_the_card() {
        let (shop, mut drive) = (shop().await, Drive::default());
        round(&shop, &mut drive, &[]).await.unwrap();
        shop.with(|browser| browser.click = Some(Brings::Name("Place order")));
        let twice = [click(false), click(false)];
        let outcome = round(&shop, &mut drive, &twice).await.unwrap();
        assert_eq!(
            (outcome.done, outcome.failed.as_deref()),
            (1, Some(CHANGED))
        );
        // The page that comes with the answer has the new name.
        let outcome = round(&shop, &mut drive, &[click(false)]).await.unwrap();
        assert_eq!((outcome.done, outcome.failed), (1, None));
        // What a field holds is not its name.
        let steps = ["password", "a"].map(|text| Step::Type {
            target: 7,
            text: text.to_string(),
        });
        shop.with(|browser| browser.nodes[2]["value"] = json!({ "value": "password" }));
        let outcome = round(&shop, &mut drive, &steps).await.unwrap();
        assert_eq!((outcome.done, outcome.failed), (2, None));
    }

    #[tokio::test]
    async fn nothing_is_opened_that_the_round_was_not_given() {
        let (shop, mut drive) = (shop().await, Drive::default());
        for step in [goto("https://pay.example.com/"), Step::Back] {
            let outcome = round(&shop, &mut drive, &[step]).await.unwrap();
            assert_eq!(outcome.done, 0);
            assert!(outcome.failed.is_some());
        }
        assert!(shop.asked("Page.navigate").is_empty());
        assert!(shop.asked("Page.navigateToHistoryEntry").is_empty());
    }

    #[tokio::test]
    async fn a_dialog_is_answered_as_the_step_says() {
        let (shop, mut drive) = (shop().await, Drive::default());
        shop.with(|browser| browser.click = Some(Brings::Dialog("confirm", "Delete\n it?")));
        round(&shop, &mut drive, &[]).await.unwrap();
        for (accept, note) in [
            (
                false,
                "The page asked “Delete it?”: Cancel. `accept` answers OK.",
            ),
            (true, "The page asked “Delete it?”: OK."),
        ] {
            let outcome = round(&shop, &mut drive, &[click(accept)]).await.unwrap();
            assert_eq!((outcome.done, outcome.notes), (1, vec![note.to_string()]));
            let answer = shop.asked("Page.handleJavaScriptDialog").pop().unwrap();
            assert_eq!(answer["accept"], accept);
        }
        shop.with(|browser| browser.click = Some(Brings::Dialog("alert", "Saved")));
        let outcome = round(&shop, &mut drive, &[click(false)]).await.unwrap();
        assert_eq!(outcome.notes, ["The page said “Saved”."]);
        let answer = shop.asked("Page.handleJavaScriptDialog").pop().unwrap();
        assert_eq!(answer["accept"], true);
    }

    #[tokio::test]
    async fn ok_is_for_the_sites_of_the_round() {
        let (shop, mut drive) = (shop().await, Drive::default());
        round(&shop, &mut drive, &[]).await.unwrap();
        let elsewhere = Some(Brings::Asks("https://pay.example.com/"));
        shop.with(|browser| browser.click = elsewhere);
        let outcome = round(&shop, &mut drive, &[click(true)]).await.unwrap();
        assert_eq!(outcome.done, 1);
        let answer = shop.asked("Page.handleJavaScriptDialog").pop().unwrap();
        assert_eq!(answer["accept"], false);
    }

    #[tokio::test]
    async fn a_page_that_asks_before_it_is_left_is_left() {
        let (shop, mut drive) = (shop().await, Drive::default());
        round(&shop, &mut drive, &[goto(SHOP)]).await.unwrap();
        shop.with(|browser| browser.holds_on = true);
        let outcome = round(&shop, &mut drive, &[goto(SHOP)]).await.unwrap();
        assert_eq!((outcome.done, outcome.failed), (1, None));
        assert_eq!(outcome.notes, ["The page asked before it was left."]);
        let answer = shop.asked("Page.handleJavaScriptDialog").pop().unwrap();
        assert_eq!(answer, json!({ "accept": true }));
    }

    #[tokio::test]
    async fn a_dialog_that_no_step_brought_up_is_the_persons() {
        let (shop, mut drive) = (shop().await, Drive::default());
        round(&shop, &mut drive, &[]).await.unwrap();
        for open in ["confirm", "alert"] {
            shop.with(|browser| browser.open = Some(open));
            let error = round(&shop, &mut drive, &[]).await.unwrap_err();
            assert_eq!(error, SLOW);
            let wait = Step::Wait { text: None };
            let outcome = round(&shop, &mut drive, &[wait]).await.unwrap();
            assert_eq!(outcome.failed.as_deref(), Some(SLOW));
        }
        assert!(shop.asked("Page.handleJavaScriptDialog").is_empty());
        // What a step does goes on past it.
        shop.with(|browser| browser.open = None);
        round(&shop, &mut drive, &[]).await.unwrap();
        shop.with(|browser| browser.open = Some("confirm"));
        let outcome = round(&shop, &mut drive, &[click(false)]).await.unwrap();
        assert_eq!((outcome.done, outcome.failed), (1, None));
        // Nobody may be looking at an alert in a tab of the agent's own.
        round(&shop, &mut drive, &[goto(SHOP)]).await.unwrap();
        shop.with(|browser| browser.open = Some("alert"));
        let outcome = round(&shop, &mut drive, &[]).await.unwrap();
        assert_eq!(outcome.notes, ["The page said “Sure?”."]);
        shop.with(|browser| browser.open = Some("confirm"));
        assert!(round(&shop, &mut drive, &[]).await.is_err());
    }

    #[tokio::test]
    async fn what_lies_over_a_target_is_named_and_not_clicked() {
        let (shop, mut drive) = (shop().await, Drive::default());
        shop.with(|browser| browser.covered = "is covered by div “We use\n cookies”");
        round(&shop, &mut drive, &[]).await.unwrap();
        let outcome = round(&shop, &mut drive, &[click(false)]).await.unwrap();
        let why = "@21 is covered by div “We use cookies”.";
        assert_eq!(outcome.failed.as_deref(), Some(why));
        assert!(shop.asked("Input.dispatchMouseEvent").is_empty());
        // A box that a site draws itself lies hidden, and its label has the click.
        shop.with(|browser| browser.label = true);
        let outcome = round(&shop, &mut drive, &[click(false)]).await.unwrap();
        assert_eq!((outcome.done, outcome.failed), (1, None));
        assert_eq!(shop.asked("Input.dispatchMouseEvent").len(), 3);
    }

    /// Runs one of the functions above on an element that is made up in `made`,
    /// which names it `it`. None where this machine has no node.
    fn played(function: &str, made: &str) -> Option<String> {
        let script = format!(
            "const page = (hit) => ({{ body: {{}}, documentElement: {{}}, elementFromPoint: () => hit,
               defaultView: {{ frameElement: null,
                 getComputedStyle: (it) => ({{ pointerEvents: it.lets ? 'none' : 'auto' }}) }} }});
             const node = (tagName, more = {{}}) => ({{ nodeType: 1, tagName, id: '', innerText: '',
               getAttribute: () => null, getAttributeNS: () => null,
               getRootNode() {{ return this.root ?? {{}}; }},
               matches: () => false,
               closest(names) {{
                 for (let at = this; at; at = at.parentNode)
                   if (names.split(',').includes(at.tagName.toLowerCase())) return at;
                 return null;
               }},
               getBoundingClientRect: () => ({{ left: 0, top: 0 }}), clientLeft: 0, clientTop: 0,
               ...more }});
             {made};
             process.stdout.write(String(({function}).call(it, 5, 5)));"
        );
        let node = std::process::Command::new("node");
        let Ok(output) = { node }.arg("-e").arg(script).output() else {
            eprintln!("skipped: node is not installed");
            return None;
        };
        assert!(output.status.success(), "{output:?}");
        Some(String::from_utf8(output.stdout).unwrap())
    }

    #[test]
    fn a_frame_in_a_button_is_not_the_button() {
        for (frame, why) in [
            (
                "{ contentWindow: {}, contentDocument: null }",
                "is covered by a frame of another site",
            ),
            ("{ contentWindow: {}, contentDocument: {} }", ""),
        ] {
            let made = format!(
                "const it = node('DIV'); const frame = node('IFRAME', {frame});
                 frame.parentNode = it; it.ownerDocument = frame.ownerDocument = page(frame)"
            );
            let Some(said) = played(COVERED, &made) else {
                return;
            };
            assert_eq!(said, why);
        }
    }

    #[test]
    fn what_covers_an_element_is_told_with_its_cut() {
        // What is hidden of a value that is cut goes by the mark.
        for (length, told) in [(100, "a".repeat(100)), (101, "a".repeat(100) + "…")] {
            let made = format!(
                "const it = node('BUTTON');
                 const over = node('DIV', {{ innerText: 'a'.repeat({length}) }});
                 it.ownerDocument = over.ownerDocument = page(over)"
            );
            let Some(said) = played(COVERED, &made) else {
                return;
            };
            assert_eq!(said, format!("is covered by div “{told}”"));
        }
    }

    #[test]
    fn a_click_counts_only_where_the_element_gets_it() {
        let reach = "is not where a click can reach it: use press with Enter or Space instead";
        let box_in = |parent: &str| {
            format!("const row = node('DIV'); const it = node('INPUT', {{ parentNode: {parent} }})")
        };
        for (made, hit, why) in [
            // A box that is hidden beside its label: the row has the click.
            (box_in("row"), "row", reach),
            // It takes no click itself, or is in a part that is closed.
            (box_in("row") + "; it.lets = true", "row", ""),
            (
                box_in("{ host: row }") + "; it.getRootNode = () => it.parentNode",
                "row",
                "",
            ),
            // What a web component was given is in its button.
            (
                "const it = node('BUTTON'); const slot = node('SLOT', { parentNode: it });
                 const host = node('MY-BUTTON');
                 const span = node('SPAN', { assignedSlot: slot, parentNode: host })"
                    .to_string(),
                "span",
                "",
            ),
            // The page hears nothing of it.
            (
                "const it = node('BUTTON', { matches: (names) => names === ':disabled' })"
                    .to_string(),
                "it",
                "is disabled",
            ),
            // A label has the click for its box.
            (
                "const it = node('INPUT'); const label = node('LABEL', { control: it });
                 const span = node('SPAN', { parentNode: label })"
                    .to_string(),
                "span",
                "",
            ),
            // One on a link in the label is for the link.
            (
                "const it = node('LABEL', { control: node('INPUT') }); const a = node('A', { parentNode: it })"
                    .to_string(),
                "a",
                reach,
            ),
            (
                "const it = node('INPUT'); const label = node('LABEL', { control: it });
                 const a = node('A', { parentNode: label, id: 'terms' })"
                    .to_string(),
                "a",
                "is covered by a “terms”",
            ),
        ] {
            let made = format!("{made}; it.ownerDocument = {hit}.ownerDocument = page({hit})");
            let Some(said) = played(COVERED, &made) else {
                return;
            };
            assert_eq!(said, why, "{made}");
        }
    }

    #[test]
    fn a_link_is_looked_for_where_a_click_goes_through() {
        let made = |parts: &str, it: &str| {
            format!(
                "const part = (name) => ({{ get() {{ return (this.own ?? this)[name]; }} }});
                 const parts = (names) => Object.fromEntries(names.map((name) => [name, part(name)]));
                 const getRootNode = {{ value() {{ return node('A').getRootNode.call(this); }} }};
                 const Element = {{ prototype:
                   Object.defineProperties({{}}, parts(['tagName', 'assignedSlot'])) }};
                 const Node = {{ prototype: Object.defineProperties({{}},
                   {{ ...parts(['parentElement']), getRootNode }}) }};
                 const baseURI = 'https://shop.example.com/';
                 const under = (more) => node('SPAN', more);
                 const link = node('A', {{ baseURI, getAttribute: () => '/a' }});
                 const chart = node('a', {{ baseURI, getAttributeNS: (space, name) =>
                   space.endsWith('/xlink') && name === 'href' ? '/chart' : null }});
                 {parts}; const it = {it}"
            )
        };
        for (parts, it, leads_to) in [
            ("", "under()", ""),
            ("", "link", "https://shop.example.com/a"),
            (
                "",
                "under({ parentElement: under({ parentElement: link }) })",
                "https://shop.example.com/a",
            ),
            // What a web component was given is where its slot is.
            (
                "const slot = node('SLOT', { parentElement: link })",
                "under({ assignedSlot: slot, parentElement: node('MY-CARD') })",
                "https://shop.example.com/a",
            ),
            (
                "",
                "under({ root: { host: link } })",
                "https://shop.example.com/a",
            ),
            // A form has its fields in place of parts that have their names.
            (
                "const field = node('INPUT'); const own = { tagName: 'FORM', parentElement: link };
                 const form = node(field, { assignedSlot: field, parentElement: field, own })",
                "under({ parentElement: form })",
                "https://shop.example.com/a",
            ),
            // A link of a drawing can have its address under an older name.
            (
                "",
                "under({ parentElement: chart })",
                "https://shop.example.com/chart",
            ),
            (
                "chart.getAttribute = () => '/b'",
                "chart",
                "https://shop.example.com/b",
            ),
        ] {
            let Some(said) = played(LEADS_TO, &made(parts, it)) else {
                return;
            };
            assert_eq!(said, leads_to, "{parts} {it}");
        }
    }

    #[tokio::test]
    async fn no_click_and_no_key_goes_into_a_frame_of_another_site() {
        let (shop, mut drive) = (shop().await, Drive::default());
        let pressed = || {
            let mouse = shop.asked("Input.dispatchMouseEvent");
            mouse.iter().filter(|it| it["type"] != "mouseMoved").count()
        };
        let enter = Step::Press {
            key: "Enter",
            target: None,
            accept: false,
        };
        let wrote = Step::Type {
            target: 7,
            text: "a".to_string(),
        };
        round(&shop, &mut drive, &[]).await.unwrap();
        // One of the page's own is a part of it.
        shop.with(|browser| browser.frame_at = Some("main"));
        let outcome = round(&shop, &mut drive, &[click(false)]).await.unwrap();
        assert_eq!((outcome.done, pressed()), (1, 2));

        // It can come up once the mouse is there.
        for place in [
            |browser: &mut Browser| browser.comes_up = Some("other"),
            |browser: &mut Browser| browser.frame_at = Some("other"),
        ] {
            shop.with(place);
            let outcome = round(&shop, &mut drive, &[click(false)]).await.unwrap();
            assert_eq!(outcome.failed.as_deref(), Some(IN_A_FRAME));
            assert_eq!(pressed(), 2);
            shop.with(|browser| (browser.comes_up, browser.frame_at) = (None, None));
        }

        let frame = json!({ "nodeName": "IFRAME", "frameId": "other" });
        // The page's document does not tell what is in a closed shadow root.
        let around = json!({ "nodeName": "DIV", "shadowRoots": [
            { "shadowRootType": "closed", "children": [{ "children": [frame] }] },
        ] });
        for focused in [frame, around] {
            shop.with(|browser| browser.focused = Some(focused));
            for step in [&enter, &wrote] {
                let outcome = round(&shop, &mut drive, &[step.clone()]).await.unwrap();
                assert_eq!(outcome.failed.as_deref(), Some(IN_A_FRAME));
            }
        }
        assert!(shop.asked("Input.dispatchKeyEvent").is_empty());
        assert!(shop.asked("Input.insertText").is_empty());
        let own = json!({ "nodeName": "IFRAME", "frameId": "main" });
        shop.with(|browser| browser.focused = Some(own));
        let outcome = round(&shop, &mut drive, &[enter, wrote]).await.unwrap();
        assert_eq!((outcome.done, outcome.failed), (2, None));
    }

    /// A page can give the functions of the DOM another meaning for its own
    /// scripts, and so for all that runs among them.
    #[tokio::test]
    async fn nothing_runs_among_the_scripts_of_the_page() {
        let (shop, mut drive) = (shop().await, Drive::default());
        round(&shop, &mut drive, &[]).await.unwrap();
        let wrote = Step::Type {
            target: 7,
            text: "a".to_string(),
        };
        round(&shop, &mut drive, &[wrote, click(false)])
            .await
            .unwrap();
        let evaluated = shop.asked("Runtime.evaluate");
        assert!(evaluated.iter().all(|call| call["contextId"] == 5));
        let resolved = shop.asked("DOM.resolveNode");
        assert!(!resolved.is_empty());
        assert!(resolved.iter().all(|call| call["executionContextId"] == 5));
    }

    #[tokio::test]
    async fn a_text_is_waited_for_where_the_agent_may_read() {
        let (shop, mut drive) = (shop().await, Drive::default());
        let wait = |text: &str| Step::Wait {
            text: Some(text.to_string()),
        };
        // As the document has it, and what only the page's own text has.
        let steps = [wait("all  OF the page"), wait("sign in")];
        let outcome = round(&shop, &mut drive, &steps).await.unwrap();
        assert_eq!((outcome.done, outcome.failed), (2, None));

        let endpoint = format!("http://127.0.0.1:{}", shop.port);
        for (url, closed) in [
            ("http://127.0.0.1:8443/", true),
            ("http://sniper.example.com:8443/", true),
            ("chrome://settings/", true),
            ("https://pay.example.com/", false),
        ] {
            shop.with(|browser| {
                browser.lead("T1", url);
                browser.calls.clear();
            });
            let round = Round {
                steps: &[wait("All of the page")],
                closed: &[8443],
                ..Round::default()
            };
            let outcome = go(&endpoint, &mut drive, round).await.unwrap();
            let why = closed.then(|| NOT_READ.to_string());
            assert_eq!((outcome.done, outcome.failed), (usize::from(!closed), why));
            let asked = shop.asked("Runtime.evaluate");
            assert_eq!(asked.is_empty(), closed, "{url}");
        }
        // One that was looked at when it was read is not taken for Sniper's.
        let mut drive = Drive {
            page: Some(Page::made_up("https://shop.example.com:8443/", "")),
            ..Drive::default()
        };
        shop.with(|browser| browser.lead("T1", "https://shop.example.com:8443/a"));
        let round = Round {
            steps: &[wait("Sign in")],
            closed: &[8443],
            ..Round::default()
        };
        assert_eq!(go(&endpoint, &mut drive, round).await.unwrap().done, 1);
    }

    #[tokio::test]
    async fn the_persons_tab_is_neither_led_elsewhere_nor_closed() {
        let (shop, mut drive) = (shop().await, Drive::default());
        let orders = "https://shop.example.com/orders";
        let outcome = round(&shop, &mut drive, &[Step::Close]).await.unwrap();
        assert_eq!(outcome.failed.as_deref(), Some(NOT_THEIRS));

        let outcome = round(&shop, &mut drive, &[goto(orders)]).await.unwrap();
        assert_eq!((outcome.done, outcome.failed), (1, None));
        let tabs = shop.with(|browser| browser.tabs.clone());
        let tab = |id: &str, url: &str| (id.to_string(), url.to_string());
        assert_eq!(tabs, [tab("T2", orders), tab("T1", SHOP)]);
        // Its own tab is used again.
        round(&shop, &mut drive, &[goto(SHOP)]).await.unwrap();
        assert_eq!(shop.with(|browser| browser.tabs.len()), 2);

        let steps = [Step::Close, Step::Tab { number: 2 }, Step::Close];
        let outcome = round(&shop, &mut drive, &steps).await.unwrap();
        assert_eq!(outcome.done, 2);
        assert_eq!(outcome.failed.as_deref(), Some(NOT_THEIRS));
        assert_eq!(shop.with(|browser| browser.tabs.clone()), [tab("T1", SHOP)]);
        assert_eq!(drive.page.unwrap().tabs.len(), 1);
    }

    #[tokio::test]
    async fn a_tab_the_page_opens_is_the_one_in_use() {
        let (shop, mut drive) = (shop().await, Drive::default());
        let help = "https://shop.example.com/help";
        shop.with(|browser| browser.click = Some(Brings::Tab(help)));
        round(&shop, &mut drive, &[]).await.unwrap();
        let outcome = round(&shop, &mut drive, &[click(false)]).await.unwrap();
        assert_eq!(outcome.notes, ["It opened in a new tab."]);
        assert_eq!(drive.page.as_ref().unwrap().url, help);
        let outcome = round(&shop, &mut drive, &[Step::Close]).await.unwrap();
        assert_eq!((outcome.done, outcome.failed), (1, None));
        assert_eq!(drive.page.unwrap().url, SHOP);
    }

    #[tokio::test]
    async fn a_new_tab_is_read_once_its_page_has_come() {
        let (shop, mut drive) = (shop().await, Drive::default());
        let help = "https://shop.example.com/help";
        round(&shop, &mut drive, &[]).await.unwrap();
        shop.with(|browser| {
            browser.click = Some(Brings::Tab(help));
            browser.on_its_way = 5;
        });
        let outcome = round(&shop, &mut drive, &[click(false)]).await.unwrap();
        assert_eq!(outcome.notes, ["It opened in a new tab."]);
        assert_eq!(drive.page.as_ref().unwrap().url, help);
        // One that stays empty is not waited for.
        shop.with(|browser| browser.click = Some(Brings::Tab("about:blank")));
        let begun = Instant::now();
        let outcome = round(&shop, &mut drive, &[click(false)]).await.unwrap();
        assert_eq!((outcome.done, outcome.failed), (1, None));
        assert!(begun.elapsed() < QUIET / 2);
    }

    #[tokio::test]
    async fn a_tab_that_closes_itself_has_done_its_step() {
        let (shop, mut drive) = (shop().await, Drive::default());
        // Another tab of the agent's, which it did not come from.
        round(&shop, &mut drive, &[goto("https://shop.example.com/a")])
            .await
            .unwrap();
        round(&shop, &mut drive, &[goto(SHOP)]).await.unwrap();
        shop.with(|browser| browser.click = Some(Brings::Tab(SHOP)));
        round(&shop, &mut drive, &[click(false)]).await.unwrap();
        assert!(drive.page.as_ref().unwrap().tabs[0].current);
        shop.with(|browser| {
            browser.add("https://shop.example.com/b");
            browser.click = Some(Brings::Closes);
        });
        let outcome = round(&shop, &mut drive, &[click(false)]).await.unwrap();
        assert_eq!((outcome.done, outcome.failed), (1, None));
        assert_eq!(outcome.notes, ["The tab closed itself."]);
        // The one that it came from is in use again.
        assert_eq!(drive.page.as_ref().unwrap().url, SHOP);
    }

    #[tokio::test]
    async fn a_page_is_waited_for_and_not_what_is_around_it() {
        let (shop, mut drive) = (shop().await, Drive::default());
        round(&shop, &mut drive, &[]).await.unwrap();
        shop.with(|browser| browser.click = Some(Brings::Loads));
        let begun = Instant::now();
        let outcome = round(&shop, &mut drive, &[click(false)]).await.unwrap();
        assert_eq!((outcome.done, outcome.failed), (1, None));
        assert!(begun.elapsed() < QUIET / 2);
    }

    #[tokio::test]
    async fn the_first_tab_of_a_browser_opened_for_it_is_the_agents() {
        let shop = shop().await;
        shop.with(|browser| browser.lead("T1", "about:blank"));
        let mut drive = Drive::default();
        let round = Round {
            steps: &[goto(SHOP), Step::HandOver],
            origins: &["https://shop.example.com".to_string()],
            opened: true,
            ..Round::default()
        };
        let endpoint = format!("http://127.0.0.1:{}", shop.port);
        let outcome = go(&endpoint, &mut drive, round).await.unwrap();
        assert!(outcome.with_person);
        assert_eq!((outcome.done, drive.page), (2, None));
        assert_eq!(shop.with(|browser| browser.tabs.len()), 1);
        assert_eq!(shop.asked("Page.bringToFront").len(), 1);
    }

    #[tokio::test]
    async fn no_click_and_no_key_opens_another_site_than_the_card_has() {
        let (shop, mut drive) = (shop().await, Drive::default());
        round(&shop, &mut drive, &[]).await.unwrap();
        let press = |key, target| Step::Press {
            key,
            target,
            accept: false,
        };
        shop.with(|browser| {
            browser.focused = Some(json!({ "nodeName": "A" }));
            browser.leads_to = "https://pay.example.com/a";
        });
        for step in [
            // Such as on an item of a list that holds a link.
            click(false),
            press("Space", Some(21)),
            press("Enter", Some(21)),
            press("Enter", None),
        ] {
            let steps = [press("Tab", None), step];
            let outcome = round(&shop, &mut drive, &steps).await.unwrap();
            let why = "This would open https://pay.example.com. Use the mark of the link itself, \
                       or goto.";
            assert_eq!((outcome.done, outcome.failed.as_deref()), (1, Some(why)));
        }
        let keys = shop.asked("Input.dispatchKeyEvent");
        assert!(keys.iter().all(|event| event["code"] == "Tab"));
        let mouse = shop.asked("Input.dispatchMouseEvent");
        assert!(mouse.iter().all(|event| event["type"] == "mouseMoved"));
        for leads_to in ["https://shop.example.com/a", ""] {
            shop.with(|browser| browser.leads_to = leads_to);
            let steps = [press("Enter", None), press("Space", None), click(false)];
            let outcome = round(&shop, &mut drive, &steps).await.unwrap();
            assert_eq!((outcome.done, outcome.failed), (3, None));
        }
    }

    #[tokio::test]
    async fn a_tab_that_does_not_stay_is_told() {
        let (shop, mut drive) = (shop().await, Drive::default());
        round(&shop, &mut drive, &[]).await.unwrap();
        for brings in [Brings::NoTab, Brings::Tab("https://shop.example.com/a.zip")] {
            shop.with(|browser| (browser.click, browser.fleeting) = (Some(brings), true));
            let outcome = round(&shop, &mut drive, &[click(false)]).await.unwrap();
            assert_eq!((outcome.done, outcome.failed), (1, None));
            assert_eq!(outcome.notes, [NOT_KEPT]);
            assert_eq!(drive.page.as_ref().unwrap().url, SHOP);
        }
    }

    #[tokio::test]
    async fn a_tab_that_the_person_opens_meanwhile_stays_theirs() {
        let help = "https://shop.example.com/help";
        for (brings, url) in [(Brings::NoTab, SHOP), (Brings::Tab(help), help)] {
            let (shop, mut drive) = (shop().await, Drive::default());
            round(&shop, &mut drive, &[]).await.unwrap();
            shop.with(|browser| {
                browser.click = Some(brings);
                browser.theirs = Some("https://mail.example.com/draft");
            });
            round(&shop, &mut drive, &[click(false)]).await.unwrap();
            assert_eq!(drive.page.as_ref().unwrap().url, url);
            let theirs = shop.with(|browser| browser.tabs[0].0.clone());
            assert!(!drive.own.contains(&theirs));
        }
    }

    #[tokio::test]
    async fn a_tab_that_a_dialog_holds_up_can_be_closed() {
        let (shop, mut drive) = (shop().await, Drive::default());
        round(&shop, &mut drive, &[goto(SHOP)]).await.unwrap();
        shop.with(|browser| browser.held_up = Some("T2"));
        let outcome = round(&shop, &mut drive, &[Step::Close]).await.unwrap();
        assert_eq!((outcome.done, outcome.failed), (1, None));
        assert_eq!(shop.with(|browser| browser.tabs.len()), 1);
        assert!(drive.page.unwrap().text.contains("Sign in"));
    }

    const NOT_THERE: &str =
        "The page has not come yet: the site is slow, or Intercept holds its request. Read the \
         page again later.";
    const NO_WORD_YET: &str =
        "A request of the page has no answer yet: the site is slow, or Intercept holds it. Do not \
         repeat the step. Read the page again later.";

    #[tokio::test]
    async fn a_page_that_does_not_come_is_no_dialog() {
        let (shop, mut drive) = (shop().await, Drive::default());
        shop.with(|browser| browser.click = Some(Brings::Held("Document")));
        let outcome = round(&shop, &mut drive, &[goto(SHOP)]).await.unwrap();
        let why = Some(NOT_THERE);
        assert_eq!((outcome.done, outcome.failed.as_deref()), (0, why));
        assert_eq!(drive.page.as_ref().unwrap().text, NOT_THERE);
        // A later round cannot tell it from a dialog, and names both.
        let error = round(&shop, &mut drive, &[]).await.unwrap_err();
        assert!(error.contains("dialog"), "{error}");
        assert!(error.contains("held by Intercept"), "{error}");
        shop.with(|browser| browser.leaving = None);
        round(&shop, &mut drive, &[]).await.unwrap();
        assert!(drive.page.unwrap().text.contains("Sign in"));
    }

    #[tokio::test]
    async fn a_click_whose_page_does_not_come_is_not_to_be_repeated() {
        let (shop, mut drive) = (shop().await, Drive::default());
        round(&shop, &mut drive, &[]).await.unwrap();
        shop.with(|browser| browser.click = Some(Brings::Held("Document")));
        let outcome = round(&shop, &mut drive, &[click(false)]).await.unwrap();
        assert_eq!((outcome.done, outcome.failed), (1, None));
        assert_eq!(outcome.notes, [NO_WORD_YET]);
        assert_eq!(drive.page.unwrap().text, NOT_THERE);
    }

    #[tokio::test]
    async fn a_click_whose_new_tab_is_held_up_is_done() {
        let (shop, mut drive) = (shop().await, Drive::default());
        round(&shop, &mut drive, &[]).await.unwrap();
        shop.with(|browser| {
            browser.click = Some(Brings::Tab("about:blank"));
            browser.held_up = Some("T2");
        });
        let outcome = round(&shop, &mut drive, &[click(false)]).await.unwrap();
        assert_eq!((outcome.done, outcome.failed), (1, None));
        assert_eq!(outcome.notes, ["It opened in a new tab."]);
        assert_eq!(drive.page.unwrap().text, SLOW);
        assert_eq!(drive.tab.as_deref(), Some("T2"));
    }

    #[tokio::test]
    async fn a_wait_is_for_the_request_of_the_step_before_it() {
        let (shop, mut drive) = (shop().await, Drive::default());
        round(&shop, &mut drive, &[]).await.unwrap();
        shop.with(|browser| browser.click = Some(Brings::Held("Fetch")));
        let begun = Instant::now();
        let steps = [click(false), Step::Wait { text: None }];
        let outcome = round(&shop, &mut drive, &steps).await.unwrap();
        assert_eq!((outcome.done, outcome.failed), (2, None));
        assert_eq!(outcome.notes, [NO_WORD_YET]);
        assert!(begun.elapsed() > QUIET * 2);
    }

    #[tokio::test]
    async fn a_file_is_the_persons_to_choose() {
        let (shop, mut drive) = (shop().await, Drive::default());
        round(&shop, &mut drive, &[]).await.unwrap();
        let on = "Page.setInterceptFileChooserDialog";
        // A page that is only read keeps its windows.
        assert!(shop.asked(on).is_empty());
        shop.with(|browser| browser.click = Some(Brings::File));
        let twice = [click(false), click(false)];
        let outcome = round(&shop, &mut drive, &twice).await.unwrap();
        assert_eq!((outcome.done, outcome.failed.as_deref()), (0, Some(A_FILE)));
        assert_eq!(shop.asked(on), [json!({ "enabled": true })]);
    }

    #[tokio::test]
    async fn a_page_that_came_from_a_form_is_not_loaded_again() {
        let (shop, mut drive) = (shop().await, Drive::default());
        for (came_by, done) in [("form_submit", 0), ("link", 1)] {
            shop.with(|browser| browser.came_by = came_by);
            round(&shop, &mut drive, &[]).await.unwrap();
            let outcome = round(&shop, &mut drive, &[Step::Reload]).await.unwrap();
            assert_eq!(outcome.done, done, "{outcome:?}");
            assert_eq!(shop.asked("Page.reload").len(), done);
        }
    }

    #[tokio::test]
    async fn a_download_is_told() {
        let (shop, mut drive) = (shop().await, Drive::default());
        round(&shop, &mut drive, &[]).await.unwrap();
        shop.with(|browser| browser.click = Some(Brings::Download("orders\n.csv")));
        for step in [click(false), goto("https://shop.example.com/orders.csv")] {
            let outcome = round(&shop, &mut drive, &[step]).await.unwrap();
            assert_eq!((outcome.done, outcome.failed), (1, None));
            assert_eq!(outcome.notes, ["A download began: “orders .csv”."]);
        }
    }

    #[tokio::test]
    async fn a_page_that_is_too_large_is_not_gone() {
        let (shop, mut drive) = (shop().await, Drive::default());
        shop.with(|browser| browser.nodes[1]["name"]["value"] = json!("a".repeat(MESSAGE)));
        let why = "This page is too large to be read here.";
        let read = round(&shop, &mut drive, &[]).await;
        assert_eq!(read.unwrap_err(), why);
        assert_eq!(shop.asked("Accessibility.getFullAXTree").len(), 1);
        let wait = Step::Wait {
            text: Some("a".to_string()),
        };
        let outcome = round(&shop, &mut drive, &[wait]).await.unwrap();
        assert_eq!((outcome.done, outcome.failed.as_deref()), (0, Some(why)));
    }

    #[tokio::test]
    async fn a_browser_that_is_gone_is_said_without_its_address() {
        let mut drive = Drive::default();
        let endpoint = "http://127.0.0.1:1";
        let error = go(endpoint, &mut drive, Round::default()).await;
        assert_eq!(error, Err(NO_ANSWER.to_string()));
    }

    const PAGE: &str = r#"<!doctype html><title>Orders</title><h1>Your orders</h1>
<form onsubmit="say([...new FormData(this).values()].join('|')); return false">
  <input aria-label="Name" name="name" value="old">
  <input aria-label="Secret" name="secret" type="password" value="hunter2">
  <input aria-label="Day" name="day" type="date">
  <select aria-label="Country" name="country">
    <option value="kr">Korea</option><option value="us">United States</option>
  </select>
  <input aria-label="Gift" name="gift" type="checkbox">
  <button>Save</button>
</form>
<p id="said"></p>
<button onclick="say(confirm('Delete it?') ? 'It is deleted' : 'It is kept')">Delete</button>
<button onmouseenter="say('Pointed at')">Price</button>
<button onclick="setTimeout(say, 1500, 'Here at last')">Later</button>
<button onclick="history.pushState({}, '', '/orders/7'); say('Order seven')">Order 7</button>
<a href="/help" target="_blank">Help</a>
<div style="position: relative; width: 200px">
  <button>Under</button>
  <div style="position: absolute; inset: 0; background: white">Cookies</div>
</div>
<iframe title="Chat" src="/chat"></iframe>
<input aria-label="Count" type="number" value="5" oninput="say('Count ' + this.value)">
<div contenteditable="true" oninput="say(this.innerText.trim())"><p><br></p></div>
<label style="display: inline-flex">
  <input type="checkbox" onchange="say(this.checked ? 'News is on' : 'News is off')"
    style="position: absolute; width: 1px; height: 1px; margin: -1px; clip: rect(0, 0, 0, 0)">
  <span style="width: 40px; background: gray"></span>News
</label>
<button onclick="open('/popup', '', 'width=300,height=200')">Sign in</button>
<a href="/slow" target="_blank">Slow</a>
<button>Before</button>
<div role="button" aria-label="Card" style="width: 200px">
  <iframe src="OTHER/pay" style="width: 200px; height: 80px"></iframe>
</div>
<div style="height: 3000px"></div>
<button onclick="say('Far down')">Bottom</button>
<div id="shut" role="button" aria-label="Captcha" style="width: 200px"></div>
<p id="half"></p>
<script>
function say(text) { document.getElementById("said").textContent = text; }
document.getElementById("shut").attachShadow({ mode: "closed" }).innerHTML =
  '<iframe src="OTHER/pay" style="width: 200px; height: 80px"></iframe>';
document.getElementById("half").textContent = "Half of \ud83d";
</script>"#;
    /// A frame of another site, which tells its server of each click and key.
    const PAY: &str = r#"<body style="margin: 0"><button style="width: 100%; height: 80px"
onclick="fetch('/used')" onkeydown="fetch('/used')">Pay</button>"#;
    // In an attribute, `close` alone is that of the document.
    const POPUP: &str =
        r#"<button onclick="opener.say('Signed in'); window.close()">Allow</button>"#;
    const DRAFT: &str = r#"<button>Edit</button>
<script>addEventListener("beforeunload", (event) => event.preventDefault());</script>"#;

    /// What a page seldom has.
    const ODD: &str = r#"<!doctype html><title>Odd</title>
<style>
  html { scroll-behavior: smooth }
  #item { position: relative; left: 0; width: 16px; padding: 0; overflow: hidden }
  .out #item { left: 1100px; transition: left 2s linear }
  #turns { animation: turn 1s linear infinite }
  @keyframes turn { to { rotate: 360deg } }
</style>
<p id="said"></p>
<div id="turns" style="width: 20px">o</div>
<button disabled>Pay</button>
<fieldset disabled><label><input type="checkbox">Terms</label></fieldset>
<button onclick="document.body.className = 'out'">Menu</button><br>
<button id="item" onclick="say('Chosen')">Item</button><br>
<input id="photo" type="file" aria-label="Photo">
<button onclick="photo.click()">Add a photo</button>
<div id="open"></div><div id="shut"></div>
<select aria-label="City" onchange="say('City ' + this.value)">
  <option value="">None</option>
  <optgroup label="Asia"><option value="s">Seoul</option></optgroup>
  <optgroup label="Europe" disabled><option value="p">Paris</option></optgroup>
</select>
<a href="/file">Report</a>
<button>Before</button>
<a href="/help">Near</a>
<a href="OTHER/pay">Bank</a>
<ul role="menu"><li role="menuitem" aria-label="Docs" style="width: fit-content">
  <a href="OTHER/pay">Docs page</a></li></ul>
<ul role="menu"><li role="menuitem" aria-label="Trick" style="width: fit-content">
  <input type="hidden" form="trick" name="assignedSlot">
  <a href="OTHER/pay"><form id="trick"><span>Try it</span></form></a></li></ul>
<svg width="60" height="20"><a xlink:href="OTHER/pay"><text y="15">Chart</text></a></svg>
<a href="OTHER/pay" aria-label="Offer"><button>Loan</button></a>
<form method="post" action="/sent"><button>Order</button></form>
<a href="/held">Held</a>
<a href="/held" target="_blank">Held apart</a>
<a href="/welcome" target="_blank">Welcome</a>
<a href="/file" target="_blank">Print</a>
<button onclick="setTimeout(alert, 1500, 'Late')">Alarm</button>
<div style="height: 3000px"></div>
<button onclick="say('It is the last')">Last</button>
<script>
function say(text) { document.getElementById("said").textContent = text; }
for (const mode of ["open", "closed"]) {
  const name = mode === "open" ? "Open" : "Shut";
  const root = document.getElementById(name.toLowerCase()).attachShadow({ mode });
  root.innerHTML = `<input aria-label="${name} field"><button>${name} part</button>`;
  root.querySelector("button").onclick = () => say(name + " " + root.querySelector("input").value);
}
</script>"#;

    const WELCOME: &str = "<script>alert('Welcome')</script><p>Come in</p>";

    struct Real {
        endpoint: String,
        origins: Vec<String>,
        drive: Drive,
    }

    impl Real {
        async fn does(&mut self, steps: &[Step]) -> (Outcome, Page) {
            let round = Round {
                steps,
                origins: &self.origins,
                ..Round::default()
            };
            let outcome = go(&self.endpoint, &mut self.drive, round).await.unwrap();
            (outcome, self.drive.page.clone().unwrap())
        }
    }

    /// Runs in a browser that is open already, in a tab that it closes again:
    /// `SNIPER_TEST_CDP=<its DevTools port> cargo test --lib -- --ignored a_real_browser`.
    #[tokio::test]
    #[ignore = "needs a browser with a DevTools port"]
    async fn a_real_browser_does_every_step() {
        use axum::{response::Html, routing::get};

        let port = std::env::var("SNIPER_TEST_CDP").expect("SNIPER_TEST_CDP is its port");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let site = format!("http://{}", listener.local_addr().unwrap());
        let chat = "<button onclick=\"parent.say('Said in the chat')\">Send</button>";
        let used = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = used.clone();
        let count = move || {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            async {}
        };
        let pays = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        // Another name, so that it is another site and has a process of its own.
        let other = format!("http://localhost:{}", pays.local_addr().unwrap().port());
        let pay = axum::Router::new()
            .route("/pay", get(|| async { Html(PAY) }))
            .route("/used", get(count));
        tokio::spawn(async move { axum::serve(pays, pay).await.unwrap() });
        let sent = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = sent.clone();
        let order = move || {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            async { Html("<p>Ordered</p>") }
        };
        // As Intercept holds a request until somebody lets it go.
        let go_on = std::sync::Arc::new(tokio::sync::Notify::new());
        let waits = go_on.clone();
        let held = move || {
            let waits = waits.clone();
            async move {
                waits.notified().await;
                Html("<p>It was let go</p>")
            }
        };
        let orders = PAGE.replace("OTHER", &other);
        let odd = ODD.replace("OTHER", &other);
        let row = |n| {
            let took = format!("this.nextSibling.textContent = 'Took {n}'");
            format!("<div><p>Row {n}</p><button onclick=\"{took}\">Take {n}</button><i></i></div>")
        };
        let many: String = (0..5000).map(row).collect();
        let welcome = || async {
            // As long as a site far away takes.
            sleep(Duration::from_millis(500)).await;
            Html(WELCOME)
        };
        let file = || async {
            let attached = "attachment; filename=\"report.txt\"";
            ([(axum::http::header::CONTENT_DISPOSITION, attached)], "a,b")
        };
        let slow = || async {
            sleep(Duration::from_secs(2)).await;
            Html("<p>Here after a while</p>")
        };
        let app = axum::Router::new()
            .route("/", get(move || async move { Html(orders) }))
            .route("/slow", get(slow))
            .route("/popup", get(|| async { Html(POPUP) }))
            .route("/draft", get(|| async { Html(DRAFT) }))
            .route("/chat", get(move || async move { Html(chat) }))
            .route("/odd", get(move || async move { Html(odd) }))
            .route("/many", get(move || async move { Html(many) }))
            .route("/file", get(file))
            .route("/sent", axum::routing::post(order))
            .route("/held", get(held))
            .route("/welcome", get(welcome))
            .route("/help", get(|| async { Html("<p>How to order</p>") }));
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let mut real = Real {
            endpoint: format!("http://127.0.0.1:{port}"),
            origins: vec![site.clone()],
            drive: Drive::default(),
        };
        // The mark on the line that has this name.
        let mark = |page: &Page, name: &str| -> u64 {
            let name = format!("\"{name}\" @");
            let rest = page.text.split_once(&name);
            let (_, rest) = rest.unwrap_or_else(|| panic!("no {name} in\n{}", page.text));
            let number = rest.split([' ', '\n']).next().unwrap();
            number.parse().unwrap()
        };
        let click = |target| Step::Click {
            target,
            accept: false,
        };
        let wrote = |target, text: &str| Step::Type {
            target,
            text: text.to_string(),
        };
        // Each step that is there to be done, and what the page says after it.
        let done = |(outcome, page): (Outcome, Page), says: &str| {
            assert_eq!(outcome.failed, None, "{says}");
            assert!(page.text.contains(says), "no {says} in\n{}", page.text);
            (outcome, page)
        };

        let (_, page) = done(real.does(&[goto(&site)]).await, "Your orders");
        assert!(page.text.contains("\"Secret\" @"), "{}", page.text);
        assert!(page.text.contains("= (7 characters)"), "{}", page.text);
        assert!(!page.text.contains("hunter2"), "{}", page.text);
        assert_eq!(page.title, "Orders");

        let steps = [
            wrote(mark(&page, "Name"), "Kim \"2\""),
            wrote(mark(&page, "Secret"), "other"),
            wrote(mark(&page, "Day"), "2026-12-24"),
            Step::Select {
                target: mark(&page, "Country"),
                text: "United States".to_string(),
            },
            click(mark(&page, "Gift")),
            click(mark(&page, "Save")),
        ];
        let saved = r#"Kim \"2\"|other|2026-12-24|us|on"#;
        let (_, page) = done(real.does(&steps).await, saved);
        let name = mark(&page, "Name");
        let enter = Step::Press {
            key: "Enter",
            target: Some(name),
            accept: false,
        };
        let steps = [wrote(name, ""), enter];
        let (_, page) = done(real.does(&steps).await, "\"|other|2026-12-24");

        let delete = mark(&page, "Delete");
        for (accept, says) in [(false, "It is kept"), (true, "It is deleted")] {
            let step = Step::Click {
                target: delete,
                accept,
            };
            let (outcome, _) = done(real.does(&[step]).await, says);
            assert!(outcome.notes[0].contains("Delete it?"), "{outcome:?}");
        }
        let over = Step::Hover {
            target: mark(&page, "Price"),
        };
        done(real.does(&[over]).await, "Pointed at");
        let later = Step::Wait {
            text: Some("here at LAST".to_string()),
        };
        let steps = [click(mark(&page, "Later")), later];
        done(real.does(&steps).await, "Here at last");
        let steps = [
            Step::Scroll {
                target: None,
                up: false,
            },
            Step::Scroll {
                target: Some(mark(&page, "Bottom")),
                up: false,
            },
            click(mark(&page, "Bottom")),
        ];
        done(real.does(&steps).await, "Far down");
        let steps = [click(mark(&page, "Send"))];
        done(real.does(&steps).await, "Said in the chat");

        let (outcome, _) = real.does(&[click(mark(&page, "Under"))]).await;
        let why = outcome.failed.unwrap();
        assert!(why.contains("covered by div “Cookies”"), "{why}");

        assert!(page.text.contains("= \"5\""), "{}", page.text);
        assert!(page.text.contains("Half of \u{fffd}"), "{}", page.text);
        let steps = [wrote(mark(&page, "Count"), "7")];
        done(real.does(&steps).await, "Count 7");
        let editor = page.text.split_once("textbox @").unwrap().1;
        let editor = editor.lines().next().unwrap().parse().unwrap();
        done(real.does(&[wrote(editor, "A note")]).await, "\"A note\"");
        for says in ["News is on", "News is off"] {
            done(real.does(&[click(mark(&page, "News"))]).await, says);
        }

        // Nothing goes into a frame of another site, wherever it stands.
        for (name, why) in [
            ("Card", "covered by a frame of another site"),
            ("Captcha", IN_A_FRAME),
        ] {
            let (outcome, _) = real.does(&[click(mark(&page, name))]).await;
            let failed = outcome.failed.unwrap();
            assert!(failed.contains(why), "{name}: {failed}");
        }
        for name in ["Before", "Bottom"] {
            let press = |key, target| Step::Press {
                key,
                target,
                accept: false,
            };
            let steps = [press("Tab", Some(mark(&page, name))), press("Enter", None)];
            let (outcome, _) = real.does(&steps).await;
            assert_eq!(
                (outcome.done, outcome.failed.as_deref()),
                (1, Some(IN_A_FRAME)),
                "{name}"
            );
        }
        assert_eq!(used.load(std::sync::atomic::Ordering::SeqCst), 0);

        // The address changes and the page stays, so its marks do too.
        let steps = [click(mark(&page, "Order 7")), click(mark(&page, "Save"))];
        let (_, page) = done(real.does(&steps).await, "|other|");
        assert_eq!(page.url, format!("{site}/orders/7"));

        let (outcome, page) = done(
            real.does(&[click(mark(&page, "Help"))]).await,
            "How to order",
        );
        assert_eq!(outcome.notes, ["It opened in a new tab."]);
        assert_eq!(page.url, format!("{site}/help"));
        let (_, page) = done(real.does(&[Step::Close]).await, "Your orders");

        let steps = [click(mark(&page, "Slow"))];
        done(real.does(&steps).await, "Here after a while");
        done(real.does(&[Step::Close]).await, "Your orders");
        let (_, popup) = done(real.does(&[click(mark(&page, "Sign in"))]).await, "Allow");
        let steps = [click(mark(&popup, "Allow"))];
        let (outcome, _) = done(real.does(&steps).await, "Signed in");
        assert_eq!(outcome.notes, ["The tab closed itself."]);

        let steps = [goto(&format!("{site}/draft"))];
        let (_, draft) = done(real.does(&steps).await, "Edit");
        // A browser asks only where somebody has used the page.
        let steps = [click(mark(&draft, "Edit")), goto(&site)];
        let (outcome, _) = done(real.does(&steps).await, "Your orders");
        assert_eq!(outcome.notes, ["The page asked before it was left."]);

        let steps = [
            goto(&format!("{site}/help")),
            Step::Back,
            goto(&site),
            Step::Reload,
        ];
        let (_, page) = done(real.does(&steps).await, "Your orders");
        // The marks are those of the page before the reload.
        let steps = [Step::Reload, click(mark(&page, "Save"))];
        let (outcome, _) = real.does(&steps).await;
        assert_eq!(
            (outcome.done, outcome.failed.as_deref()),
            (1, Some(CHANGED))
        );

        // What is seldom on a page.
        let odd_page = goto(&format!("{site}/odd"));
        let (_, odd) = done(real.does(&[odd_page.clone()]).await, "Menu");
        // No download is kept, as long as this connection is there.
        let browser = super::Browser::at(&real.endpoint).unwrap();
        let mut denies = browser
            .attach(real.drive.tab.as_ref().unwrap())
            .await
            .unwrap();
        let deny = json!({ "behavior": "deny" });
        denies
            .call("Browser.setDownloadBehavior", deny)
            .await
            .unwrap();
        let on = |name: &str| mark(&odd, name);
        let press = |key, target| Step::Press {
            key,
            target,
            accept: false,
        };
        let city = |text: &str| Step::Select {
            target: on("City"),
            text: text.to_string(),
        };
        for (steps, says) in [
            (vec![click(on("Menu")), click(on("Item"))], "Chosen"),
            (
                vec![wrote(on("Open field"), "a"), click(on("Open part"))],
                "Open a",
            ),
            (
                vec![wrote(on("Shut field"), "b"), click(on("Shut part"))],
                "Shut b",
            ),
            (vec![city("Seoul")], "City s"),
            (vec![click(on("Last"))], "It is the last"),
        ] {
            done(real.does(&steps).await, says);
        }
        for (step, why) in [
            (click(on("Pay")), "is disabled"),
            (press("Enter", Some(on("Pay"))), "takes no keys"),
            (click(on("Terms")), "is disabled"),
            (city("Paris"), "does not offer this choice"),
            (click(on("Photo")), A_FILE),
            (click(on("Add a photo")), A_FILE),
            (wrote(on("Photo"), "a"), "is no text field"),
        ] {
            let (outcome, _) = real.does(&[step]).await;
            let failed = outcome.failed.unwrap();
            assert!(failed.contains(why), "{why}: {failed}");
        }
        for step in [click(on("Report")), goto(&format!("{site}/file"))] {
            let (outcome, _) = done(real.does(&[step]).await, "Menu");
            assert_eq!(outcome.notes, ["A download began: “report.txt”."]);
        }
        // The tab for it is gone at once, and mostly before it can be seen.
        let (outcome, _) = done(real.does(&[click(on("Print"))]).await, "Menu");
        let told = outcome.notes.concat();
        assert!(told.contains("download"), "{told}");
        let steps = [press("Tab", Some(on("Near"))), press("Enter", None)];
        let (outcome, _) = real.does(&steps).await;
        let why = leads_away(&other);
        assert_eq!((outcome.done, outcome.failed), (1, Some(why)));

        // What a click or a key goes through can lead there too.
        let shown = format!("\"Chart\" @{} {other}/pay", on("Chart"));
        assert!(odd.text.contains(&shown), "{}", odd.text);
        for step in [
            click(on("Docs")),
            click(on("Trick")),
            click(on("Chart")),
            click(on("Loan")),
            press("Space", Some(on("Loan"))),
            press("Enter", Some(on("Loan"))),
        ] {
            let (outcome, _) = real.does(&[step.clone()]).await;
            let why = Some(leads_away(&other));
            assert_eq!((outcome.done, outcome.failed), (0, why), "{step:?}");
        }
        // So it does, where the card has that site.
        real.origins.push(other.clone());
        for name in ["Docs", "Trick", "Chart", "Loan"] {
            let (_, odd) = done(real.does(&[odd_page.clone()]).await, "Menu");
            let step = match mark(&odd, name) {
                loan if name == "Loan" => press("Space", Some(loan)),
                link => click(link),
            };
            let (outcome, page) = real.does(&[step]).await;
            assert_eq!(outcome.failed, None, "{name}");
            assert_eq!(page.url, format!("{other}/pay"), "{name}");
        }
        real.origins.pop();

        // A reload sends a form again, and Chrome asks nobody.
        let (_, odd) = done(real.does(&[odd_page.clone()]).await, "Menu");
        let steps = [click(mark(&odd, "Order")), Step::Reload];
        let (outcome, page) = real.does(&steps).await;
        assert!(page.text.contains("Ordered"), "{}", page.text);
        assert_eq!(
            (outcome.done, outcome.failed.as_deref()),
            (1, Some(FROM_A_FORM))
        );
        let sent = || sent.load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(sent(), 1);
        denies.call("Page.reload", json!({})).await.unwrap();
        sleep(Duration::from_secs(1)).await;
        assert_eq!(sent(), 2);

        // One request is held after a click, and one of a goto.
        let (_, odd) = done(real.does(&[odd_page.clone()]).await, "Menu");
        let (outcome, page) = real.does(&[click(mark(&odd, "Held"))]).await;
        assert_eq!((outcome.done, outcome.failed), (1, None));
        assert_eq!(outcome.notes, [NO_ANSWER_YET]);
        assert_eq!(page.text, NOT_COME);
        let (outcome, _) = real.does(&[Step::Wait { text: None }]).await;
        assert_eq!(outcome.failed.as_deref(), Some(SLOW));
        go_on.notify_one();
        sleep(Duration::from_secs(1)).await;
        done(real.does(&[]).await, "It was let go");
        let (_, odd) = done(real.does(&[odd_page.clone()]).await, "Menu");
        // A tab that has had no page yet does answer.
        let (outcome, _) = real.does(&[click(mark(&odd, "Held apart"))]).await;
        assert_eq!((outcome.done, outcome.failed), (1, None));
        let notes = ["It opened in a new tab.", "It is still loading."];
        assert_eq!(outcome.notes, notes);
        go_on.notify_one();
        sleep(Duration::from_secs(1)).await;
        done(real.does(&[]).await, "It was let go");
        done(real.does(&[Step::Close]).await, "Menu");
        let (outcome, page) = real.does(&[goto(&format!("{site}/held"))]).await;
        let why = Some(NOT_COME);
        assert_eq!((outcome.done, outcome.failed.as_deref()), (0, why));
        assert_eq!(page.text, NOT_COME);
        go_on.notify_one();
        sleep(Duration::from_secs(1)).await;
        done(real.does(&[]).await, "It was let go");

        // The person opens a tab in the middle of a round.
        let (_, page) = done(real.does(&[goto(&site)]).await, "Your orders");
        let steps = [
            click(mark(&page, "Later")),
            Step::Wait {
                text: Some("Here at last".to_string()),
            },
            click(mark(&page, "Help")),
        ];
        let opens = async {
            sleep(Duration::from_secs(1)).await;
            let draft = json!({ "url": format!("{site}/draft") });
            denies.call("Target.createTarget", draft).await.unwrap()
        };
        let (answer, theirs) = tokio::join!(real.does(&steps), opens);
        let (outcome, _) = done(answer, "How to order");
        assert_eq!(outcome.notes, ["It opened in a new tab."]);
        let theirs = theirs["targetId"].as_str().unwrap();
        assert!(!real.drive.own.contains(theirs));
        let (_, page) = done(real.does(&[Step::Close]).await, "Your orders");
        assert!(page.tabs.iter().any(|tab| tab.id == theirs), "{page:?}");
        let close = json!({ "targetId": theirs });
        denies.call("Target.closeTarget", close).await.unwrap();

        // An alert while the page loads, and one in a new tab.
        let said = "The page said “Welcome”.";
        let welcome = goto(&format!("{site}/welcome"));
        let (outcome, _) = done(real.does(&[welcome]).await, "Come in");
        assert_eq!(outcome.notes, [said]);
        let (_, odd) = done(real.does(&[odd_page]).await, "Menu");
        let step = click(mark(&odd, "Welcome"));
        let (outcome, _) = done(real.does(&[step]).await, "Come in");
        assert_eq!(outcome.notes, ["It opened in a new tab.", said]);
        done(real.does(&[Step::Close]).await, "Menu");
        // One that comes up with nobody there holds up the page, and not the
        // browser.
        done(real.does(&[click(mark(&odd, "Alarm"))]).await, "Menu");
        sleep(Duration::from_secs(2)).await;
        let (outcome, page) = real.does(&[Step::Reload]).await;
        assert_eq!(outcome.failed.as_deref(), Some(SLOW));
        assert!(page.tabs.iter().any(|tab| tab.current), "{page:?}");
        let (outcome, _) = real.does(&[Step::Close]).await;
        assert_eq!(outcome.failed, None);

        // 20,000 elements.
        let begun = Instant::now();
        let steps = [goto(&format!("{site}/many"))];
        let (_, many) = done(real.does(&steps).await, "\"Take 4999\"");
        assert!(begun.elapsed() < CALL, "{:?}", begun.elapsed());
        let steps = [click(mark(&many, "Take 4999"))];
        done(real.does(&steps).await, "Took 4999");
        // The person stops the agent in the middle of a round.
        let never = [Step::Wait {
            text: Some("Never".to_string()),
        }];
        let stopped = timeout_at(Instant::now() + CALL / 5, real.does(&never)).await;
        assert!(stopped.is_err());
        let steps = [click(mark(&many, "Take 7"))];
        done(real.does(&steps).await, "Took 7");
        let (outcome, _) = real.does(&[Step::Close]).await;
        assert_eq!(outcome.failed, None);
    }

    #[test]
    fn a_frame_of_another_site_is_left_out() {
        let frame = |id: &str, url: &str| json!({ "frame": { "id": id, "url": url } });
        let mut page = frame("page", "https://shop.example.com/a");
        let mut other = frame("other", "https://pay.example.com/");
        other["childFrames"] = json!([frame("inside", "https://shop.example.com/b")]);
        page["childFrames"] = json!([
            frame("same", "https://shop.example.com/c"),
            frame("written", "about:srcdoc"),
            other,
            frame("data", "data:text/html,a"),
        ]);
        let mut ids: Vec<_> = shown_frames(&page).into_iter().map(|(id, _)| id).collect();
        ids.sort();
        assert_eq!(ids, ["page", "same", "written"]);
    }
}
