import assert from "node:assert/strict";
import { existsSync, readdirSync, readFileSync } from "node:fs";
import test from "node:test";
import { DONE_SCENARIO, SURFACES, gherkin, indexHash, parseIndexHash } from "./mcp-apps-index.mjs";
import { putOver } from "./mcp-apps-fixtures.mjs";
import { CARD_WORDS, THREAD_WORDS } from "./mcp-apps-cards.mjs";

const fixture = name => JSON.parse(readFileSync(new URL(`./mcp-apps/fixtures/${name}.json`, import.meta.url), "utf8"));
const flowFile = name => JSON.parse(readFileSync(new URL(`./flows/${name}`, import.meta.url), "utf8"));
/** The flow files the page reads, as it reads them: every JSON file in src/flows but bots.json. */
const FILES = readdirSync(new URL("./flows/", import.meta.url)).filter(name => name.endsWith(".json") && name !== "bots.json");
const FLOWS = FILES.map(flowFile);
const BOTS = flowFile("bots.json");

test("Flows is the default and shows every flow; a link restores a flow's step, its platform or a Components canvas", () => {
  assert.deepEqual(parseIndexHash("#dev/components"), { tab: "flows", sub: "web", flow: "", step: 1, platform: "" });
  for (const hash of ["#dev/components", "#dev/components?flow=ship", "#dev/components?flow=ship&step=4", "#dev/components?platform=claude",
    "#dev/components?flow=decide&step=3&platform=chatgpt-work", "#dev/components?view=web", "#dev/components?view=mcp", "#dev/components?view=brand", "#dev/components?view=evals", "#dev/components?view=evals&eval=COL-34", "#dev/components?artboard=ship", "#dev/components?artboard=decide&platform=claude"]) {
    assert.equal(indexHash(parseIndexHash(hash)), hash);
  }
  assert.deepEqual(parseIndexHash("#dev/components?view=mcp"), { tab: "components", sub: "mcp", flow: "", step: 1, platform: "" });
  // Moving between steps keeps the platform.
  assert.equal(indexHash({ ...parseIndexHash("#dev/components?flow=decide&platform=grok"), step: 2 }), "#dev/components?flow=decide&step=2&platform=grok");
});

test("unknown values fall back instead of breaking the page", () => {
  for (const step of ["0", "1.5", "x"]) assert.equal(parseIndexHash(`#dev/components?flow=ship&step=${step}`).step, 1);
  assert.equal(parseIndexHash("#dev/components?view=nope").tab, "flows");
});

test("every flow file is a story, a done-when and its steps, named for its order and id", () => {
  const ids = new Set();
  for (const [index, flow] of FLOWS.entries()) {
    assert.deepEqual(Object.keys(flow).sort(), ["done", "id", "steps", "story", "title"], FILES[index]);
    assert.match(FILES[index], new RegExp(`^\\d+-${flow.id}\\.json$`), `${FILES[index]}: name it <order>-${flow.id}.json`);
    assert.ok(!ids.has(flow.id), `${flow.id} twice`);
    ids.add(flow.id);
    assert.ok(flow.title && flow.story && flow.steps.length, flow.id);
    // The flow's own scenario: the statement the whole journey must make true.
    assert.deepEqual(Object.keys(flow.done).sort(), ["falsifier", "given", "then", "when"], `${flow.id}: done`);
    for (const part of ["given", "when", "then", "falsifier"]) assert.ok(flow.done[part]?.trim(), `${flow.id}: done ${part}`);
    for (const step of flow.steps) {
      // A step is its screens and one scenario: Given, one When, Then and one falsifier.
      const extra = Object.keys(step).filter(key => !["title", "who", "bot", "screens", "given", "when", "then", "falsifier", "friction", "run", "captures", "evals"].includes(key));
      assert.deepEqual(extra, [], `${flow.id}: ${step.title}`);
    }
  }
  assert.ok(FLOWS.length, "no flow files");
});

test("other Studio routes are not the index", () => {
  for (const hash of ["", "#thread=1", "#knowledge&project=1", "#dev", "#dev/componentsx", "#dev/components/thread", "#settings"]) assert.equal(parseIndexHash(hash), null);
});

test("every state's fixtures exist", () => {
  const decided = JSON.parse(readFileSync(new URL("./mcp-apps-decide-fixtures.json", import.meta.url), "utf8"));
  // Where a card's button labels come from: its copy tables, the card components, or the fixture it shows.
  const cardText = [JSON.stringify(CARD_WORDS), JSON.stringify(THREAD_WORDS),
    ...readdirSync(new URL("./mcp-apps/cards/", import.meta.url)).map(file => readFileSync(new URL(`./mcp-apps/cards/${file}`, import.meta.url), "utf8"))].join("\n");
  for (const surface of SURFACES) {
    for (const state of surface.states) {
      for (const name of Object.values(state.calls ?? {}).filter(name => name.startsWith("decide:"))) assert.ok(name.slice(7) in decided, `${surface.id}/${state.id}: ${name}`);
      // A state that clicks the card's own button names it by its label; the label must still be one the card says.
      const fixture = state.result ? readFileSync(new URL(`./mcp-apps/fixtures/${state.result}.json`, import.meta.url), "utf8") : "";
      if (state.act) assert.ok(`${cardText}\n${fixture}`.includes(`"${state.act.click}"`), `${surface.id}/${state.id}: no card button says “${state.act.click}”`);
      const files = [state.result, ...Object.values(state.calls ?? {})].filter(name => name && name !== "hold" && !name.startsWith("decide:"));
      for (const name of files) assert.ok(existsSync(new URL(`./mcp-apps/fixtures/${name}.json`, import.meta.url)), `${surface.id}/${state.id}: ${name}`);
    }
  }
});

test("every step's screens resolve, as cast and as captured: a real card and the copy put over it, a Studio web screen, a chat, a wireframe or what's missing", () => {
  // The web screens are components (McpAppsIndexWeb.tsx WEB_SCREENS); a step names one by its key.
  const webScreens = readFileSync(new URL("./McpAppsIndexWeb.tsx", import.meta.url), "utf8");
  for (const flow of FLOWS) {
    for (const step of flow.steps) {
      const shows = [[`${flow.id}: ${step.title}`, step.screens],
        ...Object.entries(step.captures ?? {}).filter(([, capture]) => !capture.notComparable).map(([id, capture]) => [`${flow.id}: ${step.title} on ${id}`, capture.screens])];
      for (const [where, screens] of shows) {
        // One or two frames: a conversation in the bot, its turns and cards as they came, or a page in a browser.
        const page = screen => "web" in screen || "wireframe" in screen;
        const frames = screens.filter((screen, index) => index === 0 || page(screen) || page(screens[index - 1]) || screen.conversation || screens[index - 1].conversation).length;
        assert.ok(screens.length >= 1 && frames <= 2, `${where}: one or two frames`);
        for (const screen of screens) if (screen.conversation) {
          assert.ok(screen.conversation.who && ["Grok Bot", "Claude", "ChatGPT"].includes(screen.conversation.bot), `${where}: label the person and client`);
          assert.ok(screen.conversation.screens.length, `${where}: a conversation has content`);
        }
        for (const screen of screens.flatMap(screen => screen.conversation?.screens ?? [screen])) {
          assert.equal(["card", "web", "chat", "notification", "wireframe", "missing"].filter(key => key in screen).length, 1, `${where} shows one thing`);
          if (screen.notification) {
            assert.ok(["discovery.updated", "thread.updated", "decision.requested"].includes(screen.notification.event));
            for (const key of ["summary", "from", "to", "outcome"]) assert.ok(screen.notification[key], `${where}: notification ${key}`);
            assert.ok(screen.notification.references.length, `${where}: notification read/context references`);
          }
          if (screen.card) {
            const [surfaceId, stateId] = screen.card.split("/");
            const state = SURFACES.find(item => item.id === surfaceId)?.states.find(item => item.id === stateId);
            assert.ok(state, `${where}: ${screen.card}`);
            // The card puts the copy over its fixture by path, and refuses a path that names nothing.
            assert.doesNotThrow(() => putOver(fixture(state.result).structuredContent, screen.data ?? {}, state.result), where);
          }
          if (screen.web) assert.ok(webScreens.includes(`"${screen.web}": data =>`), `${where}: no web screen ${screen.web}`);
          if (screen.chat) assert.ok(screen.chat.length && screen.chat.every(turn => ["person", "bot"].includes(turn.from) && turn.text), where);
          if (screen.wireframe) {
            const { page, by, source, title, elements, actions } = screen.wireframe;
            assert.ok(page && typeof title === "string" && elements.length && actions.length, where);
            // A drawn page is another app's or a vendor's, and says whose; ours names the file it is drawn from.
            assert.ok(by?.trim(), `${where}: say whose page ${page} is`);
            if (["Dashboard", "Website"].includes(by)) assert.match(source ?? "", /^oss-(dashboard|website)\//, `${where}: name the ${by} file it is drawn from`);
            // A Studio instance's page is Studio's own React: render it as a web screen, never draw it.
            assert.doesNotMatch(page, /^[a-z0-9-]+\.tryhamster\.dev(\/|$)/, `${where}: render Studio's page with \`web\``);
          }
          if ("missing" in screen) assert.match(screen.missing, /^[A-Z“].+\.$/, `${where}: say what must be true, in one sentence`);
          // A bot's own screens need the bot.
          if (screen.card || screen.chat) assert.ok(step.bot, `${where}: name the bot`);
        }
      }
    }
  }
});

test("a step's live runs name their platform, who ran them and what stopped them, on the platforms bots.json lists", () => {
  const ids = BOTS.platforms.map(platform => platform.id);
  assert.equal(new Set(ids).size, ids.length, "one entry per platform");
  for (const platform of BOTS.platforms) assert.ok(platform.label && ["Grok Bot", "Claude", "Claude Duet", "ChatGPT"].includes(platform.bot), platform.id);
  // The bot table and the platform switch name the same things, in the same order.
  assert.deepEqual(BOTS.bots.map(bot => bot.name), BOTS.platforms.map(platform => platform.label), "one bot-table row per platform");
  const said = (value, where) => assert.ok(value === undefined || (typeof value === "string" && value.trim()), where);
  for (const flow of FLOWS) {
    for (const step of flow.steps) {
      const where = `${flow.id}: ${step.title}`;
      if (step.run) {
        assert.deepEqual(Object.keys(step.run).filter(key => !["on", "model", "ranBy", "blocked", "note"].includes(key)), [], `${where}: run`);
        assert.ok(step.run.ranBy?.trim(), `${where}: say who ran it`);
        for (const key of ["model", "blocked", "note"]) said(step.run[key], `${where}: run ${key}`);
        // A run in a bot names its platform, one of that bot's; a run in a browser names none.
        if (step.bot) assert.equal(BOTS.platforms.find(item => item.id === step.run.on)?.bot, step.bot, `${where}: run on ${step.run.on}`);
        else assert.equal(step.run.on, undefined, `${where}: a browser step runs on no platform`);
      }
      if (!step.captures) continue;
      // Only a step in a bot runs on a platform; a page in a browser or Studio is the same everywhere.
      assert.ok(step.bot, `${where}: captures on a step no bot acts in`);
      for (const [id, capture] of Object.entries(step.captures)) {
        assert.ok(ids.includes(id), `${where}: no platform ${id}`);
        assert.notEqual(id, step.run?.on, `${where}: the step's own screens are its ${id} run`);
        assert.deepEqual(Object.keys(capture).filter(key => !["screens", "model", "ranBy", "blocked", "note", "notComparable"].includes(key)), [], `${where} on ${id}`);
        assert.ok(capture.ranBy?.trim() && Array.isArray(capture.screens), `${where} on ${id}: its screens and who ran it`);
        for (const key of ["model", "blocked", "note", "notComparable"]) said(capture[key], `${where} on ${id}: ${key}`);
        // A run that answered something other than this step shows none of it; any other run shows what it saw.
        assert.equal(capture.screens.length === 0, Boolean(capture.notComparable), `${where} on ${id}: screens, or why they aren't this step`);
        // Not seen is the page's own note, never a capture.
        assert.ok(!capture.screens.some(screen => "missing" in screen), `${where} on ${id}: a capture holds what was seen`);
      }
    }
  }
});

test("each flow copies as a valid Gherkin feature: a Feature, then scenarios of one Given, When and Then with a falsifier", () => {
  for (const flow of FLOWS) {
    const lines = gherkin(flow).split("\n").filter(line => line.trim());
    assert.equal(lines[0], `Feature: ${flow.title}`, flow.id);
    assert.equal(lines[1].trim(), flow.story, `${flow.id}: the story describes the feature`);
    const rest = lines.slice(2).map(line => line.trim());
    // Each scenario is five lines, in this order: its name, Given, When, Then, then the falsifier as a comment.
    assert.equal(rest.length, 5 * (flow.steps.length + 1), `${flow.id}: one scenario for the flow and one per step`);
    const names = [];
    for (let at = 0; at < rest.length; at += 5) {
      const [name, given, when, then, falsifier] = rest.slice(at, at + 5);
      assert.match(name, /^Scenario: \S/, `${flow.id}: ${name}`);
      assert.match(given, /^Given \S/, `${flow.id}: ${name}`);
      assert.match(when, /^When \S/, `${flow.id}: ${name}`);
      assert.match(then, /^Then \S/, `${flow.id}: ${name}`);
      assert.match(falsifier, /^# Falsifier: \S/, `${flow.id}: ${name}`);
      names.push(name.slice("Scenario: ".length));
    }
    assert.deepEqual(names, [DONE_SCENARIO, ...flow.steps.map(step => step.title)], flow.id);
    // Friction is our note on the journey, never part of the Gherkin an agent is handed.
    for (const step of flow.steps) assert.ok(!step.friction || !gherkin(flow).includes(step.friction), `${flow.id}: ${step.title}: friction in the Gherkin`);
    // The Gherkin is the flow as cast, the same whichever platform the page shows.
    assert.equal(gherkin(flow), gherkin({ ...flow, steps: flow.steps.map(({ captures, ...step }) => step) }), `${flow.id}: captures in the Gherkin`);
  }
});

test("each step has who, one Given, one When, one Then and one falsifier, in plain words", () => {
  // A step's bot is one the page draws a mark for (BOT_GLYPHS in McpAppsIndex.tsx), each in the bots table.
  const bots = ["Grok Bot", "Claude", "Claude Duet", "ChatGPT"];
  for (const bot of bots) assert.ok(BOTS.bots.some(row => row.name.split(" / ").includes(bot)), `${bot} is not in bots.json`);
  for (const flow of FLOWS) {
    for (const step of flow.steps) {
      const where = `${flow.id}: ${step.title}`;
      assert.ok(step.who, where);
      for (const part of ["given", "when", "then", "falsifier"]) {
        assert.equal(typeof step[part], "string", `${where}: ${part}`);
        assert.ok(step[part].trim() && !step[part].includes("\n"), `${where}: one ${part}`);
      }
      assert.doesNotMatch(step.given, /\bwhen\b/i, `${where}: the Given holds no second action`);
      assert.ok(!step.bot || bots.includes(step.bot), `${where}: bot ${step.bot} is not in BOTS`);
      // The prose is plain: straight quotes, no dashes.
      for (const text of [flow.story, step.title, step.friction ?? ""]) assert.doesNotMatch(text, /[“”‘’—–]/, where);
    }
  }
  for (const bot of BOTS.bots) for (const item of BOTS.capabilities) assert.ok(bot.has[item.id]?.value && bot.has[item.id].note, `${bot.name}: ${item.id}`);
});

// A broken mapping must not silently lose a demonstration or invent a passing run.
test("illustrated collaboration journeys cover every contract with valid evidence links", () => {
  const contracts = readFileSync(new URL("../../docs/collaboration-eval-contracts.md", import.meta.url), "utf8");
  const ids = [...contracts.matchAll(/^### (COL-\d{2}) — /gm)].map(match => match[1]);
  const linked = new Set();
  for (const flow of FLOWS) for (const step of flow.steps) for (const id of step.evals ?? []) {
    assert.ok(ids.includes(id), `${flow.id}: unknown contract ${id}`);
    assert.ok(!step.run && !step.captures, `${flow.id}: illustrations are not host captures`);
    linked.add(id);
  }
  assert.deepEqual([...linked].sort(), ids.sort());
});

test("collaboration handoffs show the people separately and notifications are incoming events", () => {
  const stepsFor = number => FLOWS.flatMap(flow => flow.steps.filter(step => step.evals?.includes(`COL-${String(number).padStart(2, '0')}`)));
  for (const number of [8, 10, 17, 20, 21, 22, 26, 27, 28, 29, 33, 34]) {
    const people = new Set(stepsFor(number).flatMap(step => step.screens.map(screen => screen.conversation?.who)).filter(Boolean));
    assert.ok(people.size >= 2, `COL-${number}: requester and teammate perspectives`);
  }
  for (const number of [8, 10, 11, 12, 13, 14, 21, 24, 27, 28, 30, 33, 34]) {
    const notices = stepsFor(number).flatMap(step => step.screens.flatMap(screen => screen.conversation?.screens ?? [])).filter(screen => screen.notification);
    assert.ok(notices.length, `COL-${number}: visibly arriving notification`);
  }
  const fanoutClients = new Set(stepsFor(30).flatMap(step => step.screens.map(screen => screen.conversation?.bot)));
  assert.ok(fanoutClients.has('Claude') && fanoutClients.has('ChatGPT'));
  for (const step of stepsFor(8)) for (const screen of step.screens) {
    if (screen.conversation?.who !== 'Ana') assert.ok(!JSON.stringify(screen).includes('Keep my internal planning notes private'), 'private owner dialogue is not copied into recipient views');
  }
});
