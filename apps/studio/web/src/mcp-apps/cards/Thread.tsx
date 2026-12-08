import { repositoryLabel } from '../../repository-label.mjs';
import { videoPreviewSrc } from '../../media-card.mjs';
import { useEffect, useRef, useState } from "react";
import { GitPullRequest, MessageCircleQuestion, Network, Play, Truck } from "lucide-react";
import { ListRow } from "@/components/ListRow";
import { StatusPill } from "@/components/StatusPill";
import { SubmitField } from "@/components/SubmitField";
import { cardModel, changeEvidence, changeRows, changesSaidMerged, changeStep, commentPosted, DELIVERY_LABELS, decideOutcome, fence, operationFor, POLL_FLOOR_MS, pictureSource, previewToLoad, settleChangeOutcome, THREAD_WORDS, threadActionPlan, threadComposer, threadMeta, threadProgress, type MediaImage, type PictureLoad, type ThreadAction, type ThreadCard, type ThreadDelivery, type ThreadsCard } from "../../mcp-apps-cards.mjs";
import { bridge } from "../bridge";
import { EmptyList } from "@/components/EmptyList";
import { Actions, CardFrame, ExpandButton, Heading, Remainder, Rows, Section, studioAction, useCardAction, useRowLimit, type Action } from "./shared";

function deliveryLabel(delivery: ThreadDelivery) {
  return DELIVERY_LABELS[delivery.state] ?? "Pending";
}

function deliveryTitle(delivery: ThreadDelivery) {
  return delivery.sequence === null ? "Delivery" : `Delivery ${delivery.sequence}`;
}

export function ThreadRows({ card, limit }: { card: ThreadsCard; limit: number }) {
  return <Rows>{card.threads.slice(0, limit).map(thread => <ListRow key={thread.id} icon={<Network size={16} />} title={thread.title} subtitle={thread.stage || undefined}
    trailing={thread.state ? <StatusPill>{thread.state}</StatusPill> : undefined} onClick={() => void bridge.open(thread.studioUrl)} />)}</Rows>;
}

/** Reads the thread again with `show_thread` and shows what it read in place; the card it read, if any. A read whose
 * change Studio couldn't read this time (`sourceChangeUnavailable`) keeps the card as it is, so a merge keeps polling
 * and a refusal isn't taken for a step already done; `onRead` still gets every card read, for its new approvals. */
async function refresh(threadId: string, onRead?: (read: ThreadCard) => void) {
  const result = await bridge.callTool("show_thread", { thread_id: threadId });
  const model = cardModel("thread", result);
  if (model.kind !== "thread") return null;
  onRead?.(model);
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

/** The plan's actions as buttons: the change's step runs here, every other action opens its page. */
function useThreadActions(card: ThreadCard) {
  const { act, busy, locked, exit, notice } = useChangeActions(card);
  const open: Record<Exclude<ThreadAction["key"], ChangeAct>, string> = {
    preview: card.previewUrl, pullRequest: card.pullRequestUrl, change: card.change?.studioUrl ?? "", studio: card.studioUrl,
  };
  const actions: (Action | false)[] = exit ? [studioAction(exit)]
    : threadActionPlan(card).map(({ key, label, primary }) => key === "submit" || key === "approve"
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

/** One item at the column's width with its caption under it: an image, or a video that plays here from its member
 * link, with its poster until it starts. */
function Figure({ image, note }: { image: MediaImage; note?: string }) {
  return <figure>
    {image.video
      ? <video controls preload="metadata" playsInline poster={image.src || undefined} src={videoPreviewSrc(image.video, image.src)} aria-label={image.name} />
      : <Picture image={image} />}
    <figcaption dir="auto">{image.name}{note && <span className="mcp-apps-muted"> · {note}</span>}</figcaption>
  </figure>;
}

/** Fullscreen's media: each item at the column's width with its caption under it, a Before / After pair side by side. */
function Gallery({ card }: { card: ThreadCard }) {
  if (!card.media.rows.length) return null;
  return <Section label={THREAD_WORDS.mediaSection}>
    <div className="mcp-apps-gallery">
      {card.media.rows.map(row => <div key={row[0].index} className="mcp-apps-gallery-row" data-pair={row.length > 1 || undefined}>
        {row.map(image => <Figure key={image.index} image={image} />)}
      </div>)}
    </div>
  </Section>;
}

/** The change's evidence: the media attached to it, a pair side by side, each taken at an older head saying so. */
function Evidence({ card }: { card: ThreadCard }) {
  const rows = changeEvidence(card.media, card.change);
  if (!rows.length) return null;
  return <div className="mcp-apps-stack-tight">
    <p className="mcp-apps-muted">{THREAD_WORDS.evidence}</p>
    <div className="mcp-apps-gallery">
      {rows.map(row => <div key={row[0].index} className="mcp-apps-gallery-row" data-pair={row.length > 1 || undefined}>
        {row.map(image => <Figure key={image.index} image={image} note={image.takenAt ? THREAD_WORDS.takenAt(image.takenAt) : undefined} />)}
      </div>)}
    </div>
  </div>;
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

/** Fullscreen's change: its branch into its base, what stops this person from acting (in plain words), where it
 * merged, and its files with their added and removed lines. */
function Changes({ card }: { card: ThreadCard }) {
  const { change } = card;
  if (!change) return null;
  const { note } = changeStep(change);
  const more = change.fileCount - change.files.length;
  return <Section label={THREAD_WORDS.changes}>
    <div className="mcp-apps-stack-tight">
      <p className="mcp-apps-prose" dir="auto">
        {change.repository && <span className="mcp-apps-muted">{repositoryLabel(change.repository)} · </span>}
        <span className="mcp-apps-nowrap">{change.branch}</span> → <span className="mcp-apps-nowrap">{change.baseBranch}</span>
      </p>
      {change.state === "merged" && change.mergeSha && <p className="mcp-apps-prose">{THREAD_WORDS.mergedAs(change.mergeSha)}</p>}
      {note && <p className="mcp-apps-prose" role="status">{note}</p>}
    </div>
    <Evidence card={card} />
    {change.files.length > 0 && <ul className="mcp-apps-files">
      {change.files.map(file => <li key={file.path}>
        <span className="mcp-apps-file-path" dir="auto">{file.path}</span>
        <span className="mcp-apps-muted mcp-apps-nowrap">+{file.additions} −{file.deletions}</span>
      </li>)}
    </ul>}
    {more > 0 && <p className="mcp-apps-muted">{THREAD_WORDS.moreFiles(more)}</p>}
  </Section>;
}

/** Fullscreen's composer: an open thread's agent takes the message as its next instruction (`message threads/<id>`); a
 * finished thread's message goes to its Chief (`ask_for_changes`, with the card's one-time approval), which may start a
 * follow-up thread. A blocked, failed or stopped thread, or one waiting on an answer, says so instead: Studio's own
 * composer sends those messages to Chief (`integrations/delivery.rs` `dispatch_as`), and the card holds no approval to.
 * A retry of the same words sends the same key; a refused ask re-reads the card for a new approval. */
function Composer({ card }: { card: ThreadCard }) {
  const { mode, note } = threadComposer(card);
  const [text, setText] = useState("");
  const [sent, setSent] = useState("");
  const { run, busy, notice } = useCardAction(THREAD_WORDS.sending, () => mode === "ask" ? THREAD_WORDS.asked : THREAD_WORDS.sent);
  const pending = useRef<{ action: string; id: string } | null>(null);
  // An ask approval from a re-read the card didn't show (its change couldn't be read), while the card still holds the one
  // it replaced.
  const reread = useRef<{ replaced: string; ask: string } | null>(null);
  if (mode !== "message" && mode !== "ask") return note ? <p className="mcp-apps-muted">{note}</p> : null;
  const send = () => run("send", async () => {
    const message = text.trim();
    const operation = operationFor(pending.current, message, () => crypto.randomUUID());
    pending.current = operation;
    const approval = reread.current?.replaced === card.approvals.ask ? reread.current.ask : card.approvals.ask;
    const result = mode === "ask"
      ? await bridge.callTool("ask_for_changes", { thread_id: card.threadId, message, operation_id: operation.id, approval })
      : await bridge.callTool("message", { path: `threads/${card.threadId}?key=${operation.id}`, body: message });
    const outcome = decideOutcome(result, card.studioUrl, { chatCantRun: THREAD_WORDS.chatCantRun, refused: THREAD_WORDS.notSent });
    // A refusal that says the message was posted as a comment is as good as sent: the box empties, so Send can't post it twice.
    if (outcome.done || (mode === "ask" && commentPosted(outcome))) setText("");
    if (outcome.done) {
      setSent(mode === "ask" ? THREAD_WORDS.asked : THREAD_WORDS.sent);
      void bridge.updateModelContext(`The person ${mode === "ask" ? "asked for changes to" : "messaged"} ${fence(card.title)} from its card: ${fence(message)}`);
    }
    if (outcome.done || (mode === "ask" && outcome.refresh)) {
      await refresh(card.threadId, read => { reread.current = { replaced: card.approvals.ask, ask: read.approvals.ask }; });
    }
    // A host refusal may have reached Studio: keep its key, so sending again replays rather than sending twice.
    pending.current = outcome.retry || outcome.host ? operation : null;
    return outcome;
  });
  const label = mode === "ask" ? THREAD_WORDS.ask : THREAD_WORDS.message;
  return <Section label={label}>
    <div className="mcp-apps-stack-tight">
      <p className="mcp-apps-muted">{mode === "ask" ? THREAD_WORDS.askHelp : THREAD_WORDS.messageHelp}</p>
      <SubmitField value={text} onChange={value => { setText(value); setSent(""); }} onSubmit={() => void send()} label={label} submitLabel={THREAD_WORDS.send}
        disabled={busy !== null} maxLength={4000} placeholder={mode === "ask" ? THREAD_WORDS.askPlaceholder : THREAD_WORDS.messagePlaceholder} />
      {sent && <p className="mcp-apps-prose" role="status">{sent}{mode === "ask" && card.studioUrl && <> <a href={card.studioUrl} className="mcp-apps-title-link"
        onClick={event => { event.preventDefault(); void bridge.open(card.studioUrl); }}>{THREAD_WORDS.openInStudio}</a></>}</p>}
      {notice}
    </div>
  </Section>;
}

/** The thread's full page: title and pill, and the meta line; the media, the change with its evidence, the agent's progress,
 * questions and any delivery that hasn't landed; then, below the scrolling page, the composer and the change's
 * actions. */
function ThreadDetail({ card }: { card: ThreadCard }) {
  const { actions, notice } = useThreadActions(card);
  const line = threadMeta(card);
  const undelivered = card.deliveries.filter(delivery => delivery.state !== "delivered");
  return <div className="mcp-apps-detail">
    <div className="mcp-apps-stack mcp-apps-detail-body">
      <div className="mcp-apps-stack-tight">
        <Heading title={card.title} pill={card.change?.label ?? card.state} />
        {line && <p className="mcp-apps-muted">{line}</p>}
      </div>
      {card.waiting && <p className="mcp-apps-prose" dir="auto">{card.waiting}</p>}
      <Gallery card={card} />
      <Changes card={card} />
      <SourceChangeLinks card={card} />
      {card.progress && <Section label="Progress"><p className="mcp-apps-prose" dir="auto">{threadProgress(card)}</p></Section>}
      {card.questions.length > 0 && <Section label="Questions">
        <Rows>{card.questions.map(question => <ListRow key={question.id} icon={<MessageCircleQuestion size={16} />} title={question.question}
          subtitle={question.answer || undefined} trailing={<StatusPill>{question.answer ? "Answered" : "Open"}</StatusPill>} />)}</Rows>
      </Section>}
      {undelivered.length > 0 && <Section label="Deliveries">
        <Rows>{undelivered.map(delivery => <ListRow key={delivery.id} icon={<Truck size={16} />} title={deliveryTitle(delivery)}
          subtitle={delivery.problem || undefined} trailing={<StatusPill>{deliveryLabel(delivery)}</StatusPill>} />)}</Rows>
      </Section>}
    </div>
    <div className="mcp-apps-footer">
      <Composer card={card} />
      {notice}
      <Actions actions={actions} />
    </div>
  </div>;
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
  return <CardFrame full={false}>
    <Heading title={card.title} pill={card.change?.label ?? card.state} href={delivered ? card.studioUrl || undefined : undefined} trailing={<ExpandButton />} />
    {card.waiting && <p className="mcp-apps-prose" dir="auto">{card.waiting}</p>}
    {first && first.question !== card.waiting && <p className="mcp-apps-prose" dir="auto">{first.question}</p>}
    {line && <p className="mcp-apps-muted">{line}</p>}
    <Strip card={card} />
    <SourceChangeLinks card={card} limit={overflow ? changes.limit : undefined} />
    {note && <p className="mcp-apps-muted">{note}</p>}
    {notice}
    <Actions actions={[...actions, overflow]} />
  </CardFrame>;
}

export function Thread({ card, full }: { card: ThreadCard; full: boolean }) {
  useMergePolling(card);
  if (!full) return <Compact card={card} />;
  return <CardFrame full studioUrl={card.studioUrl}><ThreadDetail card={card} /></CardFrame>;
}

export function Threads({ card, full }: { card: ThreadsCard; full: boolean }) {
  const { limit, action } = useRowLimit(card.threads.length);
  return <CardFrame full={full} studioUrl={card.studioUrl}>
    {card.threads.length ? <ThreadRows card={card} limit={full ? card.threads.length : limit} /> : <EmptyList message="No threads yet. Ask for a change in this chat to start one." />}
    {full && <Remainder shown={card.threads.length} total={card.total} />}
    {!full && <Actions actions={[studioAction(card.studioUrl), action]} />}
  </CardFrame>;
}
