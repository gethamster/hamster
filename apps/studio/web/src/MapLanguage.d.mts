import type { ReactElement } from "react";

export type JourneyPartId = "getting-in" | "bringing-the-team-in" | "request-to-merged-change" | "ask-and-decide" | "operating-the-workspace";
export type ProofState = "unproven" | "local" | "hosted";
export type JourneyPart = {
  readonly id: JourneyPartId;
  readonly name: string;
  readonly token: "--map-part-1" | "--map-part-2" | "--map-part-3" | "--map-part-4" | "--map-part-5";
};
export type MapLegendPresent = {
  parts?: readonly JourneyPartId[];
  proof?: readonly ProofState[];
  notBuilt?: boolean;
};

export const JOURNEY_PARTS: readonly JourneyPart[];
export const PROOF_STATES: readonly { readonly id: ProofState; readonly label: string; readonly filled: 0 | 1 | 2 }[];
export const MAP_STATE_NAMES: {
  blocked: "Blocked on hosted now";
  notBuilt: "Not built";
  notLiveYet: "Not live yet";
  localOrSelfHostedOnly: "Local or self-hosted only";
  notReferenced: "Not referenced";
  readonly optional: "Optional";
};
export const OPERATION_KINDS: {
  read: "Read";
  write: "Write";
  destructive: "Destructive";
  handoff: "Hand-off to a person";
};
export function getJourneyPart(id: JourneyPartId): JourneyPart;
export function JourneyTag(props: { part: JourneyPartId; showLabel?: boolean }): ReactElement;
export function ProofScale(props: { state: ProofState }): ReactElement;
export function MapLegend(props: { present: MapLegendPresent; proofAsOf?: string }): ReactElement | null;
