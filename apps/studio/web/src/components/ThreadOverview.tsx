import { useEffect, useMemo, useRef, useState, type SyntheticEvent } from "react";
import {
  ChevronDown,
  ChevronRight,
  ExternalLink,
  LayoutTemplate,
  Maximize2,
  MoveHorizontal,
  Play,
} from "lucide-react";
import { cn } from "cn";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { HtmlFrame } from "./HtmlFrame";
import { ImageLightbox, useStudioTheme } from "./ImageLightbox";
import { PreviewVideo } from "./PreviewVideo";
import { SettingsText } from "./SettingsText";
import { AboutPill } from "./MessageAbout";
import { milestoneDotClass } from "./MilestoneBadge";
import { MarkdownView } from "../MarkdownView";
import type { MediaTileImage } from "../media-card.mjs";
import { type MilestoneTarget, type ThreadMilestone } from "../thread-milestones.mjs";
import { shortDate } from "../reader-dates.mjs";
import { eventTime } from "../thread-timeline.mjs";
import {
  canSplitBeforeAfterPair,
  defaultBeforeAfterMode,
  deriveHumanComments,
  deriveMilestoneArtifacts,
  deriveThreadContext,
  deriveVisualAids,
  deriveWhereWereAt,
  resolveBeforeAfterMode,
  type AsBuiltGalleryAid,
  type AsBuiltScenario,
  type AsBuiltScenarioVariant,
  type BeforeAfterViewMode,
  type SingleVisualAid,
  type WhereWereAtTone,
} from "../thread-overview.mjs";
import type { ThreadDetail } from "../thread-shapes";

const ROW_CAP = 6;
const COMMENT_CAP = 6;
const RECENT_COMMENTS = 5;

function statusToneDotClass(tone: WhereWereAtTone): string {
  if (tone === "done") return "bg-success";
  if (tone === "ended") return "bg-muted-foreground/60";
  if (tone === "wait") return "bg-warning";
  return "bg-info";
}

function milestoneActionLabel(item: ThreadMilestone): string {
  if (item.kind === "change") return item.status === "done" || item.waitsForChecks ? "Open" : "Review";
  if (item.status !== "done" && item.kind === "question" && !item.key.startsWith("hold:")) return "Answer";
  return "View";
}

function SingleAidCard({
  aid,
  inspectId,
  dotClass,
  fullWidth = false,
  onInspect,
}: {
  aid: SingleVisualAid;
  inspectId: string;
  dotClass: string;
  fullWidth?: boolean;
  onInspect: (tile: MediaTileImage, group: MediaTileImage[]) => void;
}) {
  const { tile } = aid;
  const dateLabel = aid.at ? shortDate(aid.at) : "";
  return (
    <article
      data-visual-card={inspectId}
      className={cn(
        "flex min-w-0 flex-col overflow-hidden rounded-panel border border-border bg-surface-panel transition-colors hover:border-stroke-hover",
        fullWidth && "sm:col-span-2",
      )}
    >
      <header
        data-visual-card-header={inspectId}
        className="flex items-center justify-between gap-2 border-b border-border bg-surface-panel px-3 py-2"
      >
        <div className="flex min-w-0 items-center gap-1.5">
          <span className={cn("size-1.5 shrink-0 rounded-full", dotClass)} aria-hidden="true" />
          <span className="truncate text-xs font-semibold tracking-tight text-foreground">
            {aid.label}
          </span>
        </div>
        <div className="flex shrink-0 items-center gap-1.5">
          <Badge
            variant="outline"
            className="h-5 rounded-pill border-border bg-surface-subtle px-2 text-xs font-medium text-muted-foreground"
          >
            {aid.badge}
          </Badge>
          {tile.kind !== "video" && (
            <Button
              type="button"
              variant="outline"
              size="icon-sm"
              data-visual-inspect={inspectId}
              aria-label={`Inspect ${aid.label}: ${tile.name}`}
              title="Inspect full screen"
              onClick={() => onInspect(tile, [tile])}
              className="size-6 rounded-control border-border bg-surface-panel text-foreground hover:border-stroke-hover hover:bg-hover"
            >
              <Maximize2 className="size-3.5" aria-hidden="true" />
            </Button>
          )}
        </div>
      </header>
      <div
        className={cn(
          "relative aspect-16/10 overflow-hidden bg-surface-subtle",
          fullWidth && "max-h-72",
        )}
      >
        {tile.kind === "html" ? (
          <HtmlFrame
            src={tile.src}
            title={tile.name}
            className="h-full rounded-none border-0"
            onExpand={() => onInspect(tile, [tile])}
            hideExpand
            hideShowMore
          />
        ) : tile.kind === "video" ? (
          <PreviewVideo
            className="block h-full w-full bg-surface-subtle object-contain"
            src={tile.src}
            poster={tile.poster}
            controls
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
      <footer className="flex items-center justify-between gap-2 border-t border-border bg-surface-panel px-3 py-2 text-xs text-muted-foreground">
        <span className="min-w-0 truncate" title={aid.caption}>
          {aid.caption}
        </span>
        {dateLabel && <span className="shrink-0 tabular-nums">{dateLabel}</span>}
      </footer>
    </article>
  );
}

function resolveScenarioVariant(
  scenario: AsBuiltScenario,
  preferredTheme: "light" | "dark",
): AsBuiltScenarioVariant {
  if (scenario.variants?.light && scenario.variants?.dark) {
    return preferredTheme === "dark" ? scenario.variants.dark : scenario.variants.light;
  }
  return {
    id: scenario.id,
    caption: scenario.caption,
    beforeCaption: scenario.beforeCaption,
    afterCaption: scenario.afterCaption,
    hasDistinctCaptions: scenario.hasDistinctCaptions,
    before: scenario.before,
    after: scenario.after,
    tile: scenario.tile,
    at: scenario.at,
    orientation: scenario.orientation,
    theme: scenario.theme,
    headSha: null,
  };
}

function scenarioTypeBadge(kind: AsBuiltScenario["kind"]): string {
  if (kind === "before_after") return "Before/After";
  if (kind === "video") return "▶";
  return "New";
}

/** A gallery pane whose picture is an HTML page, sized as on the timeline: it loads only on screen, a long page has
 * Show more, and it has its own expand button. */
function PagePane({
  tile,
  side,
  label,
  onInspect,
}: {
  tile: MediaTileImage;
  side?: "before" | "after";
  label?: string;
  onInspect: (tile: MediaTileImage, group: MediaTileImage[]) => void;
}) {
  return (
    <div data-ba-pane={side} className="relative min-w-0 bg-surface-subtle [&_.html-frame-toggle]:p-2">
      <HtmlFrame
        key={tile.key}
        src={tile.src}
        title={tile.name}
        className="rounded-none border-0"
        onExpand={() => onInspect(tile, [tile])}
      />
      {label && (
        <span className="pointer-events-none absolute top-2 left-2 z-10 rounded-control border border-border bg-surface-panel/95 px-1.5 py-0.5 text-label font-medium text-muted-foreground shadow-xs backdrop-blur-xs">
          {label}
        </span>
      )}
    </div>
  );
}

function AsBuiltGalleryCard({
  aid,
  studioTheme,
  onInspect,
}: {
  aid: AsBuiltGalleryAid;
  studioTheme: "light" | "dark";
  onInspect: (tile: MediaTileImage, group: MediaTileImage[]) => void;
}) {
  const [userSelection, setUserSelection] = useState<{
    variantId: string;
    mode: BeforeAfterViewMode;
  } | null>(null);
  const [variantOverride, setVariantOverride] = useState<{
    scenarioId: string;
    theme: "light" | "dark";
  } | null>(null);
  const [loadedDims, setLoadedDims] = useState<Record<string, { width: number; height: number }>>({});
  const [split, setSplit] = useState(50);

  const scenarios = aid.scenarios;
  const scenariosKey = useMemo(() => scenarios.map(s => s.id).join("|"), [scenarios]);
  const [scenarioIndex, setScenarioIndex] = useState(0);

  useEffect(() => {
    setScenarioIndex(0);
    setUserSelection(null);
    setVariantOverride(null);
  }, [scenariosKey]);

  useEffect(() => {
    setVariantOverride(null);
  }, [studioTheme]);

  const safeIndex = Math.min(scenarioIndex, Math.max(0, scenarios.length - 1));
  const activeScenario = scenarios[safeIndex];
  const hasLightDarkVariants = Boolean(
    activeScenario?.variants?.light && activeScenario?.variants?.dark,
  );
  const activeVariantTheme: "light" | "dark" =
    hasLightDarkVariants && variantOverride?.scenarioId === activeScenario.id
      ? variantOverride.theme
      : studioTheme;
  const activeVariant = resolveScenarioVariant(activeScenario, activeVariantTheme);

  // Collect ONLY `kind === 'image'` tiles across the gallery for ImageLightbox stepping.
  const galleryImageTiles = useMemo(() => {
    const tiles: MediaTileImage[] = [];
    for (const scenario of scenarios) {
      const themeChoice =
        scenario.variants?.light && scenario.variants?.dark && variantOverride?.scenarioId === scenario.id
          ? variantOverride.theme
          : studioTheme;
      const variant = resolveScenarioVariant(scenario, themeChoice);
      if (scenario.kind === "before_after") {
        if (variant.before?.kind === "image") tiles.push(variant.before);
        if (variant.after?.kind === "image") tiles.push(variant.after);
      } else if (scenario.kind === "single" && variant.tile?.kind === "image") {
        tiles.push(variant.tile);
      }
    }
    return tiles;
  }, [scenarios, studioTheme, variantOverride]);

  const isActiveBranch = Boolean(aid.targetChange?.isActive);
  const isMergedChange = Boolean(aid.targetChange?.isMerged);
  const beforePaneLabel = isActiveBranch ? "Live" : "Before";
  const afterPaneLabel = isActiveBranch ? "This branch" : "After";

  const isBeforeAfter =
    activeScenario.kind === "before_after" && Boolean(activeVariant.before && activeVariant.after);
  const isPortrait = activeVariant.orientation === "portrait";
  const dateLabel = activeVariant.at ? shortDate(activeVariant.at) : "";

  const beforeTile = activeVariant.before;
  const afterTile = activeVariant.after;
  const singleTile = activeVariant.tile;

  const beforeDims =
    beforeTile?.width && beforeTile?.height
      ? { width: beforeTile.width, height: beforeTile.height }
      : beforeTile
        ? loadedDims[beforeTile.key]
        : undefined;
  const afterDims =
    afterTile?.width && afterTile?.height
      ? { width: afterTile.width, height: afterTile.height }
      : afterTile
        ? loadedDims[afterTile.key]
        : undefined;

  const canSplit = isBeforeAfter ? canSplitBeforeAfterPair(beforeDims, afterDims) : false;
  const smartDefault = isBeforeAfter ? defaultBeforeAfterMode(beforeDims, afterDims) : "side-by-side";
  const selectedMode =
    userSelection && userSelection.variantId === activeVariant.id
      ? userSelection.mode
      : smartDefault;
  const mode = isBeforeAfter
    ? resolveBeforeAfterMode(selectedMode, beforeDims, afterDims)
    : "side-by-side";

  const modeOptions: { id: BeforeAfterViewMode; label: string }[] = [
    { id: "side-by-side", label: "Side-by-side" },
    { id: "stacked", label: "Stacked" },
    ...(canSplit ? [{ id: "split" as const, label: "Split" }] : []),
  ];

  function handleImageLoad(tileKey: string, event: SyntheticEvent<HTMLImageElement>) {
    const { naturalWidth, naturalHeight } = event.currentTarget;
    if (naturalWidth <= 0 || naturalHeight <= 0) return;
    setLoadedDims(current => {
      const existing = current[tileKey];
      if (existing && existing.width === naturalWidth && existing.height === naturalHeight) {
        return current;
      }
      return { ...current, [tileKey]: { width: naturalWidth, height: naturalHeight } };
    });
  }

  const primaryInspectTile = isBeforeAfter
    ? afterTile?.kind === "image" ? afterTile : null
    : activeScenario.kind === "single" && singleTile?.kind === "image"
      ? singleTile
      : null;

  const mergedContextLabel =
    isMergedChange && aid.hasNewerActiveChangeWithoutMedia
      ? aid.targetChange?.branch || aid.targetChange?.title || null
      : null;

  return (
    <article
      data-visual-card="asbuilt"
      data-gallery-kind={activeScenario.kind}
      data-gallery-scenario-id={activeScenario.id}
      data-ba-mode={isBeforeAfter ? mode : undefined}
      data-ba-can-split={isBeforeAfter ? (canSplit ? "true" : "false") : undefined}
      data-ba-pair-id={activeVariant.id}
      data-ba-orientation={activeVariant.orientation}
      className="flex min-w-0 flex-col overflow-hidden rounded-panel border border-border bg-surface-panel transition-colors hover:border-stroke-hover sm:col-span-2"
    >
      <header
        data-visual-card-header="asbuilt"
        className="flex flex-wrap items-center justify-between gap-2 border-b border-border bg-surface-panel px-3 py-2 sm:flex-nowrap"
      >
        <div className="flex min-w-0 flex-auto items-center gap-1.5 sm:flex-1">
          <span className="size-1.5 shrink-0 rounded-full bg-success" aria-hidden="true" />
          <span className="shrink-0 text-xs font-semibold tracking-tight text-foreground">
            {aid.label}
          </span>
          {isActiveBranch && aid.targetChange?.branch && (
            <Badge
              variant="outline"
              data-gallery-branch
              title={aid.targetChange.branch}
              className="h-5 min-w-0 max-w-40 truncate rounded-pill border-border bg-surface-subtle px-2 font-mono text-label font-medium text-muted-foreground"
            >
              {aid.targetChange.branch}
            </Badge>
          )}
          {isMergedChange && (
            <Badge
              variant="outline"
              data-gallery-merged
              className="h-5 shrink-0 rounded-pill border-border bg-surface-subtle px-2 text-label font-medium text-muted-foreground"
            >
              Merged
            </Badge>
          )}
          {mergedContextLabel && (
            <Badge
              variant="outline"
              data-gallery-merged-context
              title={mergedContextLabel}
              className="h-5 min-w-0 max-w-36 truncate rounded-pill border-border bg-surface-subtle px-2 text-label font-medium text-muted-foreground"
            >
              {mergedContextLabel}
            </Badge>
          )}
        </div>

        <div className="flex shrink-0 flex-wrap items-center gap-1.5">
          {hasLightDarkVariants && (
            <div
              role="group"
              aria-label="Theme variant"
              className="inline-flex items-center gap-0.5 rounded-pill border border-border bg-surface-subtle p-0.5"
            >
              {(["light", "dark"] as const).map(variantTheme => (
                <button
                  key={variantTheme}
                  type="button"
                  data-gallery-variant={variantTheme}
                  aria-pressed={activeVariantTheme === variantTheme}
                  onClick={() =>
                    setVariantOverride({ scenarioId: activeScenario.id, theme: variantTheme })
                  }
                  className={cn(
                    "h-5 rounded-pill px-2 text-xs font-medium capitalize transition-colors",
                    activeVariantTheme === variantTheme
                      ? "bg-surface-panel text-foreground shadow-xs"
                      : "text-muted-foreground hover:text-foreground",
                  )}
                >
                  {variantTheme === "light" ? "Light" : "Dark"}
                </button>
              ))}
            </div>
          )}

          {isBeforeAfter && (
            <div
              role="group"
              aria-label="Compare before and after view"
              className="inline-flex items-center gap-0.5 rounded-pill border border-border bg-surface-subtle p-0.5"
            >
              {modeOptions.map(option => (
                <button
                  key={option.id}
                  type="button"
                  data-ba-toggle={option.id}
                  aria-pressed={mode === option.id}
                  onClick={() => setUserSelection({ variantId: activeVariant.id, mode: option.id })}
                  className={cn(
                    "h-5 rounded-pill px-2 text-xs font-medium transition-colors",
                    mode === option.id
                      ? "bg-surface-panel text-foreground shadow-xs"
                      : "text-muted-foreground hover:text-foreground",
                  )}
                >
                  {option.label}
                </button>
              ))}
            </div>
          )}

          {primaryInspectTile && (
            <Button
              type="button"
              variant="outline"
              size="icon-sm"
              data-visual-inspect="asbuilt"
              aria-label={`Inspect ${aid.label}`}
              title="Inspect full screen"
              onClick={() => onInspect(primaryInspectTile, galleryImageTiles)}
              className="size-6 rounded-control border-border bg-surface-panel text-foreground hover:border-stroke-hover hover:bg-hover"
            >
              <Maximize2 className="size-3.5" aria-hidden="true" />
            </Button>
          )}
        </div>
      </header>

      {scenarios.length > 1 && (
        <div
          role="group"
          aria-label="Gallery scenarios"
          data-gallery-scenarios
          className="flex items-center gap-1.5 overflow-x-auto border-b border-border bg-surface-subtle px-3 py-1.5"
        >
          {scenarios.map((scenario, idx) => {
            const isSelected = idx === safeIndex;
            return (
              <button
                key={scenario.id}
                type="button"
                data-gallery-scenario={scenario.id}
                aria-pressed={isSelected}
                onClick={() => {
                  setScenarioIndex(idx);
                  setUserSelection(null);
                }}
                className={cn(
                  "inline-flex shrink-0 items-center gap-1.5 rounded-pill border px-2.5 py-1 text-xs font-medium transition-colors focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-stroke-strong",
                  isSelected
                    ? "border-stroke-hover bg-surface-panel text-foreground shadow-xs"
                    : "border-transparent bg-transparent text-muted-foreground hover:bg-hover hover:text-foreground",
                )}
              >
                <span className="max-w-44 truncate" title={scenario.label}>
                  {scenario.label}
                </span>
                <span className="rounded-control bg-surface-subtle px-1 py-0.5 text-label font-medium text-muted-foreground">
                  {scenarioTypeBadge(scenario.kind)}
                </span>
              </button>
            );
          })}
        </div>
      )}

      {isBeforeAfter && beforeTile && afterTile ? (
        mode === "side-by-side" ? (
          <div
            data-ba-stage="side-by-side"
            className="grid grid-cols-1 divide-y divide-border bg-surface-subtle sm:grid-cols-2 sm:divide-x sm:divide-y-0"
          >
            {(
              [
                { side: "before", label: beforePaneLabel, tile: beforeTile },
                { side: "after", label: afterPaneLabel, tile: afterTile },
              ] as const
            ).map(pane => pane.tile.kind === "html" ? (
              <PagePane key={pane.side} {...pane} onInspect={onInspect} />
            ) : (
              <button
                key={pane.side}
                type="button"
                data-ba-pane={pane.side}
                onClick={() => onInspect(pane.tile, galleryImageTiles)}
                aria-label={`Inspect ${pane.label}: ${pane.tile.name}`}
                className={cn(
                  "group/stage relative block w-full cursor-zoom-in overflow-hidden bg-surface-subtle p-0 text-left focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-stroke-strong",
                  isPortrait ? "aspect-3/4 max-h-112" : "aspect-16/10",
                )}
              >
                <img
                  src={pane.tile.src}
                  alt={pane.tile.name}
                  width={pane.tile.width}
                  height={pane.tile.height}
                  loading="lazy"
                  onLoad={event => handleImageLoad(pane.tile.key, event)}
                  className="block h-full w-full object-contain"
                />
                <span className="pointer-events-none absolute bottom-2 left-2 z-10 rounded-control border border-border bg-surface-panel/95 px-1.5 py-0.5 text-label font-medium text-muted-foreground shadow-xs backdrop-blur-xs">
                  {pane.label}
                </span>
              </button>
            ))}
          </div>
        ) : mode === "stacked" ? (
          <div
            data-ba-stage="stacked"
            className="grid grid-cols-1 divide-y divide-border bg-surface-subtle"
          >
            {(
              [
                { side: "before", label: beforePaneLabel, tile: beforeTile },
                { side: "after", label: afterPaneLabel, tile: afterTile },
              ] as const
            ).map(pane => pane.tile.kind === "html" ? (
              <PagePane key={pane.side} {...pane} onInspect={onInspect} />
            ) : (
              <button
                key={pane.side}
                type="button"
                data-ba-pane={pane.side}
                onClick={() => onInspect(pane.tile, galleryImageTiles)}
                aria-label={`Inspect ${pane.label}: ${pane.tile.name}`}
                className="group/stage relative flex min-h-20 max-h-80 w-full cursor-zoom-in items-center justify-center overflow-hidden bg-surface-subtle p-0 text-left focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-stroke-strong"
              >
                <img
                  src={pane.tile.src}
                  alt={pane.tile.name}
                  width={pane.tile.width}
                  height={pane.tile.height}
                  loading="lazy"
                  onLoad={event => handleImageLoad(pane.tile.key, event)}
                  className="block h-auto max-h-80 w-full object-contain"
                />
                <span className="pointer-events-none absolute bottom-2 left-2 z-10 rounded-control border border-border bg-surface-panel/95 px-1.5 py-0.5 text-label font-medium text-muted-foreground shadow-xs backdrop-blur-xs">
                  {pane.label}
                </span>
              </button>
            ))}
          </div>
        ) : (
          <div
            data-ba-stage="split"
            className={cn(
              "relative overflow-hidden bg-surface-subtle select-none",
              isPortrait ? "aspect-4/3 max-h-112" : "aspect-16/10",
            )}
          >
            <img
              src={afterTile.src}
              alt={afterTile.name}
              width={afterTile.width}
              height={afterTile.height}
              loading="lazy"
              onLoad={event => handleImageLoad(afterTile.key, event)}
              className="absolute inset-0 block h-full w-full object-contain"
            />

            <div
              data-ba-split-before
              className="absolute inset-0 overflow-hidden bg-surface-subtle"
              style={{ clipPath: `inset(0 ${100 - split}% 0 0)` }}
            >
              <img
                src={beforeTile.src}
                alt={beforeTile.name}
                width={beforeTile.width}
                height={beforeTile.height}
                loading="lazy"
                onLoad={event => handleImageLoad(beforeTile.key, event)}
                className="block h-full w-full object-contain"
              />
            </div>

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

            <span className="pointer-events-none absolute bottom-2.5 left-2.5 z-10 rounded-control border border-border bg-surface-panel px-1.5 py-0.5 text-label font-medium text-muted-foreground">
              {beforePaneLabel}
            </span>
            <span className="pointer-events-none absolute right-2.5 bottom-2.5 z-10 rounded-control border border-border bg-surface-panel px-1.5 py-0.5 text-label font-medium text-muted-foreground">
              {afterPaneLabel}
            </span>
          </div>
        )
      ) : activeScenario.kind === "video" && singleTile ? (
        <div
          data-gallery-stage="video"
          className="relative aspect-16/10 max-h-112 overflow-hidden bg-surface-subtle"
        >
          <PreviewVideo
            className="block h-full w-full bg-surface-subtle object-contain"
            src={singleTile.src}
            poster={singleTile.poster}
            controls
            aria-label={singleTile.name}
          />
          <span className="pointer-events-none absolute top-2 left-2 z-10 rounded-control border border-border bg-surface-panel/95 px-1.5 py-0.5 text-label font-medium text-muted-foreground shadow-xs backdrop-blur-xs">
            Walkthrough
          </span>
        </div>
      ) : singleTile?.kind === "html" ? (
        <PagePane tile={singleTile} label={isActiveBranch ? "This branch" : undefined} onInspect={onInspect} />
      ) : singleTile ? (
        <div
          data-gallery-stage="single"
          className={cn(
            "relative overflow-hidden bg-surface-subtle",
            isPortrait ? "aspect-3/4 max-h-112" : "aspect-16/10 max-h-112",
          )}
        >
          <button
            type="button"
            onClick={() => onInspect(singleTile, galleryImageTiles)}
            aria-label={`Inspect ${aid.label}: ${singleTile.name}`}
            className="group/stage block h-full w-full cursor-zoom-in p-0 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-stroke-strong"
          >
            <img
              src={singleTile.src}
              alt={singleTile.name}
              width={singleTile.width}
              height={singleTile.height}
              loading="lazy"
              className="block h-full w-full object-contain"
            />
          </button>
          {isActiveBranch && (
            <span className="pointer-events-none absolute bottom-2 left-2 z-10 rounded-control border border-border bg-surface-panel/95 px-1.5 py-0.5 text-label font-medium text-muted-foreground shadow-xs backdrop-blur-xs">
              This branch
            </span>
          )}
        </div>
      ) : null}

      <footer className="flex flex-wrap items-center justify-between gap-2 border-t border-border bg-surface-panel px-3 py-2 text-xs text-muted-foreground">
        {isBeforeAfter && activeVariant.hasDistinctCaptions ? (
          <div data-gallery-dual-caption className="flex min-w-0 flex-1 flex-col gap-0.5">
            <span className="truncate" title={activeVariant.beforeCaption ?? undefined}>
              <span className="font-medium text-secondary-foreground">{beforePaneLabel}:</span>{" "}
              {activeVariant.beforeCaption}
            </span>
            <span className="truncate" title={activeVariant.afterCaption ?? undefined}>
              <span className="font-medium text-secondary-foreground">{afterPaneLabel}:</span>{" "}
              {activeVariant.afterCaption}
            </span>
          </div>
        ) : (
          <span className="min-w-0 flex-1 truncate" title={activeVariant.caption}>
            {activeVariant.caption}
          </span>
        )}
        <div className="flex shrink-0 flex-wrap items-center gap-2">
          {aid.isStale && aid.capturedAtSha && (
            <span
              data-gallery-stale
              className="text-label text-muted-foreground tabular-nums"
              title={`Captured at ${aid.capturedAtSha}; branch head is ${aid.branchHeadSha ?? "newer"}`}
            >
              Captured at {aid.capturedAtSha.slice(0, 7)} · newer commits pushed
            </span>
          )}
          {aid.earlierMediaCount > 0 && (
            <span data-gallery-earlier className="text-label text-muted-foreground tabular-nums">
              {aid.earlierMediaCount} earlier {aid.earlierMediaCount === 1 ? "capture" : "captures"}
            </span>
          )}
          {dateLabel && <span className="tabular-nums">{dateLabel}</span>}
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
  const viewerTiles = tiles.filter(tile => tile.kind !== "html");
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
        const isVideo = tile.kind === "video";
        return (
          <button
            key={tile.key}
            type="button"
            data-artifact-thumb={tile.key}
            onClick={event => {
              event.currentTarget.focus(); // Safari doesn't focus a clicked button, and closing the viewer returns here.
              onInspect(tile, viewerTiles);
            }}
            aria-label={isVideo ? `Play video: ${tile.name}` : `Inspect ${tile.name}`}
            className={cn(
              "group/thumb flex max-w-28 flex-col overflow-hidden rounded-control border border-border bg-surface-subtle p-0 text-left transition-colors hover:border-stroke-hover focus-visible:outline-2! focus-visible:outline-offset-2 focus-visible:outline-stroke-strong!",
              isVideo ? "cursor-pointer" : "cursor-zoom-in",
            )}
          >
            {isVideo ? (
              <span className="relative block">
                <PreviewVideo
                  className="pointer-events-none block h-16 w-28 object-cover"
                  src={tile.src}
                  poster={tile.poster}
                  muted
                  tabIndex={-1}
                  aria-hidden="true"
                />
                <span className="absolute inset-0 flex items-center justify-center" aria-hidden="true">
                  <span className="flex size-7 items-center justify-center rounded-full border border-border bg-surface-panel text-foreground shadow-xs">
                    <Play className="size-3.5 fill-current" />
                  </span>
                </span>
              </span>
            ) : (
              <img
                src={tile.src}
                alt={tile.name}
                width={tile.width}
                height={tile.height}
                loading="lazy"
                className="block h-16 w-28 object-cover"
              />
            )}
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
  const theme = useStudioTheme() === "dark" ? "dark" : "light";
  const context = useMemo(() => deriveThreadContext(thread, projects), [thread, projects]);
  const whereWereAt = useMemo(() => deriveWhereWereAt(thread, milestones), [thread, milestones]);
  const visualAids = useMemo(() => deriveVisualAids(thread, { theme }), [thread, theme]);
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
  const hasFullWidthAsBuilt = Boolean(visualAids.asBuilt);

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
    const actionLabel = milestoneActionLabel(item);
    const rowBody = (
      <>
        <span
          className={cn("mt-2 size-1.5 shrink-0 rounded-full", milestoneDotClass(item.status))}
          aria-hidden="true"
        />
        <span className="mt-0.5 shrink-0 rounded-control border border-border bg-surface-subtle px-1.5 py-0.5 text-label font-medium text-muted-foreground">
          {item.stageLabel}
        </span>
        <span className="grid min-w-0 flex-1 gap-0.5">
          <span
            className={cn(
              "min-w-0 text-sm leading-snug font-medium break-words",
              isDone ? "text-secondary-foreground group-hover/row:text-foreground" : "text-foreground",
            )}
          >
            {item.title}
          </span>
          {item.meta && (
            <span className="text-xs text-muted-foreground">{item.meta}</span>
          )}
        </span>
      </>
    );
    const rowClass =
      "group/row flex w-full min-w-0 items-start gap-2.5 rounded-control px-2 py-2.5 text-left transition-colors hover:bg-hover focus-visible:bg-hover focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-stroke-strong";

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
            <span className="mt-0.5 inline-flex shrink-0 items-center gap-1 rounded-control border border-border bg-surface-panel px-2 py-0.5 text-xs font-medium text-secondary-foreground transition-colors group-hover/row:border-stroke-hover group-hover/row:text-foreground">
              <span>{actionLabel}</span>
            </span>
          </a>
        ) : changeHref && hasArtifacts ? (
          <div className="group/row flex w-full min-w-0 flex-wrap items-start gap-1 rounded-control transition-colors hover:bg-hover sm:flex-nowrap">
            <button
              type="button"
              data-overview-milestone={item.kind}
              data-overview-milestone-key={item.key}
              data-overview-group={isDone ? "done" : "remaining"}
              aria-expanded={isExpanded}
              onClick={() => toggleMilestone(item.key)}
              className="flex min-w-0 flex-1 items-start gap-2.5 rounded-control px-2 py-2.5 text-left focus-visible:bg-hover focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-stroke-strong"
            >
              {rowBody}
              <span className="mt-0.5 inline-flex shrink-0 items-center gap-1 rounded-control border border-border bg-surface-panel px-2 py-0.5 text-xs font-medium text-muted-foreground transition-colors group-hover/row:border-stroke-hover group-hover/row:text-foreground">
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
              className="mt-2.5 mr-2 inline-flex shrink-0 items-center gap-1 rounded-control border border-border bg-surface-panel px-2 py-0.5 text-xs font-medium text-secondary-foreground no-underline transition-colors hover:border-stroke-hover hover:text-foreground focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-stroke-strong"
            >
              <span>{actionLabel}</span>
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
            <span className="mt-0.5 inline-flex shrink-0 items-center gap-1 rounded-control border border-border bg-surface-panel px-2 py-0.5 text-xs font-medium text-muted-foreground transition-colors group-hover/row:border-stroke-hover group-hover/row:text-foreground">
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
                <span>{actionLabel}</span>
              )}
            </span>
          </button>
        )}

        {isExpanded && (
          <div
            data-milestone-drawer={item.key}
            className="mt-1 mb-2.5 ml-4 flex flex-col gap-2.5 border-l border-border py-1.5 pl-3"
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
                  <span>{actionLabel}</span>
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
    <div data-thread-overview className="flex flex-col gap-6 pt-1 pb-6">
      {/* 1. Context (omits duplicate H1 summary; project chip and metadata live in header Row 2) */}
      {context.summary && (
        <section aria-label="Context" data-overview-section="context" className="min-w-0 max-w-prose">
          <MarkdownView compact frontmatter={false} omitTitle={thread.title} content={context.summary} />
        </section>
      )}

      {/* 2. Where we're at (crisp status banner + visual cards with header chrome) */}
      <section aria-label="Where we’re at" data-overview-section="where-were-at" className="flex flex-col gap-3">
        <div className="flex items-center gap-2.5 rounded-panel border border-border bg-surface-subtle px-3.5 py-2.5">
          <span
            className={cn("size-1.5 shrink-0 rounded-full", statusToneDotClass(whereWereAt.tone))}
            aria-hidden="true"
          />
          <p data-overview-status className="m-0 text-sm leading-snug font-medium text-foreground">
            <SettingsText text={whereWereAt.sentence} />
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
                fullWidth={hasFullWidthAsBuilt}
                onInspect={openLightbox}
              />
            )}
            {visualAids.asBuilt && (
              <AsBuiltGalleryCard
                aid={visualAids.asBuilt}
                studioTheme={theme}
                onInspect={openLightbox}
              />
            )}
          </div>
        )}
      </section>

      {/* 3. Full-width stacked Needs attention -> Completed (Needs attention collapses when empty) */}
      {milestones.length > 0 && (
        <section
          aria-label="Milestones"
          data-overview-section="milestones"
          className="flex flex-col gap-6"
        >
          {remaining.length > 0 && (
            <div data-overview-column="remaining" className="min-w-0">
              <div className="mb-2 flex items-center justify-between px-1">
                <h2 className="m-0 text-label font-semibold tracking-wide text-muted-foreground uppercase">
                  Needs attention
                </h2>
                <span className="text-xs font-medium text-muted-foreground tabular-nums">
                  {remaining.length}
                </span>
              </div>
              <ul
                className="m-0 flex list-none flex-col divide-y divide-border border-y border-border p-0"
                role="list"
              >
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
                  className="mt-1.5 h-7 px-2 text-xs text-muted-foreground hover:text-foreground"
                >
                  {showAllRemaining ? "Show fewer" : `+${remaining.length - ROW_CAP} more`}
                </Button>
              )}
            </div>
          )}

          {done.length > 0 && (
            <div data-overview-column="done" className="min-w-0">
              <div className="mb-2 flex items-center justify-between px-1">
                <h2 className="m-0 text-label font-semibold tracking-wide text-muted-foreground uppercase">
                  Completed
                </h2>
                <span className="text-xs font-medium text-muted-foreground tabular-nums">
                  {done.length}
                </span>
              </div>
              <ul
                className="m-0 flex list-none flex-col divide-y divide-border border-y border-border p-0"
                role="list"
              >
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
                  className="mt-1.5 h-7 px-2 text-xs text-muted-foreground hover:text-foreground"
                >
                  {showAllDone ? "Show fewer" : `+${done.length - ROW_CAP} more`}
                </Button>
              )}
            </div>
          )}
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
