export type SignalView = "issues" | "incidents" | "inference";
export type SignalRecord = {
  id?: string; issue_id?: string; name?: string; service?: string; model?: string;
  provider?: string; kind?: string; summary?: string; environment?: string; scope?: string;
  status?: string; outcome?: string; timestamp?: string; last_seen_at?: string;
  opened_at?: string; recovered_at?: string; closed_at?: string; closure_reason?: string;
  trace_id?: string; span_id?: string; first_token_ms?: number | null;
  first_byte_ms?: number | null; admission_ms?: number | null; credentials_ms?: number | null;
  upstream_headers_ms?: number | null; downstream_wait_ms?: number | null;
  duration_ms?: number | null; max_chunk_gap_ms?: number | null;
};
export type SignalOccurrence = SignalRecord & { observed_at: string; failed: boolean; source_ref: string };
export type SignalIssue = {
  issue: SignalRecord;
  finding: { id: string; source_ref: string; summary: string; severity?: string; created_at?: string };
  occurrences: SignalOccurrence[];
  incidents: SignalRecord[];
  investigations: (SignalRecord & { hypotheses?: string[]; limitations?: string[]; evidence?: string[] })[];
  resolutions: { id: string; verified_at: string; release_id: string; commit_sha: string; summary: string }[];
};
