import { useState } from 'react';
import { Badge } from './components/ui/badge';
import { Button } from './components/ui/button';
import { hasAttachedEvidence, summarizeBlockedReason } from './evidence.mjs';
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
  if (check.state === 'blocked') return check.reason?.trim() || 'the description says why.';
  return null;
}

/** The evidence check as a badge, for a list or a heading. Nothing when no evidence is needed. */
export function EvidenceCheckBadge({ check }: { check?: EvidenceCheck }) {
  if (!check || check.state === 'notRequired') return null;
  return <Badge variant={check.state === 'missing' ? 'destructive' : check.state === 'blocked' ? 'outline' : 'secondary'}>{check.label}</Badge>;
}

const toggleClass = 'ml-1.5 inline cursor-pointer rounded-xs font-medium text-foreground underline decoration-foreground/40 underline-offset-2 hover:decoration-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring';

/**
 * What a reviewer sees before approving a change that lacks the evidence its files need:
 * "No evidence" (or "Evidence blocked" with the stated reason), what is missing, and a way to the Evidence view.
 */
export function EvidenceCheckNotice({ check, onOpen }: { check?: EvidenceCheck; onOpen?: () => void }) {
  const [expandedReason, setExpandedReason] = useState<string | null>(null);
  if (!check) return null;
  const action = onOpen && hasAttachedEvidence(check)
    ? <Button variant="outline" size="sm" onClick={onOpen}>View evidence</Button>
    : undefined;

  if (check.state === 'blocked') {
    const blocked = summarizeBlockedReason(check.reason);
    const expanded = blocked.collapsible && expandedReason === blocked.full;
    return <ReleaseNotice role="status" tone="warning" action={action}>
      {!blocked.collapsible ? (
        <><span className="font-medium">{check.label}:</span> {blocked.summary}</>
      ) : !expanded ? (
        <>
          <span className="font-medium">{check.label}:</span> {blocked.summary}
          <button type="button" aria-expanded={false} className={toggleClass} onClick={() => setExpandedReason(blocked.full)}>
            {blocked.expandLabel}
          </button>
        </>
      ) : blocked.items.length > 1 ? (
        <div>
          <span className="font-medium">{check.label}:</span>
          <button type="button" aria-expanded={true} className={toggleClass} onClick={() => setExpandedReason(null)}>
            Hide details
          </button>
          <ul className="mt-1.5 list-disc space-y-1 pl-4">
            {blocked.items.map((item, i) => <li key={i}>{item}</li>)}
          </ul>
        </div>
      ) : (
        <>
          <span className="font-medium">{check.label}:</span> {blocked.full}
          <button type="button" aria-expanded={true} className={toggleClass} onClick={() => setExpandedReason(null)}>
            Hide details
          </button>
        </>
      )}
    </ReleaseNotice>;
  }

  const sentence = evidenceSentence(check);
  if (!sentence) return null;
  return <ReleaseNotice role="status" tone={check.state === 'missing' ? 'destructive' : 'warning'} action={action}>
    <span className="font-medium">{check.label}.</span> {sentence}
  </ReleaseNotice>;
}
