import type { CSSProperties, MouseEvent, ReactNode } from "react";
import { FLOW_KINDS, type NormalizedAction } from "./journey-flow.mjs";
import { toolLabel } from "./mcp-surface-index.mjs";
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
  surface: string;
  built: boolean;
  proof: ProofState | null;
  optional?: boolean;
  outsidePath?: boolean;
  breakBefore?: boolean;
  link?: { file: string; step: string };
};

export type OverviewData = {
  entryName: string;
  title: string;
  subtitle: string;
  actors: { id: string; label: string }[];
  surfaces: { id: string; label: string }[];
  strips: {
    id: string;
    part: JourneyPartId;
    optional?: boolean;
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

type OutOfBotMarkProps = {
  mark: NormalizedAction["outOfBotMarks"][number];
};

export function OutOfBotMark({ mark }: OutOfBotMarkProps): ReactNode {
  const kind = FLOW_KINDS.find(kind => kind.id === mark.kind)!;
  const path = mark.main ? "Main path" : "Other path only";
  const calls = mark.operations.map(operation => `${operation.server}: ${toolLabel(operation)}`);
  const description = [kind.label, mark.placeLabel, path, ...calls].join(" · ");
  return <span className="journey-out-of-bot-mark" data-kind={mark.kind} data-main={mark.main} title={description} role="img" aria-label={description}>
    <span className="journey-out-of-bot-symbol" aria-hidden="true" />
    <span>{mark.placeLabel}</span>
  </span>;
}

type OverviewBoxProps = {
  box: OverviewBox;
  href?: string;
  panel?: NormalizedAction;
  selected?: boolean;
  onOpen?: (id: string, card: HTMLElement) => void;
};

function OverviewBox({ box, href, panel, selected, onOpen }: OverviewBoxProps): ReactNode {
  const actor = overview.actors.find(actor => actor.id === box.actor)!;
  const word = box.optional ? MAP_STATE_NAMES.optional : undefined;
  const content = <>
    <span className="overview-box-meta"><span className="sr-only">{box.id}</span>
      {box.built && box.proof && <ProofScale state={box.proof} />}
    </span>
    <span className="overview-box-label">{box.label}</span>
    <span className="overview-box-details">
      <span className="overview-box-actor" title={word ? actor.label : undefined}>
        {word ? <>{word}<span className="sr-only"> · {actor.label}</span></> : actor.label}
      </span>
      {panel && panel.outOfBotMarks.length > 0 && <span className="overview-box-marks">
        {panel.outOfBotMarks.map(mark => <OutOfBotMark key={`${mark.kind}:${mark.place}`} mark={mark} />)}
      </span>}
    </span>
  </>;
  const open = (event: MouseEvent<HTMLElement>) => {
    if (!onOpen || !panel?.opens || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey || event.button !== 0) return;
    event.preventDefault();
    onOpen(box.id, event.currentTarget);
  };
  const attributes = {
    className: "overview-box",
    "data-overview-box": box.id,
    "aria-expanded": panel?.opens ? Boolean(selected) : undefined,
    "aria-haspopup": panel?.opens ? "dialog" as const : undefined,
    "aria-controls": selected ? `overview-step-panel-${box.id}` : undefined,
    "data-selected": selected || undefined,
  };
  return <li data-built={box.built} data-optional={box.optional || undefined} data-outside-path={box.outsidePath || undefined} data-break-before={box.breakBefore || undefined}>
    {href ? <a {...attributes} href={href} onClick={open} onKeyDown={event => {
      if (event.key === " " && panel?.opens && !event.altKey && !event.ctrlKey && !event.metaKey && !event.shiftKey) { event.preventDefault(); onOpen?.(box.id, event.currentTarget); }
    }}>{content}</a> : panel?.opens ? <button {...attributes} type="button" onClick={open}>{content}</button> : <div {...attributes}>{content}</div>}
  </li>;
}

export function JourneyOverview({ links, panels, selected, onOpen }: { links: Record<string, string>; panels: Record<string, NormalizedAction>; selected?: string; onOpen: (id: string, card: HTMLElement) => void }) {
  const boxes = overview.strips.flatMap(strip => strip.boxes);
  return <ArtboardCanvas artboardId="overview" label={overview.entryName}>
    <JourneyArtboard id="overview" title={overview.title} story={overview.subtitle}>
      <div className="journeys-overview">
        <MapLegend present={{
          proof: boxes.flatMap(box => box.built && box.proof ? [box.proof] : []),
          notBuilt: boxes.some(box => !box.built),
        }} />
        <div className="overview-strips">
          {overview.strips.map(strip => <section key={strip.id} className="overview-strip" aria-labelledby={`overview-strip-${strip.id}`} style={partStyle(strip.part)}>
            <header className="overview-strip-heading">
              <h3 id={`overview-strip-${strip.id}`}><JourneyTag part={strip.part} /></h3>
              {strip.optional && <span className="overview-strip-boundary" data-overview-strip-optional="true">{MAP_STATE_NAMES.optional}</span>}
              {strip.entersAt && <span className="overview-strip-boundary">{strip.entersAt}</span>}
              {strip.endsAt && <span className="overview-strip-boundary">{strip.endsAt}</span>}
            </header>
            <div className="overview-row-scroll" onPointerDown={event => event.stopPropagation()}>
              <ol className="overview-row" aria-label={getJourneyPart(strip.part).name}>
                {strip.boxes.map(box => <OverviewBox key={box.id} box={box} href={links[box.id]} panel={panels[box.id]} selected={selected === box.id} onOpen={onOpen} />)}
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
