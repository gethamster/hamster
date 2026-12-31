export type SignalTab = "traces" | "metrics" | "incidents" | "alerts" | "errors";
export type LegacySignalView = "issues" | "incidents" | "inference";
export type SignalView = SignalTab | LegacySignalView;

export type SignalRecord = {
  id?: string; issue_id?: string; name?: string; service?: string; model?: string;
  provider?: string; kind?: string; summary?: string; environment?: string; scope?: string;
  status?: string; outcome?: string; timestamp?: string; last_seen_at?: string;
  opened_at?: string; last_failure_at?: string; recovered_at?: string; closed_at?: string; closure_reason?: string;
  trace_id?: string; span_id?: string; first_token_ms?: number | null;
  first_byte_ms?: number | null; admission_ms?: number | null; credentials_ms?: number | null;
  upstream_headers_ms?: number | null; downstream_wait_ms?: number | null;
  duration_ms?: number | null; max_chunk_gap_ms?: number | null; evidence?: MetricEvidence | ProductEvidence;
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

export type SignalWindow = { start: string; end: string; scope?: string; environment?: string };
export type SignalSource = { scope: string; environment: string };
export type SignalSources = { items: SignalSource[]; scopes?: string[] };
export type TraceSummary = {
  trace_id: string;
  span_id: string;
  operation: string;
  service: string;
  status: string;
  timestamp: string;
  duration_ms: number;
  scope: string;
  environment: string;
};
export type TraceSpan = TraceSummary & {
  parent_span_id?: string;
  attributes?: Record<string, string | number | boolean>;
  inference?: Partial<SignalRecord>;
};

/** One error an application recorded in a trace. `cut` says that a text was too long: it holds only its start, or is empty. */
export type TraceError = { error_type: string; message: string; stacktrace: string; cut: boolean };
/** `available` is false when this installation's Signals cannot read error details yet. */
export type TraceErrors = { available: boolean; items: TraceError[]; truncated: boolean };

export type MetricType = "gauge" | "sum" | "histogram" | "exponential_histogram" | "summary";
export type MetricDescriptor = { name: string; type: MetricType; unit: string; description?: string };
export type MetricEvidence = SignalWindow & Pick<MetricDescriptor, "name" | "type" | "unit"> & {
  rule_id: string;
  service: string;
  aggregation: string;
  operator: string;
  threshold: number;
  value: number;
};
/** One error group of a product incident. Signals omits the release, revision or trace a group's telemetry did not carry. */
export type ProductErrorGroup = {
  error_type: string; release?: string; source_revision?: string; trace_id?: string; group_id: string;
  count: number; first_seen: string; last_seen: string;
};
/** A product incident's evidence: a failing route or error logs in the project's own software. */
export type ProductEvidence = SignalWindow & {
  rule_id: string;
  service: string;
  operator: string;
  threshold: number;
  value: number;
  product: { route?: string; status_class?: string; requests?: number; errors?: ProductErrorGroup[]; errors_truncated?: boolean };
};
export type MetricPoint = { timestamp: string; value: number | null };
export type MetricSeries = { label: string; points: MetricPoint[] };
export type MetricResponse = {
  series: MetricSeries[];
  attributes: { name: string; values: string[] }[];
  step_seconds: number;
};

export type SignalInvestigation =
  | { kind: "trace"; evidence: SignalWindow & { traceId: string } }
  | { kind: "metric"; evidence: SignalWindow & Pick<MetricDescriptor, "name" | "type" | "unit"> & {
    service?: string; aggregation?: string; attribute?: string; attribute_value?: string; group_by?: string;
  } };

export type SignalSuggestion = {
  id: string;
  kind: string;
  title: string;
  summary?: string;
  status: string;
  thread_id?: string;
  evidence?: unknown;
  created_at?: string;
  finished_at?: string | null;
  /** The member can investigate this failed feedback report again. */
  can_retry?: boolean;
};

export type IncidentWork = {
  thread_id?: string;
  work_state?: string;
  fix_merge_commit?: string;
  merge_verification_unavailable?: boolean;
  status?: string;
  analysis_outcome?: "suggested" | "insufficient_evidence" | "failed" | "unknown";
  /** Chief's summary sentence when it recommended work or found insufficient evidence. */
  analysis_summary?: string;
  /** Why Start work started nothing for this incident when its analysis recommended work. */
  no_start_reason?: "blocked" | "capacity" | "permission" | "timed_out" | "no_repository" | null;
  shipping?: {
    status: "verified" | "unknown";
    thread_id?: string;
    commit?: string;
    rationale?: string;
  };
  releases: {
    build_id: string;
    commit_sha: string;
    artifacts: { name: string; sha256: string }[];
    stage: string;
    verified_at?: string;
  }[];
};
