import type { CSSProperties } from "react";
import { getJourneyPart, JourneyTag, MAP_STATE_NAMES, MapLegend, ProofScale } from "./MapLanguage.mjs";
import type { JourneyPartId, ProofState } from "./MapLanguage.mjs";
import { ArtboardCanvas } from "./ArtboardCanvas";
import { JourneyArtboard } from "./JourneyArtboard";
import overviewData from "./flows/overview.json";
import "./map-language.css";
import "./journey-overview.css";

type OverviewBox = {
  id: string;
  label: string;
  actor: string;
  built: boolean;
  proof: ProofState | null;
  blockedOnHosted?: boolean;
  link?: { file: string; step: string };
};

export type OverviewData = {
  entryName: string;
  title: string;
  subtitle: string;
  proofAsOf: string;
  actors: { id: string; label: string }[];
  steps?: (OverviewBox & { part: JourneyPartId })[];
  loop?: { from: string; to: string; label: string };
  strips: {
    id: string;
    part: JourneyPartId;
    title: string;
    subtitle?: string;
    entersAt?: string;
    endsAt?: string;
    boxes: OverviewBox[];
    notes?: string[];
  }[];
  catchesTitle: string;
  catches: string[];
};

export const overview = overviewData as OverviewData;

function partStyle(part: JourneyPartId): CSSProperties {
  return { "--map-part": `var(${getJourneyPart(part).token})` } as CSSProperties;
}

function OverviewBox({ box, href, number, part }: { box: OverviewBox; href?: string; number?: number; part?: JourneyPartId }) {
  const actor = overview.actors.find(actor => actor.id === box.actor)!;
  const content = <>
    <span className="overview-box-meta"><span>{number}</span><span className="sr-only">{box.id}</span>
      {box.built && box.proof && <ProofScale state={box.proof} />}
    </span>
    <span className="overview-box-label">{box.label}</span>
    <span className="overview-box-actor" data-blocked={box.blockedOnHosted || undefined} title={box.blockedOnHosted ? actor.label : undefined}>
      {box.blockedOnHosted ? <>{MAP_STATE_NAMES.blocked}<span className="sr-only"> · {actor.label}</span></> : actor.label}
    </span>
  </>;
  return <li data-built={box.built} style={part ? partStyle(part) : undefined}>
    {href ? <a className="overview-box" data-overview-box={box.id} href={href}>{content}</a> : <div className="overview-box" data-overview-box={box.id}>{content}</div>}
  </li>;
}

export function JourneyOverview({ links }: { links: Record<string, string> }) {
  const { steps, loop } = overview;
  const boxes = [...(steps ?? []), ...overview.strips.flatMap(strip => strip.boxes)];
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
        <MapLegend present={{
          proof: boxes.flatMap(box => box.built && box.proof ? [box.proof] : []),
          notBuilt: boxes.some(box => !box.built),
        }} proofAsOf={overview.proofAsOf} />
        {steps?.length ? <div className="overview-row-scroll" onPointerDown={event => event.stopPropagation()}>
          <div className="overview-row-content">
            <ol className="overview-row overview-main-row" aria-label={overview.title}>
              {steps.map((box, index) => <OverviewBox key={box.id} box={box} part={box.part} href={links[box.id]} number={index + 1} />)}
            </ol>
            {hasLoop && <div className="overview-loop" data-direction={fromIndex < toIndex ? "forward" : "backward"} style={{
              marginLeft: anchorMargin(Math.min(fromIndex, toIndex)),
              marginRight: anchorMargin(steps.length - 1 - Math.max(fromIndex, toIndex)),
            }}><span>{loop.label}</span></div>}
          </div>
        </div> : null}
        <div className="overview-strips">
          {overview.strips.map(strip => <section key={strip.id} className="overview-strip" aria-labelledby={`overview-strip-${strip.id}`} style={partStyle(strip.part)}>
            <header className="overview-strip-heading">
              <h3 id={`overview-strip-${strip.id}`}><JourneyTag part={strip.part} /></h3>
              {strip.subtitle && <p>{strip.subtitle}</p>}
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
