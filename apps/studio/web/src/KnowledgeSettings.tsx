import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { apiSession, request } from "./api";
import { userMessage } from "./api-errors.mjs";
import { ProjectSettings, type ProjectSettingsProps } from "./components/ProjectSettings";
import { SettingsRow, SettingsSection } from "./components/SettingsSection";
import { DividedList } from "./components/DividedList";
import { PillPicker } from "./components/PillPicker";
import { LoadingPulse } from "./components/LoadingPulse";
import { Switch } from "./components/ui/switch";
import { Button } from "./components/ui/button";
import { Shimmer } from "./components/Shimmer";
import { dateAndTime } from "./reader-dates.mjs";

type ActiveRun = { id: string; state: "queued" | "running"; trigger: string; startedAt: string; deferredReason?: string };
type Dreaming = {
  enabled: boolean;
  comparisons: number;
  canChange: boolean;
  activeRun?: ActiveRun | null;
  cooldownUntil?: string | null;
  lastReview?: string | null;
};

const comparisonOptions = Array.from({ length: 12 }, (_, index) => ({ value: String(index + 1), label: String(index + 1) }));

function formatClock(iso: string): string {
  const date = new Date(iso);
  return Number.isNaN(date.getTime()) ? iso : date.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
}

/** Settings > Project > Knowledge: how Chief keeps the project's shared knowledge current. */
export function KnowledgeSettings(props: ProjectSettingsProps) {
  return <ProjectSettings {...props} title="Knowledge" empty="No project available">
    {project => <KnowledgeDreaming project={project} />}
  </ProjectSettings>;
}

function KnowledgeDreaming({ project }: { project: string }) {
  const path = `/api/v1/projects/${project}/knowledge/maintenance`;
  const queryKey = ["knowledge-maintenance-permission", apiSession()?.user.id, project];
  const client = useQueryClient();
  // One read, of the stored grant and active-run state: the page never asks for repair history.
  const query = useQuery({
    queryKey,
    queryFn: ({ signal }) => request<Dreaming>(`${path}?permissionOnly=true`, { signal }),
    refetchInterval: q => (q.state.data?.activeRun ? 3000 : false),
  });
  // Turning dreaming on or off keeps the stored budget; changing the budget saves the chosen number.
  const save = useMutation({
    mutationFn: ({ enabled, comparisons, budget }: Pick<Dreaming, "enabled" | "comparisons"> & { budget: boolean }) =>
      request<Dreaming>(budget ? path : `${path}?permissionOnly=true`, { method: "PUT", body: JSON.stringify({ enabled, comparisons }) }),
    onSuccess: data => client.setQueryData<Dreaming>(queryKey, prev => ({
      enabled: data.enabled,
      comparisons: data.comparisons,
      canChange: data.canChange,
      activeRun: data.activeRun ?? prev?.activeRun ?? null,
      cooldownUntil: data.cooldownUntil ?? prev?.cooldownUntil ?? null,
      lastReview: data.lastReview ?? prev?.lastReview ?? null,
    })),
  });
  const runNow = useMutation({
    mutationFn: () => request<{ run: ActiveRun; alreadyActive: boolean }>(`${path}/run`, { method: "POST" }),
    onSuccess: result => client.setQueryData<Dreaming>(queryKey, prev => (prev ? { ...prev, activeRun: result.run } : prev)),
  });
  const data = query.data;
  const disabled = !data?.canChange || save.isPending;
  const activeRun = data?.activeRun ?? null;
  const cooldownMs = data?.cooldownUntil ? new Date(data.cooldownUntil).getTime() : 0;
  const inCooldown = !activeRun && cooldownMs > Date.now();
  const runDescription = activeRun
    ? activeRun.deferredReason ?? `Review ${activeRun.state} (started ${formatClock(activeRun.startedAt)}).`
    : inCooldown && data?.cooldownUntil
      ? `A review finished recently. Next manual review available at ${formatClock(data.cooldownUntil)}.`
      : data?.lastReview
        ? `Run one review now on the background pool. Last reviewed ${dateAndTime(data.lastReview)}.`
        : "Run one review now on the background pool using the configured comparison budget.";
  const runLabel = activeRun
    ? (activeRun.state === "running" ? "Review running" : "Review queued")
    : "Run review now";
  const error = query.error ?? save.error ?? runNow.error;
  return <div className="grid gap-5">
    <SettingsSection>
      <DividedList as="div" card>
        <SettingsRow label="Knowledge dreaming" htmlFor="knowledge-maintenance" controlLayout="inline"
          description="Allow Chief to combine duplicate guidance and apply corrections from accepted decisions on its background schedule. Each repair can be undone from the document’s version history."
          control={data ? <Switch id="knowledge-maintenance" checked={data.enabled} disabled={disabled}
            onCheckedChange={enabled => save.mutate({ enabled, comparisons: data.comparisons, budget: false })} />
            : query.isLoading ? <LoadingPulse label="Loading knowledge dreaming…" />
            : <Button size="sm" variant="secondary" onClick={() => void query.refetch()}>Try again</Button>} />
        {data?.enabled && <SettingsRow label="Comparisons per review" description="Chief reviews about every 12 hours. This limits new comparisons and changes. Chief retries previously missed comparisons first, up to 32 per review."
          control={<PillPicker ariaLabel="Comparisons per review" value={String(data.comparisons)} disabled={disabled} options={comparisonOptions}
            onChange={value => save.mutate({ enabled: data.enabled, comparisons: Number(value), budget: true })} />} />}
        {data?.enabled && <SettingsRow label="Manual review" controlLayout="inline"
          description={<Shimmer active={activeRun?.state === "running" && !activeRun.deferredReason && !query.isError}>{runDescription}</Shimmer>}
          control={<Button size="sm" variant="secondary" disabled={disabled || runNow.isPending || Boolean(activeRun) || inCooldown}
            onClick={() => runNow.mutate()}>{runLabel}</Button>} />}
      </DividedList>
    </SettingsSection>
    {error && <p role="alert" className="text-sm text-destructive">{userMessage(error)}</p>}
  </div>;
}
