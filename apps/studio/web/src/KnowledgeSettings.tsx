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

type Dreaming = { enabled: boolean; comparisons: number; canChange: boolean };

const comparisonOptions = Array.from({ length: 12 }, (_, index) => ({ value: String(index + 1), label: String(index + 1) }));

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
  // One read, of the stored grant only: the page never asks for repair history.
  const query = useQuery({ queryKey, queryFn: ({ signal }) => request<Dreaming>(`${path}?permissionOnly=true`, { signal }) });
  // Turning dreaming on or off keeps the stored budget; changing the budget saves the chosen number.
  const save = useMutation({
    mutationFn: ({ enabled, comparisons, budget }: Pick<Dreaming, "enabled" | "comparisons"> & { budget: boolean }) =>
      request<Dreaming>(budget ? path : `${path}?permissionOnly=true`, { method: "PUT", body: JSON.stringify({ enabled, comparisons }) }),
    onSuccess: data => client.setQueryData(queryKey, { enabled: data.enabled, comparisons: data.comparisons, canChange: data.canChange }),
  });
  const data = query.data;
  const disabled = !data?.canChange || save.isPending;
  return <div className="grid gap-5">
    <SettingsSection>
      <DividedList as="div" card>
        <SettingsRow label="Knowledge dreaming" htmlFor="knowledge-maintenance" controlLayout="inline"
          description="Allow Chief to combine duplicate guidance and apply corrections from accepted decisions during quiet periods. Each repair can be undone from the document’s version history."
          control={data ? <Switch id="knowledge-maintenance" checked={data.enabled} disabled={disabled}
            onCheckedChange={enabled => save.mutate({ enabled, comparisons: data.comparisons, budget: false })} />
            : query.isLoading ? <LoadingPulse label="Loading knowledge dreaming…" />
            : <Button size="sm" variant="secondary" onClick={() => void query.refetch()}>Try again</Button>} />
        {data?.enabled && <SettingsRow label="Comparisons per review" description="Chief reviews about every 12 hours. Each review makes at most this many comparisons."
          control={<PillPicker ariaLabel="Comparisons per review" value={String(data.comparisons)} disabled={disabled} options={comparisonOptions}
            onChange={value => save.mutate({ enabled: data.enabled, comparisons: Number(value), budget: true })} />} />}
      </DividedList>
    </SettingsSection>
    {(query.error || save.error) && <p role="alert" className="text-sm text-destructive">{userMessage(query.error ?? save.error)}</p>}
  </div>;
}
