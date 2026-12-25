//! `sniper-cli agent`: gives work to the agent of Sniper's Agent panel and
//! reads its answer and its files, for an agent that works for the same person
//! elsewhere.
//!
//! There is no command for what is the person's: to answer a card, or to choose
//! the mode, the program and the model. The panel's own agent has none of these
//! commands (`NOT_OFFERED`), and the server refuses it their routes.

use super::*;
use sniper::agent::files::File;

/// How often the server is asked how far the agent is.
const LOOKS_EVERY: std::time::Duration = std::time::Duration::from_millis(500);

#[derive(Subcommand, Debug)]
pub(super) enum AgentCommand {
    /// Send a message to the agent of Sniper's Agent panel.
    Send(AgentSendArgs),
    /// Read how far the agent is with a message, and its answer.
    Read(AgentReadArgs),
    /// List the files of the agent's conversation, or read one.
    File(AgentFileArgs),
    /// Stop what the agent works on.
    Stop(SessionIdArgs),
}

#[derive(Args, Debug, Serialize)]
pub(super) struct AgentSendArgs {
    /// The message, or - to read it from stdin.
    text: String,
    /// A request it is about, by its number in HTTP.
    #[arg(long)]
    request: Option<u64>,
    /// Start a new conversation first. Refused while the agent works.
    #[arg(long)]
    new: bool,
    #[command(flatten)]
    #[serde(flatten)]
    waiting: AgentWaitArgs,
    #[arg(long)]
    session_id: Option<Uuid>,
}

#[derive(Args, Debug, Serialize)]
pub(super) struct AgentReadArgs {
    /// The message to read about: `after` of an earlier answer. Without it, the
    /// last message of the conversation.
    #[arg(long)]
    after: Option<Uuid>,
    #[command(flatten)]
    #[serde(flatten)]
    waiting: AgentWaitArgs,
    #[arg(long)]
    session_id: Option<Uuid>,
}

#[derive(Args, Debug, Serialize)]
pub(super) struct AgentFileArgs {
    /// The file to print, by its id or its name: the last one of that name.
    /// Without it, the files are listed.
    file: Option<String>,
    /// Write the file here instead of to stdout.
    #[arg(long, requires = "file")]
    output_file: Option<PathBuf>,
    #[arg(long)]
    session_id: Option<Uuid>,
}

#[derive(Args, Debug, Serialize)]
struct AgentWaitArgs {
    /// Wait until the agent is done.
    #[arg(long)]
    wait: bool,
    /// Wait this many seconds at most.
    #[arg(long, default_value_t = 100)]
    timeout: u64,
}

impl AgentSendArgs {
    /// `from` counts where nothing says who runs this command.
    fn body(&self, session_id: Option<Uuid>, text: &str, about: Option<Value>) -> Value {
        json!({
            "session_id": session_id, "text": text, "about": about,
            "new": self.new, "from": "CLI",
        })
    }
}

fn check_text(text: &str) -> Result<()> {
    if text.trim().is_empty() {
        bail!("the message must not be empty");
    }
    Ok(())
}

fn read_path(session_id: Option<Uuid>, after: Option<Uuid>) -> String {
    let after = after.map(|id| ("after".to_string(), id.to_string()));
    let query = encode_query(after.into_iter().collect());
    let path = match query.is_empty() {
        true => "/api/agent/turn".to_string(),
        false => format!("/api/agent/turn?{query}"),
    };
    session_query_path(&path, session_id)
}

fn files_path(session_id: Option<Uuid>) -> String {
    session_query_path("/api/agent/files", session_id)
}

impl AgentCommand {
    pub(super) fn operation_name(&self) -> &'static str {
        match self {
            Self::Send(_) => "agent.send",
            Self::Read(_) => "agent.read",
            Self::File(_) => "agent.file",
            Self::Stop(_) => "agent.stop",
        }
    }

    /// Refused before a dry run says that it would work.
    pub(super) fn validate(&self) -> Result<()> {
        match self {
            Self::Send(args) => check_text(&args.text),
            Self::File(args) if args.file.is_none() && args.output_file.is_some() => {
                bail!("output_file needs file, which names what to write there")
            }
            _ => Ok(()),
        }
    }

    pub(super) fn input_preview(&self) -> Value {
        match self {
            Self::Send(args) => json_preview(args),
            Self::Read(args) => json_preview(args),
            Self::File(args) => json_preview(args),
            Self::Stop(args) => json_preview(args),
        }
    }

    pub(super) fn api_preview(&self) -> Value {
        match self {
            Self::Send(args) => {
                let about = args.request.map(|number| json!({ "request": number }));
                let body = args.body(args.session_id, &args.text, about);
                api_preview("POST", "/api/agent/message", Some(body))
            }
            Self::Read(args) => api_preview("GET", read_path(args.session_id, args.after), None),
            Self::File(args) => api_preview("GET", files_path(args.session_id), None),
            Self::Stop(args) => {
                let body = json!({ "session_id": args.session_id });
                api_preview("POST", "/api/agent/stop", Some(body))
            }
        }
    }
}

pub(super) fn manifest_operations() -> Vec<CliOperationSpec> {
    use CliSideEffect::{Read, Write};
    let id = "22222222-2222-2222-2222-222222222222";
    vec![
        op("agent.send", "agent send <text> [--wait]", "Send a message to the agent of Sniper's Agent panel, which has the session's traffic, its browser and what the person lets it send. The person sees who sent it. While the agent works the message waits until it comes to it. wait returns once the agent is done, or after timeout seconds; go on with agent.read and `after` then. status is done, working, waits_for_person (a card that only the person can answer, in the panel) or failed. new starts a new conversation first.", Write, true, &["text"], vec![json!({"text":"Which requests of the checkout carry a coupon code?","wait":true}), json!({"text":"Does this one check whose order it is?","request":12,"wait":true}), json!({"text":"Read the sign-in of shop.example.com and say how it renews its token.","new":true})]),
        op("agent.read", "agent read [--after <id>] [--wait]", "Read how far the panel's agent is with one message: its answer, what it did, and the card it waits with. `after` is what agent.send gave; without it this reads the last message of the conversation. wait returns once the agent is done, or after timeout seconds.", Read, false, &[], vec![json!({}), json!({"after":id,"wait":true})]),
        op("agent.file", "agent file [<id-or-name>] [--output-file <path>]", "List the files of the panel's conversation: those that its agent made and those that the person sent. With one named, print its text as it is, or write it to output_file. In a call its text is in `text`.", Read, false, &[], vec![json!({}), json!({"file":"report.md"}), json!({"file":"report.md","output_file":"./report.md"})]),
        op("agent.stop", "agent stop", "Stop what the panel's agent works on, as Stop in the panel does, whoever asked for it. What was said stays. stopped is false when it did not work.", Write, true, &[], vec![json!({})]),
    ]
}

pub(super) fn call_allowed_fields(operation: &str) -> Option<&'static [&'static str]> {
    Some(match operation {
        "agent.send" => &["text", "request", "new", "wait", "timeout", "session_id"],
        "agent.read" => &["after", "wait", "timeout", "session_id"],
        "agent.file" => &["file", "output_file", "session_id"],
        "agent.stop" => &["session_id"],
        _ => return None,
    })
}

pub(super) fn input_schema(operation: &str, required: &[&str]) -> Option<Value> {
    let mut properties = serde_json::Map::new();
    for field in call_allowed_fields(operation)? {
        let schema = match *field {
            "text" => {
                json!({"type":"string","minLength":1,"description":"The message, or - to read it from stdin."})
            }
            "request" => {
                json!({"type":["integer","null"],"minimum":1,"description":"The request it is about, by its number in HTTP."})
            }
            "new" => {
                json!({"type":["boolean","null"],"default":false,"description":"Start a new conversation first. Refused while the agent works."})
            }
            "after" => {
                legacy_uuid_input_schema(true, "The message to read about: `after` of an earlier answer. Omitted or null reads the last message.")
            }
            "file" => {
                json!({"type":["string","null"],"description":"The file to read, by its id or its name: the last one of that name. Omitted or null lists the files."})
            }
            "output_file" => {
                json!({"type":["string","null"],"description":"Write the file to this path and leave its text out of the answer."})
            }
            "wait" => {
                json!({"type":["boolean","null"],"default":false,"description":"Wait until the agent is done."})
            }
            "timeout" => {
                json!({"type":["integer","null"],"minimum":0,"maximum":u64::MAX,"default":100,"description":"Wait this many seconds at most."})
            }
            _ => legacy_uuid_input_schema(
                true,
                "The session whose agent it is; omitted or null selects the active session.",
            ),
        };
        properties.insert((*field).to_string(), schema);
    }
    Some(json!({
        "type": "object",
        "additionalProperties": false,
        "required": required,
        "properties": properties,
    }))
}

pub(super) fn output_schema(operation: &str) -> Option<Value> {
    let session = json!({"type":"string","format":"uuid"});
    if operation == "agent.stop" {
        return Some(json!({
            "type":"object", "additionalProperties":false, "required":["session_id","stopped"],
            "properties":{"session_id":session,"stopped":{"type":"boolean"}},
        }));
    }
    if operation == "agent.file" {
        let file = json!({
            "type":"object", "additionalProperties":false, "required":["id","name","size","lines"],
            "properties":{
                "id":session, "name":{"type":"string"},
                "size":{"type":"integer","minimum":0,"description":"In bytes."},
                "lines":{"type":"integer","minimum":0},
            },
        });
        return Some(json!({
            "type":"object", "additionalProperties":false, "required":["session_id","files"],
            "properties":{
                "session_id":session,
                "files":{"type":"array","items":file,"description":"The files of the conversation, oldest first, or the one that was read."},
                "text":{"type":"string","description":"The one that was read, in a call. The command prints it alone."},
                "output_file":{"type":"string","description":"Where it was written."},
            },
        }));
    }
    let mut properties = json!({
        "session_id": session,
        "after": {"type":["string","null"],"format":"uuid","description":"Names the message for agent.read. Null for one that the person wrote."},
        "status": {"type":"string","enum":["done","working","waits_for_person","failed"]},
        "answer": {"type":"string","description":"The agent's words since the message. They are whole once status is done."},
        "steps": {"type":"integer","minimum":0,"description":"How many things it did."},
        "files": {"type":"array","items":{"type":"object"},"description":"The files that it made, by name, size and lines. agent.file reads one."},
        "card": {
            "type":"object", "additionalProperties":false, "required":["title","detail"],
            "properties":{"title":{"type":"string"},"detail":{"type":"string"}},
            "description":"What the agent asks the person, with waits_for_person. No command answers it.",
        },
        "error": {"type":"string","description":"Why it failed."},
        "hint": {"type":"string","description":"How to go on, while it is not done."},
    });
    let mut required = vec!["session_id", "after", "status", "answer", "steps"];
    match operation {
        "agent.send" => {}
        "agent.read" => {
            properties["items"] = json!({"type":"array","items":{"type":"object"},"description":"What came after the message, as the panel has it: what the agent did, with record_id of a captured request, its cards and what others wrote."});
            required.push("items");
        }
        _ => return None,
    }
    Some(json!({
        "type":"object", "additionalProperties":false, "required":required, "properties":properties,
    }))
}

/// Maps `call` input to a command; `None` for operations of others.
pub(super) fn command_from_input(operation: &str, input: &Value) -> Result<Option<Command>> {
    if call_allowed_fields(operation).is_none() {
        return Ok(None);
    }
    let session_id = call_optional(operation, input, "session_id")?;
    let waiting = || -> Result<AgentWaitArgs> {
        Ok(AgentWaitArgs {
            wait: call_bool(operation, input, "wait")?,
            timeout: call_optional(operation, input, "timeout")?.unwrap_or(100),
        })
    };
    let command = match operation {
        "agent.send" => AgentCommand::Send(AgentSendArgs {
            text: call_required(operation, input, "text")?,
            request: call_optional(operation, input, "request")?,
            new: call_bool(operation, input, "new")?,
            waiting: waiting()?,
            session_id,
        }),
        "agent.read" => AgentCommand::Read(AgentReadArgs {
            after: call_optional(operation, input, "after")?,
            waiting: waiting()?,
            session_id,
        }),
        "agent.file" => AgentCommand::File(AgentFileArgs {
            file: call_optional(operation, input, "file")?,
            output_file: call_optional(operation, input, "output_file")?,
            session_id,
        }),
        _ => AgentCommand::Stop(SessionIdArgs { session_id }),
    };
    Ok(Some(Command::Agent { command }))
}

pub(super) async fn handle(api: ApiClient, command: AgentCommand) -> Result<()> {
    match command {
        AgentCommand::Send(args) => {
            let text = match args.text.as_str() {
                "-" => String::from_utf8(read_bytes_input(None, true)?)
                    .context("invalid message: stdin is not UTF-8")?,
                text => text.to_string(),
            };
            check_text(&text)?;
            // Before anything is sent: a wait that cannot be is no reason to
            // send the message twice.
            let until = intercept_wait_deadline(args.waiting.timeout)?;
            let session_id = session(&api, args.session_id).await?;
            let about = match args.request {
                Some(number) => Some(about(&api, session_id, number).await?),
                None => None,
            };
            let body = args.body(Some(session_id), &text, about);
            let sent: Value = api.post_json("/api/agent/message", &body).await?;
            let after = serde_json::from_value(sent["message"].clone())
                .context("Sniper did not name the message it took")?;
            let mut turn = follow(&api, session_id, Some(after), args.waiting.wait, until).await?;
            if let Value::Object(turn) = &mut turn {
                turn.remove("items");
            }
            print_json(&turn)
        }
        AgentCommand::Read(args) => {
            let until = intercept_wait_deadline(args.waiting.timeout)?;
            let session_id = session(&api, args.session_id).await?;
            print_json(&follow(&api, session_id, args.after, args.waiting.wait, until).await?)
        }
        AgentCommand::File(args) => {
            let session_id = session(&api, args.session_id).await?;
            let mut files: Vec<File> = api.get_json(&files_path(Some(session_id))).await?;
            let mut answer = json!({ "session_id": session_id });
            if let Some(which) = &args.file {
                let named = files.into_iter().rfind(|file| file.is(which));
                let named = named.with_context(|| {
                    format!("the conversation has no file “{which}”; without a name, `agent file` lists those that it has")
                })?;
                let path = format!("/api/agent/file?file={}", named.id);
                let path = session_query_path(&path, Some(session_id));
                let bytes = api.get_bytes(&path).await?;
                if let Some(path) = &args.output_file {
                    std::fs::write(path, bytes)
                        .with_context(|| format!("failed to write {}", path.display()))?;
                    answer["output_file"] = json!(path);
                } else if output_context().success_envelope {
                    answer["text"] = json!(String::from_utf8_lossy(&bytes));
                } else {
                    return write_stdout_bytes(&mut io::stdout().lock(), &bytes);
                }
                files = vec![named];
            }
            answer["files"] = json!(files);
            print_json(&answer)
        }
        AgentCommand::Stop(args) => {
            let session_id = session(&api, args.session_id).await?;
            let rows: Vec<Value> = api.get_json("/api/sessions/activity").await?;
            let row = rows.iter().find(|row| row["id"] == json!(session_id));
            let row = row.with_context(|| format!("session {session_id} was not found"))?;
            let running = row["running"].as_array().into_iter().flatten();
            let works = running.into_iter().any(|job| job == "agent");
            if works {
                let body = json!({ "session_id": session_id });
                api.post_status("/api/agent/stop", &body).await?;
            }
            print_json(&json!({ "session_id": session_id, "stopped": works }))
        }
    }
}

async fn session(api: &ApiClient, explicit: Option<Uuid>) -> Result<Uuid> {
    let session_id = resolve_session_id_arg(api, explicit).await?;
    session_id.context("no active session; pass --session-id to choose a session explicitly")
}

/// A request as the panel points at it.
async fn about(api: &ApiClient, session_id: Uuid, number: u64) -> Result<Value> {
    let query = encode_query(vec![
        ("limit".to_string(), "1".to_string()),
        (
            "before_sequence".to_string(),
            number.saturating_add(1).to_string(),
        ),
    ]);
    let path = format!("/api/transactions-page?{query}");
    let page: Value = api
        .get_json(&session_query_path(&path, Some(session_id)))
        .await?;
    let row = &page["items"][0];
    if row["sequence"] != json!(number) {
        bail!("request #{number} was not found in History");
    }
    let [method, path] = ["method", "path"].map(|field| row[field].as_str().unwrap_or_default());
    Ok(json!({ "label": format!("#{number} {method} {path}"), "request": number }))
}

/// How far the agent is, once it is done or the time is up.
async fn follow(
    api: &ApiClient,
    session_id: Uuid,
    after: Option<Uuid>,
    wait: bool,
    until: std::time::Instant,
) -> Result<Value> {
    let path = read_path(Some(session_id), after);
    let mut told = false;
    let mut turn: Value = loop {
        let turn: Value = api.get_json(&path).await?;
        let waits = turn["status"] == "waits_for_person";
        if waits && !told {
            told = true;
            let title = turn["card"]["title"].as_str().unwrap_or_default();
            eprintln!(
                "The agent waits for the person: {title} Only they can answer, in Sniper's Agent panel."
            );
        }
        let left = until.saturating_duration_since(std::time::Instant::now());
        if !wait || !(waits || turn["status"] == "working") || left.is_zero() {
            break turn;
        }
        tokio::time::sleep(LOOKS_EVERY.min(left)).await;
    };

    let items = turn["items"].as_array().into_iter().flatten();
    // One that stays is a word to the person, such as that it was stopped.
    let is_step = |item: &&Value| item["kind"] == "step" && item["stays"].is_null();
    let steps = items.clone().filter(is_step).count();
    let files: Vec<_> = items.filter_map(|item| item.get("file").cloned()).collect();
    let hint = {
        // By its name, also where it was read as the last one.
        let after = turn["after"].as_str();
        let after = after.map_or(String::new(), |id| format!(" --after {id}"));
        let go_on = format!("sniper-cli agent read --session-id {session_id}{after} --wait");
        match turn["status"].as_str() {
            Some("working") => Some(format!("Go on with `{go_on}`.")),
            Some("waits_for_person") => Some(format!(
                "Only the person can answer this card, in the Agent panel of Sniper. Tell them, then go on with `{go_on}`."
            )),
            _ => None,
        }
    };
    turn["session_id"] = json!(session_id);
    turn["steps"] = json!(steps);
    if !files.is_empty() {
        turn["files"] = json!(files);
    }
    if let Some(hint) = hint {
        turn["hint"] = json!(hint);
    }
    Ok(turn)
}
