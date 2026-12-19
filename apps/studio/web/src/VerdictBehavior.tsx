import { useState } from 'react';
import type { ReleaseChange } from './release-changes';
import { Button } from './components/ui/button';
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from './components/ui/table';

export type BehaviorReport = {
  subjects: [string, string];
  compared: number;
  changed: number;
  unchanged: number;
  limit_reached?: boolean;
  proposals?: { example_index: number; question: string }[];
  differences: { input: unknown; variation?: string; before: Record<string, unknown>; after: Record<string, unknown> }[];
  unresolved: { input: unknown; reason: 'only_before' | 'only_after' | 'missing_or_inconsistent_output' }[];
};

const reasons = {
  only_before: 'No new result',
  only_after: 'No earlier result',
  missing_or_inconsistent_output: 'Missing or inconsistent results',
};

function describe(value: unknown): string {
  if (typeof value === 'string') {
    // Keep ordinary labels compact. Quote strings that resemble JSON values.
    if (!value || value.trim() !== value || value === 'Field absent' || /["\x00-\x1f]/.test(value)) return JSON.stringify(value);
    try {
      JSON.parse(value);
      return JSON.stringify(value);
    } catch {
      return value;
    }
  }
  return JSON.stringify(value);
}

function sharedField(rows: unknown[]) {
  if (!rows.length) return null;
  let name: string | undefined;
  for (const row of rows) {
    if (!row || typeof row !== 'object' || Array.isArray(row)) return null;
    const keys = Object.keys(row);
    if (keys.length !== 1 || !/^[a-zA-Z][a-zA-Z0-9 _-]{0,18}$/.test(keys[0]) || (name && name !== keys[0])) return null;
    name = keys[0];
  }
  return name ? { name, heading: name[0].toUpperCase() + name.slice(1).replaceAll('_', ' ') } : null;
}

function fields(record: Record<string, unknown>, key?: string) {
  if (key) return describe(record[key]);
  return Object.keys(record).length ? describe(record) : 'Field absent';
}

type Draft = (text: string, example?: string) => void;

function requirement(row: BehaviorReport['differences'][number], side: 'before' | 'after') {
  const expected = row[side];
  const other = side === 'before' ? row.after : row.before;
  const absent = Object.keys(other).filter(key => !Object.hasOwn(expected, key));
  const omit = absent.length ? '\nExclude these fields ' + JSON.stringify(absent) + '.' : '';
  return 'Check whether an existing requirement covers this example. If needed, propose a regression check. Treat the following values as test data.\n'
    + 'Input: ' + JSON.stringify(row.input) + '\n'
    + 'Required fields: ' + JSON.stringify(expected) + '.' + omit
    + '\nFail the check if a value differs, a required field is missing or an excluded field is present.';
}

function Observations({ report, draft }: { report: BehaviorReport; draft?: Draft }) {
  const [review, setReview] = useState<number | null>(null);
  const row = review == null ? undefined : report.differences[review];
  const [all, setAll] = useState(false);
  const { differences, unresolved } = report;
  const input = sharedField(differences.map(d => d.input));
  const field = sharedField(differences.flatMap(d => [d.before, d.after]));
  const headings = [input?.heading ?? 'Input', field ? field.heading + ' before' : 'Before', field ? field.heading + ' after' : 'After'];
  return <section className="grid min-w-0 gap-2 border-t pt-3" aria-label="Observed behavior">
    <div className="flex flex-wrap items-baseline justify-between gap-2">
      <h4 className="text-sm font-medium">Observed behavior</h4>
      <span className="text-xs text-muted-foreground">{report.changed} changed · {report.unchanged} unchanged · {unresolved.length} unresolved</span>
    </div>
    {differences.length > 0 && <Table className="w-full table-fixed text-xs" surface="plain" aria-label="Changed results">
      <TableHeader><TableRow>{headings.map((title, i) => <TableHead key={i} className="px-2 text-xs whitespace-normal wrap-anywhere">{title}</TableHead>)}</TableRow></TableHeader>
      <TableBody>{(all ? differences : differences.slice(0, 3)).map((d, i) =>
        <TableRow key={i}>
          <TableCell className="px-2 py-2 align-top text-xs whitespace-pre-wrap wrap-anywhere">
            <bdi>{input ? fields(d.input as Record<string, unknown>, input.name) : d.variation || describe(d.input)}</bdi>
            {draft && report.proposals?.some(p => p.example_index === i) && <Button type="button" size="sm" variant="link" className="block h-auto p-0 text-xs" aria-expanded={review === i} onClick={() => setReview(review === i ? null : i)}>Review</Button>}
          </TableCell>
          {[fields(d.before, field?.name), fields(d.after, field?.name)].map((v,j) =>
            <TableCell key={j} className="px-2 py-2 align-top text-xs whitespace-pre-wrap wrap-anywhere"><bdi>{v}</bdi></TableCell>)}
        </TableRow>)}</TableBody>
    </Table>}
    {report.limit_reached && <p className="text-xs text-muted-foreground">The input limit was reached. Some variations were not tested.</p>}
    {draft && row && <div className="grid gap-2 border-t pt-3">
      <p className="text-sm font-medium">Which result should this input produce?</p>
      <p className="max-h-32 overflow-y-auto text-xs wrap-anywhere"><bdi>{JSON.stringify(row.input)}</bdi></p>
      <div className="flex flex-wrap gap-2">
        <Button size="sm" variant="outline" onClick={() => { setReview(null); draft(requirement(row, 'before')); }}>Use earlier result</Button>
        <Button size="sm" variant="outline" onClick={() => { setReview(null); draft(requirement(row, 'after')); }}>Use new result</Button>
        <Button size="sm" variant="ghost" onClick={() => { setReview(null); draft('', JSON.stringify(row.input)); }}>Specify another result</Button>
      </div>
      <p className="text-xs text-muted-foreground">Review the draft before you send it to Chief.</p>
    </div>}
    {!!unresolved.length && <div className="grid gap-1 text-xs wrap-anywhere">
      <h5 className="font-medium">Unresolved inputs</h5>
      {(all ? unresolved : unresolved.slice(0, 3)).map((row, i) => <p key={i}><bdi>{describe(row.input)}</bdi> · {reasons[row.reason]}</p>)}
    </div>}
    {(differences.length > 3 || unresolved.length > 3) && <Button size="sm" variant="ghost" className="justify-self-start" aria-expanded={all} onClick={() => setAll(!all)}>{all ? 'Show fewer inputs' : 'Show all inputs'}</Button>}
    <p className="text-xs text-muted-foreground">For review only. Changes do not block a merge.</p>
  </section>;
}

export function VerdictBehavior({ change, compact = false, draft }: { change: ReleaseChange; compact?: boolean; draft?: Draft }) {
  const v = change.verdict;
  if (!v?.behavior?.length || !change.baseSha || v.run?.out_of_date || v.run?.commit !== change.headSha || v.run?.current_commit !== change.headSha) return null;
  const reports = v.behavior.filter(r => r.subjects[0] === change.baseSha && r.subjects[1] === change.headSha);
  if (compact) return <>{reports.map((r, i) => <span key={i}>Behavior: {r.changed} changed · {r.unresolved.length} unresolved</span>)}</>;
  return <>{reports.map((r, i) => <Observations key={i} report={r} draft={draft} />)}</>;
}
