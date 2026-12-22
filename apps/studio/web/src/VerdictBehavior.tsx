import { useEffect, useLayoutEffect, useId, useRef, useState } from 'react';
import { explain, explanationInput, groupsFor, inputList } from './verdict-rule.mjs';
import { complete } from './verdict-language.mjs';
import type { ReleaseChange } from './release-changes';
import { Input } from './components/ui/input';
import { IntentEditor, useIntent } from './VerdictIntent';
import { describe, fieldOf, labelFor, show, wording } from './verdict-intent.mjs';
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
  const value=answer?.input===input ? answer.text : fallback;
  return value ? <p className="text-sm wrap-anywhere"><bdi>{value}</bdi></p> : null;
}

type Context = { change: ReleaseChange; project: string; reportIndex: number; editable: boolean };
type Group = { indices: number[]; canReview: boolean };
const sortInputs = new Intl.Collator('en', { numeric: true });
const pageSize = 6;

function Rule({ change, project, reportIndex, editable, group, explainRule }: Context & {group:Group; explainRule:boolean}) {
  const report = change.verdict!.behavior![reportIndex];
  const {indices} = group;
  const rows = indices.map(i=>report.differences[i]);
  const {key,field,describeInput,prior,current,summary,resource} = wording(rows);
  const multiple = rows.length > 1;
  const [expanded,setExpanded] = useState(false);
  const [selected,setSelected] = useState<number | 'all' | null>(null);
  const [query,setQuery] = useState('');
  const [page,setPage] = useState(0);
  const [fresh,setFresh] = useState(false);
  const question = useRef<HTMLHeadingElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const firstAnswer = useRef<HTMLButtonElement>(null);
  const search = useRef<HTMLInputElement>(null);
  // Transfer focus while React commits the new controls. Waiting for paint
  // lets the phone drawer reclaim focus when a trigger disappears.
  const nextFocus = useRef<(() => void) | null>(null);
  useLayoutEffect(() => {
    nextFocus.current?.();
    nextFocus.current=null;
  });
  const {draft,older,update,send} = useIntent(project,change,reportIndex,indices[0]);
  const review = editable && group.canReview;
  const choices = selected == null || selected === 'all' ? indices : [selected];
  const choice = wording(choices.map(i=>report.differences[i]));
  const inputs = inputList(rows);
  const output = (side:'before'|'after') => {
    const value = side==='before' ? choice.prior : choice.current;
    if (value.length > 42 || !choice.field || !value.trim()) return side==='before' ? 'Previous result' : 'Current result';
    return choice.option(value);
  };
  function pick(index: number|'all') {
    setSelected(index);
    setExpanded(false);
    nextFocus.current=()=>question.current?.focus();
  }
  function compose(side:'before'|'after'|'other') {
    setFresh(true);
    update({indices:choices,from:side==='other'?undefined:side,text:choice.request(side),scope:'change',future:false});
  }
  function back() {
    const individual = typeof selected==='number';
    setSelected(null);
    update();
    setFresh(false);
    setExpanded(individual);
    nextFocus.current=()=>{
      if (individual) document.getElementById(exampleId(selected))?.focus();
      else (trigger.current ?? firstAnswer.current)?.focus();
    };
  }
  const prefix=useId();
  const exampleId = (i:number) => prefix+'-example-'+i;
  const filtered = expanded ? indices.filter(i=>describeInput(report.differences[i]).toLowerCase().includes(query.trim().toLowerCase()))
    .sort((a,b)=>sortInputs.compare(describeInput(report.differences[a]),describeInput(report.differences[b]))) : [];
  const start = page * pageSize;
  const brief = !multiple && resource && summary.length<=180;
  const fallback = summary.length<=180 && field && key && !multiple ? summary : '';
  return <div className="grid min-w-0 gap-3 border-t py-3 first:border-0 first:pt-0">
    {brief ? <p className="text-sm wrap-anywhere">{summary}</p>
      : explainRule && <Explanation input={explanationInput(change.title,rows)} fallback={fallback} />}
    {!brief && <Table className="w-full table-fixed text-xs" surface="plain" aria-label="Observed results">
      <TableHeader><TableRow>
        {[key ? labelFor(key) : 'Input','Previous response','New response'].map((heading,i)=>
          <TableHead key={i} className="px-1 py-1 text-left text-xs whitespace-normal wrap-anywhere">{heading}</TableHead>)}
      </TableRow></TableHeader>
      <TableBody><TableRow>
        <TableCell className="px-1 py-2 align-top text-xs whitespace-pre-wrap wrap-anywhere">
          {inputs.slice(0,3).map((value:unknown,i:number)=><div key={i}><bdi>{show(value,key)}</bdi></div>)}
          {inputs.length>3 && <span className="text-muted-foreground">and {inputs.length-3} more</span>}
        </TableCell>
        {[prior,current].map((value,i)=><TableCell key={i} className="px-1 py-2 text-left align-top text-xs whitespace-pre-wrap wrap-anywhere"><bdi>{value}</bdi></TableCell>)}
      </TableRow></TableBody>
    </Table>}
    {review && older && <p className="text-xs text-muted-foreground">The evidence changed. Review the new result before drafting another request.</p>}
    {review && draft ? <IntentEditor {...{project,change,reportIndex,draft,update,send,fresh}} cancel={back} />
      : review && (selected !== null || !multiple) && <div className="grid gap-2">
        <h5 className="text-sm font-medium wrap-anywhere focus-visible:ring-2 focus-visible:ring-ring" tabIndex={-1} ref={question}>{choice.question}</h5>
        <div className="flex flex-wrap gap-1.5">
          {(['after','before','other'] as const).map(side=>
            <Button key={side} ref={side==='after'?firstAnswer:undefined} size="sm" variant={side==='other'?'ghost':'outline'} className="h-auto min-h-9 max-w-full text-left whitespace-normal wrap-anywhere max-sm:min-h-11"
              onClick={()=>compose(side)}>{side==='other'?'Other…':output(side)}</Button>)}
          {multiple && <Button size="sm" variant="ghost" onClick={back}>Cancel</Button>}
        </div>
      </div>}
    {multiple && !(review && (draft || selected!==null)) && <div className="flex flex-wrap items-center gap-2">
      <Button ref={trigger} size="sm" variant="outline" className="max-sm:min-h-11" aria-expanded={expanded}
        onClick={()=>{setExpanded(!expanded);if (!expanded) requestAnimationFrame(()=>search.current?.focus());}}>
        {expanded ? 'Hide examples' : 'View '+rows.length+' examples'}
      </Button>
      {review && <Button size="sm" variant="ghost" className="max-sm:min-h-11" onClick={()=>pick('all')}>Suggest a requirement</Button>}
    </div>}
    {expanded && <div className="grid min-w-0 gap-1">
      {indices.length>pageSize && <Input ref={search} type="search" aria-label="Find an example" placeholder="Find an example"
        value={query} onChange={e=>{setQuery(e.target.value);setPage(0);}} />}
      <ul aria-label="Examples">
        {filtered.slice(start,start+pageSize).map(i=>{
          const value = describeInput(report.differences[i]);
          return <li key={i} className="flex min-h-9 items-center justify-between gap-2 border-b py-1 text-sm wrap-anywhere">
            <bdi>{value}</bdi>
            {review && <Button id={exampleId(i)} size="sm" className="max-sm:min-h-11" variant="link"
              aria-label={'Review '+value} onClick={()=>pick(i)}>Review</Button>}
          </li>;
        })}
      </ul>
      <div className="flex flex-wrap items-center justify-between gap-1">
        <span className="text-xs text-muted-foreground" role="status">{filtered.length ? (start+1)+'–'+Math.min(start+pageSize,filtered.length)+' of '+filtered.length : 'No matching examples'}</span>
        {filtered.length>pageSize && <div>
          <Button size="sm" variant="ghost" disabled={page===0} onClick={()=>setPage(page-1)}>Previous</Button>
          <Button size="sm" variant="ghost" disabled={start+pageSize>=filtered.length} onClick={()=>setPage(page+1)}>Next</Button>
        </div>}
      </div>
    </div>}
    {brief && <details className="text-xs text-muted-foreground">
      <summary className="w-fit cursor-pointer py-1">View input and results</summary>
      <p className="wrap-anywhere">{labelFor(key)} = {describeInput(rows[0])} · {labelFor(field)} {prior} → {current}</p>
    </details>}
  </div>;
}

function comparisonCount(report: BehaviorReport) {
  if (!report.compared) return 'No matching results';
  if (report.compared===1) return report.changed ? '1 example changed' : '1 example unchanged';
  return report.changed+' of '+report.compared+' examples changed';
}

// A short read-only comparison can show each input once. Keep separate review
// controls for proposals, even when several results would fit in one table.
function resultColumns(report: BehaviorReport, groups: Group[], editable: boolean) {
  const rows = report.differences;
  if (rows.length < 2 || rows.length > pageSize || groups.length < 2
      || (editable && groups.some(g => g.canReview))) return;
  const input = fieldOf(rows.map(row => row.input));
  const output = fieldOf(rows.flatMap(row => [row.before, row.after]));
  if (input && output) return {input, output};
}

function Observations(props: Context) {
  const [all, setAll] = useState(false);
  const report=props.change.verdict!.behavior![props.reportIndex];
  const {unresolved}=report;
  const groups: Group[]=groupsFor(report);
  const columns = resultColumns(report, groups, props.editable);
  const showCount = !columns || report.changed !== report.compared || report.changed !== report.differences.length;
  return <section className="grid min-w-0 gap-3 px-1 py-2" aria-label="Observed behavior">
    <div className="flex flex-wrap items-baseline justify-between gap-x-2 gap-y-1">
      <div className="flex min-w-0 flex-wrap items-baseline gap-x-2 gap-y-1">
        <h3 className="text-sm font-medium">{report.changed ? 'Behavior to review' : 'Behavior comparison'}</h3>
        {columns && <span className="text-xs text-muted-foreground wrap-anywhere">{labelFor(columns.output)}</span>}
      </div>
      {showCount && <span className="text-xs text-muted-foreground">{comparisonCount(report)}</span>}
    </div>
    {columns ? <Table className="w-full table-fixed" surface="plain" aria-label={labelFor(columns.output)}>
      <TableHeader><TableRow>
        {[labelFor(columns.input),'Before','Now'].map((title,i)=>
          <TableHead key={i} className="px-1 py-1 text-left text-xs whitespace-normal wrap-anywhere">{title}</TableHead>)}
      </TableRow></TableHeader>
      <TableBody>{report.differences.map((row,i)=>
        <TableRow key={i}>
          {[show(row.input,columns.input),show(row.before,columns.output),show(row.after,columns.output)].map((value,j)=>
            <TableCell key={j} className="px-1 py-2 align-top text-sm whitespace-pre-wrap wrap-anywhere"><bdi>{value}</bdi></TableCell>)}
        </TableRow>)}</TableBody>
    </Table> : <div className="grid min-w-0">
      {(all?groups:groups.slice(0,3)).map((group,i)=>
        <Rule key={group.indices[0]} {...props} group={group} explainRule={i<3} />)}
    </div>}
    {report.limit_reached && <p className="text-xs text-muted-foreground">The input limit stopped the comparison. Some cases remain untested.</p>}
    {!!unresolved.length && <div className="grid gap-1 text-xs wrap-anywhere">
      <h4 className="font-medium">{unresolved.length} {unresolved.length===1?'example needs':'examples need'} another run</h4>
      {(all ? unresolved : unresolved.slice(0,3)).map((row,i)=><p key={i}><bdi>{describe(row.input)}</bdi> · {reasons[row.reason]}</p>)}
    </div>}
    {((!columns && groups.length>3) || unresolved.length>3) && <Button size="sm" variant="ghost" className="justify-self-start" aria-expanded={all} onClick={()=>setAll(!all)}>{all?'Show fewer results':'Show all results'}</Button>}
  </section>;
}

export function currentReports(change: ReleaseChange) {
  const v=change.verdict;
  if (!v?.behavior?.length || v.contract?.historical || !change.baseSha || v.run?.out_of_date || v.run?.commit!==change.headSha || v.run?.current_commit!==change.headSha) return [];
  return v.behavior.filter(r=>r.subjects[0]===change.baseSha && r.subjects[1]===change.headSha);
}

export function VerdictBehavior({change,project,editable=false,compact=false}: {
  change: ReleaseChange; project:string; editable?:boolean; compact?:boolean;
}) {
  const reports=currentReports(change);
  if (compact) return <>{reports.map((report,i)=>{
    const groups=groupsFor(report);
    const columns=resultColumns(report,groups,editable);
    const group=groups[0];
    const rows=group?.indices.map((j:number)=>report.differences[j]);
    const info=rows && wording(rows);
    const sentence=columns ? null : rows?.length===1 && info.field ? info.summary
      : rows?.length===report.changed && info?.field ? labelFor(info.field)+' changed from “'+info.prior+'” to “'+info.current+'”.' : null;
    return <div className="grid gap-1" key={i}>
      <span className="text-xs text-muted-foreground">{columns && report.changed === report.compared && report.differences.length === report.changed
        ? labelFor(columns.output)+' changed for '+report.changed+' inputs' : comparisonCount(report)}{report.unresolved.length?' · '+report.unresolved.length+' unresolved':''}</span>
      {sentence && sentence.length<180 && <p className="text-sm wrap-anywhere">{sentence}</p>}
    </div>;
  })}</>;
  return <>{reports.map((report,i)=><Observations key={JSON.stringify([i,change.id,change.baseSha,change.headSha,report])} change={change} project={project} reportIndex={change.verdict!.behavior!.indexOf(report)} editable={editable} />)}</>;
}
