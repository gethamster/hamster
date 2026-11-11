import { createElement } from "react";

export const JOURNEY_PARTS = [
  { id: "getting-in", name: "Getting in", token: "--map-part-1" },
  { id: "bringing-the-team-in", name: "Bringing the team in", token: "--map-part-2" },
  { id: "request-to-merged-change", name: "Request to merged change", token: "--map-part-3" },
  { id: "ask-and-decide", name: "Ask and decide", token: "--map-part-4" },
  { id: "operating-the-workspace", name: "Operating the workspace", token: "--map-part-5" },
];

export const PROOF_STATES = [
  { id: "unproven", label: "Not proven yet", filled: 0 },
  { id: "local", label: "Proven locally", filled: 1 },
  { id: "hosted", label: "Proven on hosted", filled: 2 },
];

export const MAP_STATE_NAMES = {
  blocked: "Blocked on hosted now",
  notBuilt: "Not built",
  notLiveYet: "Not live yet",
  localOrSelfHostedOnly: "Local or self-hosted only",
  notReferenced: "Not referenced",
  optional: "Optional",
};

export const OPERATION_KINDS = {
  read: "Read",
  write: "Write",
  destructive: "Destructive",
  handoff: "Hand-off to a person",
};

export function getJourneyPart(id) {
  return JOURNEY_PARTS.find((part) => part.id === id);
}

export function JourneyTag({ part, showLabel = true }) {
  const journeyPart = getJourneyPart(part);
  return createElement("span", {
    className: "map-journey-tag",
    style: { "--map-part": `var(${journeyPart.token})` },
    role: showLabel ? undefined : "img",
    "aria-label": showLabel ? undefined : journeyPart.name,
    title: showLabel ? undefined : journeyPart.name,
  },
  createElement("span", { className: "map-journey-bar", "aria-hidden": true }),
  showLabel ? journeyPart.name : null);
}

export function ProofScale({ state }) {
  const proof = PROOF_STATES.find((item) => item.id === state);
  return createElement("span", {
    className: "map-proof-scale",
    "data-proof": state,
    role: "img",
    "aria-label": proof.label,
    title: proof.label,
  }, [0, 1].map((cell) => createElement("span", {
    key: cell,
    className: "map-proof-cell",
    "data-filled": cell < proof.filled,
    "aria-hidden": true,
  })));
}

export function MapLegend({ present, proofAsOf }) {
  const entries = [
    ...JOURNEY_PARTS.filter((part) => present.parts?.includes(part.id)).map((part) =>
      createElement("span", { className: "map-legend-entry", key: part.id },
        createElement(JourneyTag, { part: part.id }))),
    ...PROOF_STATES.filter((proof) => present.proof?.includes(proof.id)).map((proof) =>
      createElement("span", { className: "map-legend-entry", key: proof.id },
        createElement(ProofScale, { state: proof.id }),
        createElement("span", { "aria-hidden": true }, proof.label))),
  ];
  if (present.notBuilt) entries.push(createElement("span", { className: "map-legend-entry", key: "not-built" },
    createElement("span", { className: "map-not-built-mark", "aria-hidden": true }),
    MAP_STATE_NAMES.notBuilt));
  if (!entries.length) return null;
  if (proofAsOf) entries.push(createElement("time", {
    className: "map-legend-date",
    dateTime: proofAsOf,
    key: "proof-date",
  }, `Proof as of ${new Date(`${proofAsOf}T00:00:00Z`).toLocaleDateString("en-US", {
    month: "short", day: "numeric", year: "numeric", timeZone: "UTC",
  })}`));
  return createElement("div", { className: "map-legend", role: "group", "aria-label": "Map legend" }, entries);
}
