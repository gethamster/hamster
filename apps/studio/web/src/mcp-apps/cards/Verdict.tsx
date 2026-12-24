import { CircleAlert, CircleCheck, CircleDashed, CircleX, Clock, LockKeyhole } from "lucide-react";
import { Item, ItemContent, ItemDescription, ItemMedia, ItemTitle } from "@/components/ui/item";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { INLINE_ROWS, THREAD_WORDS, type VerdictCard, type VerdictRow } from "../../mcp-apps-cards.mjs";
import { bridge } from "../bridge";
import { Actions, Chip, ExpandButton, Heading, type Action } from "./shared";

const words = THREAD_WORDS.verdict;
const states = {
  fixing: { Icon: CircleX, color: "text-destructive" },
  failed: { Icon: CircleX, color: "text-destructive" },
  needs_evidence: { Icon: CircleAlert, color: "text-warning" },
  running: { Icon: Clock, color: "text-info motion-safe:animate-pulse" },
  not_run: { Icon: CircleDashed, color: "text-muted-foreground" },
  passed: { Icon: CircleCheck, color: "text-success" },
};

function Progress({ rows }: { rows: VerdictRow[] }) {
  if (!rows.length) return null;
  const counts = new Map<string, number>();
  for (const row of rows) counts.set(row.label, (counts.get(row.label) ?? 0) + 1);
  const label = [...counts].map(([name, count]) => `${name} (${count})`).join(" · ");
  return <Tooltip><TooltipTrigger className="flex min-h-6 min-w-0 flex-wrap items-center gap-1.5 justify-self-start pointer-coarse:min-h-11" aria-label={label}>
    {rows.map((row, i) => <span key={i} className={`size-2 rounded-full ${states[row.state].color} ${row.state === "not_run" ? "border border-current" : "bg-current"}`} />)}
  </TooltipTrigger><TooltipContent>{label}</TooltipContent></Tooltip>;
}

function Obligation({ row, full }: { row: VerdictRow; full: boolean }) {
  const { Icon, color } = states[row.state];
  return <Item size="xs" className="flex-nowrap px-0 text-left enabled:hover:bg-hover pointer-coarse:min-h-11"
    render={row.evidenceUrl ? <button type="button" onClick={() => void bridge.open(row.evidenceUrl)} /> : undefined}>
    <ItemMedia className="gap-1.5 text-muted-foreground"><Icon size={16} className={color} aria-hidden />{row.label}</ItemMedia>
    <ItemContent className="min-w-0">
      <ItemTitle className="line-clamp-none wrap-anywhere" dir="auto">{row.name}</ItemTitle>
      {full && row.value && <ItemDescription className="wrap-anywhere" dir="auto">{row.value}</ItemDescription>}
    </ItemContent>
  </Item>;
}

/** A Verdict action opens its own Studio review. The person confirms the
 * request there. A thread's existing signed approval stays a separate step. */
function links(...choices: [string, string][]): Action[] {
  return choices.filter(([url]) => url).map(([url, label], index) => ({
    label, primary: index === 0, onClick: () => void bridge.open(url),
  }));
}

export function Verdict({ verdict, full, review }: { verdict: VerdictCard; full: boolean; review?: Action }) {
  const { row, contract, rows } = verdict;
  const expand = !full && <ExpandButton />;
  if (row) {
    const { Icon, color } = states[row.state];
    return <>
      <Heading title={row.name} pill={<span className="flex items-center gap-1"><Icon size={14} className={color} aria-hidden />{row.label}</span>} trailing={expand} />
      <div className="mcp-apps-stack-tight">
        {(row.value || row.claim) && <p className="mcp-apps-prose" dir="auto">{row.value || row.claim}</p>}
        {row.source && <div><Chip label={row.source.label} title={row.source.title} href={row.source.url} /></div>}
      </div>
      <Actions actions={links([row.evidenceUrl, words.evidence], [row.requestUrl, words.request])} />
    </>;
  }
  const stale = verdict.state === "out_of_date";
  const hasRows = !stale && !["no_contract", "unavailable", "error"].includes(verdict.state) && rows.length > 0;
  const shown = full ? rows : rows.filter(item => item.state !== "passed" && item.state !== "not_run").slice(0, INLINE_ROWS);
  const action = contract
    ? links([verdict.reviseUrl, words.revise], [verdict.evidence, words.open]).slice(0, 1)
    : links([verdict.retryUrl, words.retry], [verdict.followUpUrl, words.openFollowUp], [verdict.evidence, full ? words.evidence : words.open]);
  const pill = contract && verdict.locked ? <span className="flex items-center gap-1"><LockKeyhole size={14} aria-hidden />{words.locked}</span> : verdict.label;
  const title = contract ? words.contract : full ? words.title : verdict.title;
  const summary = !contract || !hasRows;
  const showReview = review && !contract && !stale && action.length === 1;
  return <>
    <div className="mcp-apps-stack-tight">
      <Heading title={title} pill={pill} tone={contract ? undefined : verdict.tone} trailing={expand} />
      {hasRows && <Progress rows={rows} />}
    </div>
    {hasRows && shown.length > 0 && (!contract || full) && <div className="border-t">
      {shown.map((item, i) => <Obligation key={i} row={item} full={full} />)}
    </div>}
    {summary && <div className="mcp-apps-stack-tight">
      {verdict.summary && <p className="mcp-apps-muted">{verdict.summary}</p>}
      {!stale && verdict.mode && <p className="mcp-apps-muted">{verdict.mode}</p>}
      {verdict.settingsNote && <p className="mcp-apps-muted">{verdict.settingsNote}{verdict.settingsUrl && <> <a href={verdict.settingsUrl} className="mcp-apps-title-link"
        onClick={event => { event.preventDefault(); void bridge.open(verdict.settingsUrl); }}>{words.openVariables}</a></>}</p>}
    </div>}
    <Actions actions={showReview ? [review, { ...action[0], primary: false }] : action} max={stale ? 1 : 2} />
  </>;
}
