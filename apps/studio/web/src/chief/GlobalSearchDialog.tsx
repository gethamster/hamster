// Cmd+K: one search across Studio — conversations with Chief, threads, knowledge and changes —
// grouped by kind, with keyboard navigation and, on a wide screen, a preview of the highlighted
// result. The command-palette shape follows the accepted Chief page decision.
import { useEffect, useMemo, useRef, useState, type KeyboardEvent, type ReactNode } from "react";
import { Bot, FileText, GitPullRequest, MessagesSquare, Search, UserRound, Users, X, Zap } from "lucide-react";
import { cn } from "cn";
import { request } from "../api";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogTitle } from "@/components/ui/dialog";
import { Kbd } from "@/components/ui/kbd";
import { handleListboxKey } from "../components/listbox-keys";
import { knowledgeTypeLabel } from "../knowledge.mjs";
import { knowledgeUrl, navigate } from "../navigation.mjs";
import { knowledgeIcon } from "../knowledge-icon";
import type { ThreadSummary } from "../thread-shapes";
import { loadChanges, type ReleaseChange } from "../release-changes";
import { groupResults, matches, relativeTime, starterLabel } from "../chief-search.mjs";
import { useChiefConversations, type ChiefConversation } from "./chief-conversations";
import { useIntelligence } from "../agent-intelligence";
import { IntelligenceInbox } from "../IntelligenceInbox";
import { PRODUCT_NAME } from "../product-name.mjs";

type Knowledge = { id: string; title: string; type?: string; snippet?: string; standing?: string };
type Result =
  | { kind: "conversation"; id: string; title: string; waiting: number; item: ChiefConversation }
  | { kind: "thread"; id: string; title: string; item: ThreadSummary }
  | { kind: "knowledge"; id: string; title: string; item: Knowledge }
  | { kind: "change"; id: string; title: string; item: ReleaseChange };

function ResultIcon({ result, className }: { result: Result; className?: string }) {
  if (result.kind === "conversation") {
    const by = result.item.startedBy;
    const Icon = by === "studio" ? UserRound : by === "own_agent" ? Bot : by === "teammate_agent" ? Users : Zap;
    return <Icon aria-hidden className={className} />;
  }
  const Icon = result.kind === "thread" ? MessagesSquare : result.kind === "knowledge" ? knowledgeIcon(result.item.type) : GitPullRequest;
  return <Icon aria-hidden className={className} />;
}

/** The trailing word on a result's row. */
function trailing(result: Result): { text: string; attention?: boolean } {
  if (result.kind === "conversation") {
    if (result.item.waiting > 0) return { text: "Needs you", attention: true };
    if (result.item.endedQuestions > 0) return { text: "Ended" };
    return { text: relativeTime(result.item.createdAt) };
  }
  if (result.kind === "knowledge") return { text: knowledgeTypeLabel(result.item.type) };
  if (result.kind === "change") return { text: result.item.state };
  return { text: result.item.stage ?? "" };
}

function meta(result: Result): string {
  if (result.kind === "conversation") return `${starterLabel(result.item.startedBy, result.item.client)} · ${relativeTime(result.item.createdAt)}`;
  if (result.kind === "thread") return ["Thread", result.item.stage].filter(Boolean).join(" · ");
  if (result.kind === "knowledge") return [knowledgeTypeLabel(result.item.type), result.item.standing].filter(Boolean).join(" · ");
  return ["Change", result.item.state, result.item.threadTitle].filter(Boolean).join(" · ");
}

function useKnowledge(projectId: string, query: string, open: boolean) {
  const [items, setItems] = useState<Knowledge[]>([]);
  useEffect(() => {
    if (!open || !projectId) return;
    const controller = new AbortController();
    const timer = window.setTimeout(() => {
      const words = query.trim();
      const path = `/api/v1/projects/${encodeURIComponent(projectId)}/knowledge/${words ? `search?q=${encodeURIComponent(words)}` : "documents"}`;
      request<{ results?: Knowledge[]; documents?: Knowledge[]; items?: Knowledge[] }>(path, { signal: controller.signal })
        .then(result => setItems(result.results ?? result.documents ?? result.items ?? []))
        .catch(() => { if (!controller.signal.aborted) setItems([]); });
    }, 150);
    return () => { window.clearTimeout(timer); controller.abort(); };
  }, [projectId, query, open]);
  return items;
}

function useChanges(orgId: string, projectId: string, open: boolean) {
  const [items, setItems] = useState<ReleaseChange[]>([]);
  useEffect(() => {
    if (!open || !orgId || !projectId) return;
    const controller = new AbortController();
    loadChanges(orgId, projectId, controller.signal)
      .then(result => setItems(result.changes))
      .catch(() => { if (!controller.signal.aborted) setItems([]); });
    return () => controller.abort();
  }, [orgId, projectId, open]);
  return items;
}

/** A waiting question in the preview: its line, its links and options that answer it in place. */
function WaitingQuestion({ orgId, conversation, onAnswered }: { orgId: string; conversation: ChiefConversation; onAnswered: () => void }) {
  const intelligence = useIntelligence(orgId, undefined, conversation.id, { poll: false });
  if (!intelligence.loaded) return <p className="m-0 text-sm font-medium">{conversation.question?.question}</p>;
  return <IntelligenceInbox conversationId={conversation.id} inputs={intelligence.inputs.filter(input => input.kind === "question")} onReplied={() => { intelligence.refresh(); onAnswered(); }} />;
}

function Preview({ result, orgId, onAnswered }: { result?: Result; orgId: string; onAnswered: () => void }) {
  if (!result) return <p className="m-auto text-sm text-muted-foreground">Nothing selected.</p>;
  const waiting = result.kind === "conversation" && result.item.waiting > 0;
  const body: ReactNode = result.kind === "conversation"
    ? <>
      {waiting && <WaitingQuestion key={result.item.id} orgId={orgId} conversation={result.item} onAnswered={onAnswered} />}
      {result.item.firstAsk && <p className={cn("m-0 rounded-lg bg-muted p-3 text-sm whitespace-pre-wrap wrap-anywhere", waiting && "line-clamp-4 text-muted-foreground")}>{result.item.firstAsk}</p>}
      {result.item.endedQuestions > 0 && <p className="m-0 text-sm text-muted-foreground">A question here ended before it was answered. Open the conversation to see why, reply or dismiss it.</p>}
      {result.item.produced.map(output => <p key={`${output.kind}-${output.id}`} className="m-0 flex items-center gap-2 text-sm text-muted-foreground">
        {output.kind === "thread" ? <MessagesSquare aria-hidden className="size-4 shrink-0" /> : <FileText aria-hidden className="size-4 shrink-0" />}
        <span className="min-w-0 wrap-anywhere">{output.title}</span>
      </p>)}
    </>
    : result.kind === "thread" ? result.item.brief && <p className="m-0 text-sm text-muted-foreground wrap-anywhere">{result.item.brief}</p>
    : result.kind === "knowledge" ? result.item.snippet && <p className="m-0 text-sm text-muted-foreground wrap-anywhere">{result.item.snippet}</p>
    : result.item.description && <p className="m-0 text-sm text-muted-foreground wrap-anywhere">{result.item.description}</p>;
  return <div className="flex min-w-0 flex-col gap-4 self-start p-5">
    <div className="flex flex-col gap-1">
      <h3 className="m-0 text-base font-semibold wrap-anywhere">{result.kind === "conversation" ? result.item.title : result.title}</h3>
      <p className="m-0 flex items-center gap-1.5 text-xs text-muted-foreground"><ResultIcon result={result} className="size-3.5" />{meta(result)}</p>
    </div>
    {body}
  </div>;
}

export function GlobalSearchDialog({ open, onOpenChange, orgId, projectId, threads, onOpenConversation, onOpenThread }: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  orgId: string;
  projectId: string;
  threads: ThreadSummary[];
  onOpenConversation: (id: string) => void;
  onOpenThread: (id: string) => void;
}) {
  const [query, setQuery] = useState("");
  const [active, setActive] = useState(0);
  const [revision, setRevision] = useState(0);
  const list = useRef<HTMLDivElement>(null);
  useEffect(() => { if (open) { setQuery(""); setActive(0); setRevision(value => value + 1); } }, [open]);
  const conversations = useChiefConversations(orgId, projectId, open, revision);
  const knowledge = useKnowledge(projectId, query, open);
  const changes = useChanges(orgId, projectId, open);
  const groups = useMemo(() => groupResults<Result>([
    ...conversations.items.filter(item => matches(`${item.title} ${item.question?.question ?? ""} ${item.firstAsk ?? ""} ${item.produced.map(o => o.title).join(" ")}`, query))
      .map(item => ({ kind: "conversation" as const, id: item.id, title: item.waiting > 0 && item.question ? item.question.question : item.title, waiting: item.waiting, item })),
    ...threads.filter(item => matches(`${item.title} ${item.brief ?? ""}`, query))
      .map(item => ({ kind: "thread" as const, id: item.id, title: item.title, item })),
    ...knowledge.map(item => ({ kind: "knowledge" as const, id: item.id, title: item.title, item })),
    ...changes.filter(item => matches(`${item.title} ${item.threadTitle ?? ""} ${item.branch}`, query))
      .map(item => ({ kind: "change" as const, id: item.id, title: item.title, item })),
  ]), [conversations.items, threads, knowledge, changes, query]);
  const flat = groups.flatMap(group => group.items);
  const highlighted = flat[Math.min(active, flat.length - 1)];
  useEffect(() => { list.current?.querySelector(`[data-index="${active}"]`)?.scrollIntoView({ block: "nearest" }); }, [active]);
  function choose(result?: Result) {
    if (!result) return;
    onOpenChange(false);
    if (result.kind === "conversation") onOpenConversation(result.id);
    else if (result.kind === "thread") onOpenThread(result.id);
    else if (result.kind === "knowledge") navigate(knowledgeUrl({ project: projectId, doc: result.id }));
    else if (result.item.threadId) onOpenThread(result.item.threadId);
  }
  const onKeyDown = (event: KeyboardEvent) => handleListboxKey(event, { count: flat.length, active, onActive: setActive, onChoose: index => choose(flat[index]), onDismiss: () => onOpenChange(false) });
  let index = -1;
  return <Dialog open={open} onOpenChange={onOpenChange}>
    <DialogContent showCloseButton={false} className="flex h-[min(40rem,calc(100dvh-6rem))] flex-col gap-0 overflow-hidden p-0 sm:max-w-4xl max-sm:h-dvh max-sm:max-w-full max-sm:rounded-none">
      <DialogTitle className="sr-only">Search {PRODUCT_NAME}</DialogTitle>
      <div className="flex items-center gap-3 border-b border-border px-5">
        <Search aria-hidden className="size-4 shrink-0 text-muted-foreground" />
        <input autoFocus value={query} onChange={event => { setQuery(event.target.value); setActive(0); }} onKeyDown={onKeyDown}
          placeholder="Search conversations, threads, knowledge and changes…" aria-label={`Search ${PRODUCT_NAME}`} role="combobox" aria-expanded aria-controls="global-search-list"
          aria-activedescendant={highlighted ? `global-search-${highlighted.kind}-${highlighted.id}` : undefined}
          className="h-14 min-w-0 flex-1 bg-transparent text-base outline-none placeholder:text-muted-foreground" />
        <Button type="button" variant="ghost" size="icon-sm" aria-label="Close search" className="sm:hidden" onClick={() => onOpenChange(false)}><X /></Button>
      </div>
      <div className="grid min-h-0 flex-1 grid-cols-1 sm:grid-cols-[minmax(0,2fr)_minmax(0,3fr)]">
        <div ref={list} id="global-search-list" role="listbox" aria-label="Results" className="min-h-0 overflow-y-auto px-2 pb-2 sm:border-r sm:border-border">
          {conversations.error && <p role="alert" className="px-3 pt-3 text-sm">{conversations.error}</p>}
          {groups.length === 0 && <p className="px-3 py-6 text-center text-sm text-muted-foreground wrap-anywhere">{query ? `Nothing matches "${query}".` : "Nothing to show yet."}</p>}
          {groups.map(group => <div key={group.kind} role="group" aria-label={group.label}>
            <p className="m-0 px-3 pt-3 pb-1 text-xs font-medium text-muted-foreground">{group.label}</p>
            {group.items.map(result => {
              index += 1;
              const position = index;
              const end = trailing(result);
              return <div key={`${result.kind}-${result.id}`} id={`global-search-${result.kind}-${result.id}`} data-index={position} role="option" aria-selected={position === active}
                onMouseMove={() => setActive(position)} onClick={() => choose(result)}
                className={cn("flex cursor-default items-center gap-3 rounded-md px-3 py-2 text-sm", position === active && "bg-hover-solid")}>
                <ResultIcon result={result} className="size-4 shrink-0 text-muted-foreground" />
                <span className="min-w-0 flex-1 truncate">{result.title}</span>
                <span className={cn("max-w-28 shrink-0 truncate text-xs", end.attention ? "text-destructive" : "text-muted-foreground")}>{end.text}</span>
              </div>;
            })}
          </div>)}
        </div>
        <div className="hidden min-h-0 overflow-y-auto sm:flex"><Preview result={highlighted} orgId={orgId} onAnswered={() => setRevision(value => value + 1)} /></div>
      </div>
      <div className="hidden items-center justify-end gap-4 border-t border-border px-4 py-2.5 text-xs text-muted-foreground sm:flex">
        <span className="flex items-center gap-1.5"><Kbd>↑</Kbd><Kbd>↓</Kbd>Move</span>
        <span className="flex items-center gap-1.5"><Kbd>↵</Kbd>Open</span>
        <span className="flex items-center gap-1.5"><Kbd>Esc</Kbd>Close</span>
      </div>
    </DialogContent>
  </Dialog>;
}
