import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import {
  JOURNEY_PARTS, PROOF_STATES, MAP_STATE_NAMES, OPERATION_KINDS,
  getJourneyPart, JourneyTag, ProofScale, MapLegend,
} from "./MapLanguage.mjs";

const html = (component, props) => renderToStaticMarkup(createElement(component, props));
const entryCount = (markup) => (markup.match(/class="map-legend-entry"/g) ?? []).length;

test("journey parts use the canonical order, names and chart aliases", () => {
  assert.deepEqual(JOURNEY_PARTS, [
    { id: "getting-in", name: "Getting in", token: "--map-part-1" },
    { id: "bringing-the-team-in", name: "Bringing the team in", token: "--map-part-2" },
    { id: "request-to-merged-change", name: "Request to merged change", token: "--map-part-3" },
    { id: "ask-and-decide", name: "Ask and decide", token: "--map-part-4" },
    { id: "operating-the-workspace", name: "Operating the workspace", token: "--map-part-5" },
  ]);
  for (const part of JOURNEY_PARTS) {
    assert.equal(getJourneyPart(part.id), part);
    const markup = html(JourneyTag, { part: part.id });
    assert.ok(markup.includes(`--map-part:var(${part.token})`));
    assert.ok(markup.includes(part.name));
    assert.match(markup, /class="map-journey-bar" aria-hidden="true"/);
  }
  assert.equal(getJourneyPart("missing"), undefined);
});

test("journey tags can show only their existing bar with an accessible name and tooltip", () => {
  for (const part of JOURNEY_PARTS) {
    const visible = html(JourneyTag, { part: part.id });
    assert.equal(visible, html(JourneyTag, { part: part.id, showLabel: true }));
    assert.equal(visible.replace(/<[^>]*>/g, ""), part.name);
    const hidden = html(JourneyTag, { part: part.id, showLabel: false });
    assert.equal(hidden.replace(/<[^>]*>/g, ""), "");
    assert.ok(hidden.includes(`--map-part:var(${part.token})`));
    assert.match(hidden, /role="img"/);
    assert.ok(hidden.includes(`aria-label="${part.name}"`));
    assert.ok(hidden.includes(`title="${part.name}"`));
    assert.equal((hidden.match(/class="map-journey-bar"/g) ?? []).length, 1);
  }
});

test("state and operation words are exact", () => {
  assert.deepEqual(MAP_STATE_NAMES, {
    blocked: "Blocked on hosted now",
    notBuilt: "Not built",
    notLiveYet: "Not live yet",
    localOrSelfHostedOnly: "Local or self-hosted only",
    notReferenced: "Not referenced",
    optional: "Optional",
  });
  assert.deepEqual(OPERATION_KINDS, {
    read: "Read", write: "Write", destructive: "Destructive", handoff: "Hand-off to a person",
  });
});

test("proof marks expose their exact label and fill zero, one or two neutral cells", () => {
  assert.deepEqual(PROOF_STATES, [
    { id: "unproven", label: "Not proven yet", filled: 0 },
    { id: "local", label: "Proven locally", filled: 1 },
    { id: "hosted", label: "Proven on hosted", filled: 2 },
  ]);
  for (const proof of PROOF_STATES) {
    const markup = html(ProofScale, { state: proof.id });
    assert.match(markup, /class="map-proof-scale"/);
    assert.ok(markup.includes(`data-proof="${proof.id}"`));
    assert.ok(markup.includes(`role="img" aria-label="${proof.label}"`));
    assert.ok(markup.includes(`title="${proof.label}"`));
    assert.equal((markup.match(/class="map-proof-cell"/g) ?? []).length, 2);
    assert.equal((markup.match(/data-filled="true"/g) ?? []).length, proof.filled);
    assert.equal((markup.match(/data-filled="false"/g) ?? []).length, 2 - proof.filled);
    assert.equal((markup.match(/aria-hidden="true"/g) ?? []).length, 2);
  }
});

test("legend omits absent values and does not render an empty legend", () => {
  assert.equal(html(MapLegend, { present: {} }), "");
  assert.equal(html(MapLegend, { present: { parts: [], proof: [], notBuilt: false }, proofAsOf: "2026-11-11" }), "");
  const markup = html(MapLegend, { present: { parts: ["ask-and-decide"], proof: ["local"] } });
  assert.equal(entryCount(markup), 2);
  assert.ok(markup.includes("Ask and decide"));
  assert.ok(markup.includes("Proven locally"));
  for (const absent of ["Getting in", "Bringing the team in", "Request to merged change", "Operating the workspace", "Not proven yet", "Proven on hosted", "Not built", "Proof as of"]) {
    assert.ok(!markup.includes(absent), absent);
  }
});

test("legend deduplicates and orders parts, proof, Not built and date regardless of input order", () => {
  const markup = html(MapLegend, {
    present: {
      parts: [...JOURNEY_PARTS].reverse().flatMap((part) => [part.id, part.id]),
      proof: ["hosted", "local", "unproven", "hosted", "local"],
      notBuilt: true,
    },
    proofAsOf: "2026-11-11",
  });
  assert.match(markup, /class="map-legend" role="group" aria-label="Map legend"/);
  assert.equal(entryCount(markup), 9);
  const ordered = [...JOURNEY_PARTS.map((part) => part.name), ...PROOF_STATES.map((proof) => proof.label), "Not built", "Proof as of Nov 11, 2026"];
  for (let index = 1; index < ordered.length; index++) {
    assert.ok(markup.indexOf(ordered[index - 1]) < markup.indexOf(ordered[index]), ordered[index]);
  }
  for (const part of JOURNEY_PARTS) assert.equal(markup.split(part.name).length - 1, 1);
  for (const proof of PROOF_STATES) assert.equal(markup.split(`data-proof="${proof.id}"`).length - 1, 1);
  assert.equal(markup.split(">Not built<").length - 1, 1);
  assert.match(markup, /<time class="map-legend-date" dateTime="2026-11-11">Proof as of Nov 11, 2026<\/time><\/div>$/);
  for (const proof of PROOF_STATES) assert.ok(markup.includes(`<span aria-hidden="true">${proof.label}</span>`));
});

test("actors, blockers, availability and operation kinds never become legend entries", () => {
  const markup = html(MapLegend, {
    present: {
      notBuilt: true,
      actors: ["Person", "Agent", "System", MAP_STATE_NAMES.optional],
      kinds: Object.keys(OPERATION_KINDS),
      blocked: true,
      notLiveYet: true,
      localOrSelfHostedOnly: true,
      notReferenced: true,
      optional: true,
    },
  });
  assert.equal(entryCount(markup), 1);
  assert.ok(markup.includes("Not built"));
  for (const absent of ["Person", "Agent", "System", ...Object.values(OPERATION_KINDS), MAP_STATE_NAMES.blocked, MAP_STATE_NAMES.notLiveYet, MAP_STATE_NAMES.localOrSelfHostedOnly, MAP_STATE_NAMES.notReferenced, MAP_STATE_NAMES.optional]) {
    assert.ok(!markup.includes(absent), absent);
  }
});

test("shared styles alias chart colors once and keep proof marks currentColor-neutral", () => {
  const css = readFileSync(new URL("./map-language.css", import.meta.url), "utf8");
  for (let part = 1; part <= 5; part++) {
    assert.equal((css.match(new RegExp(`--map-part-${part}:`, "g")) ?? []).length, 1);
    assert.ok(css.includes(`--map-part-${part}: var(--chart-${part});`));
  }
  assert.match(css, /border: 1px solid currentColor/);
  assert.match(css, /background: currentColor/);
  assert.doesNotMatch(css, /#[\da-f]{3,8}\b|\b(?:oklch|hsl|rgb)a?\(/i);
});
