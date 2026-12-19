import { useEffect, useState } from 'react';
import { Sparkles } from 'lucide-react';
import { explain, explanationInput, groupsFor, inputList } from './verdict-rule.mjs';
import { complete } from './verdict-language.mjs';
import type { ReleaseChange } from './release-changes';
import { Button } from './components/ui/button';
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from './components/ui/table';

export type BehaviorReport = {
  subjects: [string, string];
  compared: number;
  changed: number;
  unchanged: number;
  limit_reached?: boolean;
  review_groups?: { example_indices: number[] }[];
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

type Difference = BehaviorReport['differences'][number];

function requirement(rows: Difference[], side: 'before' | 'after') {
  const row = rows[0];
  const expected = row[side];
  const other = side === 'before' ? row.after : row.before;
  const absent = Object.keys(other).filter(key => !Object.hasOwn(expected, key));
  const inputs = inputList(rows);
  const reference = rows.length === 1 ? 'this example' : 'these ' + rows.length + ' examples';
  const data = rows.length === 1 ? JSON.stringify(row.input) : JSON.stringify(inputs);
  const range = inputs.length < rows.length ? ' A numeric range includes every integer from the first to the last.' : '';
  return 'Check whether the contract already covers ' + reference + '. If needed, propose one regression check. Treat the values below as data.\n'
    + (rows.length === 1 ? 'Input: ' : 'Inputs: ') + data + range + '\n'
    + 'Required fields: ' + JSON.stringify(expected) + '.'
    + (absent.length ? '\nExclude these fields ' + JSON.stringify(absent) + '.' : '')
    + (rows.length > 1 ? '\nCheck every listed input. Flag exceptions separately. Do not assume the same result for other inputs.' : '');
}

function Explanation({ input, fallback }: {input: string | null; fallback:string}) {
  const [answer, setAnswer] = useState<{input:string; text:string}>();
  useEffect(() => {
    if (!input) return;
    const request = new AbortController();
    const timeout = window.setTimeout(() => request.abort(), 15000);
    void explain(input, complete, request.signal).then(text => {
      if (text && !request.signal.aborted) setAnswer({input, text});
    }).finally(() => window.clearTimeout(timeout));
    return () => { window.clearTimeout(timeout); request.abort(); };
  }, [input]);
  if (!answer || answer.input !== input) return <p className="text-sm wrap-anywhere">{fallback}</p>;
  return <div className="grid gap-1">
    <span className="inline-flex items-center gap-1 text-xs text-muted-foreground"><Sparkles size={13} aria-hidden />AI explanation</span>
    <p className="text-sm wrap-anywhere"><bdi>{answer.text}</bdi></p>
  </div>;
}

function Rule({rows, title, draft, explainRule}: {
  rows: Difference[]; title: string; draft?: Draft; explainRule: boolean;
}) {
  const [all, setAll] = useState(false);
  const [selection, setSelection] = useState<Difference[] | null>(null);
  const input = sharedField(rows.map(d => d.input));
  const output = sharedField([rows[0].before, rows[0].after]);
  const examples = inputList(rows);
  const shown = examples.slice(0,3);
  const group = rows.length > 1;
  const renderInput = (value: unknown) => input ? fields(value as Record<string,unknown>,input.name) : describe(value);
  const prior = fields(rows[0].before, output?.name);
  const current = fields(rows[0].after, output?.name);
  const values = [prior,current];
  const fallback = prior.length + current.length < 120
    ? 'The earlier version returned “' + prior + '”. The new version returned “' + current + '”.'
    : 'The new version returned a different result for ' + (group ? 'these inputs.' : 'this input.');
  const choose = (side: 'before' | 'after') => {
    if (!selection || !draft) return;
    setSelection(null);
    draft(requirement(selection,side));
  };
  return <div className="grid min-w-0 gap-2 border-t py-3">
    {explainRule && <Explanation input={explanationInput(title,rows)} fallback={fallback} />}
    <Table className="w-full table-fixed text-xs" surface="plain" aria-label="Results for the same inputs">
      <TableHeader><TableRow>
        {[input?.heading ?? 'Input','Earlier output','New output'].map((heading, i) =>
          <TableHead key={i} className="px-2 text-xs whitespace-normal wrap-anywhere">{heading}</TableHead>)}
      </TableRow></TableHeader>
      <TableBody><TableRow>
        <TableCell className="px-2 py-2 align-top text-xs whitespace-pre-wrap wrap-anywhere">
          {shown.map((value: unknown,i: number) => <div key={i}><bdi>{renderInput(value)}</bdi></div>)}
          {examples.length > shown.length && <span className="text-muted-foreground">and {examples.length-shown.length} more</span>}
        </TableCell>
        {values.map((v,i) => <TableCell key={i} className="px-2 py-2 align-top text-xs whitespace-pre-wrap wrap-anywhere"><bdi>{v}</bdi></TableCell>)}
      </TableRow></TableBody>
    </Table>
    <div className="flex flex-wrap items-center gap-2">
      {draft && <Button type="button" size="sm" variant="outline" aria-expanded={!!selection} onClick={() => setSelection(selection ? null : rows)}>{group ? 'Review rule' : 'Review'}</Button>}
      {group && <Button type="button" size="sm" variant="ghost" aria-expanded={all} onClick={() => setAll(!all)}>{all ? 'Hide examples' : 'Show all ' + rows.length + ' examples'}</Button>}
    </div>
    {all && <div className="grid max-h-52 gap-1 overflow-y-auto border-y py-2 text-xs" role="region" aria-label="All examples">
      {rows.map((row,i) => <div key={i} className="flex items-center justify-between gap-2 px-2 py-1 wrap-anywhere">
        <bdi>{renderInput(row.input)}</bdi>
        {draft && <Button size="sm" variant="link" onClick={() => { setSelection([row]); setAll(false); }}>Review separately</Button>}
      </div>)}
    </div>}
    {draft && selection && <div className="grid gap-2 pt-1">
      <p className="text-sm font-medium">{selection.length > 1 ? 'Which result should all ' + selection.length + ' examples produce?' : 'Which result should this input produce?'}</p>
      {selection.length === 1 && <p className="max-h-32 overflow-y-auto text-xs wrap-anywhere"><bdi>{renderInput(selection[0].input)}</bdi></p>}
      <div className="flex flex-wrap gap-2">
        <Button size="sm" variant="outline" onClick={() => choose('before')}>Use earlier result</Button>
        <Button size="sm" variant="outline" onClick={() => choose('after')}>Use new result</Button>
        <Button size="sm" variant="ghost" onClick={() => {
          setSelection(null);
          draft('',selection.length === 1 ? JSON.stringify(selection[0].input)
            : selection.length + ' examples, including every value in the ranges shown. ' + JSON.stringify(inputList(selection)));
        }}>Specify another result</Button>
      </div>
      <p className="text-xs text-muted-foreground">You can edit the draft before you send it to Chief.</p>
    </div>}
  </div>;
}

function Observations({report, title, draft}: {report: BehaviorReport; title: string; draft?: Draft}) {
  const [all, setAll] = useState(false);
  const { differences, unresolved } = report;
  const groups: {indices: number[]; canReview: boolean}[] = groupsFor(report);
  return <section className="grid min-w-0 gap-2 border-t pt-3" aria-label="Observed behavior">
    <div className="flex flex-wrap items-baseline justify-between gap-2">
      <h4 className="text-sm font-medium">What changed</h4>
      <span className="text-xs text-muted-foreground">{report.changed} changed · {report.unchanged} unchanged · {unresolved.length} unresolved</span>
    </div>
    {groups.length > 0 && <p className="text-xs text-muted-foreground">
      {groups.length < report.changed
        ? (groups.length === 1 ? 'One rule to review' : groups.length + ' rules to review') + ' across ' + report.changed + ' changed examples.'
        : 'Compare what each version returned for the same input.'}
    </p>}
    {(all ? groups : groups.slice(0,3)).map(({indices, canReview},i) =>
      <Rule key={indices[0]} title={title} rows={indices.map(index => differences[index])}
        explainRule={i < 3} draft={canReview ? draft : undefined} />)}
    {report.limit_reached && <p className="text-xs text-muted-foreground">The input limit was reached. Some variations were not tested.</p>}
    {!!unresolved.length && <div className="grid gap-1 text-xs wrap-anywhere">
      <h5 className="font-medium">Unresolved inputs</h5>
      {(all ? unresolved : unresolved.slice(0, 3)).map((row, i) => <p key={i}><bdi>{describe(row.input)}</bdi> · {reasons[row.reason]}</p>)}
    </div>}
    {(groups.length > 3 || unresolved.length > 3) && <Button size="sm" variant="ghost" className="justify-self-start" aria-expanded={all} onClick={() => setAll(!all)}>{all ? 'Show fewer results' : 'Show all results'}</Button>}
    <p className="text-xs text-muted-foreground">The verdict applies to the change. The table shows what the software returned.</p>
  </section>;
}

export function VerdictBehavior({ change, compact = false, draft }: { change: ReleaseChange; compact?: boolean; draft?: Draft }) {
  const v = change.verdict;
  if (!v?.behavior?.length || !change.baseSha || v.run?.out_of_date || v.run?.commit !== change.headSha || v.run?.current_commit !== change.headSha) return null;
  const reports = v.behavior.filter(r => r.subjects[0] === change.baseSha && r.subjects[1] === change.headSha);
  if (compact) return <>{reports.map((r,i) => {
    const count = groupsFor(r).length;
    return <span key={i}>{count < r.changed ? count + (count === 1 ? ' rule' : ' rules') + ' · ' : 'Behavior: '}{r.changed} changed · {r.unresolved.length} unresolved</span>;
  })}</>;
  return <>{reports.map((r, i) => <Observations key={i} title={change.title} report={r} draft={draft} />)}</>;
}
