import { useEffect, useMemo, useRef, useState } from 'react';
import { ChevronsUpDown } from 'lucide-react';
import type { ReleaseChange } from './release-changes';

type DiffFile = NonNullable<ReleaseChange['files']>[number];
import { Button } from './components/ui/button';
import { Popover, PopoverContent, PopoverTrigger } from './components/ui/popover';
import { useVirtualWindow } from './hooks/useVirtualWindow';

const DIFF_VIRTUAL_THRESHOLD = 300;
const DIFF_LINE_HEIGHT = 20;

/** A diff line's colour: added, removed, a hunk header, or plain context. */
function lineClass(line: string) {
  if (line.startsWith('+') && !line.startsWith('+++')) return 'bg-success/10 text-success';
  if (line.startsWith('-') && !line.startsWith('---')) return 'bg-destructive/10 text-destructive';
  if (line.startsWith('@@')) return 'text-muted-foreground';
  return undefined;
}

/** What Studio writes in place of a file's diff that is too large to show in a review. */
const TOO_LARGE = 'Diff too large to show here. Read this file in your Git client.';

function isTooLarge(shown: string | undefined) {
  return !!shown && shown.split('\n').some(line => line === TOO_LARGE) && !shown.includes('\n@@');
}

function resolveFilePatch(item: DiffFile, filesCount: number, patches: string[], fullDiff?: string) {
  const matched = patches.find(
    patch =>
      patch.startsWith(`diff --git a/${item.path} b/${item.path}\n`) ||
      patch.includes(`\n+++ b/${item.path}\n`) ||
      patch.includes(`\n--- a/${item.path}\n`),
  );
  return item.patch ?? matched ?? (filesCount === 1 ? fullDiff : undefined);
}

function VirtualDiffPre({ text, ariaLabel, resetKey }: { text: string; ariaLabel: string; resetKey: string }) {
  const rawLines = useMemo(() => text.split('\n'), [text]);
  const preRef = useRef<HTMLPreElement | null>(null);
  const diffWindow = useVirtualWindow({
    count: rawLines.length,
    threshold: DIFF_VIRTUAL_THRESHOLD,
    estimateRowHeight: DIFF_LINE_HEIGHT,
    overscan: 30,
    containerRef: preRef,
    resetKey,
  });
  return (
    <pre
      ref={preRef}
      className="m-0 overflow-x-auto overflow-y-clip py-3 font-mono text-xs leading-relaxed [tab-size:4]"
      tabIndex={0}
      aria-label={ariaLabel}
    >
      <code className="block w-max min-w-full">
        {diffWindow.topPad > 0 && <span aria-hidden="true" className="block" style={{ height: diffWindow.topPad }} />}
        {rawLines.slice(diffWindow.start, diffWindow.end).map((line, offset) => {
          const index = diffWindow.start + offset;
          return (
            <span key={index} data-virtual-index={index} className={`block min-h-lh px-4 whitespace-pre ${lineClass(line) ?? ''}`}>
              {line}{'\n'}
            </span>
          );
        })}
        {diffWindow.bottomPad > 0 && <span aria-hidden="true" className="block" style={{ height: diffWindow.bottomPad }} />}
      </code>
    </pre>
  );
}

function DiffFileSection({ item, patch }: { item: DiffFile; patch: string | undefined }) {
  // A section that holds only the too-large note reads as a sentence, not as code.
  const tooLarge = isTooLarge(patch);
  const text = tooLarge ? undefined : patch;
  return (
    <section data-diff-file={item.path} className="min-w-0 border-t first:border-t-0">
      <h3 className="sticky top-0 z-10 m-0 flex items-baseline justify-between gap-2.5 border-b bg-surface-panel/95 px-4 py-2.5 text-xs font-medium backdrop-blur-xs">
        <span className="min-w-0 wrap-anywhere">{item.path}</span>
        <span className="shrink-0 font-normal text-muted-foreground tabular-nums">+{item.additions} −{item.deletions}</span>
      </h3>
      {text ? (
        <VirtualDiffPre text={text} ariaLabel={`Diff for ${item.path}`} resetKey={`${item.path}:${text.length}`} />
      ) : (
        <p className="m-0 p-4 text-sm text-muted-foreground">{tooLarge ? TOO_LARGE : 'No text diff is available for this file.'}</p>
      )}
    </section>
  );
}

/** A change's files beside a continuous scroll of every file's diff; in a narrow panel one row names the active file and opens the list. */
export function ReleaseDiff({ change, file, onFile }: { change: Pick<ReleaseChange, 'files' | 'diff'>; file: string | null; onFile: (path: string) => void }) {
  const files = change.files ?? [];
  const filesKey = files.map(item => item.path).join('\0');
  const patches = useMemo(() => change.diff?.split(/(?=^diff --git )/m) ?? [], [change.diff]);
  const resolvePath = (candidate: string | null) => files.find(item => item.path === candidate)?.path ?? files[0]?.path ?? null;

  const [activePath, setActivePath] = useState<string | null>(() => resolvePath(file));
  const [picking, setPicking] = useState(false);

  const scrollRef = useRef<HTMLDivElement | null>(null);
  const sidebarNavRef = useRef<HTMLElement | null>(null);
  const suppressSpyRef = useRef(false);
  const suppressFrameRef = useRef(0);
  const pendingJumpRef = useRef<string | null>(
    file && files.some(item => item.path === file) && file !== files[0]?.path ? file : null,
  );
  const lastSelectedByClickRef = useRef<string | null>(null);

  const scrollToFile = (targetPath: string) => {
    const scroller = scrollRef.current;
    if (!scroller || scroller.clientHeight === 0) {
      pendingJumpRef.current = targetPath;
      return;
    }
    const section = scroller.querySelector<HTMLElement>(`:scope > section[data-diff-file="${CSS.escape(targetPath)}"]`);
    if (!section) return;
    pendingJumpRef.current = null;
    const targetTop = Math.max(
      0,
      section.getBoundingClientRect().top - scroller.getBoundingClientRect().top + scroller.scrollTop,
    );
    suppressSpyRef.current = true;
    if (suppressFrameRef.current) window.cancelAnimationFrame(suppressFrameRef.current);
    scroller.scrollTop = targetTop;
    suppressFrameRef.current = window.requestAnimationFrame(() => {
      suppressFrameRef.current = window.requestAnimationFrame(() => {
        suppressFrameRef.current = 0;
        suppressSpyRef.current = false;
      });
    });
  };

  useEffect(() => {
    const nextPath = resolvePath(file);
    setActivePath(nextPath);
    if (!nextPath) return;
    if (lastSelectedByClickRef.current === nextPath) {
      lastSelectedByClickRef.current = null;
      return;
    }
    if (file && files.some(item => item.path === file)) {
      scrollToFile(file);
    } else if (scrollRef.current) {
      scrollRef.current.scrollTop = 0;
    }
  }, [file, filesKey]);

  useEffect(() => {
    const scroller = scrollRef.current;
    if (!scroller || files.length === 0) return;
    let frame = 0;
    const updateSpy = () => {
      frame = 0;
      if (suppressSpyRef.current || scroller.clientHeight === 0) return;
      const sections = scroller.querySelectorAll<HTMLElement>(':scope > section[data-diff-file]');
      if (sections.length === 0) return;
      if (
        scroller.scrollHeight > scroller.clientHeight &&
        scroller.scrollTop + scroller.clientHeight >= scroller.scrollHeight - 2
      ) {
        const last = sections[sections.length - 1].dataset.diffFile ?? null;
        if (last) setActivePath(prev => (prev === last ? prev : last));
        return;
      }
      const scrollerTop = scroller.getBoundingClientRect().top;
      const threshold = scrollerTop + 8;
      let current: string | null = null;
      for (const section of sections) {
        if (section.getBoundingClientRect().top <= threshold) {
          current = section.dataset.diffFile ?? null;
        } else {
          break;
        }
      }
      if (!current) {
        current = sections[0].dataset.diffFile ?? null;
      }
      if (current) {
        setActivePath(prev => (prev === current ? prev : current));
      }
    };
    const onScroll = () => {
      if (suppressSpyRef.current) return;
      if (!frame) frame = window.requestAnimationFrame(updateSpy);
    };
    const observer =
      typeof ResizeObserver !== 'undefined'
        ? new ResizeObserver(() => {
            if (pendingJumpRef.current && scroller.clientHeight > 0) {
              scrollToFile(pendingJumpRef.current);
            }
          })
        : null;
    observer?.observe(scroller);
    scroller.addEventListener('scroll', onScroll, { passive: true });
    return () => {
      if (frame) window.cancelAnimationFrame(frame);
      if (suppressFrameRef.current) {
        window.cancelAnimationFrame(suppressFrameRef.current);
        suppressFrameRef.current = 0;
      }
      scroller.removeEventListener('scroll', onScroll);
      observer?.disconnect();
    };
  }, [filesKey]);

  useEffect(() => {
    if (!activePath) return;
    const nav = sidebarNavRef.current;
    if (!nav || nav.clientHeight === 0 || nav.scrollHeight <= nav.clientHeight) return;
    const btn = nav.querySelector<HTMLElement>(`button[data-diff-nav-file="${CSS.escape(activePath)}"]`);
    if (!btn) return;
    const navRect = nav.getBoundingClientRect();
    const btnRect = btn.getBoundingClientRect();
    if (btnRect.top < navRect.top) {
      nav.scrollTop -= navRect.top - btnRect.top;
    } else if (btnRect.bottom > navRect.bottom) {
      nav.scrollTop += btnRect.bottom - navRect.bottom;
    }
  }, [activePath]);

  const selectFile = (path: string) => {
    setPicking(false);
    lastSelectedByClickRef.current = path;
    setActivePath(path);
    scrollToFile(path);
    onFile(path);
  };

  const activeFile = files.find(item => item.path === activePath) ?? files[0];
  const picker = files.length > 1 && activeFile;
  const rows = files.map(item => (
    <Button
      key={item.path}
      variant="ghost"
      size="sm"
      data-diff-nav-file={item.path}
      aria-pressed={item.path === activeFile?.path}
      onClick={() => selectFile(item.path)}
      className="h-auto w-full justify-between gap-2.5 py-1.5 font-normal aria-pressed:bg-secondary"
    >
      <span className="min-w-0 truncate" title={item.path}>{item.path}</span>
      <span className="shrink-0 text-muted-foreground tabular-nums">+{item.additions} −{item.deletions}</span>
    </Button>
  ));
  const folder = picker ? picker.path.slice(0, picker.path.lastIndexOf('/') + 1) : '';
  const position = picker ? `${files.indexOf(picker) + 1} of ${files.length}` : '';

  const fallbackTooLarge = files.length === 0 && isTooLarge(change.diff);
  const fallbackText = files.length === 0 && !fallbackTooLarge ? change.diff : undefined;

  return (
    <div className="@container/diff min-w-0">
      {picker && (
        <Popover open={picking} onOpenChange={setPicking}>
          <PopoverTrigger
            aria-label={`Changed files: ${picker.path}, ${position}`}
            render={<Button variant="outline" size="sm" className="mb-2 h-auto w-full justify-between gap-2.5 py-1.5 font-normal @3xl/diff:hidden" />}
          >
            <span className="flex min-w-0 items-baseline gap-1.5" title={picker.path}>
              <span className="max-w-full shrink-0 text-left font-medium whitespace-normal wrap-anywhere">{picker.path.slice(folder.length)}</span>
              <span className="min-w-0 truncate text-muted-foreground">{folder}</span>
            </span>
            <span className="flex shrink-0 items-center gap-2.5 text-muted-foreground tabular-nums">
              +{picker.additions} −{picker.deletions}
              <span>{position}</span>
              <ChevronsUpDown size={14} aria-hidden="true" />
            </span>
          </PopoverTrigger>
          <PopoverContent align="start" className="max-h-(--available-height) w-(--anchor-width) p-0">
            <nav aria-label="Changed files" className="grid max-h-96 min-h-0 content-start gap-0.5 overflow-auto p-2 [&>*]:min-w-0">{rows}</nav>
          </PopoverContent>
        </Popover>
      )}
      <section aria-label="Changed files" className={`grid min-w-0 overflow-hidden rounded-lg border ${files.length ? '@3xl/diff:grid-cols-[minmax(--spacing(40),24%)_minmax(0,1fr)]' : ''}`}>
        {files.length > 0 && (
          <nav
            ref={sidebarNavRef}
            aria-label="Changed files"
            className={`grid content-start gap-0.5 overflow-auto border-b p-2 [&>*]:min-w-0 @max-3xl/diff:max-h-40 @3xl/diff:max-h-136 @3xl/diff:border-r @3xl/diff:border-b-0 ${picker ? '@max-3xl/diff:hidden' : ''}`}
          >
            {rows}
          </nav>
        )}
        <div ref={scrollRef} data-diff-scroller="" className="max-h-136 min-w-0 overflow-y-auto [overflow-anchor:none]">
          {files.length > 0 ? (
            files.map(item => (
              <DiffFileSection
                key={item.path}
                item={item}
                patch={resolveFilePatch(item, files.length, patches, change.diff)}
              />
            ))
          ) : fallbackText ? (
            <VirtualDiffPre text={fallbackText} ariaLabel="Source diff" resetKey={`raw:${fallbackText.length}`} />
          ) : (
            <p className="m-0 p-4 text-sm text-muted-foreground">{fallbackTooLarge ? TOO_LARGE : 'No file diff is available for this revision.'}</p>
          )}
        </div>
      </section>
    </div>
  );
}
