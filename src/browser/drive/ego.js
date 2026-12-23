// One round in ego lite, run by `ego-browser nodejs`. `ego.rs` puts the data
// in at one place, as a JSON literal. Nothing else here is made up of what the
// agent wrote, and what runs in a page is a fixed function.
const given = "GIVEN";
const { existsSync } = await import("node:fs");
// Whether the round may go on. Where ego keeps the script from Sniper's folder
// that is not told, so it does.
const goesOn = () => !existsSync(given.folder) || existsSync(given.leave);

const say = (answer) => console.log(given.mark + JSON.stringify(answer));
const acts = ["back", "reload", "click", "type", "select", "press", "hover"];
const dialogs = [];
const notes = [];
let task;
// Whether the person had the space until now.
let taken = false;
// The entry of the tab in use, as `task.tabs()` gives it.
let tab;
// Whether a step has led away from the page that was read, or could have.
let left = false;
// Whether a step has done something, so that a dialog can be of its making.
let acted = false;

const idOf = (entry) => entry.label ?? entry.targetId;
// "unknown" is how ego marks the tabs of the person.
const isOwn = (entry) => entry.openedBy !== "unknown";
const originOf = (url) => (URL.canParse(url) ? new URL(url).origin : "");

const hasIt = (entry) => ["user", "agentDelegatedToUser"].includes(entry?.ownership);

async function open(entry) {
  if (!entry) return given.creates ? createTaskSpace(given.space) : null;
  taken = hasIt(entry);
  if (!taken) return useTaskSpace(given.space);
  return entry.ownership === "user"
    ? claimTaskSpace(given.space)
    : takeOverTaskSpace(given.space);
}

async function pick(id) {
  const tabs = await task.tabs();
  // What the person looked at last.
  const theirs = taken ? task.userPage()?.targetId : null;
  taken = false;
  tab =
    tabs.find((entry) => idOf(entry) === id) ||
    tabs.find((entry) => entry.targetId === theirs) ||
    tabs.find((entry) => entry.label === "p1") ||
    tabs.find(isOwn) ||
    tabs[0];
}

async function within(answer) {
  let timer;
  const late = new Promise((_, fail) => {
    timer = setTimeout(() => fail(new Error(given.slow)), 10000);
  });
  try {
    return await Promise.race([answer, late]);
  } finally {
    clearTimeout(timer);
  }
}

// Asks a page, which says nothing while a dialog is open in it. ego gives no
// receipt for one that comes up later than its step. One that no step can have
// brought up is a question to the person.
async function ask(page, question) {
  for (let left = 3; ; left--) {
    try {
      return await within(question(page));
    } catch (error) {
      const kind = /JavaScript (\w+) dialog/.exec(error?.message)?.[1];
      if (!kind && error?.message !== given.slow) throw error;
      if (!left || !(acted || (kind === "alert" && isOwn(tab)))) throw new Error(given.slow);
      const leaves = kind === "beforeunload";
      try {
        await (leaves ? page.acceptDialog() : page.dismissDialog());
      } catch {
        // It was slow for another reason.
        throw new Error(given.slow);
      }
      if (leaves) dialogs.push({ kind, said: "", ok: true });
      else notes.push("A dialog that came up later was closed.");
    }
  }
}

// What a fixed function in the page answers.
const evaluate = (page, run) => ask(page, () => page.evaluate(run));

// Unique to a document: the marks of a snapshot count for that one.
const documentOf = (page) => evaluate(page, () => String(performance.timeOrigin));

// Waits until nothing in the page has changed for a while, 3 s at most.
async function quiet() {
  const still = () =>
    new Promise((done) => {
      let timer;
      const end = () => {
        watch.disconnect();
        clearTimeout(timer);
        clearTimeout(limit);
        done(true);
      };
      const again = () => {
        clearTimeout(timer);
        timer = setTimeout(end, 400);
      };
      const watch = new MutationObserver(again);
      const limit = setTimeout(end, 3000);
      watch.observe(document, {
        subtree: true,
        childList: true,
        attributes: true,
        characterData: true,
      });
      again();
    });
  for (let left = 2; left > 0; left--) {
    try {
      await evaluate(tab.page, still);
      return;
    } catch (error) {
      if (error?.message === given.slow) throw error;
      // The page was left for another one. That one is waited for.
    }
  }
}

// Whether the mouse is over a frame of another site. Where the page does not say
// what it is over, one such frame in it is enough.
const over = () => {
  const shut = (it) => it.tagName === "EMBED" || (!!it.contentWindow && !it.contentDocument);
  const frames = (root) =>
    [...root.querySelectorAll("*")].some(
      (it) =>
        shut(it) ||
        (it.shadowRoot && frames(it.shadowRoot)) ||
        (it.contentDocument && frames(it.contentDocument)),
    );
  let hit;
  for (let at = document; at; at = hit.shadowRoot ?? hit.contentDocument) {
    const inner = [...at.querySelectorAll(":hover")].pop();
    if (!inner) break;
    hit = inner;
  }
  return hit ? shut(hit) : frames(document);
};

// Whether a key would go to a frame of another site.
const focused = () => {
  let at = document.activeElement;
  for (let inner; (inner = at?.shadowRoot?.activeElement || at?.contentDocument?.activeElement); )
    at = inner;
  return at?.tagName === "EMBED" || (!!at?.contentWindow && !at.contentDocument);
};

// Where the links lead that have the keys and the mouse, "" for none.
const leadsTo = () => {
  // A form has its fields in place of parts of its own that have their names.
  const part = (of, name, at) => Reflect.get(of.prototype, name, at);
  const from = (at) => {
    while (at) {
      if (["A", "AREA"].includes(part(Element, "tagName", at).toUpperCase())) {
        // A link of a drawing can have its address under an older name.
        const to =
          at.getAttribute("href") ?? at.getAttributeNS("http://www.w3.org/1999/xlink", "href");
        if (to !== null) return URL.canParse(to, at.baseURI) ? new URL(to, at.baseURI).href : "";
      }
      // What a web component was given is where its slot is.
      const around = part(Element, "assignedSlot", at) || part(Node, "parentElement", at);
      at = around || Node.prototype.getRootNode.call(at).host;
    }
    return "";
  };
  let keys = document.activeElement;
  for (let inner; (inner = keys?.shadowRoot?.activeElement || keys?.contentDocument?.activeElement); )
    keys = inner;
  let mouse;
  for (let at = document; at; at = mouse.shadowRoot ?? mouse.contentDocument) {
    const inner = [...at.querySelectorAll(":hover")].pop();
    if (!inner) break;
    mouse = inner;
  }
  return { keys: from(keys), mouse: from(mouse) };
};

// Refuses a click or a key that would open another site than the card has.
async function staysOn(page, what) {
  const to = (await evaluate(page, leadsTo))[what];
  if (/^https?:/.test(to) && !given.origins.includes(originOf(to))) return { leads_to: to };
}

// Whether the agent may know what a page says.
function mayRead(url) {
  const { protocol, port, origin } = new URL(url);
  if (!["http:", "https:"].includes(protocol)) return false;
  const number = Number(port) || (protocol === "https:" ? 443 : 80);
  return given.known.includes(origin) || !given.closed.includes(number);
}

// Waits until the page shows a text. The scripts of a page see what is given to
// a function in it, so the text stays here.
async function shows(text) {
  const words = (text) => text.split(/\s+/).join(" ").trim().toLowerCase();
  const says = () => ({ text: document.body?.innerText ?? "", url: location.href });
  for (const until = Date.now() + 15000; Date.now() < until && goesOn(); ) {
    // A page that was left for another one gives nothing.
    const shown = await evaluate(tab.page, says).catch((error) => {
      if (error?.message === given.slow) throw error;
    });
    if (shown && shown.url !== "about:blank") {
      if (!mayRead(shown.url)) return given.not_read;
      if (words(shown.text).includes(words(text))) return;
    }
    await new Promise((done) => setTimeout(done, 300));
  }
  return `The page did not show “${text}” within 15 seconds.`;
}

async function back(page) {
  const { currentIndex, entries } = await page.cdp("Page.getNavigationHistory", {});
  const before = entries[currentIndex - 1];
  if (!before) return "There is no page before this one.";
  if (!given.origins.includes(originOf(before.url)))
    return "The page before this one is of another site. Use goto.";
  await page.cdp("Page.navigateToHistoryEntry", { entryId: before.id });
}

async function scroll(page, up) {
  const [width, height] = await evaluate(page, () => [innerWidth, innerHeight]);
  await page.mouse.move(width / 2, height / 2);
  await page.mouse.wheel(0, height * (up ? -0.8 : 0.8));
}

// Answers a dialog that a step brought up, and follows it into a new tab. The
// step is done by then, so nothing here makes it a failed one.
async function follow(step, receipt) {
  const dialog = receipt?.dialog;
  if (dialog) {
    const ok = step.accept === true || ["alert", "beforeunload"].includes(dialog.type);
    dialogs.push({ kind: dialog.type ?? "", said: dialog.message ?? "", ok });
    try {
      await (ok ? tab.page.acceptDialog() : tab.page.dismissDialog());
    } catch {
      notes.push("The dialog could not be answered.");
    }
  }
  const popup = receipt?.popups?.[0];
  if (popup) {
    await pick(popup.label);
    notes.push("It opened in a new tab.");
    await tab.page.waitForLoadState().catch(() => {});
  }
  await quiet().catch(() => {});
}

// What a line of the text says of its mark: the role, the name, and where it
// leads. What it holds is left out, which can be another thing by then.
function said(text, target) {
  const marks = [`@${target}`, `ref=${target}`];
  for (const line of text.split("\n")) {
    const plain = line.replace(/"(?:\\.|[^"\\])*"/g, " ").split(/\s+/);
    if (!plain.some((word) => marks.includes(word.replace(/^[[(,:]+|[\]),:]+$/g, "")))) continue;
    const role = plain.find((word) => /^[a-z]/i.test(word) && !word.includes("="));
    const quoted = [...line.matchAll(/(=\s*)?"((?:\\.|[^"\\])*)"/g)];
    const name = quoted.find((found) => !found[1])?.[2];
    return JSON.stringify([role, name, line.match(/https?:\/\/[^\s"\])>,]+/)?.[0]]);
  }
}

// Does one step. Answers why not, or nothing.
async function run(step) {
  const stillThere = !left;
  acted ||= acts.includes(step.do) || ["goto", "close"].includes(step.do);
  left ||= acted || step.do === "tab";
  if (step.do === "goto") {
    if (!given.origins.includes(originOf(step.url))) return { went_on: step.url };
    // The person's tabs stay where they are.
    if (!tab || !isOwn(tab)) {
      const { targetId } = await task.newPage();
      tab = (await task.tabs()).find((entry) => entry.targetId === targetId);
    }
    return follow(step, await tab.page.goto(step.url));
  }
  if (step.do === "tab") {
    await pick(given.tabs[step.number]);
    if (idOf(tab) !== given.tabs[step.number]) return `Tab ${step.number} is closed.`;
    return;
  }
  if (!tab) return "No tab is open. Open a page with goto.";
  const { page } = tab;
  if (step.do === "close") {
    if (!isOwn(tab)) return given.not_theirs;
    await page.close();
    tab = null;
    return;
  }
  if (acts.includes(step.do)) {
    const url = await page.url();
    if (!given.origins.includes(originOf(url))) return { went_on: url };
  }
  const at = "@" + step.target;
  const ofTheRead = step.target || (acts.includes(step.do) && stillThere);
  if (ofTheRead && (await documentOf(page)) !== given.document) return given.changed;
  switch (step.do) {
    case "back": {
      const why = await back(page);
      return why ?? follow(step);
    }
    case "reload": {
      const { currentIndex, entries } = await page.cdp("Page.getNavigationHistory", {});
      if (entries[currentIndex]?.transitionType === "form_submit") return given.from_a_form;
      return follow(step, await page.reload());
    }
    case "click":
      // ego takes a frame in the element for the element. The mouse goes there
      // first, so that the page can be asked what it is over.
      await page.hover(at);
      if (await evaluate(page, over)) return given.in_a_frame;
      // A script can give an element another name, and it keeps its mark.
      if (said(await textOf(page), step.target) !== said(given.lines[step.target], step.target))
        return given.changed;
      return (await staysOn(page, "mouse")) ?? follow(step, await page.click(at));
    case "type":
      await page.focus(at);
      if (await evaluate(page, focused)) return given.in_a_frame;
      return follow(step, await page.fill(at, step.text));
    case "select":
      return follow(step, await page.selectOption(at, step.text));
    case "press":
      if (step.target) await page.focus(at);
      if (await evaluate(page, focused)) return given.in_a_frame;
      // They are a click on a link, or on a button in one.
      const away = ["Enter", "Space"].includes(step.key) && (await staysOn(page, "keys"));
      return away || follow(step, await page.keyboard.press(step.key));
    case "hover":
      return follow(step, await page.hover(at));
    case "scroll":
      // ego scrolls to a target only to use it, and this step uses nothing.
      if (step.target) return "ego lite does not scroll to a target. Use up or down.";
      return scroll(page, step.up);
    case "wait":
      return step.text ? shows(step.text) : quiet();
    case "hand_over":
      await task.handOff();
  }
}

// What the password fields of the page hold.
const secrets = () => {
  const found = [];
  const look = (root) => {
    for (const it of root.querySelectorAll("*")) {
      if (it.tagName === "INPUT" && it.type === "password" && it.value) found.push(it.value);
      if (it.shadowRoot) look(it.shadowRoot);
      if (it.contentDocument) look(it.contentDocument);
    }
  };
  look(document);
  return found;
};

// The text of a page without those. A short one is looked for in the lines of
// fields alone, as a word: elsewhere it is one like any other.
function without(text, values) {
  const escaped = (text) => text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const lines = text.split("\n");
  for (const value of values.sort((a, b) => b.length - a.length)) {
    const long = value.length > 7;
    const inside = JSON.stringify(value).slice(1, -1);
    const any = `(?:${escaped(inside)}|${escaped(value)})`;
    const form = long ? `"${any}"|${any}` : `"${any}"|(?<!ref=|@|\\w)${any}(?!\\w)`;
    const told = `(${[...value].length} characters)`;
    lines.forEach((line, at) => {
      if (long || /textbox|password/i.test(line))
        lines[at] = line.replace(new RegExp(form, "g"), told);
    });
  }
  return lines.join("\n");
}

// The text of a page, which its marks count for from now on.
async function textOf(page) {
  const text = await ask(page, () => page.snapshot({ scope: "full_page" }));
  const values = await evaluate(page, secrets);
  return without(typeof text === "string" ? text : JSON.stringify(text), values);
}

async function read() {
  if (!tab) await pick();
  if (!tab) return null;
  await quiet();
  const { page } = tab;
  for (let left = 2; left > 0; left--) {
    const document = await documentOf(page);
    const text = await textOf(page);
    const answer = { document, text, url: await page.url(), title: await page.title() };
    // A page that is on its way elsewhere is read where it arrives.
    if ((await documentOf(page)) !== document) continue;
    const tabs = (await task.tabs()).map((entry) => ({
      id: idOf(entry),
      title: entry.title,
      url: entry.url,
      current: entry.targetId === tab.targetId,
    }));
    return { ...answer, tabs };
  }
  throw new Error("The page keeps changing. Wait, then read it again.");
}

const why = (error) => String(error?.message ?? error).split("\n")[0].slice(0, 300);

async function round() {
  if (typeof createTaskSpace !== "function") return { stopped: "old" };
  const entry = (await listTaskSpaces()).find((space) => space.name === given.space);
  if (!given.takes && hasIt(entry)) return { stopped: "with_person" };
  task = await open(entry);
  if (!task) return { stopped: "no_space" };
  await pick(given.tab);
  if (given.wants && (!tab || idOf(tab) !== given.wants)) return { stopped: "closed" };
  // From here on the round is not begun again.
  console.log(given.mark + "begun");
  const answer = { done: 0, failed: null, notes, dialogs, page: null };
  for (const step of given.steps) {
    // The person stopped it, or it took too long.
    if (!goesOn()) return { ...answer, failed: "The round was stopped." };
    try {
      answer.failed = (await run(step)) ?? null;
    } catch (error) {
      answer.failed = why(error);
    }
    if (answer.failed) break;
    answer.done += 1;
    if (step.do === "hand_over") return answer;
  }
  try {
    answer.page = await read();
  } catch (error) {
    answer.unread = why(error);
  }
  return answer;
}

try {
  say(await round());
} catch (error) {
  // Nothing has been done yet: every step answers for itself.
  say({ stopped: "not_ready" });
}
