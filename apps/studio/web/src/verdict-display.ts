import type { ReleaseChange, VerdictCheck as Check } from './release-changes';

const special = {
  stale_contract: 'Out of date', stale_head: 'Out of date', error: 'Error',
  unavailable: 'Unavailable', not_installed: 'Unavailable', no_contract: 'No contract',
  insufficient_evidence: 'Insufficient evidence', running: 'Running',
} as const;

export function result(check: Check) {
  if (check.missingToolchain || check.unavailable) return 'Unavailable';
  if (check.verdictStatus) return special[check.verdictStatus] ?? 'Error';
  if (check.state === 'failed') return check.fixing ? 'Fixing' : 'Failed';
  if (check.evidence?.some(item => item.observation.reason_code === 'evidence_unavailable')) return 'Insufficient evidence';
  if (check.state === 'passed') return 'Passed';
  return check.obligationState ? 'Needs evidence' : 'Not run';
}

const order = ['Out of date', 'Error', 'Unavailable', 'No contract', 'Fixing', 'Failed', 'Insufficient evidence', 'Needs evidence', 'Running', 'Not run', 'Passed'];

export function verdictDisplay(change: ReleaseChange, stale: boolean) {
  const checks = change.checks.filter(c => c.reportOnly).sort((a, b) => order.indexOf(result(a)) - order.indexOf(result(b)));
  const first = checks[0];
  const status = stale ? 'Out of date' : first ? result(first) : 'Not run';
  const enforce = checks.some(c => c.verdictMode === 'enforce');
  const failed = checks.filter(c => c.state === 'failed').length;
  const fixes = !stale && change.state !== 'merged' ? checks.filter(c => result(c) === 'Fixing').length : 0;
  const label = status === 'Failed' || status === 'Fixing'
    ? change.state === 'merged' && !enforce ? 'Merged with failures' : 'Failed'
    : status;
  const footer = label === 'Failed' ? fixes ? 'In progress' : 'Needs you' : label;
  const blocked = enforce && label !== 'Passed';
  const history = !stale && first?.verdictStatus === 'stale_head' ? first.previousObligations : undefined;
  const obligations = history?.length ? history : checks.filter(c => c.verdictId != null || c.explanation || c.evidence?.length);
  return { first, label, history: !!history?.length, enforce, obligations, fixes, failed, footer, blocked };
}
