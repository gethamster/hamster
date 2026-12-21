import type { VerdictCheck as Check } from './release-changes';
import type { currentModel } from './verdict-model';
import { latencyComparison } from './verdict-measurement.mjs';

type Model = NonNullable<ReturnType<typeof currentModel>>;

function fieldName(name: string) {
  return /^[a-z][a-zA-Z0-9_]*$/.test(name)
    ? name.replace(/([a-z])([A-Z])/g, '$1 $2').replaceAll('_',' ').toLowerCase()
    : JSON.stringify(name);
}

function fields(data: Record<string, unknown>) {
  return Object.entries(data).map(([key,v]) =>
    fieldName(key) + ' = ' + (v === '' ? '""' : JSON.stringify(v))).join(', ') || '{}';
}

export function ModelSummary({ proof, label }: Model) {
  const example = proof.counterexample;
  if (!example) return <strong>{label}</strong>;
  const required = example.expected.requires;
  const prerequisite = required && typeof required === 'object' && !Array.isArray(required)
    ? required as Record<string, unknown> : null;
  return <span className="grid gap-1">
    <strong className="text-foreground">{label}</strong>
    <span>Input · {fields(example.input)}</span>
    <span>{prerequisite ? 'Required input' : 'Expected'} · {fields(prerequisite ?? example.expected)}</span>
    <span>Actual · {fields(example.actual)}</span>
  </span>;
}

function ModelFinding(model: Model) {
  const { proof } = model;
  return <div className="grid min-w-0 gap-2">
    <ModelSummary {...model} />
    <p><strong>Assumptions</strong> · {proof.assumptions}</p>
    <p><strong>Model limits</strong> · {proof.limits}</p>
    <details className="text-xs">
      <summary className="cursor-pointer">Model details</summary>
      <p>Decision · <bdi>{proof.decision.id}@{proof.decision.revision}</bdi></p>
      <p>Rule · {proof.rule}</p>
      <p>Method · {proof.method}</p>
      <p>Inputs checked · {proof.cases}</p>
      <p>Model digest · <code className="break-all">{proof.model_digest}</code></p>
      {proof.counterexample && <pre className="whitespace-pre-wrap">{JSON.stringify(proof.counterexample,null,2)}</pre>}
    </details>
  </div>;
}

export function Findings({ check, model, suffix, heading }: { check: Check; model?: Model; suffix: string; heading?: string }) {
  return <div className="grid min-w-0 gap-2 pb-3 text-sm wrap-anywhere">
    {check.verdictFreeze && <p className="text-xs text-muted-foreground">
      {check.verdictSource === 'chief_request' ? 'Chief handoff' : 'Accepted scope'} · Frozen before coding
    </p>}
    {check.explanation && check.explanation !== heading && <p><strong>Claim</strong> · {check.explanation}</p>}
    {check.falsifier && <p><strong>Failure condition</strong> · {check.falsifier}</p>}
    {!model && check.limitations && <p><strong>Limits</strong> · {check.limitations}</p>}
    {check.output && !check.evidence?.length && <pre className="whitespace-pre-wrap rounded-md bg-muted p-3">{check.output}</pre>}
    {check.evidence?.map(item => {
      const id = `verdict-evidence-${check.verdictFreeze ? 'scope-' : ''}${check.verdictId}-${item.id}${suffix}`;
      const obs = item.observation;
      return <div key={item.id} id={id} className="grid min-w-0 gap-2">
        <p className="text-xs text-muted-foreground">
          <a href={`#${id}`} onClick={event => { event.preventDefault(); document.getElementById(id)?.scrollIntoView({ block: 'nearest' }); }}>Evidence #{item.id}</a>
          {item.procedure_id && ` · ${item.procedure_id}`}{obs.exit_code != null && ` · exit ${obs.exit_code}`}{item.collection_status && ` · ${item.collection_status}`}
        </p>
        {model?.id === item.id && <ModelFinding {...model} />}
        {!model && obs.note && <p>{obs.note}</p>}
        {obs.measurement && <p>{latencyComparison(obs.measurement) ?? 'Measurement unavailable.'}</p>}
        {!model && obs.output_tail && <pre className="whitespace-pre-wrap rounded-md bg-muted p-3">{obs.output_tail}</pre>}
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
