import { apiSession, ApiError, request } from './api';
import type { ChangeState, ChecksWait } from './change-labels.mjs';
import { isTransientError } from './api-errors.mjs';
import { changeUrl, effectiveHash, hashUrl, navigate } from './navigation.mjs';

/** Studio's check of a change's evidence against what its files need (decision e2523454). */
export type EvidenceCheck = {
  state: 'attached' | 'missing' | 'blocked' | 'notRequired';
  label: string; needs: ('screens' | 'runtime')[]; required: number; attached: number;
  screens?: string; runtime?: string; reason?: string; missing?: string; howToAdd?: string;
};

export type ModelProof = {
  scope: 'model';
  method: 'decision-table-v1';
  result: 'verified' | 'counterexample';
  decision: { id: string; revision: string };
  model_digest: string;
  rule: string;
  assumptions: string;
  limits: string;
  cases: number;
  counterexample?: { input: Record<string, unknown>; expected: Record<string, unknown>; actual: Record<string, unknown> };
};

export type VerdictCheck = {
  name: string;
  requirementId?: string;
  mandatory?: boolean;
  decision?: string;
  decisionRef?: string;
  modelProofEvidenceId?: number;
  state: 'pending' | 'passed' | 'failed';
  reportOnly?: boolean;
  output?: string;
  missingToolchain?: string;
  refreshFailure?: string;
  unavailable?: boolean;
  verdictMode?: 'report' | 'enforce';
  checkedAt?: string;
  previousHead?: string;
  previousDecision?: string;
  previousObligations?: VerdictCheck[];
  verdictStatus?: 'stale_contract' | 'stale_head' | 'no_contract' | 'running' | 'insufficient_evidence' | 'error' | 'unavailable' | 'not_installed' | null;
  explanation?: string;
  falsifier?: string;
  limitations?: string | null;
  obligationState?: string;
  contractHash?: string;
  verdictSource?: 'chief_request' | 'accepted_scope';
  verdictScope?: string;
  verdictRevision?: string;
  verdictFreeze?: string;
  displayName?: string;
  fixing?: boolean;
  source?: { kind: 'ask' | 'decision' | 'guidance' | 'rule' | 'knowledge'; id: string; title: string; revision?: string };
  evidenceLinks?: string[];
  evidenceIds?: number[];
  verdictId?: number;
  evidence?: {
    id: number;
    procedure_id?: string;
    observation: {
      result?: string;
      reason_code?: string;
      exit_code?: number | null;
      output_tail?: string;
      note?: string;
      model_proof?: ModelProof;
      measurement?: { baseline_ms: number; candidate_ms: number; threshold_ratio: number; samples: number; provenance: string };
    };
    collection_status?: string;
    artifact_match?: boolean | number;
    limitations?: string[];
  }[];
};

export type ReleaseChange = {
  id: string; provider: 'our_git' | 'github';
  /** The change's own title; `threadTitle` names the thread it is on, `description` says what it does. */
  title: string; threadTitle?: string; description?: string;
  repositoryId: string; repository: string; branch: string; baseBranch: string;
  headSha: string; baseSha?: string; threadId?: string; url?: string; author?: string;
  state: ChangeState;
  latestChangeId?: string;
  /** Earlier heads of a change raised from a member's branch, oldest first: it follows its branch. */
  previousHeads?: { headSha: string; at: string; rewritten: boolean }[];
  mergeSha?: string; blockers: string[]; canReview: boolean; canApprove: boolean; canReject?: boolean;
  checks: VerdictCheck[];
  /** Read with the review: a GitHub change that only its checks stop. */
  checksWait?: ChecksWait;
  /** A repair policy and a completed follow-up each need an explicit workflow record. */
  verdict?: {
    verdict?: string;
    summary?: string;
    /** What people can do when Verdict blocks this change and its check can never run again. */
    next_step?: string;
    /** Who can change the rule that blocks it, on the project's variables page. */
    settings_note?: string;
    actions?: string[];
    run?: { commit?: string; current_commit?: string; out_of_date?: boolean };
    contract?: { historical?: boolean };
    behavior?: import('./VerdictBehavior').BehaviorReport[];
    merge?: { allowed?: boolean; on_merge?: string | null; merged?: boolean; follow_up_thread?: { url: string; obligations: string[] } };
  };
  files?: { path: string; status: string; additions: number; deletions: number; patch?: string }[];
  diff?: string;
  /** Whether the head merges with the base branch as it is now: read with the review. */
  merge?: { baseSha: string; clean: boolean; conflicts?: string[] };
  /** Read with the review, for a change that takes evidence. */
  evidenceCheck?: EvidenceCheck;
};

export type ChangeOverview = { changes: ReleaseChange[]; errors?: string[] };
const path = (org: string, project: string) => `/api/v1/admin/organizations/${encodeURIComponent(org)}/projects/${encodeURIComponent(project)}/releases/changes`;
export const loadChanges = (org: string, project: string, signal?: AbortSignal) => request<ChangeOverview>(path(org, project), { signal });
export const loadRecordedChanges = (org: string, project: string, signal: AbortSignal) => request<ChangeOverview>(`${path(org, project)}?recorded=true`, { signal });
/** One change's review. Our Git or a gateway that fails for a moment is tried twice more before the review reports it. */
export async function loadChange(org: string, project: string, id: string, signal?: AbortSignal) {
  for (let attempt = 1; ; attempt++) {
    try {
      return await request<ReleaseChange>(`${path(org, project)}/${encodeURIComponent(id)}`, { signal });
    } catch (failure) {
      if (attempt >= 3 || signal?.aborted || !isTransientError(failure)) throw failure;
      await new Promise(resolve => setTimeout(resolve, attempt * 1000));
    }
  }
}

/** The project change `id` belongs to, when the member may read it there, or null: a link
 * from an agent or a copied address can name the wrong project. */
export async function changeProject(org: string, id: string, signal?: AbortSignal): Promise<string | null> {
  try {
    const value = await request<{ projectId: string }>(`/api/v1/admin/organizations/${encodeURIComponent(org)}/releases/changes/${encodeURIComponent(id)}/project`, { signal });
    return value.projectId;
  } catch (failure) {
    if (failure instanceof ApiError && failure.status === 404) return null;
    throw failure;
  }
}

/** What the review says about merging the head into the base branch as it is now, or nothing to say. */
export function mergeNote(change: ReleaseChange): { text: string; conflict: boolean } | null {
  if (!change.merge || !['pending', 'held', 'approved'].includes(change.state)) return null;
  if (change.merge.clean) return { text: `Merges cleanly into ${change.baseBranch} as it is now.`, conflict: false };
  const files = change.merge.conflicts ?? [];
  const listed = files.slice(0, 5).join(', ') + (files.length > 5 ? ` and ${files.length - 5} more` : '');
  return { text: files.length ? `Conflicts with ${change.baseBranch} in ${listed}.` : `Conflicts with ${change.baseBranch}.`, conflict: true };
}

const pendingOperations = new Map<string, string>();

// An uncertain response must survive reload with the same operation and reviewed revision.
export async function changeAction(org: string, project: string, change: ReleaseChange, action: 'review' | 'approve' | 'reject') {
  const key = `studio:${apiSession()?.user.id}:release:${org}:${project}:${change.id}:${action}:${change.headSha}:${change.baseSha ?? ''}`;
  let operationId: string | null = pendingOperations.get(key) ?? null;
  try { operationId ??= sessionStorage.getItem(key); } catch { /* Storage is optional. */ }
  operationId ??= crypto.randomUUID();
  pendingOperations.set(key, operationId);
  try { sessionStorage.setItem(key, operationId); } catch { /* The mounted review retains its operation below. */ }
  const body = { operationId, headSha: change.headSha, ...(action === 'approve' && change.baseSha ? { baseSha: change.baseSha } : {}) };
  try {
    const value = await request<ReleaseChange>(`${path(org, project)}/${encodeURIComponent(change.id)}/${action}`, { method: 'POST', body: JSON.stringify(body) });
    pendingOperations.delete(key);
    try { sessionStorage.removeItem(key); } catch { /* Storage is optional. */ }
    return value;
  } catch (error) {
    if (error instanceof ApiError && error.status < 500) { pendingOperations.delete(key); try { sessionStorage.removeItem(key); } catch { /* Storage is optional. */ } }
    throw error;
  }
}

export type ReleaseLocation = { view: 'changes' | 'builds' | 'tracks'; change: string | null; track: string | null; file: string | null; imported: boolean; build: string | null; repository: string | null };
export function releaseLocation(): ReleaseLocation {
  const hash = effectiveHash();
  const query = new URLSearchParams(hash.split('?')[1] ?? '');
  return { view: query.get('view') === 'tracks' ? 'tracks' : query.get('view') === 'builds' ? 'builds' : 'changes', change: query.get('change'), track: query.get('track'), file: query.get('file'), imported: query.get('review') === 'imported', build: query.get('build'), repository: query.get('repository') };
}
export function navigateReleases(project: string | null, patch: Partial<ReleaseLocation>, replace = false) {
  const next = { ...releaseLocation(), ...patch };
  if (next.view === 'changes' && !next.imported && project && next.change) {
    navigate(changeUrl({ project, change: next.change, file: next.file }), { replace });
    return;
  }
  const query = new URLSearchParams();
  if (project) query.set('project', project);
  if (next.view === 'tracks') { query.set('view', 'tracks'); if (next.track) query.set('track', next.track); }
  else if (next.view === 'builds') { query.set('view', 'builds'); if (next.build) query.set('build', next.build); if (next.repository) query.set('repository', next.repository); }
  else { if (next.imported) query.set('review', 'imported'); if (next.change) query.set('change', next.change); if (next.file) query.set('file', next.file); }
  const hash = `#releases${query.size ? `?${query}` : ''}`;
  navigate(hashUrl(hash), { replace });
}
