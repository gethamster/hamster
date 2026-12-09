import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { request } from "./api";
import { userMessage } from "./api-errors.mjs";
import { ProjectSettings, type ProjectSettingsProps } from "./components/ProjectSettings";
import { SettingsRow, SettingsSection } from "./components/SettingsSection";
import { DividedList } from "./components/DividedList";
import { PillPicker } from "./components/PillPicker";
import { LoadingPulse } from "./components/LoadingPulse";
import { Switch } from "./components/ui/switch";
import { Button } from "./components/ui/button";

type Settings = {
  enabled: boolean; comparisons: number; compared: number; repaired: number; modelCalls: number; canChange: boolean;
  repairs: { id: string; survivor: string; other: string; reviewedRevision: string; title: string; reason: string; undone: boolean }[];
};

export function KnowledgeMaintenanceSettings(props: ProjectSettingsProps) {
  return <ProjectSettings {...props} title="Knowledge" empty="Choose a project to see its shared knowledge settings.">
    {project => <Maintenance key={project} project={project} />}
  </ProjectSettings>;
}

function Maintenance({ project }: { project: string }) {
  const path = `/api/v1/projects/${project}/knowledge/maintenance`;
  const queryKey = ["knowledge-maintenance", project];
  const client = useQueryClient();
  const query = useQuery({ queryKey, queryFn: ({ signal }) => request<Settings>(path, { signal }) });
  const save = useMutation({
    mutationFn: (values: Pick<Settings, "enabled" | "comparisons">) => request<Settings>(path, { method: "PUT", body: JSON.stringify(values) }),
    onSuccess: data => client.setQueryData(queryKey, data),
  });
  const undo = useMutation({
    mutationFn: (id: string) => request(`${path}/${id}/undo`, { method: "POST" }),
    onSuccess: () => client.invalidateQueries({ queryKey }),
  });
  const data = query.data;
  if (!data) return query.error
    ? <div><p role="alert">{userMessage(query.error)}</p><Button variant="secondary" onClick={() => void query.refetch()}>Try again</Button></div>
    : <LoadingPulse label="Loading knowledge settings…" />;
  const disabled = !data.canChange || save.isPending || undo.isPending;
  const error = save.error ?? undo.error;
  return <div className="grid gap-6">
    <SettingsSection><DividedList as="div" card>
      <SettingsRow label="Maintain shared knowledge" htmlFor="knowledge-maintenance" controlLayout="inline"
        description="Allow Hamster to combine compatible guidance and apply rules already settled by accepted decisions. Each repair keeps its evidence and can be undone."
        control={<Switch id="knowledge-maintenance" checked={data.enabled} disabled={disabled}
          onCheckedChange={enabled => save.mutate({ enabled, comparisons: data.comparisons })} />} />
      {data.enabled && <SettingsRow label="Comparisons per review" description="Hamster checks twice a day. The limit covers model and exact-text comparisons."
        control={<PillPicker ariaLabel="Comparisons per review" value={String(data.comparisons)} disabled={disabled}
          options={Array.from({ length: 12 }, (_, i) => ({ value: String(i + 1), label: String(i + 1) }))}
          onChange={value => save.mutate({ enabled: data.enabled, comparisons: Number(value) })} />} />}
    </DividedList></SettingsSection>
    {error && <p role="alert" className="text-sm text-destructive">{userMessage(error)}</p>}
    {data.compared > 0 && <SettingsSection label="Recent repairs"
      description={[[data.compared, "comparison"], [data.repaired, "repair"], [data.modelCalls, "model call"]].map(([n, label]) => `${n} ${label}${n === 1 ? "" : "s"}`).join(" · ")}>
      <DividedList as="div" card>{data.repairs.map(repair => <SettingsRow key={repair.id}
        label={<a href={`/projects/${project}/knowledge/${repair.survivor}`}>{repair.title}</a>}
        description={<>{repair.reason} <a className="underline" href={`/projects/${project}/knowledge/${repair.other}?version=${repair.reviewedRevision}`}>View evidence</a></>} controlLayout="inline"
        control={repair.undone ? "Undone" : <Button variant="secondary" size="sm" disabled={disabled}
          onClick={() => undo.mutate(repair.id)}>Undo</Button>} />)}</DividedList>
    </SettingsSection>}
  </div>;
}
