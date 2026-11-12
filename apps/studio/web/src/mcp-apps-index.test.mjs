import assert from "node:assert/strict";
import { existsSync, readdirSync, readFileSync } from "node:fs";
import test from "node:test";
import { BROWSER, SURFACES, fillBot, illustrated, indexHash, lane, parseIndexHash, seen, splice, state } from "./mcp-apps-index.mjs";
import { putOver } from "./mcp-apps-fixtures.mjs";
import { CARD_WORDS, THREAD_WORDS } from "./mcp-apps-cards.mjs";
import { PROOF_STATES } from "./MapLanguage.mjs";
import { buildToolIndex, toolException, toolKey, toolLabel } from "./mcp-surface-index.mjs";
import { buildJourneyFlow } from "./journey-flow.mjs";
import { parseEvalCatalog } from "./eval-catalog.mjs";

const fixture = name => JSON.parse(readFileSync(new URL(`./mcp-apps/fixtures/${name}.json`, import.meta.url), "utf8"));
const flowFile = name => JSON.parse(readFileSync(new URL(`./flows/${name}`, import.meta.url), "utf8"));
/** The journey files the page reads, excluding catalogs and the overview artboard. */
const FILES = readdirSync(new URL("./flows/", import.meta.url)).filter(name => name.endsWith(".json") && !["bots.json", "overview.json", "mcp-surface.json"].includes(name));
const FLOWS = FILES.map(flowFile);
const BOTS = flowFile("bots.json");

test("overview label definitions retain stable identities, canonical actors and surfaces, proof and links", () => {
  const overview = flowFile("overview.json");
  const catalog = flowFile("mcp-surface.json");
  const map = catalog.flowMap;
  const model = buildJourneyFlow({
    map, actions: overview.strips.flatMap(group => group.boxes),
    groups: overview.strips.map(group => ({ id: group.id, name: group.name ?? group.id, side: Boolean(group.optional), actions: group.boxes.map(box => box.id) })),
    actors: overview.actors, surfaces: overview.surfaces, catalog,
    flowFiles: Object.fromEntries(FILES.map(file => [file, flowFile(file)])),
    evals: ["collaboration", "invite", "learning", "team"].flatMap(name => parseEvalCatalog(
      readFileSync(new URL(`../../docs/${name}-eval-contracts.md`, import.meta.url), "utf8"),
      readFileSync(new URL(`../../evals/${name}/results.md`, import.meta.url), "utf8"))),
  });
  assert.ok(overview.entryName?.trim(), "overview entry name");
  const proofIds = new Set(PROOF_STATES.map(proof => proof.id));
  const actorIds = new Set(overview.actors.map(actor => actor.id));
  const surfaceIds = new Set(overview.surfaces.map(surface => surface.id));
  assert.equal(surfaceIds.size, overview.surfaces.length, "unique canonical surface IDs");
  for (const surface of overview.surfaces) {
    assert.ok(surface.id?.trim(), "surface ID");
    assert.ok(surface.label?.trim(), `${surface.id}: nonempty surface label`);
  }
  for (const [id, action] of Object.entries(map.actions)) {
    for (const move of [action, ...action.otherPaths].flatMap(route => route.moves)) {
      if (move.surface) assert.ok(surfaceIds.has(move.surface), `${id}/${move.id}: registered move surface`);
    }
  }
  assert.ok(actorIds.has("each-person"));
  const boxes = overview.strips.flatMap(group => group.boxes);
  assert.equal(boxes.length, Object.keys(map.actions).length);
  assert.equal(new Set(boxes.map(box => box.id)).size, boxes.length, "unique action identities");
  assert.deepEqual(Object.keys(map.actions).sort(), boxes.map(box => box.id).sort());
  for (const box of boxes) {
    assert.ok(box.id?.trim(), "box id");
    assert.ok(box.label?.trim(), `${box.id}: label`);
    assert.ok(actorIds.has(box.actor), `${box.id}: canonical actor`);
    assert.equal(Object.hasOwn(box, "surface"), false, `${box.id}: surface is derived from moves`);
    assert.ok(surfaceIds.has(model.byId[box.id].surface), `${box.id}: canonical derived surface`);
    assert.equal(typeof box.built, "boolean", `${box.id}: implementation state`);
    if (box.built) assert.ok(proofIds.has(box.proof), `${box.id}: proof state`);
    else assert.equal(box.proof, null, `${box.id}: unbuilt actions have no proof scale`);
    if (box.link) {
      assert.ok(FILES.includes(box.link.file), `${box.id}: journey file ${box.link.file}`);
      assert.ok(flowFile(box.link.file).steps.some(step => step.id === box.link.step), `${box.id}: exact authored destination`);
    }
  }
  assert.equal(boxes.find(box => box.id === "B10").actor, "each-person");
  assert.equal(model.byId.B10.surface, "claude");
  const deployment = boxes.find(box => box.id === "D7");
  assert.equal(deployment.built, false);
  assert.equal(deployment.outsidePath, true);
  for (const id of ["B8", "B9", "B10", "B11", "D5", "D8", "E7", "E8", "E9"]) {
    assert.equal(boxes.find(box => box.id === id).proof, "unproven", `${id}: proof is not inferred from wiring`);
  }
});

test("updates follows coding setup and retains its existing authored journey identity", () => {
  const boxes = flowFile("overview.json").strips.flatMap(group => group.boxes);
  const coding = boxes.findIndex(box => box.id === "B10");
  const updates = boxes.findIndex(box => box.id === "B12");
  assert.ok(coding >= 0 && updates === coding + 1, "updates follows the coding connection");
  assert.deepEqual(boxes[updates].link, { file: "2-sign-up.json", step: "turn-on-updates-in-this-chat" });
  assert.ok(flowFile(boxes[updates].link.file).steps.some(step => step.id === boxes[updates].link.step));
});
/** Every platform and bot bots.json names, as a word in our words. */
const PLATFORM_NAMES = new RegExp(`\\b(${[...new Set(BOTS.platforms.flatMap(platform => [platform.label, platform.bot]))].sort((a, b) => b.length - a.length).join("|")})\\b`);
/** Step frictions that still name a platform: about one platform with no difference recorded there to carry its fix,
 * or comparing several. The friction pass moves or rewords each; this list only shrinks. */
const FRICTION_PASS = new Set(["deliver her-change-is-ready-to-look-at", "deliver approve-it-and-merge-on-github", "sign-up copy-the-onboard-prompt",
  "sign-up save-tesseras-first-rule", "teammate invite-marcus-as-an-admin", "teammate marcus-connects-bot", "teammate marcuss-bot-already-knows-the-rules",
  "decide jordan-proposes-the-frankfurt-hold", "decide marcus-hears-a-decision-is-waiting", "decide marcus-accepts-it-on-the-card",
  "decide jordan-hears-it-was-accepted", "decide anyone-can-find-what-was-decided", "ask ask-marcus-about-resolve-week", "ask marcuss-bot-hears-only-his-question"]);

test("Flows is the default and shows every flow; a link restores a flow's step, its platform, our journey over it or a Components canvas", () => {
  assert.deepEqual(parseIndexHash("#dev/components"), { tab: "flows", sub: "web", flow: "", step: 1, platform: "", splices: false });
  for (const hash of ["#dev/components", "#dev/components?flow=ship", "#dev/components?flow=ship&step=4", "#dev/components?platform=claude",
    "#dev/components?flow=decide&step=3&platform=chatgpt-work", "#dev/components?flow=decide&platform=claude-duet&splices=1", "#dev/components?view=web", "#dev/components?view=mcp", "#dev/components?view=brand", "#dev/components?view=evals", "#dev/components?view=evals&eval=COL-34", "#dev/components?view=evals&eval=TEAM-01", "#dev/components?artboard=ship", "#dev/components?artboard=decide&platform=claude"]) {
    assert.equal(indexHash(parseIndexHash(hash)), hash);
  }
  assert.deepEqual(parseIndexHash("#dev/components?view=mcp"), { tab: "components", sub: "mcp", flow: "", step: 1, platform: "", splices: false });
  // Moving between steps keeps the platform; our journey laid over nothing is no layer at all.
  assert.equal(indexHash({ ...parseIndexHash("#dev/components?flow=decide&platform=grok"), step: 2 }), "#dev/components?flow=decide&step=2&platform=grok");
  assert.equal(indexHash(parseIndexHash("#dev/components?flow=decide&splices=1")), "#dev/components?flow=decide");
});

test("overview step links round-trip only on the overview chart", () => {
  for (const id of ["C1", "card:with spaces/&"]) {
    const view = { ...parseIndexHash("#dev/components"), overviewStep: id };
    const hash = indexHash(view);
    assert.equal(parseIndexHash(hash).overviewStep, id);
    assert.equal(indexHash(parseIndexHash(hash)), hash);
    for (const patch of [{ tab: "evals" }, { tab: "components" }, { tab: "brand" }, { flow: "ship" }, { artboard: "ship" }, { sub: "mcp" }]) {
      assert.equal(new URLSearchParams(indexHash({ ...view, ...patch }).split("?")[1]).has("overviewStep"), false);
    }
  }
  assert.equal(parseIndexHash("#dev/components?artboard=overview&overviewStep=C1").overviewStep, "C1");
  for (const query of ["view=evals", "view=web", "view=mcp", "view=brand", "flow=ship", "artboard=ship"]) {
    assert.equal(parseIndexHash(`#dev/components?${query}&overviewStep=C1`).overviewStep, undefined);
  }
  assert.equal(parseIndexHash("#dev/components?overviewStep=").overviewStep, undefined);
});

test("matrix presentation round-trips with action deep links and stays scoped to overview", () => {
  for (const hash of ["#dev/components?view=matrix", "#dev/components?artboard=overview&view=matrix", "#dev/components?view=matrix&overviewStep=C1"]) {
    const view = parseIndexHash(hash);
    assert.equal(view.mapView, "matrix");
    assert.equal(indexHash(view), hash);
  }
  const matrix = parseIndexHash("#dev/components?view=matrix&overviewStep=C1");
  assert.equal(parseIndexHash(indexHash({ ...matrix, mapView: "path" })).mapView, undefined);
  assert.equal(parseIndexHash(indexHash({ ...matrix, mapView: "path" })).overviewStep, "C1");
  for (const patch of [{ tab: "evals" }, { tab: "components" }, { tab: "brand" }, { flow: "ship" }, { artboard: "ship" }]) {
    const hash = indexHash({ ...matrix, ...patch });
    assert.notEqual(new URLSearchParams(hash.split("?")[1]).get("view"), "matrix");
    assert.equal(parseIndexHash(hash).mapView, undefined);
  }
  for (const query of ["view=matrix&flow=ship", "view=matrix&artboard=ship"]) {
    assert.equal(parseIndexHash(`#dev/components?${query}`).mapView, undefined);
  }
});

test("retired path and filter parameters do not become overview route state", () => {
  for (const query of ["overviewPath=code", "overviewStep=B4&overviewPath=code",
    "overviewStep=B4&filter=by-hand", "overviewStep=B4&kinds=by-hand,no-eval"]) {
    const view = parseIndexHash(`#dev/components?${query}`);
    const params = new URLSearchParams(indexHash(view).split("?")[1]);
    for (const name of ["overviewPath", "filter", "kinds"]) assert.equal(params.has(name), false);
  }
});

test("retired Tools links fall back to the clean Flows overview without tool route state", () => {
  const overview = parseIndexHash("#dev/components");
  for (const query of [
    "view=tools",
    "view=tools&tool=account%3Astatus",
    "view=tools&group=workspace-access&groupScope=unreferenced",
    "view=tools&flow=ship&step=4&platform=claude&overviewStep=B4&overviewPath=code",
  ]) {
    const view = parseIndexHash(`#dev/components?${query}`);
    assert.deepEqual(view, { ...overview, artboard: "overview" });
    assert.equal(indexHash(view), indexHash({ ...overview, artboard: "overview" }));
  }
  for (const tab of ["flows", "evals", "components", "brand"]) {
    const view = { ...overview, tab, tool: "account:status", group: "workspace-access", groupScope: "unreferenced" };
    const params = new URLSearchParams(indexHash(view).split("?")[1]);
    for (const name of ["tool", "group", "groupScope"]) assert.equal(params.has(name), false);
  }
});

test("tool labels retain canonical paths and exceptions use the shared vocabulary", () => {
  assert.equal(toolLabel({ surface: "tool", name: "status" }), "status");
  assert.equal(toolLabel({ surface: "path", verb: "read", path: "knowledge/<documentId>[?revision=<revision>]" }), "read knowledge/<documentId>");
  assert.equal(toolLabel({ surface: "path", verb: "update", path: "changes/<changeId>/approval?key=<key>&head=<headSha>" }), "update changes/<changeId>/approval");
  assert.equal(toolException({ availability: ["notLiveYet"], kind: "destructive" }), "Not live yet");
  assert.equal(toolException({ availability: [], kind: "destructive" }), "Destructive");
  assert.equal(toolException({ availability: [], kind: "handoff" }), "Hand-off to a person");
  assert.equal(toolException({ availability: [], kind: "read" }), null);
});

test("effective journey calls use canonical mapped steps and aggregate their actual first-use order", () => {
  const catalog = flowFile("mcp-surface.json");
  const overview = flowFile("overview.json");
  const files = Object.fromEntries(FILES.map(file => [`./flows/${file}`, flowFile(file)]));
  const model = buildJourneyFlow({
    map: catalog.flowMap, actions: overview.strips.flatMap(group => group.boxes),
    groups: overview.strips.map(group => ({ id: group.id, name: group.name ?? group.id, side: Boolean(group.optional), actions: group.boxes.map(box => box.id) })),
    actors: overview.actors, surfaces: overview.surfaces, catalog, flowFiles: files,
    evals: ["collaboration", "invite", "learning", "team"].flatMap(name => parseEvalCatalog(
      readFileSync(new URL(`../../docs/${name}-eval-contracts.md`, import.meta.url), "utf8"),
      readFileSync(new URL(`../../evals/${name}/results.md`, import.meta.url), "utf8"))),
  });
  const index = buildToolIndex(catalog, files, model.byStep);
  for (const flow of FLOWS) {
    const expectedTools = [];
    const expectedMissing = [];
    const expectedUnresolved = [];
    for (const step of flow.steps) {
      const key = `${flow.id}#${step.id}`;
      const calls = index.byStep[key];
      if (model.byStep[key]) {
        const hasAuthored = screens => screens.some(screen =>
          screen.chat?.some(turn => turn.mcp?.length) || hasAuthored(screen.conversation?.screens ?? []));
        if (!hasAuthored(step.screens)) assert.deepEqual(calls, model.byStep[key], key);
      }
      for (const operation of calls.tools) if (!expectedTools.some(item => toolKey(item) === toolKey(operation))) expectedTools.push(operation);
      for (const item of calls.missing) if (!expectedMissing.some(earlier => earlier.name === item.name)) expectedMissing.push(item);
      for (const raw of calls.unresolved ?? []) if (!expectedUnresolved.includes(raw)) expectedUnresolved.push(raw);
    }
    assert.deepEqual(index.byFlow[flow.id], {
      tools: expectedTools, missing: expectedMissing, ...(expectedUnresolved.length ? { unresolved: expectedUnresolved } : {}),
    });
  }
  assert.deepEqual(buildToolIndex(catalog, Object.fromEntries(FILES.map(file => [file, flowFile(file)])), model.byStep), index);
  const invalidReference = { ...catalog, operations: [{ ...catalog.operations[0], journeySteps: [{ flow: "unknown", step: "unknown" }] }] };
  assert.throws(() => buildToolIndex(invalidReference, files, model.byStep), /Unknown tool journey step/);
  const invalidCoverage = { ...catalog, stepCoverage: { "unknown.json#unknown": { kind: "not-built", missing: [] } } };
  assert.throws(() => buildToolIndex(invalidCoverage, files, model.byStep), /Unknown tool coverage step/);
});

test("unknown values fall back instead of breaking the page", () => {
  for (const step of ["0", "1.5", "x"]) assert.equal(parseIndexHash(`#dev/components?flow=ship&step=${step}`).step, 1);
  assert.equal(parseIndexHash("#dev/components?view=nope").tab, "flows");
});

test("every flow file is a story, a done-when, our steps and what was recorded, named for its order and id", () => {
  const ids = new Set();
  const places = [...BOTS.platforms.map(platform => platform.id), BROWSER];
  for (const [index, flow] of FLOWS.entries()) {
    assert.deepEqual(Object.keys(flow).filter(key => !["done", "id", "steps", "story", "title", "observed"].includes(key)), [], FILES[index]);
    assert.match(FILES[index], new RegExp(`^\\d+-${flow.id}\\.json$`), `${FILES[index]}: name it <order>-${flow.id}.json`);
    assert.ok(!ids.has(flow.id), `${flow.id} twice`);
    ids.add(flow.id);
    assert.ok(flow.title && flow.story && flow.steps.length, flow.id);
    // The flow's own scenario: the statement the whole journey must make true.
    assert.deepEqual(Object.keys(flow.done).sort(), ["falsifier", "given", "then", "when"], `${flow.id}: done`);
    for (const part of ["given", "when", "then", "falsifier"]) assert.ok(flow.done[part]?.trim(), `${flow.id}: done ${part}`);
    const stepIds = new Set();
    for (const step of flow.steps) {
      // A step of ours is what we want to be true: its screens and one scenario, never a run's fields.
      const extra = Object.keys(step).filter(key => !["id", "title", "label", "who", "cast", "screens", "given", "when", "then", "falsifier", "friction", "evals"].includes(key));
      // A short name is three words at most.
      assert.ok(step.label === undefined || (step.label.trim() && step.label.split(/\s+/).length <= 3), `${flow.id}: ${step.title}: label`);
      assert.deepEqual(extra, [], `${flow.id}: ${step.title}`);
      assert.match(step.id ?? "", /^[a-z0-9]+(-[a-z0-9]+)*$/, `${flow.id}: ${step.title}: an id`);
      assert.ok(!stepIds.has(step.id), `${flow.id}: ${step.id} twice`);
      stepIds.add(step.id);
      assert.ok(step.cast === undefined || BOTS.platforms.some(platform => platform.id === step.cast), `${flow.id}: ${step.title}: cast on ${step.cast}`);
      // Our friction is true whatever bot is used; one platform's is the `fix` on its recording.
      if (step.friction) assert.equal(PLATFORM_NAMES.test(step.friction), FRICTION_PASS.has(`${flow.id} ${step.id}`), `${flow.id}: ${step.id}: friction names a platform`);
    }
    // One name per thing, and a rule a test can check: the cast's names, never the instance owner's. The cast's
    // repository is its organization's, every tenant host the cast's (or the docs' example), every email address the
    // cast's, an example or Hamster's own mail, and every GitHub login the cast's organization and every GitHub App the
    // cast's, wherever they show: an address, a repository's owner, an App's `app/<name>` or `<name>[bot]`.
    const text = JSON.stringify(flow);
    for (const [, owner] of text.matchAll(/(?<![\w.-])([A-Za-z0-9-]+)\/tessera-app\b/g)) assert.equal(owner, "tesseralabs", `${flow.id}: repository owner ${owner}`);
    for (const [host] of text.matchAll(/[a-z0-9.-]+\.tryhamster\.dev/g)) assert.ok(["tessera.tryhamster.dev", "yourname.tryhamster.dev"].includes(host), `${flow.id}: host ${host}`);
    for (const [, domain] of text.matchAll(/[A-Za-z0-9._%+-]@([A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)+)/g)) assert.ok(["tessera.dev", "example.com", "emails.tryhamster.com"].includes(domain), `${flow.id}: email domain ${domain}`);
    for (const [, app, login] of text.matchAll(/github\.com\/(?:apps\/([A-Za-z0-9-]+)|([A-Za-z0-9-]+))/g)) {
      if (app) assert.equal(app, "system-tessera-tryhamster", `${flow.id}: GitHub App ${app}`);
      else assert.equal(login, "tesseralabs", `${flow.id}: GitHub login ${login}`);
    }
    for (const [, app, bot] of text.matchAll(/(?<![\w/-])(?:app\/([a-z0-9-]+)\b(?![./])|([a-z0-9-]+)\[bot\])/g)) assert.equal(app ?? bot, "system-tessera-tryhamster", `${flow.id}: GitHub App ${app ?? bot}`);
    // What was recorded is keyed by platform, or `browser` for a browser or Studio, the one place that is no platform.
    for (const [place, entries] of Object.entries(flow.observed ?? {})) {
      assert.ok(places.includes(place), `${flow.id}: no platform ${place}`);
      const linked = new Set();
      for (const entry of entries) {
        const where = `${flow.id} on ${place}: ${entry.title || entry.step}`;
        assert.deepEqual(Object.keys(entry).filter(key => !["step", "title", "who", "given", "when", "then", "screens", "model", "ranBy", "blocked", "note", "departs", "setup", "fix", "verdict", "recorded"].includes(key)), [], where);
        const step = flow.steps.find(item => item.id === entry.step);
        // A recording attempts one of our steps, at most once a place, or is the platform's own step: never a browser one.
        assert.ok(entry.step === null ? place !== BROWSER : step, `${where}: step ${entry.step}`);
        if (step) assert.equal(place === BROWSER, !step.cast, `${where}: a bot step is recorded on a platform, a browser or Studio step in ${BROWSER}`);
        assert.ok(!linked.has(entry.step) || entry.step === null, `${where}: recorded twice`);
        linked.add(entry.step);
        assert.ok(entry.who && entry.ranBy?.trim(), `${where}: who took it and who ran it`);
        // Every hosted run was the instance owner's, standing in for the persona, and its ranBy says so.
        if (entry.recorded?.on === "hosted") assert.match(entry.ranBy, /instance owner/i, `${where}: ranBy says the instance owner stood in`);
        for (const key of ["model", "blocked", "note"]) assert.ok(entry[key] === undefined || (typeof entry[key] === "string" && entry[key].trim()), `${where}: ${key}`);
        // What happened there, in its own words: a title and one Given, When and Then, each one line. The When is one
        // action, the first message sent; a follow-up and its reply are the Then, in order.
        for (const part of ["title", "given", "when", "then"]) assert.ok(typeof entry[part] === "string" && entry[part].trim() && !entry[part].includes("\n"), `${where}: one ${part}`);
        assert.doesNotMatch(entry.when, /"[^"]*"[^"]*\bthen\b/, `${where}: a follow-up in the When`);
        // The two layers never share text: what happened on a platform is never our step's Then.
        if (step && place !== BROWSER) assert.notEqual(entry.then, step.then, `${where}: our Then as what happened`);
        // How it compares with ours, on every recording of one of our steps: a sentence, or null for came out as ours,
        // so silence is never read as agreement. A platform's own step has none.
        if (step) assert.ok(entry.departs === null || (typeof entry.departs === "string" && entry.departs.trim()), `${where}: departs, a sentence or null`);
        else assert.equal(entry.departs, undefined, `${where}: departs on a platform's own step`);
        // What in the run's starting state did not match our step's Given: only on a recording of one of our steps.
        assert.ok(entry.setup === undefined || (step && typeof entry.setup === "string" && entry.setup.trim()), `${where}: setup`);
        // This platform's fix: only where there is a difference, a stop or a mismatched start to fix.
        assert.ok(entry.fix === undefined || (typeof entry.fix === "string" && entry.fix.trim() && ((typeof entry.departs === "string" && entry.departs.trim()) || entry.blocked || entry.setup)), `${where}: fix`);
        // A person's verdict on a difference: absent until judged (no null form), only where there is a difference to
        // judge, from the closed three, no older than the recording, and a product verdict needs a fix: our friction on
        // the step, or this platform's on the recording.
        if (entry.verdict !== undefined) {
          assert.deepEqual(Object.keys(entry.verdict ?? {}).sort(), ["at", "is"], `${where}: verdict`);
          assert.ok((typeof entry.departs === "string" && entry.departs.trim()) || entry.blocked, `${where}: a verdict on no difference`);
          assert.ok(["product", "ours", "setup"].includes(entry.verdict.is), `${where}: verdict ${entry.verdict.is}`);
          assert.match(entry.verdict.at, /^\d{4}-\d{2}-\d{2}$/, `${where}: verdict at`);
          assert.ok(entry.verdict.at >= entry.recorded.at, `${where}: a verdict older than the recording it judges`);
          if (entry.verdict.is === "product") assert.ok(step?.friction || entry.fix, `${where}: a product verdict with no friction on the step or fix on the recording`);
        }
        // When and against what it was recorded; a build only where a recording states one.
        assert.deepEqual(Object.keys(entry.recorded).filter(key => !["at", "on", "build"].includes(key)), [], `${where}: recorded`);
        assert.match(entry.recorded.at, /^\d{4}-\d{2}-\d{2}$/, `${where}: recorded at`);
        assert.ok(["hosted", "test instance"].includes(entry.recorded.on), `${where}: recorded on`);
        assert.ok(entry.recorded.build === undefined || /^oss-system [0-9a-f]{8}$/.test(entry.recorded.build), `${where}: build`);
        // A recording holds what was seen, in its own words: never ours, never a placeholder, never what's missing.
        assert.ok(entry.screens.length && !entry.screens.some(screen => "missing" in screen), `${where}: what was seen`);
        assert.doesNotMatch(JSON.stringify(entry), /\{bot(:[a-z-]+)?\}/, `${where}: a recording names its own bot`);
      }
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

test("every screen resolves, ours and recorded: a real card and the copy put over it, a Studio web screen, a chat, a wireframe or what's missing", () => {
  // The web screens are components (McpAppsIndexWeb.tsx WEB_SCREENS); a step names one by its key.
  const webScreens = readFileSync(new URL("./McpAppsIndexWeb.tsx", import.meta.url), "utf8");
  for (const flow of FLOWS) {
    const shows = [...flow.steps.map(step => ({ where: `${flow.id}: ${step.title}`, screens: step.screens, bot: step.cast, ours: !illustrated(flow) }))];
    for (const [place, entries] of Object.entries(flow.observed ?? {})) for (const entry of entries) shows.push({ where: `${flow.id}: ${entry.title || entry.step} on ${place}`, screens: entry.screens, bot: place !== BROWSER });
    for (const { where, screens, bot, ours } of shows) {
      // One or two frames: a conversation in the bot, its turns and cards as they came, or a page in a browser.
      const page = screen => "web" in screen || "wireframe" in screen;
      const frames = screens.filter((screen, index) => index === 0 || page(screen) || page(screens[index - 1]) || screen.conversation || screens[index - 1].conversation).length;
      assert.ok(screens.length >= 1 && frames <= 2, `${where}: one or two frames`);
      for (const screen of screens) if (screen.conversation) {
        assert.ok(screen.conversation.who && BOTS.platforms.some(platform => platform.bot === screen.conversation.bot), `${where}: label the person and client`);
        assert.ok(screen.conversation.screens.length, `${where}: a conversation has content`);
      }
      const contents = screens.flatMap(screen => screen.conversation
        ? screen.conversation.screens.map(content => ({ screen: content, hasBot: true }))
        : [{ screen, hasBot: bot }]);
      for (const { screen, hasBot } of contents) {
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
        if (screen.chat) {
          assert.ok(screen.chat.length && screen.chat.every(turn => ["person", "bot"].includes(turn.from) && turn.text), where);
          for (const turn of screen.chat.filter(turn => turn.mcp)) {
            assert.ok(turn.from === "bot" && turn.mcp.length && turn.mcp.every(call => /^(read|search|create|update|delete|message) \S+$/.test(call)), `${where}: name each MCP tool and path`);
          }
        }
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
        if (screen.card || screen.chat) assert.ok(hasBot, `${where}: name the bot`);
        // Our journey comes from the code: real cards and Studio screens, our own pages drawn from their source, or what
        // must be true. A conversation or another vendor's page is only ever a recording.
        if (ours) {
          assert.ok(!screen.chat, `${where}: our journey shows no recorded conversation`);
          assert.ok(!screen.wireframe || ["Dashboard", "Website"].includes(screen.wireframe.by), `${where}: our journey draws only our own pages`);
        }
      }
    }
  }
});

test("the platforms are bots.json's, and each names a bot the page draws", () => {
  const ids = BOTS.platforms.map(platform => platform.id);
  assert.equal(new Set(ids).size, ids.length, "one entry per platform");
  assert.ok(!ids.includes(BROWSER), `${BROWSER} is no platform`);
  for (const platform of BOTS.platforms) assert.ok(platform.label && ["Grok Bot", "Claude", "Claude Duet", "ChatGPT"].includes(platform.bot), platform.id);
  // The bot table and the platform switch name the same things, in the same order.
  assert.deepEqual(BOTS.bots.map(bot => bot.name), BOTS.platforms.map(platform => platform.label), "one bot-table row per platform");
});

test("a platform's ground truth is our steps as recorded there, its gaps and its own steps, and the splices follow from the data", () => {
  for (const flow of FLOWS.filter(item => item.observed)) {
    for (const platform of BOTS.platforms) {
      const items = lane(flow, platform.id);
      // Every step of ours appears once, recorded or a gap; every recording of this platform appears once.
      assert.deepEqual(items.filter(item => item.step).map(item => item.step.id), flow.steps.map(step => step.id), `${flow.id} on ${platform.id}`);
      assert.equal(items.filter(item => item.kind === "observed" && item.on === platform.id).length, (flow.observed[platform.id] ?? []).length, `${flow.id} on ${platform.id}`);
      for (const item of items) {
        const mark = splice(item);
        if (item.on === BROWSER) assert.equal(mark, undefined, `${flow.id}: a browser step is never a splice`);
        else if (item.kind === "gap") assert.equal(mark, "Expected, not observed");
        else if (!item.entry.step) assert.equal(mark, "Not in our journey");
        // A run that started from a state other than our Given asks for a rerun, unless it came out as ours anyway.
        else if (item.entry.setup && item.entry.departs !== null) assert.equal(mark, "Not a fair run");
        // Only a recording that says it came out as ours is taken as ours; silence is not agreement.
        else assert.equal(mark, item.entry.departs === null && !item.entry.blocked ? undefined : "Differs from ours");
        if (item.kind !== "intent") assert.equal(state(item), item.kind === "gap" ? "gap" : item.entry.setup && item.entry.departs !== null ? "rerun" : item.entry.blocked ? "blocked" : !item.entry.step ? "extra" : item.entry.departs === null ? "ours" : "differs");
      }
      const { seen: count, of } = seen(flow, platform.id);
      assert.equal(count, items.filter(item => item.kind === "observed" && item.step?.cast).length);
      assert.equal(of, flow.steps.filter(step => step.cast).length);
    }
  }
  // Our words name the selected platform's bot, or the step's cast one.
  assert.equal(fillBot("Approve {bot} for {bot:chatgpt}", BOTS.platforms, { cast: "grok" }), "Approve Grok Bot for ChatGPT");
  assert.equal(fillBot("Approve {bot} for {bot:chatgpt}", BOTS.platforms, { cast: "grok", selected: BOTS.platforms.find(item => item.id === "claude-duet") }), "Approve Claude Duet for Claude Duet");
});

test("each state of a place, and the splice it asks for", () => {
  const step = { id: "ask", title: "Ask", who: "Lena", cast: "grok", screens: [], given: "g", when: "w", then: "t", falsifier: "f" };
  const recorded = { at: "2026-11-10", on: "hosted" };
  const at = (fields, entryStep = "ask") => ({ kind: "observed", step: entryStep ? step : undefined, on: "grok", entry: { step: entryStep, title: "", who: "Lena", given: "", when: "", then: "", screens: [], ranBy: "Lena", recorded, ...fields } });
  const cases = [
    [{ kind: "intent", step }, undefined, undefined],
    [{ kind: "gap", step, on: "grok" }, "gap", "Expected, not observed"],
    [at({ departs: null }), "ours", undefined],
    [at({ departs: null, setup: "The account was already signed in." }), "ours", undefined],
    [at({ departs: "It asked twice." }), "differs", "Differs from ours"],
    [at({}), "differs", "Differs from ours"],
    [at({ departs: "It saved nothing new.", setup: "The rule was seeded as accepted." }), "rerun", "Not a fair run"],
    [at({ setup: "The repository was connected beforehand.", blocked: "GitHub isn't set up." }), "rerun", "Not a fair run"],
    [at({ departs: "No thread started.", blocked: "GitHub isn't set up." }), "blocked", "Differs from ours"],
    [at({}, null), "extra", "Not in our journey"],
  ];
  for (const [item, expected, mark] of cases) {
    assert.equal(state(item), expected, JSON.stringify(item.entry ?? item.kind));
    assert.equal(splice(item), mark, JSON.stringify(item.entry ?? item.kind));
  }
});

test("our journey's words name every bot: no {bot} placeholder survives in a step or the flow", () => {
  for (const flow of FLOWS) {
    const cast = flow.steps.find(step => step.cast)?.cast;
    const fill = (text, step) => fillBot(text, BOTS.platforms, { cast: step?.cast ?? cast });
    for (const text of [flow.title, flow.story, ...Object.values(flow.done)]) assert.doesNotMatch(fill(text), /\{bot/, `${flow.id}: ${text}`);
    for (const step of flow.steps) for (const text of [step.title, step.given, step.when, step.then, step.falsifier, JSON.stringify(step.screens)]) assert.doesNotMatch(fill(text, step), /\{bot/, `${flow.id}: ${step.title}`);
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
      // The prose is plain: straight quotes, no dashes.
      for (const text of [flow.story, step.title, step.friction ?? ""]) assert.doesNotMatch(text, /[“”‘’—–]/, where);
      // Our journey names no one platform's quirks: no vendor's address, and its bot only as `{bot}`.
      if (!illustrated(flow)) assert.doesNotMatch([step.title, step.given, step.when, step.then, step.falsifier].join(" "), /cursor\.com|grok\.com|chatgpt\.com|claude\.ai|\b(Grok Bot|ChatGPT|Claude Duet)\b/, `${where}: our journey names the bot as {bot}`);
    }
    if (!illustrated(flow)) assert.doesNotMatch([flow.title, flow.story].join(" "), /\b(Grok Bot|ChatGPT|Claude Duet)\b/, `${flow.id}: our journey names the bot as {bot}`);
  }
  for (const bot of BOTS.bots) for (const item of BOTS.capabilities) assert.ok(bot.has[item.id]?.value && bot.has[item.id].note, `${bot.name}: ${item.id}`);
});

// A broken mapping must not silently lose a demonstration or invent a passing run.
test("illustrated evaluation journeys cover every contract with valid evidence links", () => {
  const contracts = ["collaboration", "invite", "learning", "team"].map(name => readFileSync(new URL(`../../docs/${name}-eval-contracts.md`, import.meta.url), "utf8")).join("\n");
  const ids = [...contracts.matchAll(/^### ([A-Z]+-\d{2}) — /gm)].map(match => match[1]);
  const linked = new Set();
  for (const flow of FLOWS) for (const step of flow.steps) for (const id of step.evals ?? []) {
    assert.ok(ids.includes(id), `${flow.id}: unknown contract ${id}`);
    assert.ok(!flow.observed, `${flow.id}: illustrations are not host recordings`);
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
