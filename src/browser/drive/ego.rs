//! ego lite, through its own command. It keeps the agent's tabs in a task space
//! of their own, beside the person's.

use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::LazyLock,
    time::Duration,
};

use serde::Deserialize;
use serde_json::{json, Value};
use tokio::{
    io::AsyncWriteExt,
    process::Command,
    time::{sleep, timeout, Instant},
};
use uuid::Uuid;

use super::{
    dialog_note, leads_away, tree, went_on, Drive, Outcome, Page, Round, Step, Tab, CHANGED,
    FROM_A_FORM, IN_A_FRAME, NOT_READ, NOT_THEIRS, SLOW, WITH_PERSON,
};

const SCRIPT: &str = include_str!("ego.js");
/// How long a round may take in all.
const ROUND: Duration = Duration::from_secs(120);
/// How long ego may take to listen after Sniper opened it.
const STARTS: Duration = Duration::from_secs(25);

pub const NOT_SET_UP: &str =
    "The command that drives ego lite is not there. Ask the person to finish the setup that ego \
     lite begins with.";
const NO_ANSWER: &str = "ego lite does not answer. Ask the person to look at it.";
const BROKE: &str = "ego lite broke off in the middle. Read the page to see how far it came.";

pub async fn go(server: &str, drive: &mut Drive, round: Round<'_>) -> Result<Outcome, String> {
    let command = super::super::command_found("ego-browser").ok_or(NOT_SET_UP)?;
    run(&command, server, drive, round).await
}

/// What the script says when it comes to its end.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Answer {
    /// Why no step was begun.
    stopped: Option<String>,
    done: usize,
    failed: Option<Failed>,
    notes: Vec<String>,
    dialogs: Vec<Dialog>,
    page: Option<Read>,
    /// Why the page could not be read.
    unread: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Failed {
    WentOn { went_on: String },
    LeadsTo { leads_to: String },
    Text(String),
}

#[derive(Debug, Deserialize)]
struct Dialog {
    kind: String,
    said: String,
    ok: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Read {
    document: String,
    text: String,
    url: String,
    title: String,
    tabs: Vec<ReadTab>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ReadTab {
    id: String,
    title: String,
    url: String,
    current: bool,
}

/// Where the rounds of this run of Sniper have their files. It stays when they
/// end: a script that sees it and not its file knows that its round is over.
static ROUNDS: LazyLock<PathBuf> =
    LazyLock::new(|| std::env::temp_dir().join(format!("sniper-rounds-{}", Uuid::new_v4())));

/// A file that is there for as long as a round may go on. ego runs the script
/// elsewhere, where the end of its command need not reach, so the script looks
/// for this before each step.
struct Leave(PathBuf);

impl Leave {
    fn new() -> std::io::Result<Self> {
        // Something may have cleared the temporary files since the last round.
        std::fs::create_dir_all(&*ROUNDS)?;
        let path = ROUNDS.join(Uuid::new_v4().to_string());
        std::fs::File::create_new(&path).map(|_| Self(path))
    }
}

impl Drop for Leave {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

async fn run(
    command: &Path,
    server: &str,
    drive: &mut Drive,
    round: Round<'_>,
) -> Result<Outcome, String> {
    let page = drive.page.as_ref();
    let wanted = match round.tab {
        None => None,
        Some(number) => {
            let tab = page.and_then(|page| page.tab(number));
            let tab = tab.ok_or(format!("There is no tab {number} in the last answer."))?;
            Some(tab.id.clone())
        }
    };
    // Unknown to the pages, which could have a line of theirs printed.
    let mark = format!("sniper-{} ", Uuid::new_v4().simple());
    let leave = Leave::new().map_err(|_| "Sniper cannot write a temporary file.")?;
    let given = json!({
        "mark": mark,
        "folder": ROUNDS.to_string_lossy(),
        "leave": leave.0.to_string_lossy(),
        "space": drive.space,
        "creates": matches!(round.steps.first(), Some(Step::Goto { .. })),
        "takes": round.take,
        "tab": wanted.as_ref().or(drive.tab.as_ref()),
        "wants": wanted,
        "tabs": page.iter().flat_map(|page| &page.tabs)
            .map(|tab| (tab.number.to_string(), Value::from(&*tab.id)))
            .collect::<serde_json::Map<_, _>>(),
        "document": page.map(|page| &page.document),
        "lines": round.steps.iter().filter_map(|step| {
            let target = step.target()?;
            Some((target.to_string(), Value::from(page?.line(target)?)))
        }).collect::<serde_json::Map<_, _>>(),
        "origins": round.origins,
        "known": round.known(page),
        "closed": round.closed,
        "steps": round.steps,
        "changed": CHANGED,
        "from_a_form": FROM_A_FORM,
        "not_theirs": NOT_THEIRS,
        "in_a_frame": IN_A_FRAME,
        "not_read": NOT_READ,
        "slow": SLOW,
    });
    let script = script(&given);
    // A round that is stopped, or whose answer is lost, leaves another page than
    // the one that was read.
    drive.page = None;
    let until = Instant::now() + if round.opened { STARTS } else { Duration::ZERO };
    let answer = loop {
        let answer = ask(command, server, &script, &mark).await?;
        let begun = (answer.as_ref()).is_ok_and(|it| it.stopped.as_deref() != Some("not_ready"));
        if begun || Instant::now() >= until {
            break answer.map_err(|said| match &*said {
                "" => NO_ANSWER.to_string(),
                said => format!("{NO_ANSWER} It said: {said}"),
            })?;
        }
        sleep(Duration::from_secs(1)).await;
    };
    outcome(answer, drive, round)
}

/// The script with the data in its place.
fn script(given: &Value) -> String {
    SCRIPT.replacen("\"GIVEN\"", &literal(given), 1)
}

/// JSON that is also a literal of JavaScript, wherever the script is put.
fn literal(value: &Value) -> String {
    let json = value.to_string();
    json.replace('<', "\\u003c")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

/// Runs the script. The error inside is what ego said last where the script did
/// not come to its steps, as while ego starts.
async fn ask(
    command: &Path,
    server: &str,
    script: &str,
    mark: &str,
) -> Result<Result<Answer, String>, String> {
    let work = async {
        let mut child = Command::new(command)
            .arg(format!("--ego-server-name={server}"))
            .arg("nodejs")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        // Not as an argument: other users of this machine read those.
        if let Some(mut stdin) = child.stdin.take() {
            // One that ends at once reads nothing of it.
            let _ = stdin.write_all(script.as_bytes()).await;
        }
        child.wait_with_output().await
    };
    let slow = "ego lite took too long. Read the page to see how far it came.";
    let output = match timeout(ROUND, work).await.map_err(|_| slow)? {
        Ok(output) => output,
        Err(error) => return Ok(Err(error.to_string())),
    };
    // ego's own lines are around those of the script. Which of the two it
    // writes them to differs from version to version.
    let printed =
        [output.stdout, output.stderr].map(|it| String::from_utf8_lossy(&it).into_owned());
    let lines = || printed.iter().flat_map(|it| it.lines());
    let Some(last) = lines().filter_map(|line| line.strip_prefix(mark)).last() else {
        let said = lines().map(str::trim).rfind(|line| !line.is_empty());
        return Ok(Err(said.unwrap_or_default().chars().take(200).collect()));
    };
    let answer = serde_json::from_str(last);
    answer.map(Ok).map_err(|_| BROKE.to_string())
}

fn outcome(answer: Answer, drive: &mut Drive, round: Round<'_>) -> Result<Outcome, String> {
    if let Some(stopped) = answer.stopped {
        return match stopped.as_str() {
            "with_person" => Ok(Outcome {
                failed: Some(WITH_PERSON.to_string()),
                with_person: true,
                ..Outcome::default()
            }),
            "old" => Err(
                "This ego lite is older than Sniper needs. Ask the person to update it."
                    .to_string(),
            ),
            "no_space" => {
                Err("You have no page open in ego lite. Open one with browser_do.".to_string())
            }
            "closed" => Err("This tab is closed.".to_string()),
            _ => Err(NO_ANSWER.to_string()),
        };
    }
    let mut notes: Vec<String> = Vec::new();
    for dialog in &answer.dialogs {
        let said = tree::folded(&dialog.said);
        notes.push(dialog_note(&dialog.kind, &said, dialog.ok));
    }
    notes.extend(answer.notes);
    let with_person =
        answer.done == round.steps.len() && matches!(round.steps.last(), Some(Step::HandOver));
    drive.tab = None;
    drive.page = match answer.page {
        _ if with_person => None,
        Some(read) => {
            let tabs: Vec<Tab> = read
                .tabs
                .into_iter()
                .enumerate()
                .map(|(at, tab)| Tab {
                    number: at + 1,
                    title: tree::folded(&tab.title),
                    url: tab.url,
                    current: tab.current,
                    id: tab.id,
                })
                .collect();
            drive.tab = tabs
                .iter()
                .find(|tab| tab.current)
                .map(|tab| tab.id.clone());
            Some(Page {
                url: read.url,
                title: tree::folded(&read.title),
                text: read.text,
                tabs,
                document: read.document,
                hides_links: true,
            })
        }
        None => {
            let why = answer.unread.as_deref().unwrap_or(super::NO_TAB);
            Some(Page::not_shown(why, Vec::new()))
        }
    };
    Ok(Outcome {
        done: answer.done,
        failed: answer.failed.map(|failed| match failed {
            Failed::WentOn { went_on: url } => went_on(&url),
            Failed::LeadsTo { leads_to } => leads_away(&leads_to),
            Failed::Text(why) => tree::folded(&why),
        }),
        notes,
        with_person,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_agent_wrote_stays_a_value_in_the_script() {
        let text = "\"'`\\ ${1}\n\r</script>\u{2028}\u{2029}<!-- \"GIVEN\"";
        let given = json!({ "steps": [{ "do": "type", "target": 7, "text": text }] });
        let literal = literal(&given);
        assert!(!literal.contains(['<', '\n', '\r', '\u{2028}', '\u{2029}']));
        assert_eq!(serde_json::from_str::<Value>(&literal).unwrap(), given);
        let whole = script(&given);
        let (before, after) = SCRIPT.split_once("\"GIVEN\"").unwrap();
        assert_eq!(whole, format!("{before}{literal}{after}"));
    }

    #[test]
    fn a_link_in_ego_is_looked_for_where_the_mouse_and_the_keys_are() {
        let (_, function) = SCRIPT.split_once("const leadsTo = ").unwrap();
        let (function, _) = function.split_once("\n};").unwrap();
        let script = format!(
            "const baseURI = 'https://shop.example.com/';
             const part = (name) => ({{ get() {{ return this[name]; }} }});
             const Element = {{ prototype: Object.defineProperties({{}},
               {{ tagName: part('tagName'), assignedSlot: part('assignedSlot') }}) }};
             const Node = {{ prototype: Object.defineProperties({{}},
               {{ parentElement: part('parentElement') }}) }};
             const node = (tagName, more) => ({{ tagName, baseURI,
               getAttribute: () => null, getAttributeNS: () => null, ...more }});
             const chart = node('a', {{ getAttributeNS: (space, name) =>
               space.endsWith('/xlink') && name === 'href' ? '/chart' : null }});
             const link = node('A', {{ getAttribute: () => '/a' }});
             const span = node('SPAN', {{ parentElement: node('B', {{ parentElement: link }}) }});
             const list = node('UL', {{ shadowRoot: {{ querySelectorAll: () => [link, span] }} }});
             globalThis.document = {{ activeElement: node('text', {{ parentElement: chart }}),
               querySelectorAll: () => [list] }};
             process.stdout.write(JSON.stringify(({function}\n}})()));"
        );
        let node = std::process::Command::new("node");
        let Ok(output) = { node }.arg("-e").arg(script).output() else {
            eprintln!("skipped: node is not installed");
            return;
        };
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            serde_json::from_slice::<Value>(&output.stdout).unwrap(),
            json!({
                "keys": "https://shop.example.com/chart",
                "mouse": "https://shop.example.com/a",
            })
        );
    }

    /// Plays `ego-browser`: it runs the script on spaces that it keeps in a
    /// file, and writes down there what was called.
    #[cfg(unix)]
    struct Ego {
        server: String,
        kept: std::path::PathBuf,
    }

    #[cfg(unix)]
    impl Ego {
        /// None where this machine has no node to run it.
        fn new(spaces: Value) -> Option<Self> {
            let node = std::process::Command::new("node").arg("--version").output();
            if node.is_err() {
                eprintln!("skipped: node is not installed");
                return None;
            }
            let server = format!("sniper-test-{}", Uuid::new_v4());
            let kept = std::env::temp_dir().join(format!("{server}.json"));
            std::fs::write(&kept, json!({ "spaces": spaces }).to_string()).unwrap();
            Some(Self { server, kept })
        }

        fn state(&self) -> Value {
            serde_json::from_slice(&std::fs::read(&self.kept).unwrap()).unwrap()
        }

        fn change(&self, change: impl FnOnce(&mut Value)) {
            let mut state = self.state();
            change(&mut state);
            state["calls"] = json!([]);
            std::fs::write(&self.kept, state.to_string()).unwrap();
        }

        fn calls(&self) -> Vec<Value> {
            let mut calls = self.state()["calls"].take();
            calls.as_array_mut().map(std::mem::take).unwrap_or_default()
        }

        async fn round(&self, drive: &mut Drive, round: Round<'_>) -> Result<Outcome, String> {
            drive.space = "Shop · Sniper".to_string();
            let command = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/agents/ego-browser");
            run(&command, &self.server, drive, round).await
        }

        async fn does(&self, drive: &mut Drive, steps: &[Step]) -> Outcome {
            let round = Round {
                steps,
                origins: &["https://shop.example.com".to_string()],
                ..Round::default()
            };
            self.round(drive, round).await.unwrap()
        }
    }

    #[cfg(unix)]
    impl Drop for Ego {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.kept);
        }
    }

    #[cfg(unix)]
    fn goto(url: &str) -> Step {
        Step::Goto {
            url: url.to_string(),
        }
    }

    #[cfg(unix)]
    fn click(accept: bool) -> Step {
        Step::Click { target: 21, accept }
    }

    #[cfg(unix)]
    const SHOP: &str = "https://shop.example.com/";

    #[cfg(unix)]
    #[tokio::test]
    async fn a_page_is_opened_in_a_space_of_its_own_and_used() {
        let Some(ego) = Ego::new(json!([{ "name": "Mine", "ownership": "user", "tabs": [] }]))
        else {
            return;
        };
        let mut drive = Drive::default();
        let error = ego.round(&mut drive, Round::default()).await.unwrap_err();
        assert!(error.contains("no page open"), "{error}");

        let outcome = ego.does(&mut drive, &[goto(SHOP)]).await;
        assert_eq!((outcome.done, outcome.failed), (1, None));
        assert_eq!(
            ego.calls(),
            [
                json!(["createTaskSpace", "Shop · Sniper"]),
                json!(["p1.goto", SHOP]),
            ]
        );
        let page = drive.page.clone().unwrap();
        assert_eq!((&*page.url, page.tabs.len()), (SHOP, 1));
        let marked = page.marked(21).unwrap();
        assert_eq!((&*marked.role, &*marked.name), ("button", "Sign in"));

        ego.change(|_| {});
        let text = "a\"'`\\</script>\n${1}\u{2028}";
        let steps = [
            Step::Type {
                target: 22,
                text: text.to_string(),
            },
            Step::Press {
                key: "Enter",
                target: None,
                accept: false,
            },
            Step::Select {
                target: 23,
                text: "KR".to_string(),
            },
            click(false),
        ];
        let outcome = ego.does(&mut drive, &steps).await;
        assert_eq!((outcome.done, outcome.failed), (4, None));
        assert_eq!(
            ego.calls(),
            [
                json!(["useTaskSpace", "Shop · Sniper"]),
                json!(["p1.focus", "@22"]),
                json!(["p1.fill", "@22", text]),
                json!(["keyboard.press", "Enter"]),
                json!(["p1.selectOption", "@23", "KR"]),
                json!(["p1.hover", "@21"]),
                json!(["p1.click", "@21"]),
            ]
        );
        // The person's own space is as it was.
        assert_eq!(ego.state()["spaces"][0]["name"], "Mine");
        assert_eq!(ego.state()["spaces"][0]["ownership"], "user");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_round_in_ego_stops_where_the_page_is_another_one() {
        let Some(ego) = Ego::new(json!([])) else {
            return;
        };
        let mut drive = Drive::default();
        ego.does(&mut drive, &[goto(SHOP)]).await;
        ego.change(|state| state["spaces"][0]["tabs"][0]["document"] = json!("other"));
        let outcome = ego.does(&mut drive, &[click(false)]).await;
        assert_eq!(
            (outcome.done, outcome.failed.as_deref()),
            (0, Some(CHANGED))
        );

        let enter = Step::Press {
            key: "Enter",
            target: None,
            accept: false,
        };
        ego.change(|state| state["spaces"][0]["tabs"][0]["document"] = json!("third"));
        let outcome = ego.does(&mut drive, &[enter]).await;
        assert_eq!(outcome.failed.as_deref(), Some(CHANGED));
        // It can also get another name.
        let page = drive.page.clone().unwrap();
        ego.change(|state| {
            state["snapshot"] = json!(page.text.replace("Sign in", "Place order"));
        });
        let outcome = ego.does(&mut drive, &[click(false)]).await;
        assert_eq!(outcome.failed.as_deref(), Some(CHANGED));
        assert!(ego.calls().iter().all(|call| call[0] != "p1.click"));

        ego.change(|state| state["click"] = json!({ "leads": "https://pay.example.com/a" }));
        let outcome = ego.does(&mut drive, &[click(false), Step::Reload]).await;
        let why = "The page went on to https://pay.example.com. Look at it, then go on.";
        assert_eq!((outcome.done, outcome.failed.as_deref()), (1, Some(why)));
        assert_eq!(drive.page.unwrap().url, "https://pay.example.com/a");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn nothing_in_ego_goes_into_a_frame_of_another_site() {
        let Some(ego) = Ego::new(json!([])) else {
            return;
        };
        let mut drive = Drive::default();
        ego.does(&mut drive, &[goto(SHOP)]).await;
        ego.change(|state| (state["over"], state["focused"]) = (json!(true), json!(true)));
        let press = |target| Step::Press {
            key: "Enter",
            target,
            accept: false,
        };
        let wrote = Step::Type {
            target: 22,
            text: "a".to_string(),
        };
        for step in [click(false), wrote, press(None), press(Some(22))] {
            let outcome = ego.does(&mut drive, &[step]).await;
            assert_eq!(outcome.failed.as_deref(), Some(IN_A_FRAME));
        }
        let called = |name| ego.calls().iter().any(|call| call[0] == name);
        assert!(!["p1.click", "p1.fill", "keyboard.press"]
            .into_iter()
            .any(called));
        ego.change(|state| state["focused"] = json!(false));
        let outcome = ego.does(&mut drive, &[press(Some(22))]).await;
        assert_eq!((outcome.done, outcome.failed), (1, None));
        assert_eq!(
            ego.calls()[1..],
            [
                json!(["p1.focus", "@22"]),
                json!(["keyboard.press", "Enter"])
            ]
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn no_click_and_no_key_in_ego_opens_another_site_than_the_card_has() {
        let Some(ego) = Ego::new(json!([])) else {
            return;
        };
        let mut drive = Drive::default();
        ego.does(&mut drive, &[goto(SHOP)]).await;
        let press = |key, target| Step::Press {
            key,
            target,
            accept: false,
        };
        ego.change(|state| state["leads_to"] = json!("https://pay.example.com/a"));
        for step in [
            click(false),
            press("Space", Some(22)),
            press("Enter", Some(22)),
            press("Enter", None),
        ] {
            let outcome = ego.does(&mut drive, &[press("Tab", None), step]).await;
            let why = "This would open https://pay.example.com. Use the mark of the link itself, \
                       or goto.";
            assert_eq!((outcome.done, outcome.failed.as_deref()), (1, Some(why)));
        }
        let calls = ego.calls();
        assert!(!calls.iter().any(|call| call[0] == "p1.click"));
        let keys = calls.iter().filter(|call| call[0] == "keyboard.press");
        assert!(keys.into_iter().all(|call| call[1] == "Tab"));
        for leads_to in ["https://shop.example.com/a", ""] {
            ego.change(|state| state["leads_to"] = json!(leads_to));
            let steps = [press("Enter", None), press("Space", None), click(false)];
            let outcome = ego.does(&mut drive, &steps).await;
            assert_eq!((outcome.done, outcome.failed), (3, None));
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_page_in_ego_that_came_from_a_form_is_not_loaded_again() {
        let Some(ego) = Ego::new(json!([])) else {
            return;
        };
        let mut drive = Drive::default();
        ego.does(&mut drive, &[goto(SHOP)]).await;
        for (came_by, done) in [("form_submit", 0), ("link", 1)] {
            ego.change(|state| state["came_by"] = json!(came_by));
            let outcome = ego.does(&mut drive, &[Step::Reload]).await;
            assert_eq!(outcome.done, done, "{outcome:?}");
            let calls = ego.calls();
            let reloads = calls.iter().filter(|call| call[0] == "p1.reload");
            assert_eq!(reloads.count(), done);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_page_in_ego_is_not_given_the_text_that_is_waited_for() {
        let Some(ego) = Ego::new(json!([])) else {
            return;
        };
        let mut drive = Drive::default();
        let wait = |text: Option<&str>| Step::Wait {
            text: text.map(str::to_string),
        };
        ego.change(|state| state["shows"] = json!("Your order\n  4711 "));
        let steps = [
            goto(SHOP),
            wait(None),
            wait(Some("order  4711")),
            Step::Press {
                key: "Enter",
                target: None,
                accept: false,
            },
        ];
        let outcome = ego.does(&mut drive, &steps).await;
        assert_eq!((outcome.done, outcome.failed), (4, None));
        assert_eq!(
            ego.calls()[1..],
            [json!(["p1.goto", SHOP]), json!(["keyboard.press", "Enter"])]
        );

        for (url, closed) in [
            ("http://127.0.0.1:8443/", true),
            ("http://sniper.example.com:8443/", true),
            ("chrome://settings/", true),
            ("https://pay.example.com/", false),
        ] {
            ego.change(|state| state["spaces"][0]["tabs"][0]["url"] = json!(url));
            let round = Round {
                steps: &[wait(Some("order"))],
                closed: &[8443],
                ..Round::default()
            };
            let outcome = ego.round(&mut drive, round).await.unwrap();
            let why = closed.then(|| NOT_READ.to_string());
            assert_eq!((outcome.done, outcome.failed), (usize::from(!closed), why));
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn dialogs_and_new_tabs_of_ego_are_told() {
        let Some(ego) = Ego::new(json!([])) else {
            return;
        };
        let mut drive = Drive::default();
        ego.does(&mut drive, &[goto(SHOP)]).await;
        let asks = json!({ "dialog": { "type": "confirm", "message": "Delete it?" } });
        ego.change(|state| state["click"] = asks);
        for (accept, call, note) in [
            (
                false,
                "p1.dismissDialog",
                "The page asked “Delete it?”: Cancel. `accept` answers OK.",
            ),
            (true, "p1.acceptDialog", "The page asked “Delete it?”: OK."),
        ] {
            let outcome = ego.does(&mut drive, &[click(accept)]).await;
            assert_eq!(outcome.notes, [note]);
            assert_eq!(ego.calls().last(), Some(&json!([call])));
        }

        // ego gives no receipt for one that comes after it.
        let later = "A dialog that came up later was closed.";
        let ok = "The page asked “Delete it?”: OK.";
        let alert = json!({ "type": "alert", "message": "Deleted" });
        for hangs in [false, true] {
            ego.change(|state| {
                state["hangs"] = json!(hangs);
                state["click"]["late"] = alert.clone();
            });
            let outcome = ego.does(&mut drive, &[click(true)]).await;
            assert_eq!((outcome.done, outcome.failed), (1, None));
            assert_eq!(outcome.notes, [ok, later]);
            assert_eq!(drive.page.as_ref().unwrap().url, SHOP);
        }

        // A click that was made stays one, whatever comes of what it brought up.
        ego.change(|state| {
            state["hangs"] = json!(false);
            state["click"] = json!({ "dialog": { "type": "alert", "message": "Saved" } });
            state["gone"] = json!(true);
        });
        let outcome = ego.does(&mut drive, &[click(false)]).await;
        assert_eq!((outcome.done, outcome.failed), (1, None));
        assert_eq!(outcome.notes[1], "The dialog could not be answered.");
        ego.change(|state| {
            state["open"] = Value::Null;
            state["click"] = json!({ "popup": "https://shop.example.com/help" });
            state["never_loads"] = json!(true);
        });
        let outcome = ego.does(&mut drive, &[click(false)]).await;
        assert_eq!((outcome.done, outcome.failed), (1, None));
        assert_eq!(outcome.notes, ["It opened in a new tab."]);
        let page = drive.page.clone().unwrap();
        assert_eq!(page.url, "https://shop.example.com/help");
        assert!(page.tabs[1].current);

        // The agent's own tab is closed, and one of the person's is not.
        ego.change(|state| {
            state["spaces"][0]["tabs"][0]["openedBy"] = json!("unknown");
        });
        let steps = [Step::Close, Step::Tab { number: 1 }, Step::Close];
        let outcome = ego.does(&mut drive, &steps).await;
        assert_eq!(
            (outcome.done, outcome.failed.as_deref()),
            (2, Some(NOT_THEIRS))
        );
        // It leads that one nowhere either.
        ego.does(&mut drive, &[goto(SHOP)]).await;
        let urls = ego.state()["spaces"][0]["tabs"].clone();
        assert_eq!(urls.as_array().unwrap().len(), 2);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_dialog_in_ego_that_no_step_brought_up_is_the_persons() {
        let Some(ego) = Ego::new(json!([])) else {
            return;
        };
        let mut drive = Drive::default();
        ego.does(&mut drive, &[goto(SHOP)]).await;
        for hangs in [false, true] {
            ego.change(|state| {
                state["hangs"] = json!(hangs);
                state["open"] = json!({ "type": "confirm", "message": "Delete it?" });
            });
            let outcome = ego.does(&mut drive, &[]).await;
            assert_eq!(outcome.done, 0);
            assert_eq!(drive.page.as_ref().unwrap().text, SLOW);
            assert_eq!(ego.calls().len(), 1);
        }
        // An alert in a tab of the agent's own asks nothing.
        ego.change(|state| {
            state["hangs"] = json!(false);
            state["open"] = json!({ "type": "alert", "message": "Saved" });
        });
        ego.does(&mut drive, &[]).await;
        assert_eq!(drive.page.as_ref().unwrap().url, SHOP);
        assert_eq!(ego.calls().last(), Some(&json!(["p1.dismissDialog"])));
        // A page that asks before it is left is left.
        ego.change(|state| state["holds_on"] = json!(true));
        let outcome = ego.does(&mut drive, &[Step::Back]).await;
        assert_eq!((outcome.done, outcome.failed), (1, None));
        assert_eq!(ego.calls().last(), Some(&json!(["p1.acceptDialog"])));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_space_that_the_person_has_is_taken_back_only_when_told() {
        let Some(ego) = Ego::new(json!([])) else {
            return;
        };
        let mut drive = Drive::default();
        ego.does(&mut drive, &[goto(SHOP)]).await;
        let outcome = ego.does(&mut drive, &[Step::HandOver]).await;
        assert!(outcome.with_person && drive.page.is_none());
        for (ownership, takes) in [
            ("agentDelegatedToUser", "takeOverTaskSpace"),
            ("user", "claimTaskSpace"),
            // The person gave it back in ego.
            ("agent", "useTaskSpace"),
        ] {
            ego.change(|state| state["spaces"][0]["ownership"] = json!(ownership));
            if ownership != "agent" {
                let outcome = ego.does(&mut drive, &[]).await;
                assert!(outcome.with_person);
                assert_eq!(outcome.failed.as_deref(), Some(WITH_PERSON));
                // What was read before is not what is open now.
                assert!(drive.page.is_none());
                assert!(ego.calls().is_empty());
            }
            let round = Round {
                take: true,
                ..Round::default()
            };
            let outcome = ego.round(&mut drive, round).await.unwrap();
            assert!(!outcome.with_person);
            assert_eq!(ego.calls(), [json!([takes, "Shop · Sniper"])]);
            assert_eq!(drive.page.as_ref().unwrap().url, SHOP);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_round_that_is_stopped_goes_no_further_in_ego() {
        let Some(ego) = Ego::new(json!([])) else {
            return;
        };
        let mut drive = Drive::default();
        ego.does(&mut drive, &[goto(SHOP)]).await;
        // One that cannot see Sniper's folder is not held up by it.
        ego.change(|state| {
            state["blind"] = json!(true);
            state["shows"] = json!("Order 7");
        });
        let wait = Step::Wait {
            text: Some("Order 7".to_string()),
        };
        let outcome = ego.does(&mut drive, &[click(false), wait]).await;
        assert_eq!((outcome.done, outcome.failed), (2, None));
        ego.change(|state| state["blind"] = json!(false));
        ego.change(|state| {
            state["finished"] = json!(false);
            state["elsewhere"] = json!(true);
            state["slow"] = json!(1000);
        });
        // It can be in the middle of being written.
        let now = || {
            let kept = std::fs::read(&ego.kept).unwrap();
            serde_json::from_slice::<Value>(&kept).unwrap_or_default()
        };
        let clicks = || {
            let calls = now()["calls"].take();
            let calls = calls.as_array().cloned().unwrap_or_default();
            calls.iter().filter(|call| call[0] == "p1.click").count()
        };
        let until = |done: &dyn Fn() -> bool| {
            let begun = Instant::now();
            while !done() {
                assert!(begun.elapsed() < Duration::from_secs(30));
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let steps = [click(false), click(false)];
        {
            let round = ego.does(&mut drive, &steps);
            tokio::pin!(round);
            while clicks() == 0 {
                let a_while = Duration::from_millis(10);
                assert!(timeout(a_while, &mut round).await.is_err());
            }
        }
        until(&|| now()["finished"] == true);
        assert_eq!(clicks(), 1);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_page_in_ego_is_given_as_one_and_without_passwords() {
        let Some(ego) = Ego::new(json!([])) else {
            return;
        };
        let mut drive = Drive::default();
        ego.does(&mut drive, &[goto(SHOP)]).await;
        let next = "https://shop.example.com/next";
        ego.change(|state| state["leaves_for"] = json!(next));
        ego.does(&mut drive, &[]).await;
        assert_eq!(drive.page.as_ref().unwrap().url, next);
        // The marks are those of the page that it went on to.
        let outcome = ego.does(&mut drive, &[click(false)]).await;
        assert_eq!((outcome.done, outcome.failed), (1, None));
        ego.change(|state| {
            state["leaves_for"] = json!(next);
            state["restless"] = json!(true);
        });
        ego.does(&mut drive, &[]).await;
        let text = drive.page.clone().unwrap().text;
        assert!(text.contains("keeps changing"), "{text}");

        ego.change(|state| {
            state["leaves_for"] = Value::Null;
            state["secrets"] = json!(["21", "a \"b\" (c)"]);
            state["snapshot"] = json!(
                r#"- textbox "Secret" [ref=24]: a "b" (c)
- textbox [ref=21]: "21"
- textbox "Code" [value=21] [ref=22]
- text "Not a \"b\" (c)""#
            );
        });
        ego.does(&mut drive, &[]).await;
        assert_eq!(
            drive.page.as_ref().unwrap().text,
            r#"- textbox "Secret" [ref=24]: (9 characters)
- textbox [ref=21]: (2 characters)
- textbox "Code" [value=(2 characters)] [ref=22]
- text "Not (9 characters)""#
        );
        // What stands for it is not taken for a change of the page.
        let outcome = ego.does(&mut drive, &[click(false)]).await;
        assert_eq!((outcome.done, outcome.failed), (1, None));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_ego_that_is_too_old_or_silent_is_said() {
        let Some(ego) = Ego::new(json!([])) else {
            return;
        };
        let mut drive = Drive::default();
        ego.change(|state| state["old"] = json!(true));
        let error = ego.round(&mut drive, Round::default()).await.unwrap_err();
        assert!(error.contains("older than Sniper needs"), "{error}");
        ego.change(|state| *state = json!({ "spaces": [], "silent": 1 }));
        let error = ego.round(&mut drive, Round::default()).await.unwrap_err();
        // Without its own words nobody could tell what to do about it.
        assert_eq!(
            error,
            format!("{NO_ANSWER} It said: no server of this name")
        );
        // An earlier version wrote to the other of the two.
        ego.change(|state| *state = json!({ "spaces": [], "prints_to_stdout": true }));
        let error = ego.round(&mut drive, Round::default()).await.unwrap_err();
        assert!(error.contains("no page open"), "{error}");
        ego.change(|state| *state = json!({ "spaces": [] }));
        // What broke off in the middle is not done a second time.
        ego.change(|state| state["dies"] = json!(true));
        let round = Round {
            steps: &[goto(SHOP)],
            origins: &["https://shop.example.com".to_string()],
            opened: true,
            ..Round::default()
        };
        drive.page = Some(Page::made_up(SHOP, ""));
        assert_eq!(ego.round(&mut drive, round).await, Err(BROKE.to_string()));
        let called = ego.calls().iter().filter(|it| it[0] == "p1.goto").count();
        assert_eq!(called, 1);
        // Nobody knows what its marks stand for now.
        assert!(drive.page.is_none());
        ego.change(|state| *state = json!({ "spaces": [] }));
        // One that Sniper opened just now is still starting.
        ego.change(|state| state["silent"] = json!(1));
        let round = Round {
            steps: &[goto(SHOP)],
            origins: &["https://shop.example.com".to_string()],
            opened: true,
            ..Round::default()
        };
        assert_eq!(ego.round(&mut drive, round).await.unwrap().done, 1);
    }
}
