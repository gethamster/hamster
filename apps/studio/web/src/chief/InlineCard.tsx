import type { ReactNode } from "react";
import type { InlineCard as Descriptor, InlineCardKind } from "../agent-events";
import { ChiefGitHubCard } from "./ChiefGitHubCard";

type Props = { orgId: string; projectId: string; card: Descriptor; revision: number };

/** One component per inline card kind. A new card adds its kind to `InlineCardKind` and its
 * component here, and shows in the same slot under Chief's reply. */
const CARDS: { [Kind in InlineCardKind]: (props: Props) => ReactNode } = {
  github: ({ orgId, projectId, card, revision }) =>
    <ChiefGitHubCard orgId={orgId} projectId={card.projectId || projectId} provider={card.provider}
      sourceReady={card.sourceReady} ourGitCreationAvailable={card.ourGitCreationAvailable} newRepository={card.newRepository} revision={revision} />,
};

export function InlineCard(props: Props) {
  return CARDS[props.card.kind]?.(props) ?? null;
}
