"""Stands in for OMP and OpenCode, which both speak the Agent Client Protocol,
in the tests of src/agent/run.rs, as `claude` beside it."""
import json
import os
import sys

LOG = os.environ["STAND_IN_LOG"]
KIND = sys.argv[1]
MODELS = {"toy/new": ["low", "high"], "toy/old": ["medium", "max"], "toy/plain": []}
BLIND = ["toy/plain"]
TOOLS = {"omp": "mcp__sniper_", "opencode": "sniper_"}[KIND]
EFFORT = {"omp": "thinking", "opencode": "effort"}[KIND]
model, effort, said, waiting = "toy/old", "max", 0, None


def beside(name):
    return os.path.exists(os.path.join(os.path.dirname(LOG), name))


def table():
    """What `omp models` prints. A file named "silent" makes it a version that
    does not say which models take pictures, and "mute" makes it fail."""
    head = ["model", "context", "thinking", "images"]
    rows = [[id.split("/")[1], "200K", ",".join(MODELS[id]) or "-", "no" if id in BLIND else "yes"] for id in MODELS]
    rows = [row[: 3 if beside("silent") else 4] for row in [head, *rows]]
    widths = [max(map(len, column)) for column in zip(*rows)]
    rule = lambda left, middle, right: left + middle.join("─" * (width + 2) for width in widths) + right
    lines = ["│ " + " │ ".join(cell.ljust(width) for cell, width in zip(row, widths)) + " │" for row in rows]
    return "\n".join(["toy (3)", rule("┌", "┬", "┐"), lines[0], rule("├", "┼", "┤"), *lines[1:], rule("└", "┴", "┘")])


if KIND == "omp" and sys.argv[2] == "models":
    if beside("mute"):
        sys.exit("A provider did not answer.")
    print(table())
    sys.exit()
# OMP writes every session to a file, whatever it is told.
kept = sys.argv[sys.argv.index("--session-dir") + 1] if KIND == "omp" else None


def log(entry):
    with open(LOG, "a") as file:
        file.write(json.dumps(entry) + "\n")


def say(**line):
    print(json.dumps({"jsonrpc": "2.0", **line}), flush=True)


def update(kind, **more):
    say(method="session/update", params={"sessionId": "s", "update": {"sessionUpdate": kind, **more}})


def answer(text):
    global said
    said += 1
    for part in (text[:4], text[4:]):
        update("agent_message_chunk", messageId=f"m{said}", content={"type": "text", "text": part})


def select(id, category, value, values):
    options = [{"value": value, "name": value.split("/")[-1].upper()} for value in values]
    return {"id": id, "category": category, "type": "select", "currentValue": value, "options": options}


def options():
    """The levels are those of the model that is set, and only those."""
    rows = [select("mode", "mode", "default", ["default"]), select("model", "model", model, MODELS)]
    if MODELS[model]:
        rows.append(select(EFFORT, "thought_level", effort, MODELS[model]))
    return {"configOptions": rows}


env = {name: value for name, value in os.environ.items() if name.startswith(("OMP_", "OPENCODE_", "PI_"))}
log({"args": sys.argv[2:], "folder": os.getcwd(), "token": os.environ.get("SNIPER_AGENT_TOKEN"), "pid": os.getpid(), "env": env})
if beside("broken"):
    sys.exit("The list is broken.")
for line in sys.stdin:
    message = json.loads(line)
    log(message)
    method, params = message.get("method"), message.get("params") or {}
    if method == "session/cancel" and waiting:
        say(id=waiting, result={"stopReason": "cancelled"})
        waiting = None
    if "id" not in message or method is None:
        continue
    reply = lambda **reply: say(id=message["id"], **reply)
    if method == "initialize":
        reply(result={"protocolVersion": 1})
    elif method == "session/new":
        if kept:
            os.makedirs(kept, exist_ok=True)
            open(os.path.join(kept, "s.jsonl"), "w").close()
        reply(result={"sessionId": "s", **options()})
    elif method == "session/set_config_option":
        value = params["value"]
        if params["configId"] == "model" and value not in MODELS:
            reply(error={"code": -32602, "message": f"Model '{value}' not found"})
            continue
        if params["configId"] == "model":
            model = value
            effort = effort if effort in MODELS[model] else (MODELS[model] or [None])[0]
        else:
            effort = value
        reply(result=options())
    elif method == "session/prompt":
        text = params["prompt"][0]["text"].splitlines()[-1]
        if "die" in text:
            sys.exit("Something broke.")
        elif "shell" in text:
            update("tool_call", toolCallId="c", name="bash", title="ls", status="pending")
        elif "wait" in text:
            answer("Working on it")
            waiting = message["id"]
        elif "fail" in text:
            reply(error={"code": -32000, "message": "Not logged in"})
        else:
            if "look" in text:
                answer("Looking")
            update("tool_call", toolCallId="c", name=TOOLS + "history_search", title="search", status="pending")
            update("tool_call_update", toolCallId="c", status="completed")
            answer(f"{model} {effort}")
            reply(result={"stopReason": "refusal" if "refuse" in text else "end_turn"})
    else:
        reply(result={})
log("left")
