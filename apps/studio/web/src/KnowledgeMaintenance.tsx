import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { apiSession, request } from "./api";
import { userMessage } from "./api-errors.mjs";
import { knowledgeUrl } from "./navigation.mjs";
import { SettingsRow, SettingsSection } from "./components/SettingsSection";
import { DividedList } from "./components/DividedList";
import { LoadingPulse } from "./components/LoadingPulse";
import { Switch } from "./components/ui/switch";
import { Button } from "./components/ui/button";

type Permission = { enabled: boolean; comparisons: number; canChange: boolean };
type Repair = { id: string; survivor: string; other: string; resultRevision: string; reviewedRevision: string; reason: string; undone: boolean };

export function MaintenancePermission({ project }: { project: string }) {
  const path = `/api/v1/projects/${project}/knowledge/maintenance?permissionOnly=true`;
  const queryKey = ["knowledge-maintenance-permission", apiSession()?.user.id, project];
  const client = useQueryClient();
  const query = useQuery({ queryKey, queryFn: ({ signal }) => request<Permission>(path, { signal }) });
  const save = useMutation({
    mutationFn: (input: Pick<Permission, "enabled" | "comparisons">) => request<Permission>(path, { method: "PUT", body: JSON.stringify(input) }),
    onSuccess: data => client.setQueryData(queryKey, data),
  });
  const data = query.data;
  return <SettingsSection label="Chief">
    <DividedList as="div" card><SettingsRow label="Knowledge dreaming" htmlFor="knowledge-maintenance" controlLayout="inline"
      description="Allow Chief to combine duplicate guidance and apply corrections from accepted decisions during quiet periods."
      control={data ? <Switch id="knowledge-maintenance" checked={data.enabled} disabled={!data.canChange || save.isPending}
        onCheckedChange={enabled => save.mutate({ enabled, comparisons: data.comparisons })} />
        : query.isLoading ? <LoadingPulse label="Loading permission…" />
        : <Button size="sm" variant="secondary" onClick={() => void query.refetch()}>Try again</Button>} /></DividedList>
    {(query.error || save.error) && <p role="alert" className="text-sm text-destructive">{userMessage(query.error ?? save.error)}</p>}
  </SettingsSection>;
}

export function VersionRepair({ project, document, revision }: { project: string; document: string; revision: string }) {
  const client = useQueryClient();
  const session = apiSession();
  const path = `/api/v1/projects/${project}/knowledge/maintenance`;
  const queryKey = ["knowledge-maintenance-repair", session?.user.id, project, document, revision];
  const query = useQuery({ queryKey, queryFn: ({ signal }) => request<{ repairs: Repair[]; canChange: boolean }>(
    `${path}?document=${encodeURIComponent(document)}&revision=${encodeURIComponent(revision)}`, { signal }),
  });
  const undo = useMutation({
    mutationFn: (id: string) => request(`${path}/${id}/undo`, { method: "POST" }),
    onSuccess: async () => {
      await Promise.all([
        client.invalidateQueries({ queryKey: ["knowledge-maintenance-repair", session?.user.id, project] }),
        client.invalidateQueries({ queryKey: ["knowledge", session?.user.id], predicate: q => q.queryKey[3] === project }),
      ]);
    },
  });
  if (query.error) return <div role="alert">{userMessage(query.error)} <Button size="sm" variant="secondary" onClick={() => void query.refetch()}>Try again</Button></div>;
  const repair = query.data?.repairs.find(r => r.resultRevision === revision && (r.survivor === document || r.other === document));
  if (!repair) return null;
  return <div className="grid gap-2 text-sm">
    <p>{repair.reason}</p>
    <div className="flex items-center gap-3">
      <a className="underline" href={knowledgeUrl({ project, doc: repair.other, version: repair.reviewedRevision })}>View evidence</a>
      {repair.undone ? <span>Repair undone</span> : query.data?.canChange && <Button size="sm" variant="secondary"
        disabled={undo.isPending} onClick={() => undo.mutate(repair.id)}>Undo repair</Button>}
    </div>
    {undo.error && <p role="alert" className="text-destructive">{userMessage(undo.error)}</p>}
  </div>;
}
