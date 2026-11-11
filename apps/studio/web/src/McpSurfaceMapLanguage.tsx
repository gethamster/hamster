import surface from "./flows/mcp-surface.json";
import "./mcp-surface-map-language.css";

export const ATLAS_JOURNEY_PARTS = ["getting-in", "team", "request-merge", "ask-decide", "operate"].flatMap(id => surface.journeyParts.filter(part => part.id === id));
const KINDS = [
  { id: "read", label: "Read" },
  { id: "write", label: "Write" },
  { id: "destructive", label: "Destructive" },
  { id: "hand-off", label: "Hand-off to a person" },
];

export function AtlasJourneyTag({ parts }: { parts: string[] }) {
  return <span className="mcp-surface-journey-marks">{ATLAS_JOURNEY_PARTS.filter(part => parts.includes(part.id)).map(part =>
    <span key={part.id} className="mcp-surface-journey-mark" data-journey={part.id} title={part.label} role="img" aria-label={part.label} />)}</span>;
}

export function AtlasOperationKind({ kind, availability }: { kind: string; availability: string[] }) {
  return <span className="mcp-surface-kind">{KINDS.find(item => item.id === kind)?.label}{availability.length ? ` · ${availability.join(" · ")}` : ""}</span>;
}

export function AtlasMapLegend({ present }: { present: { parts?: string[] } }) {
  const parts = ATLAS_JOURNEY_PARTS.filter(part => !present.parts || present.parts.includes(part.id));
  if (!parts.length) return null;
  return <div className="mcp-surface-legend" aria-label="Journey legend">
    {parts.map(part => <span key={part.id}><AtlasJourneyTag parts={[part.id]} />{part.label}</span>)}
  </div>;
}
