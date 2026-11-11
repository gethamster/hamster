import { ArtboardCanvas } from "./ArtboardCanvas";
import { JourneyArtboard } from "./JourneyArtboard";
import overviewData from "./flows/overview.json";
import "./journey-overview.css";

type OverviewBox = {
  id: string;
  label: string;
  actor: string;
  built: boolean;
  proof: string | null;
  link?: { file: string; step: string };
};

export type OverviewData = {
  entryName: string;
  title: string;
  subtitle: string;
  proofAsOf: string;
  proofDateLabel: string;
  actors: { id: string; label: string }[];
  proofStates: { id: string; label: string; mark: string }[];
  borderLegend: { built?: string; unbuilt?: string };
  proofNote: string;
  steps?: OverviewBox[];
  loop?: { from: string; to: string; label: string };
  strips: {
    id: string;
    title: string;
    subtitle: string;
    zoom?: string;
    entersAt?: string;
    endsAt?: string;
    boxes: OverviewBox[];
    notes?: string[];
  }[];
  catchesTitle: string;
  catches: string[];
};

const overview = overviewData as OverviewData;

function OverviewBox({ box, href }: { box: OverviewBox; href?: string }) {
  const actor = overview.actors.find(actor => actor.id === box.actor)!;
  const proof = box.built ? overview.proofStates.find(proof => proof.id === box.proof) : undefined;
  const content = <>
    <span className="overview-box-meta"><span className="sr-only">{box.id}</span><span className="sr-only">{actor.label}</span>
      {proof && <span className="overview-proof" data-proof={proof.id} role="img" aria-label={proof.label} title={proof.label}>{proof.mark}</span>}
    </span>
    <span className="overview-box-label">{box.label}</span>
  </>;
  return <li data-actor={box.actor} data-built={box.built}>
    {href ? <a className="overview-box" data-overview-box={box.id} href={href}>{content}</a> : <div className="overview-box" data-overview-box={box.id}>{content}</div>}
  </li>;
}

export function JourneyOverview({ links }: { links: Record<string, string> }) {
  const { steps, loop } = overview;
  const borderKinds = new Set([...(steps ?? []), ...overview.strips.flatMap(strip => strip.boxes)].map(box => box.built));
  const fromIndex = steps?.findIndex(box => box.id === loop?.from) ?? -1;
  const toIndex = steps?.findIndex(box => box.id === loop?.to) ?? -1;
  const hasLoop = loop && fromIndex >= 0 && toIndex >= 0 && fromIndex !== toIndex;
  const anchorMargin = (index: number) => {
    const fraction = (index + 0.5) / steps!.length;
    return `calc(${fraction * 100}% + ${(fraction - 0.5)} * var(--space-4))`;
  };
  return <ArtboardCanvas artboardId="overview" label={overview.entryName}>
    <JourneyArtboard id="overview" title={overview.title} story={overview.subtitle}>
      <div className="journeys-overview">
        <div className="overview-key">
          <ul className="overview-actors" aria-label={overview.entryName}>
            {overview.actors.map(actor => <li key={actor.id} data-actor={actor.id}><span className="overview-actor-swatch" aria-hidden="true" />{actor.label}</li>)}
          </ul>
          <div className="overview-proof-key">
            <time dateTime={overview.proofAsOf}>{overview.proofDateLabel}</time>
            {overview.proofStates.map(proof => <span key={proof.id}><span className="overview-proof" data-proof={proof.id} aria-hidden="true">{proof.mark}</span>{proof.label}</span>)}
          </div>
          {borderKinds.size > 1 && <div className="overview-border-key">
            {overview.borderLegend.built && <span><i data-built="true" aria-hidden="true" />{overview.borderLegend.built}</span>}
            {overview.borderLegend.unbuilt && <span><i data-built="false" aria-hidden="true" />{overview.borderLegend.unbuilt}</span>}
          </div>}
          <p className="overview-proof-note">{overview.proofNote}</p>
        </div>
        {steps?.length ? <div className="overview-row-scroll" onPointerDown={event => event.stopPropagation()}>
          <div className="overview-row-content">
            <ol className="overview-row overview-main-row" aria-label={overview.title}>
              {steps.map(box => <OverviewBox key={box.id} box={box} href={links[box.id]} />)}
            </ol>
            {hasLoop && <div className="overview-loop" data-direction={fromIndex < toIndex ? "forward" : "backward"} style={{
              marginLeft: anchorMargin(Math.min(fromIndex, toIndex)),
              marginRight: anchorMargin(steps.length - 1 - Math.max(fromIndex, toIndex)),
            }}><span>{loop.label}</span></div>}
          </div>
        </div> : null}
        <div className="overview-strips">
          {overview.strips.map(strip => <section key={strip.id} className="overview-strip" aria-labelledby={`overview-strip-${strip.id}`}>
            <header className="overview-strip-heading">
              <h3 id={`overview-strip-${strip.id}`}><span className="sr-only">{strip.id}</span>{strip.title}</h3>
              <p>{strip.subtitle}</p>
              {strip.zoom && <span className="overview-zoom">{strip.zoom}</span>}
              {strip.entersAt && <span className="overview-strip-boundary">{strip.entersAt}</span>}
              {strip.endsAt && <span className="overview-strip-boundary">{strip.endsAt}</span>}
            </header>
            <div className="overview-row-scroll" onPointerDown={event => event.stopPropagation()}>
              <ol className="overview-row" aria-label={strip.title}>
                {strip.boxes.map(box => <OverviewBox key={box.id} box={box} href={links[box.id]} />)}
              </ol>
            </div>
            {strip.notes && <ul className="overview-strip-notes">{strip.notes.map(note => <li key={note}>{note}</li>)}</ul>}
          </section>)}
        </div>
        <aside className="overview-catches" aria-labelledby="overview-catches-title">
          <h3 id="overview-catches-title">{overview.catchesTitle}</h3>
          <ul>{overview.catches.map(item => <li key={item}>{item}</li>)}</ul>
        </aside>
      </div>
    </JourneyArtboard>
  </ArtboardCanvas>;
}
