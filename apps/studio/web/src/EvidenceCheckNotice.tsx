import { Badge } from './components/ui/badge';
import { Button } from './components/ui/button';
import { hasAttachedEvidence } from './evidence.mjs';
import { ReleaseNotice } from './release-parts';
import type { EvidenceCheck } from './release-changes';

/** Short words for the reviewer, from Studio's evidence check state. */
export function evidenceSentence(check: EvidenceCheck): string | null {
  if (check.state === 'missing') {
    if (check.needs.length === 1 && check.needs[0] === 'runtime') {
      return "Attach a screenshot or recording of a live check’s output, such as a log line or API response.";
    }
    return check.missing ?? 'This change has less evidence than its files need.';
  }
  if (check.state === 'blocked') return `The live check could not run: ${check.reason ?? 'the description says why.'}`;
  return null;
}

/** The evidence check as a badge, for a list or a heading. Nothing when no evidence is needed. */
export function EvidenceCheckBadge({ check }: { check?: EvidenceCheck }) {
  if (!check || check.state === 'notRequired') return null;
  return <Badge variant={check.state === 'missing' ? 'destructive' : check.state === 'blocked' ? 'outline' : 'secondary'}>{check.label}</Badge>;
}

/**
 * What a reviewer sees before approving a change that lacks the evidence its files need:
 * "No evidence" (or "Evidence blocked" with the stated reason), what is missing, and a way to the Evidence view.
 */
export function EvidenceCheckNotice({ check, onOpen }: { check?: EvidenceCheck; onOpen?: () => void }) {
  if (!check) return null;
  const sentence = evidenceSentence(check);
  if (!sentence) return null;
  return <ReleaseNotice role="status" tone={check.state === 'missing' ? 'destructive' : 'warning'}
    action={onOpen && hasAttachedEvidence(check) ? <Button variant="outline" size="sm" onClick={onOpen}>View evidence</Button> : undefined}>
    <span className="font-medium">{check.label}.</span> {sentence}
  </ReleaseNotice>;
}
