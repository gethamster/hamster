import type { VerdictCheck as Check } from './release-changes';
import { latencyComparison } from './verdict-measurement.mjs';

export function Findings({ check, suffix, heading }: { check: Check; suffix: string; heading?: string }) {
  return <div className="grid min-w-0 gap-2 pb-3 text-sm wrap-anywhere">
    {check.verdictFreeze && <p className="text-xs text-muted-foreground">
      {check.verdictSource === 'chief_request' ? 'Chief handoff' : 'Accepted scope'} · Frozen before coding
    </p>}
    {check.explanation && check.explanation !== heading && <p><strong>Claim</strong> · {check.explanation}</p>}
    {check.falsifier && <p><strong>Failure condition</strong> · {check.falsifier}</p>}
    {check.limitations && <p><strong>Limits</strong> · {check.limitations}</p>}
    {check.output && !check.evidence?.length && <pre className="whitespace-pre-wrap rounded-md bg-muted p-3">{check.output}</pre>}
    {check.evidence?.map(item => {
      const id = `verdict-evidence-${check.verdictFreeze ? 'scope-' : ''}${check.verdictId}-${item.id}${suffix}`;
      const obs = item.observation;
      return <div key={item.id} id={id} className="grid min-w-0 gap-2">
        <p className="text-xs text-muted-foreground">
          <a href={`#${id}`} onClick={event => { event.preventDefault(); document.getElementById(id)?.scrollIntoView({ block: 'nearest' }); }}>Evidence #{item.id}</a>
          {item.procedure_id && ` · ${item.procedure_id}`}{obs.exit_code != null && ` · exit ${obs.exit_code}`}{item.collection_status && ` · ${item.collection_status}`}
        </p>
        {obs.note && <p>{obs.note}</p>}
        {obs.measurement && <p>{latencyComparison(obs.measurement) ?? 'Measurement unavailable.'}</p>}
        {obs.output_tail && <pre className="whitespace-pre-wrap rounded-md bg-muted p-3">{obs.output_tail}</pre>}
        {item.limitations?.map((limitation, index) => <p key={index} className="text-xs text-muted-foreground">{limitation}</p>)}
      </div>;
    })}
    {check.explanation && !check.evidence?.length && !check.output && <p>No evidence yet</p>}
    {check.contractHash && <details className="text-xs text-muted-foreground">
      <summary className="cursor-pointer">Contract digest</summary>
      <code className="break-all">{check.contractHash}</code>
      {check.verdictFreeze && check.verdictScope && <dl className="mt-2 grid gap-1">
        {check.verdictRevision && <><dt>Accepted revision</dt><dd className="break-all font-mono">{check.verdictRevision}</dd></>}
        <dt>Scope SHA-256</dt><dd className="break-all font-mono">{check.verdictScope}</dd>
        <dt>Freeze receipt</dt><dd className="break-all font-mono">{check.verdictFreeze}</dd>
      </dl>}
    </details>}
  </div>;
}
