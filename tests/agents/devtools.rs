// Stands in for the DevTools port of a browser: one window whose pages are made
// up. It writes down what it was asked to do.

use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex},
};

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use tokio_tungstenite::tungstenite::Message;

/// What a click on a mark, or a key, brings up.
#[derive(Clone, Copy)]
#[allow(dead_code)]
pub enum Brings {
    Dialog(&'static str, &'static str),
    Page(&'static str),
    Tab(&'static str),
    /// Another name for the button itself.
    Name(&'static str),
    /// Another page, which asks for an OK while it loads.
    Asks(&'static str),
    /// Requests: one of the page that is left, that of the next page, and one of
    /// a frame of another site, whose end is told elsewhere.
    Loads,
    /// The end of the tab.
    Closes,
    /// The window that asks for a file.
    File,
    /// A tab that is gone again at once.
    NoTab,
    /// A download with this name.
    Download(&'static str),
    /// A request of this kind that gets no answer.
    Held(&'static str),
}

#[derive(Default)]
pub struct Browser {
    /// The tabs and their URLs, the front one first.
    pub tabs: Vec<(String, String)>,
    /// The nodes of every page, as `Accessibility.getFullAXTree` gives them.
    pub nodes: Vec<Value>,
    pub snapshot: Value,
    pub click: Option<Brings>,
    /// Why a click does not reach an element.
    pub covered: &'static str,
    /// Whether the elements are in a frame of the page's own site.
    pub framed: bool,
    /// Whether the element has a label, which a click does reach.
    pub label: bool,
    /// The frame that stands where the mouse is, and the one that comes up there
    /// once the mouse does.
    pub frame_at: Option<&'static str>,
    pub comes_up: Option<&'static str>,
    /// The kind of a dialog that comes up as soon as somebody connects.
    pub open: Option<&'static str>,
    /// The tab with one that was there before. Chrome says nothing of it, and the
    /// page answers nothing.
    pub held_up: Option<&'static str>,
    /// The tabs that a page opened, and the one it is in.
    pub opened_by: HashMap<String, String>,
    /// A tab that the person opens right after a click.
    pub theirs: Option<&'static str>,
    /// Whether a new tab is gone as soon as somebody connects to it.
    pub fleeting: bool,
    /// The tab whose next page does not come. Chrome answers nothing about a
    /// page from the request for the next one until that is there.
    pub leaving: Option<String>,
    /// How often a new tab still says that its page has not come.
    pub on_its_way: usize,
    /// Whether the page asks before it is left.
    pub holds_on: bool,
    /// What `DOM.describeNode` says of the element that has the keys.
    pub focused: Option<Value>,
    /// Where the link leads that has the keys, or would have the click.
    pub leads_to: &'static str,
    /// How the browser came to the page, as its history has it.
    pub came_by: &'static str,
    /// Counts up when a tab shows another document.
    pub documents: HashMap<String, usize>,
    pub calls: Vec<(String, Value)>,
}

#[derive(Clone)]
pub struct Devtools {
    pub port: u16,
    browser: Arc<Mutex<Browser>>,
}

impl Devtools {
    /// Must be called in a runtime.
    pub async fn start(browser: Browser) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let devtools = Self {
            port: listener.local_addr().unwrap().port(),
            browser: Arc::new(Mutex::new(browser)),
        };
        let served = devtools.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(served.clone().serve(stream));
            }
        });
        devtools
    }

    /// Makes Sniper take this for the Chrome it opened: what a browser leaves in
    /// its profile, with this process for the browser's.
    #[allow(dead_code)]
    pub fn runs_in(&self, data_dir: &Path, proxy: &str) {
        let profile = data_dir.join("browser-profiles").join("chrome");
        std::fs::create_dir_all(&profile).unwrap();
        let owner = json!({
            "pid": std::process::id(), "exe": std::env::current_exe().unwrap(),
            "proxy": proxy, "devtools_port": true,
        });
        std::fs::write(profile.join("sniper-browser.json"), owner.to_string()).unwrap();
        let port = format!("{}\n/devtools/browser/a", self.port);
        std::fs::write(profile.join("DevToolsActivePort"), port).unwrap();
    }

    pub fn with<T>(&self, change: impl FnOnce(&mut Browser) -> T) -> T {
        change(&mut self.browser.lock().unwrap())
    }

    /// The calls of one method, and what each was given.
    #[allow(dead_code)]
    pub fn asked(&self, method: &str) -> Vec<Value> {
        self.with(|browser| {
            let calls = browser.calls.iter().filter(|call| call.0 == method);
            calls.map(|call| call.1.clone()).collect()
        })
    }

    async fn serve(self, mut stream: TcpStream) {
        let mut head = [0; 2048];
        let read = stream.peek(&mut head).await.unwrap_or(0);
        let head = String::from_utf8_lossy(&head[..read]).into_owned();
        let path = head.split_whitespace().nth(1).unwrap_or_default();
        if let Some(tab) = path.strip_prefix("/devtools/page/") {
            assert!(!head.to_lowercase().contains("origin:"), "{head}");
            return self.page(tab.to_string(), stream).await;
        }
        let _ = stream.read(&mut [0; 2048]).await;
        let tab = |(id, url): &(String, String)| json!({ "id": id, "type": "page", "title": format!("Title of {id}"), "url": url });
        let answer = self.with(|browser| {
            if path.starts_with("/json/new") {
                assert!(head.starts_with("PUT "), "{head}");
                browser.add("about:blank");
                return tab(&browser.tabs[0]);
            }
            if let Some(id) = path.strip_prefix("/json/close/") {
                browser.tabs.retain(|(tab, _)| tab != id);
            }
            let mut list: Vec<Value> = browser.tabs.iter().map(tab).collect();
            list.push(json!({ "id": "worker", "type": "service_worker", "url": "" }));
            Value::from(list)
        });
        let answer = answer.to_string();
        let answer = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
             connection: close\r\n\r\n{answer}",
            answer.len()
        );
        let _ = stream.write_all(answer.as_bytes()).await;
    }

    async fn page(self, tab: String, stream: TcpStream) {
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        if tab != "T1" && self.with(|browser| browser.fleeting) {
            return self.with(|browser| browser.tabs.retain(|(id, _)| *id != tab));
        }
        // What the page answers once its dialog is closed.
        let mut held = None;
        while let Some(Ok(Message::Text(call))) = socket.next().await {
            let leaving = |browser: &mut Browser| browser.leaving.as_ref() == Some(&tab);
            if self.with(|browser| browser.held_up == Some(&tab) || leaving(browser)) {
                continue;
            }
            let call: Value = serde_json::from_str(&call).unwrap();
            let method = call["method"].as_str().unwrap();
            if call["params"].get("promptText") == Some(&Value::Null) {
                let error = json!({ "code": -32602, "message": "Invalid parameters" });
                let answer = json!({ "id": call["id"], "error": error });
                let _ = socket.send(Message::text(answer.to_string())).await;
                continue;
            }
            let (result, event) =
                self.with(|browser| browser.answer(&tab, method, &call["params"]));
            let mut answer = json!({ "id": call["id"], "result": result });
            if let Some(why) = answer["result"].get("refused") {
                answer = json!({ "id": call["id"], "error": { "message": why } });
            }
            if method != "Page.close"
                && !self.with(|browser| browser.tabs.iter().any(|(id, _)| *id == tab))
            {
                return;
            }
            let more = event.as_ref().and_then(Value::as_array);
            for event in more
                .into_iter()
                .flatten()
                .chain(event.as_ref().filter(|it| it.is_object()))
            {
                let _ = socket.send(Message::text(event.to_string())).await;
            }
            if method == "Page.navigate" && self.with(leaving) {
                continue;
            }
            if event.is_some_and(|event| event["method"] == "Page.javascriptDialogOpening") {
                held = Some(answer);
                continue;
            }
            // As Chrome tells half of an emoji that a page cut in two.
            let answer = answer.to_string().replace("HALF", "\\ud83d");
            let _ = socket.send(Message::text(answer)).await;
            if method == "Page.handleJavaScriptDialog" {
                if let Some(held) = held.take() {
                    let _ = socket.send(Message::text(held.to_string())).await;
                }
            }
            if method == "Page.close" {
                return;
            }
        }
    }
}

impl Browser {
    /// A page with a button that signs in, `@21`, and a field, `@7`.
    #[allow(dead_code)]
    pub fn sign_in(url: &str) -> Self {
        let node = |id: u64, role: &str, name: &str, children: &[&str]| {
            json!({
                "nodeId": id.to_string(), "backendDOMNodeId": id, "childIds": children,
                "role": { "value": role }, "name": { "value": name },
            })
        };
        let mut browser = Self {
            nodes: vec![
                node(1, "RootWebArea", "", &["21", "7"]),
                node(21, "button", "Sign in", &[]),
                node(7, "textbox", "Name", &[]),
            ],
            ..Self::default()
        };
        browser.add(url);
        browser
    }

    pub fn add(&mut self, url: &str) {
        let id = format!("T{}", self.documents.len() + 1);
        self.documents.insert(id.clone(), 1);
        self.tabs.insert(0, (id, url.to_string()));
    }

    /// Shows another page in a tab.
    pub fn lead(&mut self, tab: &str, url: &str) {
        *self.documents.entry(tab.to_string()).or_default() += 1;
        if let Some(tab) = self.tabs.iter_mut().find(|(id, _)| id == tab) {
            tab.1 = url.to_string();
        }
    }

    fn answer(&mut self, tab: &str, method: &str, params: &Value) -> (Value, Option<Value>) {
        self.calls.push((method.to_string(), params.clone()));
        let event =
            |method: &str, params: Value| Some(json!({ "method": method, "params": params }));
        let result = match method {
            "Page.getFrameTree" => {
                let url = self.tabs.iter().find(|(id, _)| id == tab);
                let document = format!("{tab}-{}", self.documents[tab]);
                let mut url = url.map(|tab| tab.1.as_str());
                if tab != "T1" && self.on_its_way > 0 {
                    self.on_its_way -= 1;
                    url = Some(":");
                }
                let mut tree = json!({ "frame": {
                    "id": "main", "loaderId": document, "url": url,
                } });
                if self.framed {
                    let inside = json!({ "id": "inside", "loaderId": "inside", "url": url });
                    tree["childFrames"] = json!([{ "frame": inside }]);
                }
                json!({ "frameTree": tree })
            }
            "Accessibility.getFullAXTree" => json!({ "nodes": self.nodes }),
            "DOMSnapshot.captureSnapshot" => self.snapshot.clone(),
            "DOM.getContentQuads" => json!({ "quads": [
                // A line that is broken begins with an empty part.
                [5, 5, 5, 5, 5, 5, 5, 5],
                [10, 20, 110, 20, 110, 60, 10, 60],
            ] }),
            "Page.createIsolatedWorld" => json!({
                "executionContextId": if params["frameId"] == "inside" { 6 } else { 5 },
            }),
            // An element is only to be had in a world of its own frame.
            "DOM.resolveNode"
                if params["executionContextId"] != if self.framed { 6 } else { 5 } =>
            {
                json!({ "refused": "Node with given id does not belong to the document" })
            }
            "DOM.resolveNode" => json!({ "object": {
                "objectId": if params["backendNodeId"] == 30 { "label" } else { "node" },
            } }),
            "DOM.getNodeForLocation" => json!({ "backendNodeId": 21, "frameId": "main" }),
            "DOM.describeNode" => json!({ "node": match params["objectId"].as_str() {
                Some("focused") => self.focused.clone().unwrap(),
                Some("label") => json!({ "nodeName": "LABEL", "backendNodeId": 30 }),
                _ => json!({ "nodeName": "IFRAME", "frameId": self.frame_at }),
            } }),
            "Runtime.callFunctionOn" => {
                let function = params["functionDeclaration"].as_str().unwrap();
                if function.contains("this.labels") && self.label {
                    return (json!({ "result": { "objectId": "label" } }), None);
                }
                let looks = function.contains("elementFromPoint");
                if looks && !function.contains("is covered by") {
                    return (json!({ "result": { "objectId": "under" } }), None);
                }
                if matches!(params["objectId"].as_str(), Some("focused" | "under")) {
                    return (json!({ "result": { "value": self.leads_to } }), None);
                }
                let answer = match function.contains("elementFromPoint") {
                    true if params["objectId"] == "label" => "",
                    true => self.covered,
                    false if function.contains("selectAllChildren") => "type",
                    false => "",
                };
                json!({ "result": { "value": answer } })
            }
            "Runtime.evaluate" => {
                let expression = params["expression"].as_str().unwrap();
                if expression.contains("MutationObserver") {
                    json!({ "result": { "value": true } })
                } else if expression.contains("activeElement") {
                    json!({ "result": { "objectId": self.focused.as_ref().map(|_| "focused") } })
                } else {
                    json!({ "result": { "value": "All of the page" } })
                }
            }
            "Page.getLayoutMetrics" => json!({
                "cssVisualViewport": { "clientWidth": 1000, "clientHeight": 500 },
            }),
            "Target.getTargets" => {
                let info = |(id, url): &(String, String)| {
                    let mut info = json!({ "targetId": id, "type": "page", "url": url });
                    if let Some(opener) = self.opened_by.get(id) {
                        info["openerId"] = json!(opener);
                    }
                    info
                };
                json!({ "targetInfos": self.tabs.iter().map(info).collect::<Vec<_>>() })
            }
            "Page.getNavigationHistory" => json!({ "currentIndex": 1, "entries": [
                { "id": 3, "url": "https://other.example.com/" },
                { "id": 4, "url": "https://shop.example.com/", "transitionType": self.came_by },
            ] }),
            "Page.enable" | "Page.navigate" if self.open.is_some() || self.holds_on => {
                let leaves = method == "Page.navigate";
                if leaves {
                    self.lead(tab, params["url"].as_str().unwrap());
                }
                let kind = if leaves {
                    Some("beforeunload")
                } else {
                    self.open
                };
                // Chrome leaves out what a dialog has none of.
                let dialog = |kind| json!({ "type": kind, "message": "Sure?" });
                let event = |kind| event("Page.javascriptDialogOpening", dialog(kind));
                return (json!({}), kind.and_then(event));
            }
            "Page.navigate" => {
                if let Some(Brings::Held(kind)) = self.click {
                    self.leaving = Some(tab.to_string());
                    let asked = json!({ "requestId": "page", "type": kind, "frameId": "main" });
                    return (json!({}), event("Network.requestWillBeSent", asked));
                }
                if let Some(Brings::Download(name)) = self.click {
                    let result = json!({ "errorText": "net::ERR_ABORTED", "isDownload": true });
                    let begun = json!({ "suggestedFilename": name });
                    return (result, event("Page.downloadWillBegin", begun));
                }
                self.lead(tab, params["url"].as_str().unwrap());
                json!({ "frameId": "main" })
            }
            "Page.handleJavaScriptDialog" => {
                self.open = None;
                json!({})
            }
            "Page.close" => {
                self.tabs.retain(|(id, _)| id != tab);
                json!({})
            }
            "Input.dispatchMouseEvent" if params["type"] == "mouseMoved" => {
                self.frame_at = self.comes_up.or(self.frame_at);
                json!({})
            }
            "Input.dispatchMouseEvent" if params["type"] == "mouseReleased" => {
                let event = match self.click {
                    Some(Brings::Dialog(kind, message)) => {
                        let url = &self.tabs.iter().find(|(id, _)| id == tab).unwrap().1;
                        let dialog = json!({
                            "type": kind, "message": message, "url": url, "defaultPrompt": "",
                        });
                        event("Page.javascriptDialogOpening", dialog)
                    }
                    Some(Brings::Asks(url)) => {
                        self.lead(tab, url);
                        let dialog = json!({ "type": "confirm", "message": "OK?", "url": url });
                        event("Page.javascriptDialogOpening", dialog)
                    }
                    Some(Brings::Page(url)) => {
                        self.lead(tab, url);
                        None
                    }
                    Some(Brings::Tab(url)) => {
                        self.add(url);
                        let id = self.tabs[0].0.clone();
                        self.opened_by.insert(id, tab.to_string());
                        event("Page.windowOpen", json!({ "url": url }))
                    }
                    Some(Brings::Loads) => {
                        let asked = |id: &str, kind: &str, frame: &str| {
                            let asked = json!({ "requestId": id, "type": kind, "frameId": frame });
                            event("Network.requestWillBeSent", asked)
                        };
                        let page = json!({ "requestId": "page" });
                        Some(json!([
                            asked("left", "Fetch", "main"),
                            asked("page", "Document", "main"),
                            event("Network.loadingFinished", page),
                            asked("frame", "Document", "other"),
                        ]))
                    }
                    Some(Brings::Held(kind)) => {
                        self.leaving = (kind == "Document").then(|| tab.to_string());
                        let asked = json!({ "requestId": "page", "type": kind, "frameId": "main" });
                        event("Network.requestWillBeSent", asked)
                    }
                    Some(Brings::Closes) => {
                        self.tabs.retain(|(id, _)| id != tab);
                        None
                    }
                    Some(Brings::NoTab) => event("Page.windowOpen", json!({})),
                    Some(Brings::File) => event("Page.fileChooserOpened", json!({})),
                    Some(Brings::Download(name)) => event(
                        "Page.downloadWillBegin",
                        json!({ "suggestedFilename": name }),
                    ),
                    Some(Brings::Name(name)) => {
                        self.nodes[1]["name"]["value"] = json!(name);
                        None
                    }
                    None => None,
                };
                if let Some(url) = self.theirs.take() {
                    self.add(url);
                }
                return (json!({}), event);
            }
            _ => json!({}),
        };
        (result, None)
    }
}
