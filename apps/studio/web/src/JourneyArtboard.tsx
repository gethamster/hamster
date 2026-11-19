import type { ReactNode } from "react";
import { MarkdownView } from "./MarkdownView";
import { EvaluationEvidence } from "./EvaluationEvidence";

type Scenario = { given: string; when: string; then: string; falsifier?: string; evidence?: string; note?: string; records?: { title: string; content: string }[] };

export function JourneyScenario({ scenario }: { scenario: Scenario }) {
  return <section className="journey-scenario" aria-label="Given/When/Then scenario">
    {scenario.note && <EvaluationEvidence note={scenario.note} records={scenario.records} />}
    <dl>
      {([['Given', scenario.given], ['When', scenario.when], ['Then', scenario.then]] as const).map(([keyword, value]) => <div key={keyword}>
        <dt>{keyword}</dt><dd><MarkdownView content={value} frontmatter={false} compact /></dd>
      </div>)}
    </dl>
    {scenario.falsifier && <div className="journey-scenario-note"><h5>Falsifier</h5><MarkdownView content={scenario.falsifier} frontmatter={false} compact /></div>}
    {scenario.evidence && <div className="journey-scenario-note"><h5>Required evidence</h5><MarkdownView content={scenario.evidence} frontmatter={false} compact /></div>}
  </section>;
}

export function JourneyArtboard({ id, title, story, overall, overallAfter, status, children }: {
  id: string;
  title: string;
  story?: string;
  overall?: Scenario;
  overallAfter?: ReactNode;
  status?: ReactNode;
  children?: ReactNode;
}) {
  return <section className="journey-artboard" data-artboard={id} aria-labelledby={`artboard-${id}`}>
    <header className="journey-artboard-heading">
      <div className="journey-artboard-title"><h2 id={`artboard-${id}`}>{title}</h2>{status}</div>
      {story && <p>{story}</p>}
    </header>
    <div className="journey-artboard-content">
      {overall && <aside className="journey-overall" aria-label="The whole journey">
        <h3>The whole journey</h3>
        <JourneyScenario scenario={overall} />
        {overallAfter}
      </aside>}
      {children}
    </div>
  </section>;
}

export function JourneyStep({ index, title, mark, onOpen, scenario, after, children }: {
  index: number;
  title: string;
  mark?: ReactNode;
  onOpen?: { label: string; run: () => void };
  scenario?: Scenario;
  /** What follows the step's own scenario: with our journey laid over a recording, how it departs and ours. */
  after?: ReactNode;
  children: ReactNode;
}) {
  const heading = <><span className="mcp-index-step-number">{String(index + 1).padStart(2, "0")}</span><span>{title}</span>{mark}</>;
  return <li>
    {onOpen
      ? <button type="button" className="journey-step-title" aria-label={onOpen.label} onClick={onOpen.run}>{heading}</button>
      : <h3 className="journey-step-title">{heading}</h3>}
    {children}
    {scenario && <JourneyScenario scenario={scenario} />}
    {after}
  </li>;
}

export function JourneyFrame({ heading, trailing, agent, footer, children }: {
  heading?: ReactNode;
  trailing?: ReactNode;
  agent?: string;
  footer?: ReactNode;
  children: ReactNode;
}) {
  return <figure className="mcp-index-surface" data-agent={agent}>
    {heading && <figcaption className="journey-frame-header"><span>{heading}</span>{trailing}</figcaption>}
    <div className="mcp-index-surface-body">{children}</div>
    {footer}
  </figure>;
}
