import { Fragment, useEffect, useMemo, useRef, useState } from "react";
import {
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  ExternalLink,
  Film,
  LayoutTemplate,
  Maximize2,
  MoveHorizontal,
} from "lucide-react";
import { cn } from "cn";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { HtmlFrame } from "./HtmlFrame";
import { ImageLightbox } from "./ImageLightbox";
import { AboutPill } from "./MessageAbout";
import { milestoneDotClass } from "./MilestoneBadge";
import { MarkdownView } from "../MarkdownView";
import { videoPreviewSrc, type MediaTileImage } from "../media-card.mjs";
import { shortDate, type MilestoneTarget, type ThreadMilestone } from "../thread-milestones.mjs";
import { eventTime } from "../thread-timeline.mjs";
import {
  deriveHumanComments,
  deriveMilestoneArtifacts,
  deriveThreadContext,
  deriveVisualAids,
  deriveWhereWereAt,
  type BeforeAfterVisualAid,
  type SingleVisualAid,
  type WhereWereAtTone,
} from "../thread-overview.mjs";
import type { ThreadDetail } from "../thread-shapes";

const ROW_CAP = 6;
const COMMENT_CAP = 6;
const RECENT_COMMENTS = 5;

function statusToneDotClass(tone: WhereWereAtTone): string {
  if (tone === "done") return "bg-success";
  if (tone === "wait") return "bg-warning";
  return "bg-info";
}

function milestoneActionLabel(item: ThreadMilestone): string {
  if (item.status === "done") return "View";
  if (item.kind === "change") return "Review";
  if (item.kind === "question") return "Answer";
  return "View";
}

function SingleAidCard({
  aid,
  inspectId,
  dotClass,
  onInspect,
}: {
  aid: SingleVisualAid;
  inspectId: string;
  dotClass: string;
  onInspect: (tile: MediaTileImage, group: MediaTileImage[]) => void;
}) {
  const { tile } = aid;
  return (
    <article
      data-visual-card={inspectId}
      className="flex min-w-0 flex-col overflow-hidden rounded-panel border border-border bg-surface-panel transition-colors hover:border-stroke-hover"
    >
      <div className="relative aspect-16/10 overflow-hidden border-b border-border bg-surface-subtle">
        {tile.kind !== "video" && (
          <Button
            type="button"
            variant="outline"
            size="icon-sm"
            data-visual-inspect={inspectId}
            aria-label={`Inspect ${aid.label}: ${tile.name}`}
            title="Inspect full screen"
            onClick={() => onInspect(tile, [tile])}
            className="absolute top-2.5 right-2.5 z-20 size-7 rounded-control border-border bg-surface-panel/95 text-foreground shadow-sm backdrop-blur-xs hover:border-stroke-hover hover:bg-surface-panel"
          >
            <Maximize2 className="size-3.5" aria-hidden="true" />
          </Button>
        )}
        {tile.kind === "html" ? (
          <HtmlFrame
            src={tile.src}
            title={tile.name}
            className="h-full rounded-none border-0"
            onExpand={() => onInspect(tile, [tile])}
            hideExpand
          />
        ) : tile.kind === "video" ? (
          <video
            className="block h-full w-full bg-surface-subtle object-contain"
            src={videoPreviewSrc(tile.src, tile.poster)}
            poster={tile.poster}
            controls
            preload="metadata"
            playsInline
            aria-label={tile.name}
          />
        ) : (
          <button
            type="button"
            onClick={() => onInspect(tile, [tile])}
            aria-label={`Inspect ${aid.label}: ${tile.name}`}
            className="group/stage block h-full w-full cursor-zoom-in p-0 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-stroke-strong"
          >
            <img
              src={tile.src}
              alt={tile.name}
              width={tile.width}
              height={tile.height}
              loading="lazy"
              className="block h-full w-full object-contain"
            />
          </button>
        )}
      </div>
      <footer className="flex flex-wrap items-center justify-between gap-2 bg-surface-panel px-3.5 py-2.5">
        <div className="min-w-0 flex-1">
          <div className="text-xs font-semibold tracking-tight text-foreground">{aid.label}</div>
          <div className="truncate text-xs text-muted-foreground" title={aid.caption}>
            {aid.caption}
          </div>
        </div>
        <div className="flex shrink-0 items-center gap-1.5">
          <Badge
            variant="outline"
            className="h-5 gap-1.5 rounded-pill border-border bg-surface-subtle px-2 text-xs font-medium text-muted-foreground"
          >
            <span className={cn("size-1.5 shrink-0 rounded-full", dotClass)} aria-hidden="true" />
            <span>{aid.badge}</span>
          </Badge>
        </div>
      </footer>
    </article>
  );
}

function BeforeAfterCard({
  aid,
  onInspect,
}: {
  aid: BeforeAfterVisualAid;
  onInspect: (tile: MediaTileImage, group: MediaTileImage[]) => void;
}) {
  const [mode, setMode] = useState<"before" | "split" | "after">("split");
  const [split, setSplit] = useState(50);
  const effectiveSplit = mode === "before" ? 100 : mode === "after" ? 0 : split;
  const pairImages = [aid.before, aid.after];

  return (
    <article
      data-visual-card="asbuilt"
      data-ba-mode={mode}
      className="flex min-w-0 flex-col overflow-hidden rounded-panel border border-border bg-surface-panel transition-colors hover:border-stroke-hover"
    >
      <div className="relative aspect-16/10 overflow-hidden border-b border-border bg-surface-subtle select-none">
        <div className="absolute top-2.5 right-2.5 z-20 flex items-center gap-1.5">
          <div
            role="group"
            aria-label="Compare before and after view"
            className="inline-flex items-center gap-0.5 rounded-pill border border-border bg-surface-panel/95 p-0.5 shadow-sm backdrop-blur-xs"
          >
            {(["before", "split", "after"] as const).map(option => (
              <button
                key={option}
                type="button"
                data-ba-toggle={option}
                aria-pressed={mode === option}
                onClick={() => setMode(option)}
                className={cn(
                  "h-5 rounded-pill px-2 text-xs font-medium capitalize transition-colors",
                  mode === option
                    ? "bg-surface-subtle text-foreground"
                    : "text-muted-foreground hover:text-foreground",
                )}
              >
                {option}
              </button>
            ))}
          </div>
          <Button
            type="button"
            variant="outline"
            size="icon-sm"
            data-visual-inspect="asbuilt"
            aria-label={`Inspect ${aid.label}`}
            title="Inspect full screen"
            onClick={() => onInspect(mode === "before" ? aid.before : aid.after, pairImages)}
            className="size-7 rounded-control border-border bg-surface-panel/95 text-foreground shadow-sm backdrop-blur-xs hover:border-stroke-hover hover:bg-surface-panel"
          >
            <Maximize2 className="size-3.5" aria-hidden="true" />
          </Button>
        </div>

        <img
          src={aid.after.src}
          alt={aid.after.name}
          width={aid.after.width}
          height={aid.after.height}
          loading="lazy"
          className="absolute inset-0 block h-full w-full object-contain"
        />

        <div
          className="absolute inset-0 overflow-hidden"
          style={{ clipPath: `inset(0 ${100 - effectiveSplit}% 0 0)` }}
        >
          <img
            src={aid.before.src}
            alt={aid.before.name}
            width={aid.before.width}
            height={aid.before.height}
            loading="lazy"
            className="block h-full w-full object-contain"
          />
        </div>

        {mode === "split" && (
          <>
            <div
              aria-hidden="true"
              className="pointer-events-none absolute inset-y-0 z-10 w-0.5 bg-foreground"
              style={{ left: `${split}%` }}
            />
            <div
              aria-hidden="true"
              className="pointer-events-none absolute top-1/2 z-10 flex size-6 -translate-x-1/2 -translate-y-1/2 items-center justify-center rounded-full border border-border bg-surface-panel text-secondary-foreground shadow-xs"
              style={{ left: `${split}%` }}
            >
              <MoveHorizontal className="size-3" />
            </div>
            <input
              type="range"
              min={0}
              max={100}
              value={split}
              data-ba-slider
              aria-label="Compare before and after"
              onChange={event => setSplit(Number(event.target.value))}
              className="absolute inset-0 z-10 m-0 h-full w-full cursor-ew-resize opacity-0"
            />
          </>
        )}

        {mode !== "after" && (
          <span className="pointer-events-none absolute bottom-2.5 left-2.5 z-10 rounded-control border border-border bg-surface-panel px-1.5 py-0.5 text-label font-medium text-muted-foreground">
            Before
          </span>
        )}
        {mode !== "before" && (
          <span className="pointer-events-none absolute right-2.5 bottom-2.5 z-10 rounded-control border border-border bg-surface-panel px-1.5 py-0.5 text-label font-medium text-muted-foreground">
            After
          </span>
        )}
      </div>

      <footer className="flex flex-wrap items-center justify-between gap-2 bg-surface-panel px-3.5 py-2.5">
        <div className="min-w-0 flex-1">
          <div className="text-xs font-semibold tracking-tight text-foreground">{aid.label}</div>
          <div className="truncate text-xs text-muted-foreground" title={aid.caption}>
            {aid.caption}
          </div>
        </div>
        <div className="flex shrink-0 items-center gap-1.5">
          <Badge
            variant="outline"
            className="h-5 gap-1.5 rounded-pill border-border bg-surface-subtle px-2 text-xs font-medium text-muted-foreground"
          >
            <span className="size-1.5 shrink-0 rounded-full bg-success" aria-hidden="true" />
            <span>{aid.badge}</span>
          </Badge>
        </div>
      </footer>
    </article>
  );
}

function ArtifactThumbnailStrip({
  tiles,
  onInspect,
}: {
  tiles: MediaTileImage[];
  onInspect: (tile: MediaTileImage, group: MediaTileImage[]) => void;
}) {
  const imageTiles = tiles.filter(tile => tile.kind === "image");
  return (
    <div className="flex flex-wrap items-start gap-2">
      {tiles.map(tile => {
        if (tile.kind === "html") {
          return (
            <button
              key={tile.key}
              type="button"
              data-artifact-thumb={tile.key}
              onClick={() => onInspect(tile, [tile])}
              className="flex h-16 max-w-44 min-w-28 flex-col justify-between rounded-control border border-border bg-surface-subtle px-2.5 py-2 text-left transition-colors hover:border-stroke-hover hover:bg-hover focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-stroke-strong"
            >
              <span className="inline-flex items-center gap-1 text-label font-medium text-muted-foreground">
                <LayoutTemplate className="size-3 shrink-0" aria-hidden="true" />
                <span>Prototype</span>
              </span>
              <span className="w-full truncate text-xs font-medium text-foreground" title={tile.name}>
                {tile.name}
              </span>
            </button>
          );
        }
        if (tile.kind === "video") {
          return (
            <div
              key={tile.key}
              data-artifact-thumb={tile.key}
              className="flex h-16 max-w-44 min-w-28 flex-col overflow-hidden rounded-control border border-border bg-surface-subtle"
            >
              <video
                className="block h-full w-full object-cover"
                src={videoPreviewSrc(tile.src, tile.poster)}
                poster={tile.poster}
                controls
                preload="metadata"
                playsInline
                aria-label={tile.name}
              />
              <span className="sr-only">
                <Film className="size-3" aria-hidden="true" />
                {tile.name}
              </span>
            </div>
          );
        }
        return (
          <button
            key={tile.key}
            type="button"
            data-artifact-thumb={tile.key}
            onClick={() => onInspect(tile, imageTiles)}
            aria-label={`Inspect ${tile.name}`}
            className="group/thumb flex max-w-28 cursor-zoom-in flex-col overflow-hidden rounded-control border border-border bg-surface-subtle p-0 text-left transition-colors hover:border-stroke-hover focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-stroke-strong"
          >
            <img
              src={tile.src}
              alt={tile.name}
              width={tile.width}
              height={tile.height}
              loading="lazy"
              className="block h-16 w-28 object-cover"
            />
            <span className="w-full truncate px-1.5 py-1 text-label text-muted-foreground" title={tile.name}>
              {tile.name}
            </span>
          </button>
        );
      })}
    </div>
  );
}

/**
 * Thread Visual Overview v2: inline Context, cohesive Where we're at (with latest visual
 * proofs folded right beneath the status line), borderless Remaining / Done columns with
 * inline expandable milestone artifacts, and inline human Discussion.
 */
export function ThreadOverview({
  thread,
  projects,
  milestones,
  onSelectMilestone,
  onOpenArtifact,
}: {
  thread: ThreadDetail;
  projects: { id: string; name: string }[];
  milestones: ThreadMilestone[];
  onSelectMilestone: (target: MilestoneTarget) => void;
  onOpenArtifact: (id: string) => void;
}) {
  const context = useMemo(() => deriveThreadContext(thread, projects), [thread, projects]);
  const whereWereAt = useMemo(() => deriveWhereWereAt(thread, milestones), [thread, milestones]);
  const visualAids = useMemo(() => deriveVisualAids(thread), [thread]);
  const milestoneArtifacts = useMemo(
    () => deriveMilestoneArtifacts(thread, milestones),
    [thread, milestones],
  );
  const humanComments = useMemo(() => deriveHumanComments(thread), [thread]);

  const [expandedMilestones, setExpandedMilestones] = useState<Set<string>>(() => new Set());
  const milestoneItemRefs = useRef<Map<string, HTMLLIElement>>(new Map());
  const [showAllRemaining, setShowAllRemaining] = useState(false);
  const [showAllDone, setShowAllDone] = useState(false);
  const [showEarlierComments, setShowEarlierComments] = useState(false);
  const [lightbox, setLightbox] = useState<{ image: MediaTileImage; images: MediaTileImage[] } | null>(null);

  useEffect(() => {
    if (expandedMilestones.size === 0 || lightbox !== null) return;

    function handlePointerDown(event: PointerEvent) {
      const target = event.target as Node | null;
      if (!target) return;
      for (const key of expandedMilestones) {
        const container = milestoneItemRefs.current.get(key);
        if (container?.contains(target)) return;
      }
      setExpandedMilestones(new Set());
    }

    function handleKeyDown(event: KeyboardEvent) {
      if (event.key === "Escape") {
        setExpandedMilestones(new Set());
      }
    }

    document.addEventListener("pointerdown", handlePointerDown);
    document.addEventListener("keydown", handleKeyDown);
    return () => {
      document.removeEventListener("pointerdown", handlePointerDown);
      document.removeEventListener("keydown", handleKeyDown);
    };
  }, [expandedMilestones, lightbox]);

  const remaining = useMemo(() => milestones.filter(item => item.status !== "done"), [milestones]);
  const done = useMemo(() => milestones.filter(item => item.status === "done"), [milestones]);

  const visibleRemaining = showAllRemaining ? remaining : remaining.slice(0, ROW_CAP);
  const visibleDone = showAllDone ? done : done.slice(0, ROW_CAP);

  const hiddenCommentCount = humanComments.length > COMMENT_CAP && !showEarlierComments
    ? humanComments.length - RECENT_COMMENTS
    : 0;
  const visibleComments = hiddenCommentCount > 0
    ? humanComments.slice(-RECENT_COMMENTS)
    : humanComments;

  const hasBothVisuals = Boolean(visualAids.proposed && visualAids.asBuilt);
  const hasAnyVisual = Boolean(visualAids.proposed || visualAids.asBuilt);

  const metaParts = [
    context.starter ? `Started by ${context.starter}` : null,
    context.originLabel,
    context.updatedAt ? `Updated ${shortDate(context.updatedAt)}` : null,
  ].filter(Boolean) as string[];

  function openLightbox(image: MediaTileImage, images: MediaTileImage[]) {
    setLightbox({ image, images: images.length ? images : [image] });
  }

  function toggleMilestone(key: string) {
    setExpandedMilestones(current => {
      const next = new Set(current);
      if (next.has(key)) next.delete(key);
      else next.add(key);
      return next;
    });
  }

  const renderMilestoneRow = (item: ThreadMilestone, isDone: boolean) => {
    const artifacts = milestoneArtifacts[item.key] ?? [];
    const hasArtifacts = artifacts.length > 0;
    const isExpanded = hasArtifacts && expandedMilestones.has(item.key);
    const changeHref = item.target?.type === "change" && item.target.href ? item.target.href : null;
    const rowBody = (
      <>
        <span
          className={cn("mt-1.5 size-1.5 shrink-0 rounded-full", milestoneDotClass(item.status))}
          aria-hidden="true"
        />
        <span className="grid min-w-0 flex-1 gap-0.5">
          <span className="flex min-w-0 items-baseline gap-1.5 text-sm leading-snug">
            <span className="shrink-0 text-xs font-medium text-muted-foreground">
              {item.stageLabel} →
            </span>
            <span
              className={cn(
                "min-w-0 truncate font-medium",
                isDone ? "text-secondary-foreground group-hover/row:text-foreground" : "text-foreground",
              )}
            >
              {item.title}
            </span>
          </span>
          {item.meta && (
            <span className="truncate text-xs text-muted-foreground">{item.meta}</span>
          )}
        </span>
      </>
    );
    const rowClass =
      "group/row flex w-full min-w-0 items-start gap-2.5 rounded-control px-2 py-2 text-left transition-colors hover:bg-hover focus-visible:bg-hover focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-stroke-strong";

    return (
      <li
        key={item.key}
        ref={node => {
          if (node) milestoneItemRefs.current.set(item.key, node);
          else milestoneItemRefs.current.delete(item.key);
        }}
        className="min-w-0"
      >
        {changeHref && !hasArtifacts ? (
          <a
            href={changeHref}
            data-overview-milestone={item.kind}
            data-overview-milestone-key={item.key}
            data-overview-group={isDone ? "done" : "remaining"}
            className={cn(rowClass, "no-underline")}
          >
            {rowBody}
            <span className="mt-0.5 inline-flex shrink-0 items-center gap-1 rounded-control px-1.5 py-0.5 text-xs font-medium text-muted-foreground transition-colors group-hover/row:text-foreground">
              <span>{milestoneActionLabel(item)}</span>
            </span>
          </a>
        ) : changeHref && hasArtifacts ? (
          <div className="group/row flex w-full min-w-0 items-start gap-1 rounded-control transition-colors hover:bg-hover">
            <button
              type="button"
              data-overview-milestone={item.kind}
              data-overview-milestone-key={item.key}
              data-overview-group={isDone ? "done" : "remaining"}
              aria-expanded={isExpanded}
              onClick={() => toggleMilestone(item.key)}
              className="flex min-w-0 flex-1 items-start gap-2.5 rounded-control px-2 py-2 text-left focus-visible:bg-hover focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-stroke-strong"
            >
              {rowBody}
              <span className="mt-0.5 inline-flex shrink-0 items-center gap-1 rounded-control px-1.5 py-0.5 text-xs font-medium text-muted-foreground transition-colors group-hover/row:text-foreground">
                <span className="tabular-nums">
                  {artifacts.length} {artifacts.length === 1 ? "visual" : "visuals"}
                </span>
                {isExpanded ? (
                  <ChevronDown className="size-3.5" aria-hidden="true" />
                ) : (
                  <ChevronRight className="size-3.5" aria-hidden="true" />
                )}
              </span>
            </button>
            <a
              href={changeHref}
              data-overview-change-link={item.key}
              onClick={event => event.stopPropagation()}
              className="mt-2.5 mr-2 inline-flex shrink-0 items-center gap-1 rounded-control px-1.5 py-0.5 text-xs font-medium text-muted-foreground no-underline transition-colors hover:text-foreground focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-stroke-strong"
            >
              <span>{isDone ? "Open change" : "Review"}</span>
            </a>
          </div>
        ) : (
          <button
            type="button"
            data-overview-milestone={item.kind}
            data-overview-milestone-key={item.key}
            data-overview-group={isDone ? "done" : "remaining"}
            aria-expanded={hasArtifacts ? isExpanded : undefined}
            onClick={() => (hasArtifacts ? toggleMilestone(item.key) : onSelectMilestone(item.target))}
            className={rowClass}
          >
            {rowBody}
            <span className="mt-0.5 inline-flex shrink-0 items-center gap-1 rounded-control px-1.5 py-0.5 text-xs font-medium text-muted-foreground transition-colors group-hover/row:text-foreground">
              {hasArtifacts ? (
                <>
                  <span className="tabular-nums">
                    {artifacts.length} {artifacts.length === 1 ? "visual" : "visuals"}
                  </span>
                  {isExpanded ? (
                    <ChevronDown className="size-3.5" aria-hidden="true" />
                  ) : (
                    <ChevronRight className="size-3.5" aria-hidden="true" />
                  )}
                </>
              ) : (
                <span>{milestoneActionLabel(item)}</span>
              )}
            </span>
          </button>
        )}

        {isExpanded && (
          <div
            data-milestone-drawer={item.key}
            className="mt-1 mb-2 ml-4 flex flex-col gap-2.5 border-l border-border py-1.5 pl-3"
          >
            <ArtifactThumbnailStrip tiles={artifacts} onInspect={openLightbox} />
            <div className="flex flex-wrap items-center gap-3 text-xs">
              <button
                type="button"
                data-milestone-jump={item.key}
                onClick={() =>
                  onSelectMilestone(
                    item.target.type === "change" ? { ...item.target, href: null } : item.target,
                  )
                }
                className="font-medium text-muted-foreground underline-offset-2 transition-colors hover:text-foreground hover:underline"
              >
                Jump to timeline
              </button>
              {changeHref && (
                <a
                  href={changeHref}
                  className="inline-flex items-center gap-1 font-medium text-muted-foreground underline-offset-2 transition-colors hover:text-foreground hover:underline"
                >
                  <span>Open change</span>
                  <ExternalLink className="size-3" aria-hidden="true" />
                </a>
              )}
            </div>
          </div>
        )}
      </li>
    );
  };

  return (
    <div data-thread-overview className="flex flex-col gap-7 pt-2 pb-6">
      {/* 1. Context */}
      <section aria-label="Context" data-overview-section="context" className="flex flex-col gap-2">
        <h2 className="m-0 text-label font-semibold tracking-wide text-muted-foreground uppercase">
          Context
        </h2>
        {context.summary && (
          <p className="m-0 max-w-prose text-sm leading-relaxed text-foreground">
            {context.summary}
          </p>
        )}
        {(context.projectName || metaParts.length > 0) && (
          <div className="flex flex-wrap items-center gap-x-2 gap-y-1 text-xs text-muted-foreground">
            {context.projectName && (
              <span className="inline-flex items-center rounded-pill bg-surface-subtle px-2 py-0.5 text-xs font-medium text-secondary-foreground">
                {context.projectName}
              </span>
            )}
            {metaParts.map((part, index) => (
              <Fragment key={part}>
                {(context.projectName || index > 0) && (
                  <span className="text-muted-foreground" aria-hidden="true">
                    ·
                  </span>
                )}
                <span>{part}</span>
              </Fragment>
            ))}
          </div>
        )}
      </section>

      {/* 2. Where we're at (1-sentence state + latest visual aids folded cohesively beneath) */}
      <section aria-label="Where we’re at" data-overview-section="where-were-at" className="flex flex-col gap-3">
        <div className="flex flex-wrap items-baseline justify-between gap-2">
          <h2 className="m-0 text-label font-semibold tracking-wide text-muted-foreground uppercase">
            Where we’re at
          </h2>
          {hasAnyVisual && (
            <span className="text-xs text-muted-foreground">
              {visualAids.asBuilt?.mode === "before_after"
                ? "Click to inspect · drag split to compare"
                : visualAids.totalMediaCount > (hasBothVisuals ? 2 : 1)
                  ? `${hasBothVisuals ? 2 : 1} pinned · ${visualAids.totalMediaCount} total in Full timeline`
                  : "Click to inspect"}
            </span>
          )}
        </div>

        <div className="flex items-baseline gap-2.5 border-y border-border py-3">
          <span
            className={cn("size-1.5 shrink-0 rounded-full", statusToneDotClass(whereWereAt.tone))}
            aria-hidden="true"
          />
          <p data-overview-status className="m-0 text-sm font-medium leading-snug text-foreground">
            {whereWereAt.sentence}
          </p>
        </div>

        {hasAnyVisual && (
          <div
            data-overview-visuals
            className={cn("grid grid-cols-1 gap-4", hasBothVisuals && "sm:grid-cols-2")}
          >
            {visualAids.proposed && visualAids.proposed.mode === "single" && (
              <SingleAidCard
                aid={visualAids.proposed}
                inspectId="proposed"
                dotClass="bg-info"
                onInspect={openLightbox}
              />
            )}
            {visualAids.asBuilt &&
              (visualAids.asBuilt.mode === "before_after" ? (
                <BeforeAfterCard aid={visualAids.asBuilt} onInspect={openLightbox} />
              ) : (
                <SingleAidCard
                  aid={visualAids.asBuilt}
                  inspectId="asbuilt"
                  dotClass="bg-success"
                  onInspect={openLightbox}
                />
              ))}
          </div>
        )}
      </section>

      {/* 3. Remaining / Done borderless two-column grid */}
      {milestones.length > 0 && (
        <section
          aria-label="Milestones"
          data-overview-section="milestones"
          className="border-t border-border pt-5"
        >
          <div className="grid grid-cols-1 gap-6 md:grid-cols-2">
            {/* Remaining */}
            <div data-overview-column="remaining" className="min-w-0">
              <div className="mb-2 flex items-center justify-between px-2">
                <h2 className="m-0 text-label font-semibold tracking-wide text-muted-foreground uppercase">
                  Remaining
                </h2>
                <span className="text-xs font-medium text-muted-foreground tabular-nums">
                  {remaining.length}
                </span>
              </div>
              {remaining.length === 0 ? (
                <div
                  data-overview-empty-remaining
                  className="flex items-center gap-2 px-2 py-2.5 text-sm text-secondary-foreground"
                >
                  <CheckCircle2 className="size-4 shrink-0 text-success" aria-hidden="true" />
                  <span>
                    Nothing remaining — all {milestones.length}{" "}
                    {milestones.length === 1 ? "milestone" : "milestones"} settled.
                  </span>
                </div>
              ) : (
                <>
                  <ul className="m-0 flex list-none flex-col gap-0.5 p-0" role="list">
                    {visibleRemaining.map(item => renderMilestoneRow(item, false))}
                  </ul>
                  {remaining.length > ROW_CAP && (
                    <Button
                      type="button"
                      variant="ghost"
                      size="xs"
                      data-overview-overflow="remaining"
                      aria-expanded={showAllRemaining}
                      onClick={() => setShowAllRemaining(current => !current)}
                      className="mt-1 h-7 px-2 text-xs text-muted-foreground hover:text-foreground"
                    >
                      {showAllRemaining ? "Show fewer" : `+${remaining.length - ROW_CAP} more`}
                    </Button>
                  )}
                </>
              )}
            </div>

            {/* Done */}
            <div data-overview-column="done" className="min-w-0">
              <div className="mb-2 flex items-center justify-between px-2">
                <h2 className="m-0 text-label font-semibold tracking-wide text-muted-foreground uppercase">
                  Done
                </h2>
                <span className="text-xs font-medium text-muted-foreground tabular-nums">
                  {done.length}
                </span>
              </div>
              {done.length === 0 ? (
                <p className="m-0 px-2 py-2.5 text-sm text-muted-foreground">
                  No settled milestones yet.
                </p>
              ) : (
                <>
                  <ul className="m-0 flex list-none flex-col gap-0.5 p-0" role="list">
                    {visibleDone.map(item => renderMilestoneRow(item, true))}
                  </ul>
                  {done.length > ROW_CAP && (
                    <Button
                      type="button"
                      variant="ghost"
                      size="xs"
                      data-overview-overflow="done"
                      aria-expanded={showAllDone}
                      onClick={() => setShowAllDone(current => !current)}
                      className="mt-1 h-7 px-2 text-xs text-muted-foreground hover:text-foreground"
                    >
                      {showAllDone ? "Show fewer" : `+${done.length - ROW_CAP} more`}
                    </Button>
                  )}
                </>
              )}
            </div>
          </div>
        </section>
      )}

      {/* 4. Inline Discussion (human comments) */}
      {humanComments.length > 0 && (
        <section
          aria-label="Discussion"
          data-overview-section="discussion"
          className="border-t border-border pt-5"
        >
          <div className="mb-3 flex items-center justify-between px-2">
            <h2 className="m-0 text-label font-semibold tracking-wide text-muted-foreground uppercase">
              Discussion
            </h2>
            <span className="text-xs font-medium text-muted-foreground tabular-nums">
              {humanComments.length}
            </span>
          </div>

          {hiddenCommentCount > 0 && (
            <div className="mb-2 px-2">
              <Button
                type="button"
                variant="ghost"
                size="xs"
                data-discussion-earlier
                onClick={() => setShowEarlierComments(true)}
                className="h-7 px-2 text-xs text-muted-foreground hover:text-foreground"
              >
                Show {hiddenCommentCount} earlier {hiddenCommentCount === 1 ? "comment" : "comments"}
              </Button>
            </div>
          )}

          <ul className="m-0 flex list-none flex-col gap-3 p-0" role="list">
            {visibleComments.map(comment => (
              <li
                key={comment.id}
                data-overview-comment={comment.id}
                className="flex min-w-0 flex-col gap-1.5 rounded-control px-2 py-1.5"
              >
                <div className="flex flex-wrap items-center gap-2 text-xs">
                  <span className="font-semibold text-foreground">
                    {comment.outgoing ? "You" : comment.author}
                  </span>
                  {comment.at && (
                    <time dateTime={comment.at} className="text-muted-foreground tabular-nums">
                      {eventTime(comment.at)}
                    </time>
                  )}
                  {comment.about && (
                    <AboutPill about={comment.about} onOpenArtifact={onOpenArtifact} />
                  )}
                </div>
                {comment.text && (
                  <div className="text-sm leading-relaxed text-secondary-foreground">
                    <MarkdownView compact frontmatter={false} content={comment.text} />
                  </div>
                )}
                {comment.tiles.length > 0 && (
                  <div className="pt-1">
                    <ArtifactThumbnailStrip tiles={comment.tiles} onInspect={openLightbox} />
                  </div>
                )}
              </li>
            ))}
          </ul>
        </section>
      )}

      <ImageLightbox
        image={lightbox?.image ?? null}
        images={lightbox?.images ?? []}
        onChange={next => setLightbox(current => (current ? { ...current, image: next } : null))}
        onClose={() => setLightbox(null)}
      />
    </div>
  );
}
