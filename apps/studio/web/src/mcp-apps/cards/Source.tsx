import { GitBranch, Lock } from "lucide-react";
import { EmptyList } from "@/components/EmptyList";
import { ListRow } from "@/components/ListRow";
import { isSafeCardUrl } from "../../agent-events";
import { INLINE_ROWS, type SourceCard, type SourceRepository } from "../../mcp-apps-cards.mjs";
import { Actions, CardFrame, Heading, Rows, Section, studioAction, useShowAll } from "./shared";

function repoSubtitle(repo: SourceRepository): string | undefined {
  const parts = [
    repo.baseBranch ? `branch ${repo.baseBranch}` : "",
    repo.private ? "Private" : "",
  ].filter(Boolean);
  return parts.length > 0 ? parts.join(" · ") : undefined;
}

function RepositoryRows({ repositories }: { repositories: SourceRepository[] }) {
  return (
    <Rows>
      {repositories.map(repo => (
        <ListRow
          key={repo.fullName}
          icon={repo.private ? <Lock size={16} aria-hidden="true" /> : <GitBranch size={16} aria-hidden="true" />}
          title={repo.fullName}
          subtitle={repoSubtitle(repo)}
        />
      ))}
    </Rows>
  );
}

/** Compact Source card for MCP Card View: shows connected repositories (owner/name + base branch),
 * connection status, and a safe Studio link (`Open in Hamster` or `Connect GitHub`). Never renders
 * OAuth secrets or tokens. */
export function Source({ card, full }: { card: SourceCard; full: boolean }) {
  const all = useShowAll();
  const safeUrl = isSafeCardUrl(card.studioUrl) ? card.studioUrl : "";
  const title = card.provider === "our_git" ? "Built-in Git" : "Source repositories";
  const hasRepos = card.repositories.length > 0;
  const visible = full || all.inPlace ? card.repositories : card.repositories.slice(0, INLINE_ROWS);
  const more = !full && card.repositories.length > INLINE_ROWS;

  if (full) {
    return (
      <CardFrame full studioUrl={safeUrl}>
        <Heading title={title} pill={card.statusLabel} as="h1" href={safeUrl || undefined} />
        {hasRepos && card.summary && <p className="mcp-apps-prose" dir="auto">{card.summary}</p>}
        {hasRepos ? (
          <Section label="Connected repositories">
            <RepositoryRows repositories={visible} />
          </Section>
        ) : (
          <EmptyList message={card.summary || "No repositories connected yet."} />
        )}
      </CardFrame>
    );
  }

  return (
    <CardFrame full={false}>
      <Heading title={title} pill={card.statusLabel} href={safeUrl || undefined} />
      {hasRepos ? (
        <RepositoryRows repositories={visible} />
      ) : (
        <EmptyList message={card.summary || "No repositories connected yet."} />
      )}
      <Actions actions={[studioAction(safeUrl, card.actionLabel), more && all.action]} />
    </CardFrame>
  );
}
