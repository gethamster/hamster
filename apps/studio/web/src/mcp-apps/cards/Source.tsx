import { useState } from "react";
import { FolderGit2, GitBranch, Lock } from "lucide-react";
import { EmptyList } from "@/components/EmptyList";
import { ListRow } from "@/components/ListRow";
import { Item, ItemActions, ItemContent, ItemDescription, ItemMedia, ItemTitle } from "@/components/ui/item";
import { isSafeCardUrl } from "../../agent-events";
import { CARD_WORDS, INLINE_ROWS, connectCall, connectContext, connectOutcome, type ConnectRow, type SourceCard, type SourceRepository } from "../../mcp-apps-cards.mjs";
import { bridge } from "../bridge";
import { Actions, CardFrame, Heading, Rows, Section, studioAction, useCardAction, useShowAll } from "./shared";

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

/** Studio's Get started row: what to connect, the line under it, and Connect, which starts the sign-in and opens it
 * outside the host. A connected row says Connected and has no button. */
function ConnectItem({ row }: { row: ConnectRow }) {
  const { run, busy, locked, notice } = useCardAction(CARD_WORDS.connecting);
  const [next, setNext] = useState("");
  const connect = () => run("connect", async () => {
    const outcome = connectOutcome(await bridge.callTool("update", connectCall(row.service)));
    if (!outcome.done) return outcome;
    setNext(outcome.next);
    void bridge.updateModelContext(connectContext(row, outcome));
    await bridge.open(outcome.url);
    return outcome;
  });
  const description = next || row.description;
  return <>
    <Item size="sm" className="-mx-2 w-[calc(100%+--spacing(4))] px-2 max-sm:flex-wrap">
      <ItemMedia className="h-5 w-5 self-start text-muted-foreground"><FolderGit2 size={20} aria-hidden="true" /></ItemMedia>
      <ItemContent className="min-w-0 gap-0.5">
        <ItemTitle dir="auto">{row.title}</ItemTitle>
        {description && <ItemDescription className="text-xs" dir="auto">{description}</ItemDescription>}
      </ItemContent>
      <ItemActions>
        {row.connected
          ? <span className="mcp-apps-muted">{CARD_WORDS.connected}</span>
          : <Actions actions={[{ label: CARD_WORDS.connectAction, busyLabel: CARD_WORDS.connecting, primary: true, busy: busy !== null, disabled: locked, onClick: () => void connect() }]} />}
      </ItemActions>
    </Item>
    {notice}
  </>;
}

/** Compact Source card for MCP Card View: the one connect row `show_source` was asked about, else connected
 * repositories (owner/name + base branch), connection status, and a safe Studio link (`Open in Hamster` or
 * `Connect GitHub`). Never renders OAuth secrets or tokens. */
export function Source({ card, full }: { card: SourceCard; full: boolean }) {
  const all = useShowAll();
  if (card.connect) return <CardFrame full={full}><ConnectItem row={card.connect} /></CardFrame>;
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
