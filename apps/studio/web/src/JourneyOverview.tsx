import { Fragment, useState, type CSSProperties, type MouseEvent, type ReactNode } from "react";
import { AppWindow, ExternalLink } from "lucide-react";
import { MATRIX_CALL_MARKS, type ExitGroupId, type ExitPlace as ExitPlaceModel, type JourneyFlow, type MatrixCallMarkDescriptor, type NormalizedAction } from "./journey-flow.mjs";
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

function ActionTrigger({ box, href, panel, selected, matchesFilter, onOpen, children, className = "overview-box" }: OverviewBoxProps & { children: ReactNode; className?: string }): ReactNode {
  const open = (event: MouseEvent<HTMLElement>) => {
    if (!onOpen || !panel?.opens || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey || event.button !== 0) return;
    event.preventDefault();
    onOpen(box.id, event.currentTarget);
  };
  const attributes = {
    className,
    "data-overview-box": box.id,
    "aria-expanded": panel?.opens ? Boolean(selected) : undefined,
    "aria-haspopup": panel?.opens ? "dialog" as const : undefined,
    "aria-controls": selected ? `overview-step-panel-${box.id}` : undefined,
    "data-selected": selected || undefined,
    "data-filter-match": matchesFilter,
  };
  return href ? <a {...attributes} href={href} onClick={open} onKeyDown={event => {
    if (event.key === " " && panel?.opens && !event.altKey && !event.ctrlKey && !event.metaKey && !event.shiftKey) { event.preventDefault(); onOpen?.(box.id, event.currentTarget); }
  }}>{children}</a> : panel?.opens ? <button {...attributes} type="button" onClick={open}>{children}</button> : <div {...attributes}>{children}</div>;
}

function OverviewBox({ box, ...trigger }: OverviewBoxProps): ReactNode {
  const { panel } = trigger;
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
      <span className="overview-box-actor" title={box.optional ? actor.label : undefined}>{box.optional ? <>{MAP_STATE_NAMES.optional}<span className="sr-only"> · {actor.label}</span></> : actor.label}</span>
      {places.length > 0 && <span className="overview-box-exits">
        {visiblePlaces.map(place => <ExitPlace key={place.place} place={place} />)}
        {hiddenPlaces > 0 && <span className="overview-exit-more" title={places.slice(2).map(place => place.label).join("\n")}>+{hiddenPlaces}</span>}
      </span>}
    </span>
  </>;
  return <li data-built={box.built} data-optional={box.optional || undefined} data-outside-path={box.outsidePath || undefined} data-break-before={box.breakBefore || undefined}>
    <ActionTrigger box={box} {...trigger}>{content}</ActionTrigger>
  </li>;
}

type MatrixCallMarkProps = {
  mark: MatrixCallMarkDescriptor;
  count?: number;
};

function MatrixCallMark({ mark, count = 0 }: MatrixCallMarkProps): ReactNode {
  return <span className="overview-matrix-mark" data-call-mark={mark.id} role="img" aria-label={mark.label}>
    <span aria-hidden="true" data-count={count > 1 || undefined}>{count > 1 ? count : null}</span>
  </span>;
}

type JourneyOverviewProps = {
  links: Record<string, string>;
  model: JourneyFlow;
  selected?: string;
  onOpen: (id: string, card: HTMLElement) => void;
  presentation: "path" | "matrix";
  onPresentation: (presentation: "path" | "matrix") => void;
};

export function JourneyOverview({ links, model, selected, onOpen, presentation, onPresentation }: JourneyOverviewProps): ReactNode {
  const [activeGroup, setActiveGroup] = useState<ExitGroupId | null>(null);
  const [activeColumn, setActiveColumn] = useState<string | null>(null);
  useMountEffect(() => {
    function clearOnEscape(event: KeyboardEvent): void {
      if (event.key === "Escape") { setActiveGroup(null); setActiveColumn(null); }
    }
    window.addEventListener("keydown", clearOnEscape);
    return () => window.removeEventListener("keydown", clearOnEscape);
  });
  const boxes = overview.strips.flatMap(strip => strip.boxes);
  const activeChip = model.exitChips.find(chip => chip.id === activeGroup);
  const matches = (id: string) => (!activeChip || activeChip.actionIds.includes(id)) && (!activeColumn || Boolean(model.matrix.rows.find(row => row.id === id)?.cells[activeColumn]));
  return <ArtboardCanvas artboardId={`overview-${presentation}`} label={overview.entryName}>
    <JourneyArtboard id="overview" title={overview.title} story={overview.subtitle}>
      <div className="journeys-overview" data-presentation={presentation}>
        <div className="overview-legends">
          <div className="overview-view-switch" role="group" aria-label="Overview presentation" onPointerDown={event => event.stopPropagation()}>
            {(["path", "matrix"] as const).map(mode => <button key={mode} type="button" aria-pressed={presentation === mode} onClick={() => { if (mode === "path") setActiveColumn(null); onPresentation(mode); }}>{mode === "path" ? "Path" : "Matrix"}</button>)}
          </div>
          <div className="overview-exit-legend" role="group" aria-label="Exit ownership" onPointerDown={event => event.stopPropagation()}>
            {model.exitChips.map(chip => <button
              key={chip.id}
              type="button"
              className="overview-exit-chip"
              data-group={chip.id}
              aria-pressed={activeGroup === chip.id}
              onClick={() => { setActiveColumn(null); setActiveGroup(activeGroup === chip.id ? null : chip.id); }}
            >
              <ExitIcon group={chip.id} />
              <span>{chip.label}</span>
              <span>{chip.count}</span>
            </button>)}
          </div>
          {presentation === "matrix" && <div className="overview-matrix-key" role="group" aria-label="Matrix call marks">
            {MATRIX_CALL_MARKS.map(mark => <span key={mark.id} className="overview-matrix-key-item">
              <MatrixCallMark mark={mark} /><span>{mark.label}</span>
            </span>)}
          </div>}
          <MapLegend present={{
            proof: boxes.flatMap(box => box.built && box.proof ? [box.proof] : []),
            notBuilt: boxes.some(box => !box.built),
          }} />
        </div>
        {presentation === "matrix" ? <div className="overview-matrix-scroll" onPointerDown={event => event.stopPropagation()}>
          <table className="overview-matrix" aria-label="Actions by calls and places">
            <colgroup><col />{model.matrix.columns.map(column => <col key={column.id} style={column.label.length > 40 ? { width: "2.5rem" } : undefined} />)}</colgroup>
            <thead><tr><th scope="col">Action</th>{model.matrix.columns.map(column => <th key={column.id} scope="col" data-matrix-column={column.id} data-kind={column.kind} data-group={column.exitGroup}>
              <button type="button" aria-pressed={activeColumn === column.id} onClick={() => { setActiveGroup(null); setActiveColumn(activeColumn === column.id ? null : column.id); }}>
                {column.exitGroup && <ExitIcon group={column.exitGroup} />}<span>{column.label.split("/").map((segment, index) => <Fragment key={index}>{index > 0 && <>/<wbr /></>}{segment}</Fragment>)}</span>
              </button>
            </th>)}</tr></thead>
            {overview.strips.map(strip => <tbody key={strip.id} data-matrix-group={strip.id}>
              <tr className="overview-matrix-group"><th colSpan={model.matrix.columns.length + 1} scope="rowgroup"><JourneyTag part={strip.part} />{strip.optional && <span>{MAP_STATE_NAMES.optional}</span>}</th></tr>
              {strip.boxes.map(box => {
                const row = model.matrix.rows.find(row => row.id === box.id)!;
                return <tr key={box.id} data-matrix-row={box.id} data-filter-match={activeGroup || activeColumn ? matches(box.id) : undefined} data-built={box.built}>
                  <th scope="row"><ActionTrigger box={box} href={links[box.id]} panel={row.action} selected={selected === box.id} onOpen={onOpen} className="overview-matrix-action">
                    <span className="sr-only">{box.id} · </span><span>{box.label}</span>
                    {box.built && box.proof && <ProofScale state={box.proof} />}
                  </ActionTrigger></th>
                  {model.matrix.columns.map(column => {
                    const cell = row.cells[column.id];
                    return <td key={column.id} data-matrix-cell={cell ? column.id : undefined} data-state={cell?.state} data-other-only={cell ? cell.main === 0 && cell.other > 0 : undefined} title={cell?.title}>
                      {cell && column.kind === "call" && <span className="overview-matrix-call-marks">
                        {MATRIX_CALL_MARKS.map(mark => {
                          if (mark.id === "actual" && cell.count === 0) return null;
                          if (mark.id === "potential" && cell.potentialRefs.length === 0) return null;
                          return <MatrixCallMark key={mark.id} mark={mark} count={mark.id === "actual" ? cell.count : undefined} />;
                        })}
                      </span>}
                      {cell && column.exitGroup && <span className="overview-matrix-mark" aria-label={cell.title}><ExitIcon group={column.exitGroup} /></span>}
                    </td>;
                  })}
                </tr>;
              })}
            </tbody>)}
            <tfoot><tr><th scope="row">Actions</th>{model.matrix.columns.map(column => <td key={column.id} data-matrix-total={column.id} title={`${column.main} main-path occurrences · ${column.other} other-path occurrences`}>{column.count}</td>)}</tr></tfoot>
          </table>
        </div> : <div className="overview-strips">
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
        </div>}
        <aside className="overview-catches" aria-labelledby="overview-catches-title">
          <h3 id="overview-catches-title">{overview.catchesTitle}</h3>
          <ul>{overview.catches.map(item => <li key={item}>{item}</li>)}</ul>
        </aside>
      </div>
    </JourneyArtboard>
  </ArtboardCanvas>;
}
