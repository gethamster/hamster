import { useEffect, useRef, useState } from "react";
import { GitPullRequest, Network, Play } from "lucide-react";
import { ListRow } from "@/components/ListRow";
import { StatusPill } from "@/components/StatusPill";
import { cardModel, changeRows, changesSaidMerged, changeStep, decideOutcome, fence, operationFor, POLL_FLOOR_MS, pictureSource, previewToLoad, proseParts, settleChangeOutcome, THREAD_WORDS, threadActionPlan, threadNote, threadMeta, type MediaImage, type PictureLoad, type ThreadAction, type ThreadCard, type ThreadsCard } from "../../mcp-apps-cards.mjs";
import { bridge } from "../bridge";
import { EmptyList } from "@/components/EmptyList";
import { Actions, CardFrame, ExpandButton, Heading, Remainder, Rows, Section, StudioButton, studioAction, useCardAction, useRowLimit, type Action } from "./shared";
import { openThroughHost, ThreadTimeline } from "./ThreadTimeline";
import { Verdict } from "./Verdict";
import { ThreadActivityIndicator } from "@/components/ThreadActivityIndicator";
import { cardStatus } from "../../thread-card-timeline.mjs";
import { statusCard } from "../../status-card.mjs";

export function ThreadRows({ card, limit }: { card: ThreadsCard; limit: number }) {
  return <Rows>{card.threads.slice(0, limit).map(thread => <ListRow key={thread.id} icon={<Network size={16} />} title={thread.title} subtitle={thread.stage || undefined}
    trailing={thread.state ? <StatusPill>{thread.state}</StatusPill> : undefined} onClick={() => void bridge.open(thread.studioUrl)} />)}</Rows>;
}

/** Reads the thread again with `show_thread` and shows what it read in place; the card it read, if any. A read whose
 * change Studio couldn't read this time (`sourceChangeUnavailable`) keeps the card as it is, so a merge keeps polling
 * and a refusal isn't taken for a step already done. */
async function refresh(threadId: string) {
  const result = await bridge.callTool("show_thread", { thread_id: threadId });
  const model = cardModel("thread", result);
  if (model.kind !== "thread") return null;
  if ((result?.structuredContent as { sourceChangeUnavailable?: boolean } | undefined)?.sourceChangeUnavailable === true) return null;
  bridge.showFollowUp(result);
  return model;
}

/** An approved change merges on Studio's own schedule: the card re-reads every few seconds, while visible, until the
 * change settles (merged or held) or two minutes pass. */
const MERGE_POLL_MS = POLL_FLOOR_MS;
const MERGE_POLL_LIMIT_MS = 120_000;
function useMergePolling(card: ThreadCard) {
  const merging = card.change?.state === "approved" && !!card.threadId;
  useEffect(() => {
    if (!merging) return;
    const started = Date.now();
    let timer = 0;
    let live = true;
    const tick = async () => {
      if (!live || Date.now() - started > MERGE_POLL_LIMIT_MS) return;
      if (document.visibilityState === "visible") await refresh(card.threadId);
      if (live) timer = window.setTimeout(tick, MERGE_POLL_MS);
    };
    const stop = () => { live = false; window.clearTimeout(timer); };
    const unregister = bridge.onTeardown(stop);
    timer = window.setTimeout(tick, MERGE_POLL_MS);
    return () => { stop(); unregister(); };
    // One loop while the change merges; each polled result keeps it rather than restarting it.
  }, [merging, card.threadId]);
}

type ChangeAct = "submit" | "approve";

/** Submit for review and Approve and merge, as the person's own Git access: one at a time, a retry of the same click
 * sends the same operation_id, and every outcome but a retryable fault re-reads the thread, which shows the change's
 * new state. After a refusal the re-read settles it, as a decision card's does: a change past the clicked step (an
 * earlier attempt landed, or someone else acted) is done; one still at that step (it moved to a new head) offers it
 * again under a new operation; any other keeps the refusal Studio gave. A refusal that retrying can't help leaves
 * `exit`, the change's Studio page. */
function useChangeActions(card: ThreadCard) {
  const { run, busy, locked, exit, notice } = useCardAction(
    key => key === "submit" ? THREAD_WORDS.submitting : THREAD_WORDS.approving,
    key => key === "submit" ? THREAD_WORDS.submitted : THREAD_WORDS.approved,
  );
  const pending = useRef<{ action: ChangeAct; id: string } | null>(null);
  const act = (action: ChangeAct) => run(action, async () => {
    const change = card.change!;
    const operation = operationFor(pending.current, action, () => crypto.randomUUID());
    pending.current = operation;
    const tool = action === "submit" ? "submit_change" : "approve_change";
    const result = await bridge.callTool(tool, { change_id: change.id, head_sha: change.headSha, operation_id: operation.id,
      approval: card.approvals[action], ...(action === "approve" && change.baseSha ? { base_sha: change.baseSha } : {}) });
    const outcome = decideOutcome(result, change.studioUrl || card.studioUrl, THREAD_WORDS);
    if (outcome.done) void bridge.updateModelContext(`The person ${action === "submit" ? "submitted for review" : "approved and merged"} the change from ${fence(card.title)} on its card.`);
    const read = outcome.done || outcome.refresh ? await refresh(card.threadId) : null;
    const settled = settleChangeOutcome(outcome, read, action);
    // A host refusal may have reached Studio: keep its key, so sending again replays rather than acting twice.
    pending.current = (settled.retry && !settled.calm) || (outcome.host && !settled.done) ? operation : null;
    return settled;
  });
  return { act, busy, locked, exit, notice };
}

/** The plan's actions as buttons: the change's step runs here, every other action opens its page. The full page
 * leaves out Open in Hamster, which its heading carries. */
function useThreadActions(card: ThreadCard, full = false) {
  const { act, busy, locked, exit, notice } = useChangeActions(card);
  const open: Record<Exclude<ThreadAction["key"], ChangeAct>, string> = {
    preview: card.previewUrl, pullRequest: card.pullRequestUrl, change: card.change?.studioUrl ?? "", studio: card.studioUrl,
  };
  const actions: (Action | false)[] = exit ? [studioAction(exit)]
    : threadActionPlan(card).filter(({ key }) => !full || key !== "studio").map(({ key, label, primary }) => key === "submit" || key === "approve"
      ? { id: key, label, primary, busy: busy === key, busyLabel: key === "submit" ? THREAD_WORDS.submitting : THREAD_WORDS.approving, disabled: locked, onClick: () => void act(key) }
      : { id: key, label, primary, onClick: () => void bridge.open(open[key]) });
  return { actions, notice };
}

/** An image from its inline data, sharpened to its member preview once that loads, at the same size. */
function Picture({ image, className, alt = "" }: { image: MediaImage; className?: string; alt?: string }) {
  const inline = useRef<HTMLImageElement>(null);
  const [loaded, setLoaded] = useState<PictureLoad | null>(null);
  const url = previewToLoad(image, loaded);
  useEffect(() => {
    const { id } = image;
    if (!url) return;
    let live = true;
    const probe = new Image();
    probe.src = url;
    Promise.all([probe.decode(), inline.current?.decode()]).then(() => {
      const width = inline.current?.naturalWidth;
      if (live && width) setLoaded({ id, url, preview: probe.naturalWidth, inline: width });
    }, () => {});
    return () => { live = false; };
  }, [image.id, url]);
  return <img ref={inline} className={className} {...pictureSource(image, loaded)} alt={alt} />;
}

/** One tile of the inline strip: an image's thumbnail, or a video's poster (or a play tile without one) with a play
 * mark. */
function Thumb({ image }: { image: MediaImage }) {
  if (!image.video) return <Picture className="mcp-apps-thumb" image={image} alt={image.name} />;
  return <span className="mcp-apps-thumb mcp-apps-thumb-video" role="img" aria-label={image.name}>
    {image.src && <Picture image={image} />}
    <Play size={20} aria-hidden="true" />
  </span>;
}

/** The media inline: up to three thumbnails across the card's width, then how many more. With fullscreen it opens the
 * gallery, where video plays. */
function Strip({ card }: { card: ThreadCard }) {
  const { images } = card.media;
  if (!images.length) return null;
  const shown = images.slice(0, 3);
  const more = images.length - shown.length;
  const tiles = <>
    {shown.map(image => <Thumb key={image.index} image={image} />)}
    {more > 0 && <span className="mcp-apps-thumb-more">+{more}</span>}
  </>;
  return bridge.canExpand()
    ? <button type="button" className="mcp-apps-strip" data-count={shown.length} title={THREAD_WORDS.showMedia} onClick={() => void bridge.expand()}>{tiles}</button>
    : <div className="mcp-apps-strip" data-count={shown.length}>{tiles}</div>;
}

/** A thread's changes when it has more than one: each by its own title, the first `limit` of them, with its state
 * unless the line under the title already says they all merged. */
function SourceChangeLinks({ card, limit = card.changes.length }: { card: ThreadCard; limit?: number }) {
  if (card.changes.length < 2) return null;
  const pills = !changesSaidMerged(card);
  return <Section label={THREAD_WORDS.changes}>
    <Rows>{changeRows(card.changes).slice(0, limit).map(change => <ListRow key={change.id} icon={<GitPullRequest size={16} />} title={change.title}
      subtitle={change.subtitle || undefined} trailing={pills ? <StatusPill>{change.label}</StatusPill> : undefined} onClick={change.studioUrl ? () => void bridge.open(change.studioUrl) : undefined} />)}</Rows>
  </Section>;
}

/** What the card says about reaching the thread, when that needs saying: a question waiting for its answer, or a
 * blocked, failed or stopped thread. The card holds no text field: the host's own message box is the only place to
 * type. */
function ThreadNote({ card }: { card: ThreadCard }) {
  const note = threadNote(card);
  return note ? <p className="mcp-apps-muted">{note}</p> : null;
}

/** The thread's full page, as Studio's thread page reads: the title with its state and the one Open in Hamster
 * link, the meta line and what the thread waits for, then its timeline (`ThreadTimeline`) and the state and progress
 * Studio shows above its composer (`ThreadActivityIndicator`). What stops this
 * person from acting and how to reach the thread sit under the last entry, right above the change's actions. */
function ThreadDetail({ card }: { card: ThreadCard }) {
  const { actions, notice } = useThreadActions(card, true);
  const status = cardStatus(card.read);
  // A status Studio shows as a plain line (no progress to card) already says the stage.
  const line = threadMeta(!statusCard(status.label, card.read) && status.label.startsWith(card.stage) ? { ...card, stage: "" } : card);
  const { note } = changeStep(card.change);
  const [first] = card.openQuestions;
  const waiting = card.waiting && first?.question !== card.waiting && !status.label.includes(card.waiting);
  return <div className="mcp-apps-detail" data-page="thread">
    <div className="mcp-apps-stack mcp-apps-detail-body">
      <div className="mcp-apps-stack-tight">
        <Heading as="h1" title={card.title} pill={card.change?.label ?? card.state}
          trailing={card.studioUrl && <StudioButton url={card.studioUrl} label={THREAD_WORDS.openInStudio} />} />
        {line && <p className="mcp-apps-muted">{line}</p>}
      </div>
      {waiting && <Prose text={card.waiting} studioUrl={card.studioUrl} />}
      {card.verdict && <Verdict verdict={card.verdict} full />}
      <ThreadTimeline card={card} />
      {/* Studio's status above its composer, as a box of its own: the card has no composer under it. */}
      <div className="contents" onClickCapture={event => openThroughHost(event, card.studioOrigin)}>
        <ThreadActivityIndicator {...status} surface="conversation" work={card.read} className="rounded-lg border-b" />
      </div>
    </div>
    <div className="mcp-apps-footer">
      {note && note !== card.waiting && <p className="mcp-apps-muted">{note}</p>}
      <ThreadNote card={card} />
      {notice}
      <Actions actions={actions} />
    </div>
  </div>;
}

/** A question's text or what the thread waits for, with Studio's own links (such as the project's Source settings) and
 * the Settings pages it names as links that open in Studio. */
function Prose({ text, studioUrl }: { text: string; studioUrl: string }) {
  return <p className="mcp-apps-prose" dir="auto">{proseParts(text, studioUrl).map((part, index) => part.href
    ? <a key={index} href={part.href} className="mcp-apps-title-link" onClick={event => { event.preventDefault(); void bridge.open(part.href!); }}>{part.text}</a>
    : part.text)}</p>;
}

/** The inline card, the decision card's anatomy: title and pill (the change's state once it has one) with Expand on
 * one row, the muted meta line, the media strip, what stops this person from acting, then at most two actions.
 * A delivered thread's title opens Studio. */
function Compact({ card }: { card: ThreadCard }) {
  const { actions, notice } = useThreadActions(card);
  const line = threadMeta(card);
  const { note } = changeStep(card.change);
  const [first] = card.openQuestions;
  const delivered = card.work === "completed" || !!card.change;
  const changes = useRowLimit(card.changes.length, true);
  const overflow = actions.filter(Boolean).length < 2 && changes.action;
  if (card.verdict) return <CardFrame full={false}>
    <Verdict verdict={card.verdict} full={false} review={actions.find((action): action is Action => !!action && (action.id === "submit" || action.id === "approve"))} />
    {card.waiting && card.actionRequired && <Prose text={card.waiting} studioUrl={card.studioUrl} />}
    {first && first.question !== card.waiting && <Prose text={first.question} studioUrl={card.studioUrl} />}
    {notice}
  </CardFrame>;
  return <CardFrame full={false}>
    <Heading title={card.title} pill={card.change?.label ?? card.state} href={delivered ? card.studioUrl || undefined : undefined} trailing={<ExpandButton />} />
    {card.waiting && <Prose text={card.waiting} studioUrl={card.studioUrl} />}
    {first && first.question !== card.waiting && <Prose text={first.question} studioUrl={card.studioUrl} />}
    {line && <p className="mcp-apps-muted">{line}</p>}
    <Strip card={card} />
    <SourceChangeLinks card={card} limit={overflow ? changes.limit : undefined} />
    {note && note !== card.waiting && <p className="mcp-apps-muted">{note}</p>}
    {notice}
    <Actions actions={[...actions, overflow]} />
  </CardFrame>;
}

export function Thread({ card, full }: { card: ThreadCard; full: boolean }) {
  useMergePolling(card);
  if (!full) return <Compact card={card} />;
  return <CardFrame full topbar={false}><ThreadDetail card={card} /></CardFrame>;
}

export function Threads({ card, full }: { card: ThreadsCard; full: boolean }) {
  const { limit, action } = useRowLimit(card.threads.length);
  return <CardFrame full={full} studioUrl={card.studioUrl}>
    {card.threads.length ? <ThreadRows card={card} limit={full ? card.threads.length : limit} /> : <EmptyList message="No threads yet. Ask for a change in this chat to start one." />}
    {full && <Remainder shown={card.threads.length} total={card.total} />}
    {!full && <Actions actions={[studioAction(card.studioUrl), action]} />}
  </CardFrame>;
}
