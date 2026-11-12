import { useState, type CSSProperties, type MouseEvent, type ReactNode } from "react";
import { AppWindow, ExternalLink } from "lucide-react";
import type { ExitGroupId, ExitPlace as ExitPlaceModel, JourneyFlow, NormalizedAction } from "./journey-flow.mjs";
import { useMountEffect } from "./hooks/useMountEffect";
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

type ExitIconProps = { group: ExitGroupId };

function ExitIcon({ group }: ExitIconProps): ReactNode {
  const Icon = group === "off-platform" ? ExternalLink : AppWindow;
  return <Icon className="journey-exit-icon" size={13} strokeWidth={1.5} aria-hidden="true" />;
}

type ExitPlaceProps = { place: ExitPlaceModel };

export function ExitPlace({ place }: ExitPlaceProps): ReactNode {
  return <span className="journey-exit-place" data-group={place.group} title={place.label}>
    <ExitIcon group={place.group} />
    <span>{place.label}</span>
  </span>;
}

type OverviewBoxProps = {
  box: OverviewBox;
  href?: string;
  panel?: NormalizedAction;
  selected?: boolean;
  matchesFilter?: boolean;
  onOpen?: (id: string, card: HTMLElement) => void;
};

function OverviewBox({ box, href, panel, selected, matchesFilter, onOpen }: OverviewBoxProps): ReactNode {
  const actor = overview.actors.find(actor => actor.id === box.actor)!;
  const places = panel?.exitPlaces ?? [];
  const visiblePlaces = places.length > 3 ? places.slice(0, 2) : places;
  const hiddenPlaces = places.length - visiblePlaces.length;
  const content = <>
    <span className="overview-box-meta"><span className="sr-only">{box.id}</span>
      {box.built && box.proof && <ProofScale state={box.proof} />}
    </span>
    <span className="overview-box-label">{box.label}</span>
    <span className="overview-box-details">
      <span className="overview-box-actor">{actor.label}</span>
      {places.length > 0 && <span className="overview-box-exits">
        {visiblePlaces.map(place => <ExitPlace key={place.place} place={place} />)}
        {hiddenPlaces > 0 && <span className="overview-exit-more" title={places.slice(2).map(place => place.label).join("\n")}>+{hiddenPlaces}</span>}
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
    "data-filter-match": matchesFilter,
  };
  return <li data-built={box.built} data-optional={box.optional || undefined} data-outside-path={box.outsidePath || undefined} data-break-before={box.breakBefore || undefined}>
    {href ? <a {...attributes} href={href} onClick={open} onKeyDown={event => {
      if (event.key === " " && panel?.opens && !event.altKey && !event.ctrlKey && !event.metaKey && !event.shiftKey) { event.preventDefault(); onOpen?.(box.id, event.currentTarget); }
    }}>{content}</a> : panel?.opens ? <button {...attributes} type="button" onClick={open}>{content}</button> : <div {...attributes}>{content}</div>}
  </li>;
}

type JourneyOverviewProps = {
  links: Record<string, string>;
  model: JourneyFlow;
  selected?: string;
  onOpen: (id: string, card: HTMLElement) => void;
};

export function JourneyOverview({ links, model, selected, onOpen }: JourneyOverviewProps): ReactNode {
  const [activeGroup, setActiveGroup] = useState<ExitGroupId | null>(null);
  useMountEffect(() => {
    function clearOnEscape(event: KeyboardEvent): void {
      if (event.key === "Escape") setActiveGroup(null);
    }
    window.addEventListener("keydown", clearOnEscape);
    return () => window.removeEventListener("keydown", clearOnEscape);
  });
  const boxes = overview.strips.flatMap(strip => strip.boxes);
  const activeChip = model.exitChips.find(chip => chip.id === activeGroup);
  return <ArtboardCanvas artboardId="overview" label={overview.entryName}>
    <JourneyArtboard id="overview" title={overview.title} story={overview.subtitle}>
      <div className="journeys-overview">
        <div className="overview-legends">
          <div className="overview-exit-legend" role="group" aria-label="Exit ownership" onPointerDown={event => event.stopPropagation()}>
            {model.exitChips.map(chip => <button
              key={chip.id}
              type="button"
              className="overview-exit-chip"
              data-group={chip.id}
              aria-pressed={activeGroup === chip.id}
              onClick={() => setActiveGroup(activeGroup === chip.id ? null : chip.id)}
            >
              <ExitIcon group={chip.id} />
              <span>{chip.label}</span>
              <span>{chip.count}</span>
            </button>)}
          </div>
          <MapLegend present={{
            proof: boxes.flatMap(box => box.built && box.proof ? [box.proof] : []),
            notBuilt: boxes.some(box => !box.built),
          }} />
        </div>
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
                {strip.boxes.map(box => <OverviewBox key={box.id} box={box} href={links[box.id]} panel={model.byId[box.id]} selected={selected === box.id} matchesFilter={activeChip ? activeChip.actionIds.includes(box.id) : undefined} onOpen={onOpen} />)}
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
