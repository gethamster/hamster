import type { ReleaseChange, VerdictCheck } from './release-changes';

function record(value: unknown): value is Record<string, unknown> {
  return value != null && typeof value === 'object' && !Array.isArray(value);
}

function ordered(_key: string, value: unknown): unknown {
  return record(value) ? Object.fromEntries(Object.keys(value).sort().map(key => [key, value[key]])) : value;
}

/** Only describe a model result attached to this judgment. A Knowledge
 * snapshot identifies a document, so it cannot stand in for a model revision. */
export function currentModel(change: ReleaseChange, check: VerdictCheck) {
  const verdict = change.verdict;
  const [item, other] = check.evidence?.filter(item => item.observation.model_proof != null) ?? [];
  if (!item || other || change.latestChangeId || !change.headSha || verdict?.contract?.historical
    || verdict?.run?.out_of_date || verdict?.run?.commit !== change.headSha || verdict.run.current_commit !== change.headSha
    || !['passed','failed','merged_with_failures'].includes(verdict.verdict ?? '')
    || check.reportOnly !== true || check.mandatory !== true || check.previousHead || check.verdictStatus
    || check.missingToolchain || check.unavailable || !check.checkedAt || !check.contractHash || !check.verdictId
    || !Number.isSafeInteger(item.id) || item.id < 1 || !check.evidenceIds?.includes(item.id)
    || item.collection_status !== 'complete' || (item.artifact_match !== true && item.artifact_match !== 1)) return;

  const { model_proof: proof, result, exit_code, reason_code } = item.observation;
  if (!proof || proof.scope !== 'model' || proof.method !== 'decision-table-v1' || reason_code != null
    || !Number.isSafeInteger(proof.cases) || proof.cases <= 0 || proof.rule !== check.name
    || typeof proof.model_digest !== 'string' || !/^sha256:[a-fA-F0-9]{64}$/.test(proof.model_digest)
    || [proof.decision?.id, proof.decision?.revision, proof.rule, proof.assumptions, proof.limits]
      .some(field => typeof field !== 'string' || !field.trim() || /[\x00-\x1f\x7f-\x9f]/.test(field))) return;
  // Studio validates the pin before removing raw citations for this reader.
  if (check.decisionRef != null ? check.decisionRef !== proof.decision.id + '@' + proof.decision.revision
    : check.modelProofEvidenceId !== item.id) return;
  const example = proof.counterexample;
  const failedSibling = check.decision === 'reject' && verdict.verdict !== 'passed' && change.checks.some(other =>
    other.verdictId === check.verdictId && other.contractHash === check.contractHash && other.decision === 'reject'
    && other.mandatory === true && other.obligationState === 'contradicted' && other.state === 'failed');
  if (proof.result === 'verified' && (check.decision === 'accept' || failedSibling) && check.state === 'passed'
    && check.obligationState === 'supported' && result === 'pass' && exit_code === 0 && example == null) {
    return { id: item.id, proof, label: 'Model verified' };
  }
  if (proof.result === 'counterexample' && verdict.verdict !== 'passed' && check.decision === 'reject' && check.state === 'failed'
    && check.obligationState === 'contradicted' && result === 'fail' && exit_code === 1 && example
    && record(example.input) && record(example.expected) && record(example.actual)
    && JSON.stringify(example.expected, ordered) !== JSON.stringify(example.actual, ordered)) {
    return { id: item.id, proof, label: 'Counterexample' };
  }
}
