import { useMemo } from 'react';
import type { ReleaseChange } from './release-changes';
import { Button } from './components/ui/button';

export function ReleaseDiff({ change, file, onFile }: { change: Pick<ReleaseChange, 'files' | 'diff'>; file: string | null; onFile: (path: string) => void }) {
  const files = change.files ?? [];
  const selected = files.find(item => item.path === file) ?? files[0];
  const patches = useMemo(() => change.diff?.split(/(?=^diff --git )/m) ?? [], [change.diff]);
  const selectedPatch = selected ? patches.find(patch => patch.startsWith(`diff --git a/${selected.path} b/${selected.path}\n`) || patch.includes(`\n+++ b/${selected.path}\n`) || patch.includes(`\n--- a/${selected.path}\n`)) : undefined;
  const text = selected ? selected.patch ?? selectedPatch ?? (files.length === 1 ? change.diff : undefined) : change.diff;
  const lines = useMemo(() => text?.split('\n').map((line, index) => <span key={index} className={line.startsWith('+') && !line.startsWith('+++') ? 'release-line-add' : line.startsWith('-') && !line.startsWith('---') ? 'release-line-remove' : line.startsWith('@@') ? 'release-line-hunk' : undefined}>{line}{'\n'}</span>), [text]);
  return <section aria-label="Changed files" className="release-diff">
    {files.length > 0 && <nav aria-label="Changed files" className="release-file-list">{files.map(item => <Button key={item.path} variant="ghost" className="release-file" aria-pressed={item.path === selected?.path} onClick={() => onFile(item.path)}>
      <span className="truncate" title={item.path}>{item.path}</span><span className="text-xs text-muted-foreground shrink-0">+{item.additions} −{item.deletions}</span>
    </Button>)}</nav>}
    <div className="release-patch-wrap">
      {selected && <h3 className="release-file-heading">{selected.path}</h3>}
      {text ? <pre className="release-patch" tabIndex={0} aria-label={selected ? `Diff for ${selected.path}` : 'Source diff'}><code>{lines}</code></pre>
        : <p className="p-4 text-sm text-muted-foreground">{selected ? 'No text diff is available for this file.' : 'No file diff is available for this revision.'}</p>}
    </div>
  </section>;
}
