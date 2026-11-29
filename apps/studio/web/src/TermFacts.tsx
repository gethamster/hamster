import type { Term, TermRelation } from "./knowledge-types";

const ORIGIN: Record<Term["origin"], string> = {
  seed: "Starter vocabulary",
  learned: "Learned from evidence",
  human: "Set by a person",
};

const SAYS: Record<TermRelation["rel"], string> = { kind_of: "A kind of", part_of: "Part of", same_as_in: "The same as" };

/** One relation in plain words: the other term by name, or a term of another project. */
function relationText(relation: TermRelation) {
  const other = relation.preferred ?? (relation.project ? "a term in another project" : "another term");
  return `${SAYS[relation.rel]} ${other}`;
}

/** The names a vocabulary term answers to, the names to avoid, and where it lives in code. */
export function TermFacts({ term }: { term: Term }) {
  return <dl className="mt-0 mb-4 grid grid-cols-[max-content_minmax(0,1fr)] gap-x-4 gap-y-2 text-sm [&_dd]:m-0 [&_dd]:wrap-anywhere [&_dt]:text-muted-foreground [&_ul]:m-0 [&_ul]:pl-4" aria-label="Vocabulary term">
    <dt>Use</dt><dd><strong>{term.preferred}</strong> <span className="muted-note">{ORIGIN[term.origin]}</span></dd>
    {term.aliases.length > 0 && <><dt>Also called</dt><dd>{term.aliases.join(", ")}</dd></>}
    {term.avoid.length > 0 && <><dt>Never say</dt><dd><ul role="list">{term.avoid.map(a => <li key={a.name}>{a.name}{a.reason ? ` — ${a.reason}` : ""}</li>)}</ul></dd></>}
    <dt>Means</dt><dd>{term.definition}</dd>
    {term.identity && <><dt>Identity</dt><dd>{term.identity}</dd></>}
    {term.states.length > 0 && <><dt>States</dt><dd>{term.states.join(", ")}</dd></>}
    {(term.relations?.length ?? 0) > 0 && <><dt>Related</dt><dd><ul role="list">{term.relations!.map(relation => <li key={`${relation.rel}-${relation.termId ?? relation.term}`}>{relationText(relation)}</li>)}</ul></dd></>}
    {term.instruction && <><dt>When writing</dt><dd>{term.instruction}</dd></>}
    {term.represents.length > 0 && <><dt>In code</dt><dd><ul role="list">{term.represents.map(anchor => <li key={anchor}><code>{anchor}</code></li>)}</ul></dd></>}
  </dl>;
}
