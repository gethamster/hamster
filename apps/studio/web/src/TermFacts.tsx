import type { Term } from "./knowledge-types";

const ORIGIN: Record<Term["origin"], string> = {
  seed: "Starter vocabulary",
  learned: "Learned from evidence",
  human: "Set by a person",
};

/** The names a vocabulary term answers to, the names to avoid, and where it lives in code. */
export function TermFacts({ term }: { term: Term }) {
  return <dl className="term-facts" aria-label="Vocabulary term">
    <dt>Use</dt><dd><strong>{term.preferred}</strong> <span className="muted-note">{ORIGIN[term.origin]}</span></dd>
    {term.aliases.length > 0 && <><dt>Also called</dt><dd>{term.aliases.join(", ")}</dd></>}
    {term.avoid.length > 0 && <><dt>Never say</dt><dd><ul role="list">{term.avoid.map(a => <li key={a.name}>{a.name}{a.reason ? ` — ${a.reason}` : ""}</li>)}</ul></dd></>}
    <dt>Means</dt><dd>{term.definition}</dd>
    {term.identity && <><dt>Identity</dt><dd>{term.identity}</dd></>}
    {term.states.length > 0 && <><dt>States</dt><dd>{term.states.join(", ")}</dd></>}
    {term.represents.length > 0 && <><dt>In code</dt><dd><ul role="list">{term.represents.map(anchor => <li key={anchor}><code>{anchor}</code></li>)}</ul></dd></>}
  </dl>;
}
