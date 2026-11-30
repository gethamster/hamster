import { useMemo } from 'react';
import type { ReleaseChange } from './release-changes';
import { Button } from './components/ui/button';

/** A diff line's colour: added, removed, a hunk header, or plain context. */
function lineClass(line: string) {
  if (line.startsWith('+') && !line.startsWith('+++')) return 'bg-success/10 text-success';
  if (line.startsWith('-') && !line.startsWith('---')) return 'bg-destructive/10 text-destructive';
  if (line.startsWith('@@')) return 'text-muted-foreground';
  return undefined;
}

/** A change's files beside the selected file's diff; in a narrow panel the file list sits above the diff. */
export function ReleaseDiff({ change, file, onFile }: { change: Pick<ReleaseChange, 'files' | 'diff'>; file: string | null; onFile: (path: string) => void }) {
  const files = change.files ?? [];
  const selected = files.find(item => item.path === file) ?? files[0];
  const patches = useMemo(() => change.diff?.split(/(?=^diff --git )/m) ?? [], [change.diff]);
  const selectedPatch = selected ? patches.find(patch => patch.startsWith(`diff --git a/${selected.path} b/${selected.path}\n`) || patch.includes(`\n+++ b/${selected.path}\n`) || patch.includes(`\n--- a/${selected.path}\n`)) : undefined;
  const text = selected ? selected.patch ?? selectedPatch ?? (files.length === 1 ? change.diff : undefined) : change.diff;
  const lines = useMemo(() => text?.split('\n').map((line, index) => <span key={index} className={`block min-h-lh px-4 whitespace-pre ${lineClass(line) ?? ''}`}>{line}{'\n'}</span>), [text]);
  return <div className="@container/diff min-w-0"><section aria-label="Changed files" className={`grid min-w-0 overflow-hidden rounded-lg border ${files.length ? '@3xl/diff:grid-cols-[minmax(--spacing(40),24%)_minmax(0,1fr)]' : ''}`}>
    {files.length > 0 && <nav aria-label="Changed files" className="grid content-start gap-0.5 overflow-auto border-b p-2 [&>*]:min-w-0 @max-3xl/diff:max-h-40 @3xl/diff:max-h-136 @3xl/diff:border-r @3xl/diff:border-b-0">
      {files.map(item => <Button key={item.path} variant="ghost" size="sm" aria-pressed={item.path === selected?.path} onClick={() => onFile(item.path)}
        className="h-auto w-full justify-between gap-2.5 py-1.5 font-normal aria-pressed:bg-secondary">
        <span className="min-w-0 truncate" title={item.path}>{item.path}</span><span className="shrink-0 text-muted-foreground tabular-nums">+{item.additions} −{item.deletions}</span>
      </Button>)}
    </nav>}
    <div className="min-w-0">
      {selected && <h3 className="m-0 border-b px-4 py-2.5 text-xs font-medium wrap-anywhere">{selected.path}</h3>}
      {text ? <pre className="m-0 max-h-136 overflow-auto py-3 font-mono text-xs leading-relaxed [tab-size:4]" tabIndex={0} aria-label={selected ? `Diff for ${selected.path}` : 'Source diff'}><code className="block w-max min-w-full">{lines}</code></pre>
        : <p className="m-0 p-4 text-sm text-muted-foreground">{selected ? 'No text diff is available for this file.' : 'No file diff is available for this revision.'}</p>}
    </div>
  </section></div>;
}
