import { useEffect, useMemo, useRef, useState } from 'react';
import { ChevronsUpDown } from 'lucide-react';
import type { ReleaseChange } from './release-changes';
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

/** A change's files beside the selected file's diff; in a narrow panel one row names the selected file and opens the list. */
export function ReleaseDiff({ change, file, onFile }: { change: Pick<ReleaseChange, 'files' | 'diff'>; file: string | null; onFile: (path: string) => void }) {
  const files = change.files ?? [];
  const selected = files.find(item => item.path === file) ?? files[0];
  const patches = useMemo(() => change.diff?.split(/(?=^diff --git )/m) ?? [], [change.diff]);
  const selectedPatch = selected ? patches.find(patch => patch.startsWith(`diff --git a/${selected.path} b/${selected.path}\n`) || patch.includes(`\n+++ b/${selected.path}\n`) || patch.includes(`\n--- a/${selected.path}\n`)) : undefined;
  const shown = selected ? selected.patch ?? selectedPatch ?? (files.length === 1 ? change.diff : undefined) : change.diff;
  // A section that holds only the too-large note reads as a sentence, not as code.
  const tooLarge = !!shown && shown.split('\n').some(line => line === TOO_LARGE) && !shown.includes('\n@@');
  const text = tooLarge ? undefined : shown;
  const rawLines = useMemo(() => (text ? text.split('\n') : []), [text]);
  const preRef = useRef<HTMLPreElement | null>(null);
  useEffect(() => { if (preRef.current) preRef.current.scrollTop = 0; }, [selected?.path, text]);
  const diffWindow = useVirtualWindow({
    count: rawLines.length,
    threshold: DIFF_VIRTUAL_THRESHOLD,
    estimateRowHeight: DIFF_LINE_HEIGHT,
    overscan: 30,
    containerRef: preRef,
    resetKey: selected?.path ?? null,
  });
  const [picking, setPicking] = useState(false);
  const picker = files.length > 1 && selected;
  const rows = files.map(item => <Button key={item.path} variant="ghost" size="sm" aria-pressed={item.path === selected?.path} onClick={() => { setPicking(false); onFile(item.path); }}
    className="h-auto w-full justify-between gap-2.5 py-1.5 font-normal aria-pressed:bg-secondary">
    <span className="min-w-0 truncate" title={item.path}>{item.path}</span><span className="shrink-0 text-muted-foreground tabular-nums">+{item.additions} −{item.deletions}</span>
  </Button>);
  const folder = picker ? picker.path.slice(0, picker.path.lastIndexOf('/') + 1) : '';
  const position = picker ? `${files.indexOf(picker) + 1} of ${files.length}` : '';
  return <div className="@container/diff min-w-0">
    {picker && <Popover open={picking} onOpenChange={setPicking}>
      <PopoverTrigger aria-label={`Changed files: ${picker.path}, ${position}`} render={<Button variant="outline" size="sm" className="mb-2 h-auto w-full justify-between gap-2.5 py-1.5 font-normal @3xl/diff:hidden" />}>
        <span className="flex min-w-0 items-baseline gap-1.5" title={picker.path}><span className="max-w-full shrink-0 text-left font-medium whitespace-normal wrap-anywhere">{picker.path.slice(folder.length)}</span><span className="min-w-0 truncate text-muted-foreground">{folder}</span></span>
        <span className="flex shrink-0 items-center gap-2.5 text-muted-foreground tabular-nums">+{picker.additions} −{picker.deletions}<span>{position}</span><ChevronsUpDown size={14} aria-hidden="true" /></span>
      </PopoverTrigger>
      <PopoverContent align="start" className="max-h-(--available-height) w-(--anchor-width) p-0">
        <nav aria-label="Changed files" className="grid max-h-96 min-h-0 content-start gap-0.5 overflow-auto p-2 [&>*]:min-w-0">{rows}</nav>
      </PopoverContent>
    </Popover>}
    <section aria-label="Changed files" className={`grid min-w-0 overflow-hidden rounded-lg border ${files.length ? '@3xl/diff:grid-cols-[minmax(--spacing(40),24%)_minmax(0,1fr)]' : ''}`}>
    {files.length > 0 && <nav aria-label="Changed files" className={`grid content-start gap-0.5 overflow-auto border-b p-2 [&>*]:min-w-0 @max-3xl/diff:max-h-40 @3xl/diff:max-h-136 @3xl/diff:border-r @3xl/diff:border-b-0 ${picker ? '@max-3xl/diff:hidden' : ''}`}>{rows}</nav>}
    <div className="min-w-0">
      {selected && <h3 className={`m-0 border-b px-4 py-2.5 text-xs font-medium wrap-anywhere ${picker ? '@max-3xl/diff:hidden' : ''}`}>{selected.path}</h3>}
      {text ? <pre ref={preRef} className="m-0 max-h-136 overflow-auto [overflow-anchor:none] py-3 font-mono text-xs leading-relaxed [tab-size:4]" tabIndex={0} aria-label={selected ? `Diff for ${selected.path}` : 'Source diff'}><code className="block w-max min-w-full">
        {diffWindow.topPad > 0 && <span aria-hidden="true" className="block" style={{ height: diffWindow.topPad }} />}
        {rawLines.slice(diffWindow.start, diffWindow.end).map((line, offset) => {
          const index = diffWindow.start + offset;
          return <span key={index} data-virtual-index={index} className={`block min-h-lh px-4 whitespace-pre ${lineClass(line) ?? ''}`}>{line}{'\n'}</span>;
        })}
        {diffWindow.bottomPad > 0 && <span aria-hidden="true" className="block" style={{ height: diffWindow.bottomPad }} />}
      </code></pre>
        : <p className="m-0 p-4 text-sm text-muted-foreground">{tooLarge ? TOO_LARGE : selected ? 'No text diff is available for this file.' : 'No file diff is available for this revision.'}</p>}
    </div>
  </section></div>;
}
