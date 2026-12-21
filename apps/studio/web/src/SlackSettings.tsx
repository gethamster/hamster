import { useCallback, useEffect, useId, useMemo, useRef, useState, type FormEvent, type ReactNode } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { Check, Copy, ExternalLink, Lock, RefreshCw } from 'lucide-react';
import { SlackGlyph } from './components/brand-glyphs';
import { Button, buttonVariants } from './components/ui/button';
import { Input } from './components/ui/input';
import { NativeSelect } from './components/ui/native-select';
import { toast } from './components/ui/sonner';
import { Field, formClass } from './admin/AdminControls';
import { SettingsSection, SettingsActions } from './components/SettingsSection';
import { DividedList } from './components/DividedList';
import { DetailRow } from './components/DetailRow';
import { ConfirmInline } from './components/ConfirmInline';
import { sendOnboardingEvent } from './onboarding-beacon';
import { SettingsSkeleton } from './components/SettingsSkeleton';
import { cachedSettings, rememberSettings, settingsKey } from './settings-cache';
import { StatusPill } from './components/StatusPill';
import { CopyValue } from './components/CopyValue';
import { EvidenceDialog } from './components/EvidenceDialog';
import { Textarea } from './components/ui/textarea';
import { isAccessRefusal, isTransientError, userMessage } from './api-errors.mjs';
import { runAction } from './run-action';
import { authorizeInPopup } from './authorization-window.mjs';
import { apiSession } from './api';
import { PRODUCT_NAME } from './product-name.mjs';
import { cancelChatApp, connectChat, disconnectChat, loadChat, loadChatAlignmentChannel, loadChatThreadList, resumeChatApp, saveChatAlignmentChannel, saveChatThreadList, startChatApp, updateChatApp, type ChatSettings, type ChatThreadList, type ProjectThreadListMode } from './chat';
import { SetupGuideLink } from './components/SetupGuideLink';
import { settingsQueryKey } from './workspace-query-keys.mjs';
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from './components/ui/table';
import { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger } from './components/ui/tooltip';
import {
  COPY_COMMAND_FEEDBACK_MS,
  DEFAULT_PROJECT_CHOICE,
  MISSING_CHANNEL_LABEL,
  PRIVATE_PROJECT_HINT,
  SAVED_CHANNEL_LABEL,
  applyProjectOverrideChange,
  applyRestrictedDecisionsOverrideChange,
  buildChannelRoutingOverrides,
  encodeProjectSelectValue,
  encodeRestrictedDecisionsSelectValue,
  formatChannelLabel,
  inviteCommand,
  projectOverridesFromResponse,
} from './slack-channel-routing.mjs';

type Settings = ChatSettings<{ manifest: unknown }>;
type Mode = 'setup' | 'manual' | 'manage' | 'replace' | 'disconnect' | 'update' | null;
const SLACK_APPS = 'https://api.slack.com/apps';
/** How often the page checks Slack setup while it waits for Allow, or for Slack to check a by-hand app's Request URL. */
const SETUP_POLL_MS = 5000;
/** Numbered setup steps: the same look for the guided, by-hand and update paths. */
const stepsClass = 'm-0 grid list-decimal gap-2 pl-5 text-sm marker:text-muted-foreground';

/** A command or address to copy: the text in code, and one button. */
function CopyCode({ text, what }: { text: string; what: string }) {
  return <CopyValue value={text} label={what} toastId={`slack:copy:${what}`} />;
}

const external = (href: string, label: string, variant: 'default' | 'outline' | 'ghost' = 'outline') =>
  <a className={buttonVariants({ size: 'sm', variant })} href={href} target="_blank" rel="noreferrer">{label}<ExternalLink size={14} /></a>;

type ProjectChannelDraft = { mode: ProjectThreadListMode; channel: string };
type ChannelRoutingKind = 'thread-list' | 'alignment-channel';

/**
 * Settings → Organization → Agents → Slack: the organization's own internal Slack app (scopes/slack-direct-path-v1.md).
 * Usual setup: paste one Slack configuration token, then allow the app in Slack; Hamster makes the app.
 * By hand: create it from the manifest and paste its bot token and signing secret.
 */
function slackThreadListQueryKey(orgId: string) {
  return settingsQueryKey(orgId, '', apiSession()?.user.id ?? '', 'slack-thread-list');
}

function slackAlignmentChannelQueryKey(orgId: string) {
  return settingsQueryKey(orgId, '', apiSession()?.user.id ?? '', 'slack-alignment-channel');
}

function SaveStatus({ fieldKey, savingField }: {
  fieldKey: string;
  savingField: string | null;
}) {
  if (savingField === fieldKey) {
    return <span role="status" className="text-xs text-muted-foreground">Applying…</span>;
  }
  return null;
}

function linkedLabel(count: number) {
  if (count === 0) return 'No one linked';
  if (count === 1) return '1 linked';
  return `${count} linked`;
}

function CopyInviteChip({ command }: { command: string }) {
  const [copied, setCopied] = useState(false);
  useEffect(() => {
    if (!copied) return;
    const timer = window.setTimeout(() => setCopied(false), COPY_COMMAND_FEEDBACK_MS);
    return () => window.clearTimeout(timer);
  }, [copied]);
  return <span className="inline-flex w-fit items-center rounded-md border bg-surface-control">
    <code className="px-2 py-0.5 font-mono text-xs">{command}</code>
    <Button type="button" variant="ghost" size="icon-xs" aria-label="Copy command" title="Copy command"
      onClick={() => { void navigator.clipboard.writeText(command).then(() => setCopied(true)).catch(() => undefined); }}>
      {copied ? <Check aria-hidden="true" /> : <Copy aria-hidden="true" />}
    </Button>
    <span className="sr-only" aria-live="polite">{copied ? 'Copied' : ''}</span>
  </span>;
}

type ChannelColumn = {
  kind: ChannelRoutingKind;
  channel: string;
  saved: string;
  projectDrafts: Record<string, ProjectChannelDraft>;
  savedProjects: Record<string, ProjectChannelDraft>;
  savingField: string | null;
  saveError: { field: string; message: string } | null;
  loadError: string;
  readOnly: boolean;
  problem: string;
  unlinked: number;
  allChannels: { id: string; name: string }[];
  persist: (fieldKey: string, nextChannel: string, nextProjects: Record<string, ProjectChannelDraft>) => Promise<void>;
};

function useChannelColumn({
  kind,
  orgId,
  projects,
  busy,
  queryKey,
  data,
  queryError,
  blocked,
  restrictedIds,
  onSavingChange,
  onSaveFailed,
}: {
  kind: ChannelRoutingKind;
  orgId: string;
  projects: { id: string; name: string }[];
  busy: boolean;
  queryKey: readonly unknown[];
  data: ChatThreadList | undefined;
  queryError: unknown;
  blocked: boolean;
  restrictedIds?: Set<string>;
  onSavingChange: (saving: boolean) => void;
  onSaveFailed: () => void;
}): ChannelColumn {
  const queryClient = useQueryClient();
  const loadError = queryError ? userMessage(queryError) : '';
  const readOnly = blocked || !!queryError;
  const isAlignment = kind === 'alignment-channel';
  const [channel, setChannel] = useState(() => data?.channel ?? '');
  const [saved, setSaved] = useState(() => data?.channel ?? '');
  const [projectDrafts, setProjectDrafts] = useState<Record<string, ProjectChannelDraft>>(
    () => projectOverridesFromResponse(data?.projectChannels) as Record<string, ProjectChannelDraft>,
  );
  const [savedProjects, setSavedProjects] = useState<Record<string, ProjectChannelDraft>>(
    () => projectOverridesFromResponse(data?.projectChannels) as Record<string, ProjectChannelDraft>,
  );
  const [savingField, setSavingField] = useState<string | null>(null);
  const [saveError, setSaveError] = useState<{ field: string; message: string } | null>(null);

  const alive = useRef(true);
  const savingRef = useRef(false);
  const savedRef = useRef(saved);
  const savedProjectsRef = useRef<Record<string, ProjectChannelDraft>>(savedProjects);
  const names = useRef(new Map<string, string>());
  savedRef.current = saved;
  savedProjectsRef.current = savedProjects;

  useEffect(() => {
    alive.current = true;
    return () => { alive.current = false; };
  }, []);

  useEffect(() => {
    if (!data) return;
    for (const option of data.options ?? []) names.current.set(option.id, option.name);
    const nextSaved = data.channel ?? '';
    const nextSavedProjects = projectOverridesFromResponse(data.projectChannels) as Record<string, ProjectChannelDraft>;
    setSaved(nextSaved);
    setSavedProjects(nextSavedProjects);
    if (!savingRef.current) {
      setChannel(nextSaved);
      setProjectDrafts(nextSavedProjects);
    }
  }, [data]);

  const options = data ? (data.options ?? []) : null;
  const problem = data?.problem ?? '';
  const unlinked = data?.unlinked ?? 0;
  const saveFn = isAlignment ? saveChatAlignmentChannel : saveChatThreadList;
  const showProjectOverrides = projects.length > 0 || Object.keys(savedProjects).length > 0;

  async function persist(fieldKey: string, nextChannel: string, nextProjects: Record<string, ProjectChannelDraft>) {
    if (savingRef.current || busy) return;
    const previousChannel = savedRef.current;
    const previousProjects = savedProjectsRef.current;
    const overridesPayload = showProjectOverrides
      ? buildChannelRoutingOverrides(projects, nextProjects, nextChannel, restrictedIds)
      : undefined;
    savingRef.current = true;
    onSavingChange(true);
    setSavingField(fieldKey);
    setSaveError(null);
    setChannel(nextChannel);
    setProjectDrafts(nextProjects);
    try {
      const result = await saveFn(orgId, nextChannel || null, overridesPayload);
      if (!alive.current) return;
      const persistedChannel = result.channel ?? '';
      const persistedProjects = projectOverridesFromResponse(result.projectChannels) as Record<string, ProjectChannelDraft>;
      setChannel(persistedChannel);
      setSaved(persistedChannel);
      if (showProjectOverrides) {
        setProjectDrafts(persistedProjects);
        setSavedProjects(persistedProjects);
      }
      toast.success(
        isAlignment ? 'Decisions channel saved.' : 'Thread updates channel saved.',
        { id: `slack:${kind}` },
      );
      await queryClient.invalidateQueries({ queryKey, exact: true });
    } catch (err) {
      if (!alive.current) return;
      setChannel(previousChannel);
      setProjectDrafts(previousProjects);
      setSaveError({ field: fieldKey, message: userMessage(err) });
      onSaveFailed();
    } finally {
      savingRef.current = false;
      if (alive.current) {
        setSavingField(null);
        onSavingChange(false);
      }
    }
  }

  const listed = options ?? [];
  const extras: { id: string; name: string }[] = [];
  const referencedIds = [saved, channel];
  for (const map of [savedProjects, projectDrafts]) {
    for (const entry of Object.values(map)) {
      if (entry.mode === 'channel' && entry.channel) referencedIds.push(entry.channel);
    }
  }
  for (const id of referencedIds) {
    if (!id || listed.some(option => option.id === id) || extras.some(option => option.id === id)) continue;
    extras.push({ id, name: names.current.get(id) || (readOnly ? SAVED_CHANNEL_LABEL : MISSING_CHANNEL_LABEL) });
  }

  return {
    kind,
    channel,
    saved,
    projectDrafts,
    savedProjects,
    savingField,
    saveError,
    loadError,
    readOnly,
    problem,
    unlinked,
    allChannels: [...extras, ...listed],
    persist,
  };
}

function ChannelSelect({
  id,
  label,
  value,
  inherit,
  restricted,
  disabled,
  channels,
  onChange,
}: {
  id: string;
  label: string;
  value: string;
  inherit?: boolean;
  restricted?: boolean;
  disabled: boolean;
  channels: { id: string; name: string }[];
  onChange: (value: string) => void;
}) {
  const inheritedShown = !!inherit && value === (restricted ? 'off' : DEFAULT_PROJECT_CHOICE);
  return <NativeSelect
    id={id}
    aria-label={label}
    value={value}
    disabled={disabled}
    onChange={event => onChange(event.target.value)}
    wrapperClassName="w-56 @max-xl/table:w-full"
    className={inheritedShown ? 'w-56 border-dashed text-muted-foreground @max-xl/table:w-full' : 'w-56 @max-xl/table:w-full'}
  >
    {inherit
      ? restricted
        ? <option value="off">Off</option>
        : <>
            <option value={DEFAULT_PROJECT_CHOICE}>Default</option>
            <option value="off">Off</option>
          </>
      : <option value="">Off</option>}
    {channels.map(option => <option key={option.id} value={inherit ? `channel:${option.id}` : option.id}>{formatChannelLabel(option)}</option>)}
  </NativeSelect>;
}

function PrivateProjectLock() {
  return <Tooltip>
    <TooltipTrigger
      type="button"
      aria-label={PRIVATE_PROJECT_HINT}
      title={PRIVATE_PROJECT_HINT}
      className="inline-flex shrink-0 rounded-sm text-muted-foreground hover:bg-hover focus-visible:bg-hover"
    >
      <Lock size={13} aria-hidden="true" />
    </TooltipTrigger>
    <TooltipContent role="tooltip" className="max-w-64">{PRIVATE_PROJECT_HINT}</TooltipContent>
  </Tooltip>;
}

function SlackWorkCard({
  orgId,
  appName,
  appId,
  projects,
  busy,
  workspaceName,
  linkedPeople,
  reachable,
  manageOpen,
  manageLabel,
  onManage,
  manageBody,
  hints,
  onTokenRefused,
  onUpdate,
}: {
  orgId: string;
  appName: string;
  appId?: string | null;
  projects: { id: string; name: string }[];
  busy: boolean;
  workspaceName: string;
  linkedPeople: number;
  reachable: boolean;
  manageOpen: boolean;
  manageLabel: string;
  onManage: () => void;
  manageBody: ReactNode;
  hints: ReactNode;
  onTokenRefused: () => void;
  onUpdate: () => void;
}) {
  const queryClient = useQueryClient();
  const threadListQueryKey = useMemo(() => slackThreadListQueryKey(orgId), [orgId]);
  const alignmentQueryKey = useMemo(() => slackAlignmentChannelQueryKey(orgId), [orgId]);
  const threadListQuery = useQuery<ChatThreadList>({
    queryKey: threadListQueryKey,
    queryFn: ({ signal }) => loadChatThreadList(orgId, signal),
    staleTime: 60_000,
    retry: false,
  });
  const alignmentQuery = useQuery<ChatThreadList>({
    queryKey: alignmentQueryKey,
    queryFn: ({ signal }) => loadChatAlignmentChannel(orgId, signal),
    staleTime: 60_000,
    retry: false,
  });

  const tokenRefused = !!threadListQuery.data?.tokenRefused || !!alignmentQuery.data?.tokenRefused;
  useEffect(() => { if (tokenRefused) onTokenRefused(); }, [tokenRefused, onTokenRefused]);

  const [refreshing, setRefreshing] = useState(false);
  const [refreshError, setRefreshError] = useState('');
  const [savingCount, setSavingCount] = useState(0);
  const alive = useRef(true);
  useEffect(() => {
    alive.current = true;
    return () => { alive.current = false; };
  }, []);

  const handleSavingChange = useCallback((saving: boolean) => {
    setSavingCount(count => Math.max(0, count + (saving ? 1 : -1)));
  }, []);

  const anySaving = savingCount > 0;
  const refused = [threadListQuery.data, alignmentQuery.data].find(data => data?.optionsError);
  const blocked = !!refused;
  const problem = refreshError || (refused?.optionsError ?? '');
  const action = refreshError ? undefined : refused?.optionsAction;
  const restricted = useMemo(() => new Set(alignmentQuery.data?.restrictedProjects ?? []), [alignmentQuery.data?.restrictedProjects]);

  const thread = useChannelColumn({
    kind: 'thread-list', orgId, projects, busy, queryKey: threadListQueryKey,
    data: threadListQuery.data, queryError: threadListQuery.error, blocked,
    onSavingChange: handleSavingChange, onSaveFailed: onTokenRefused,
  });
  const decisions = useChannelColumn({
    kind: 'alignment-channel', orgId, projects, busy, queryKey: alignmentQueryKey,
    data: alignmentQuery.data, queryError: alignmentQuery.error, blocked,
    restrictedIds: restricted,
    onSavingChange: handleSavingChange, onSaveFailed: onTokenRefused,
  });

  const refreshAll = () => {
    if (refreshing || anySaving || busy) return;
    setRefreshing(true);
    setRefreshError('');
    void Promise.allSettled([
      loadChatThreadList(orgId, undefined, { refresh: true }),
      loadChatAlignmentChannel(orgId, undefined, { refresh: true }),
    ])
      .then(([threadResult, alignmentResult]) => {
        if (!alive.current) return;
        if (threadResult.status === 'fulfilled') {
          queryClient.setQueryData(threadListQueryKey, threadResult.value);
        }
        if (alignmentResult.status === 'fulfilled') {
          queryClient.setQueryData(alignmentQueryKey, alignmentResult.value);
        }
        const firstFailure =
          threadResult.status === 'rejected'
            ? threadResult.reason
            : alignmentResult.status === 'rejected'
              ? alignmentResult.reason
              : null;
        if (firstFailure) setRefreshError(userMessage(firstFailure));
      })
      .finally(() => {
        if (alive.current) setRefreshing(false);
      });
  };

  const disabled = busy || anySaving || refreshing;
  const invite = inviteCommand(appName);
  const unlinked = Math.max(thread.unlinked, decisions.unlinked);
  const mention = appName && appName !== 'the app' ? `@${appName}` : 'the app';

  const cellNotes = (column: ChannelColumn, fieldKey: string, extra?: ReactNode) => <>
    <SaveStatus fieldKey={fieldKey} savingField={column.savingField} />
    {column.saveError?.field === fieldKey && <span role="alert" className="text-xs text-destructive">{column.saveError.message}</span>}
    {extra}
  </>;

  const projectMeta = (column: ChannelColumn, projectId: string) => {
    const item = (column.kind === 'thread-list' ? threadListQuery.data : alignmentQuery.data)?.projectChannels?.find(entry => entry.projectId === projectId);
    return item;
  };

  return <DividedList as="div" card>
    <div className="flex flex-wrap items-center gap-2 px-(--card-inset) py-3">
      <SlackGlyph size={16} />
      <span className="list-row-title flex min-w-0 flex-1 flex-wrap items-center gap-x-2">
        <span className="font-medium wrap-anywhere">{workspaceName}</span>
        {reachable && <span className="inline-flex shrink-0 items-center gap-1 font-normal whitespace-nowrap text-muted-foreground">
          <span className="size-1.5 shrink-0 rounded-full bg-success" aria-hidden="true" />
          {linkedLabel(linkedPeople)}
        </span>}
      </span>
      <Button type="button" variant="ghost" size="icon-sm" aria-label="Refresh channel list" title="Refresh channel list"
        disabled={busy || refreshing || anySaving} aria-busy={refreshing} onClick={refreshAll}>
        <RefreshCw aria-hidden="true" />
      </Button>
      <Button size="sm" variant="secondary" disabled={busy} aria-expanded={manageOpen} onClick={onManage}>{manageLabel}</Button>
    </div>
    {(manageBody || hints) && <div className="grid gap-3 px-(--card-inset) pb-3">{manageBody}{hints}</div>}
    {problem && <p role="alert" className="m-0 px-(--card-inset) pb-3 text-sm text-destructive">{action === 'permissions' ? linkOAuthPermissions(problem, appId) : problem}</p>}
    {action === 'update' && <div className="px-(--card-inset) pb-3"><Button size="sm" type="button" disabled={busy} onClick={onUpdate}>Update the Slack app</Button></div>}
    {projects.length === 0 && <p className="m-0 px-(--card-inset) pb-3 text-sm">
      <a className="underline underline-offset-4" href="#settings/projects">Create a project in {PRODUCT_NAME}</a>
      {' '}before choosing Slack channels.
    </p>}
    <TooltipProvider>
    <Table responsive="stacked" surface="plain" aria-label="Slack channel routing">
      <TableHeader>
        <TableRow>
          <TableHead className="w-1/3"><span className="sr-only">Project</span></TableHead>
          <TableHead className="text-left last:text-left">Thread updates<span className="mt-0.5 block text-xs font-normal">New work and progress. Replies become comments.</span></TableHead>
          <TableHead className="text-left last:text-left">Decisions<span className="mt-0.5 block text-xs font-normal">Proposals to accept or reject.</span></TableHead>
        </TableRow>
      </TableHeader>
      <TableBody>
        <TableRow className="bg-surface-control/40">
          <TableCell className="align-top text-left last:text-left @max-xl/table:w-full @max-xl/table:px-(--card-inset)">
            <span className="font-semibold">Default</span>
            <span className="mt-0.5 block text-xs font-normal text-muted-foreground">All projects unless changed below</span>
          </TableCell>
          <TableCell className="align-top text-left last:text-left @max-xl/table:w-full @max-xl/table:px-(--card-inset)">
            <div className="grid gap-1 @max-xl/table:grid-cols-[auto_minmax(0,1fr)] @max-xl/table:items-center @max-xl/table:gap-2">
              <span className="@xl/table:hidden w-32 shrink-0 whitespace-nowrap text-xs text-muted-foreground">Thread updates</span>
              <div className="grid justify-items-start gap-1 @max-xl/table:w-full @max-xl/table:justify-items-stretch">
                {cellNotes(thread, 'default', <>
                  {thread.loadError && <span role="alert" className="text-xs text-destructive">{thread.loadError}</span>}
                  {thread.problem && <span role="alert" className="text-xs text-destructive">{thread.problem}</span>}
                </>)}
                <ChannelSelect id="slack-thread-list" label="Default thread updates" value={thread.channel}
                  disabled={thread.readOnly || disabled || (projects.length === 0 && !thread.saved)}
                  channels={thread.allChannels}
                  onChange={next => { if (next !== thread.saved) void thread.persist('default', next, thread.savedProjects); }} />
              </div>
            </div>
          </TableCell>
          <TableCell className="align-top text-left last:text-left @max-xl/table:w-full @max-xl/table:px-(--card-inset)">
            <div className="grid gap-1 @max-xl/table:grid-cols-[auto_minmax(0,1fr)] @max-xl/table:items-center @max-xl/table:gap-2">
              <span className="@xl/table:hidden w-32 shrink-0 whitespace-nowrap text-xs text-muted-foreground">Decisions</span>
              <div className="grid justify-items-start gap-1 @max-xl/table:w-full @max-xl/table:justify-items-stretch">
                {cellNotes(decisions, 'default', <>
                  {decisions.loadError && <span role="alert" className="text-xs text-destructive">{decisions.loadError}</span>}
                  {decisions.problem && <span role="alert" className="text-xs text-destructive">{decisions.problem}</span>}
                </>)}
                <ChannelSelect id="slack-alignment-channel" label="Default decisions" value={decisions.channel}
                  disabled={decisions.readOnly || disabled || (projects.length === 0 && !decisions.saved)}
                  channels={decisions.allChannels}
                  onChange={next => { if (next !== decisions.saved) void decisions.persist('default', next, decisions.savedProjects); }} />
              </div>
            </div>
          </TableCell>
        </TableRow>
        {projects.map(project => {
          const privateProject = restricted.has(project.id);
          const threadValue = encodeProjectSelectValue(thread.projectDrafts[project.id], thread.channel);
          const decisionsValue = privateProject
            ? encodeRestrictedDecisionsSelectValue(decisions.projectDrafts[project.id])
            : encodeProjectSelectValue(decisions.projectDrafts[project.id], decisions.channel);
          const threadSavedMatch = threadValue === encodeProjectSelectValue(thread.savedProjects[project.id], thread.saved);
          const decisionsSavedMatch = privateProject
            ? decisionsValue === encodeRestrictedDecisionsSelectValue(decisions.savedProjects[project.id])
            : decisionsValue === encodeProjectSelectValue(decisions.savedProjects[project.id], decisions.saved);
          const threadMeta = projectMeta(thread, project.id);
          const decisionsMeta = projectMeta(decisions, project.id);
          return <TableRow key={project.id}>
            <TableCell className="align-top text-left last:text-left font-medium @max-xl/table:w-full @max-xl/table:px-(--card-inset)">
              <span className="inline-flex min-w-0 items-center gap-1">
                <span className="wrap-anywhere">{project.name}</span>
                {privateProject && <PrivateProjectLock />}
              </span>
              {privateProject && <span className="mt-0.5 block text-xs font-normal text-muted-foreground">Private project</span>}
            </TableCell>
            <TableCell className="align-top text-left last:text-left @max-xl/table:w-full @max-xl/table:px-(--card-inset)">
              <div className="grid gap-1 @max-xl/table:grid-cols-[auto_minmax(0,1fr)] @max-xl/table:items-center @max-xl/table:gap-2">
                <span className="@xl/table:hidden w-32 shrink-0 whitespace-nowrap text-xs text-muted-foreground">Thread updates</span>
                <div className="grid justify-items-start gap-1 @max-xl/table:w-full @max-xl/table:justify-items-stretch">
                  {cellNotes(thread, `project:${project.id}`, <>
                    {threadSavedMatch && threadMeta?.problem && <span role="alert" className="text-xs text-destructive">{threadMeta.problem}</span>}
                    {threadSavedMatch && (threadMeta?.unlinked ?? 0) > 0 && <span className="text-xs text-muted-foreground">{threadMeta?.unlinked} not linked</span>}
                  </>)}
                  <ChannelSelect id={`slack-thread-list-project-${project.id}`} label={`${project.name} thread updates`}
                    value={threadValue} inherit disabled={thread.readOnly || disabled} channels={thread.allChannels}
                    onChange={next => {
                      const nextProjects = applyProjectOverrideChange(thread.savedProjects, project.id, next, thread.saved) as Record<string, ProjectChannelDraft>;
                      void thread.persist(`project:${project.id}`, thread.saved, nextProjects);
                    }} />
                </div>
              </div>
            </TableCell>
            <TableCell className="align-top text-left last:text-left @max-xl/table:w-full @max-xl/table:px-(--card-inset)">
              <div className="grid gap-1 @max-xl/table:grid-cols-[auto_minmax(0,1fr)] @max-xl/table:items-center @max-xl/table:gap-2">
                <span className="@xl/table:hidden w-32 shrink-0 whitespace-nowrap text-xs text-muted-foreground">Decisions</span>
                <div className="grid justify-items-start gap-1 @max-xl/table:w-full @max-xl/table:justify-items-stretch">
                  {cellNotes(decisions, `project:${project.id}`, <>
                    {decisionsSavedMatch && decisionsMeta?.problem && <span role="alert" className="text-xs text-destructive">{decisionsMeta.problem}</span>}
                    {decisionsSavedMatch && (decisionsMeta?.unlinked ?? 0) > 0 && <span className="text-xs text-muted-foreground">{decisionsMeta?.unlinked} not linked</span>}
                  </>)}
                  <ChannelSelect id={`slack-alignment-project-${project.id}`} label={`${project.name} decisions`}
                    value={decisionsValue} inherit restricted={privateProject} disabled={decisions.readOnly || disabled} channels={decisions.allChannels}
                    onChange={next => {
                      const nextProjects = (privateProject
                        ? applyRestrictedDecisionsOverrideChange(decisions.savedProjects, project.id, next)
                        : applyProjectOverrideChange(decisions.savedProjects, project.id, next, decisions.saved)) as Record<string, ProjectChannelDraft>;
                      void decisions.persist(`project:${project.id}`, decisions.saved, nextProjects);
                    }} />
                </div>
              </div>
            </TableCell>
          </TableRow>;
        })}
      </TableBody>
    </Table>
    </TooltipProvider>
    <div className="grid gap-2 border-t px-(--card-inset) py-3 text-xs text-muted-foreground">
      <div className="flex flex-wrap items-center gap-2">
        <span>Channel not listed? Invite the app in Slack, then refresh:</span>
        <CopyInviteChip command={invite} />
      </div>
      {unlinked > 0 && <p className="m-0">
        {unlinked === 1
          ? `1 teammate can read but not reply. To link, they mention ${mention} in Slack and sign in from its reply.`
          : `${unlinked} teammates can read but not reply. To link, they mention ${mention} in Slack and sign in from its reply.`}
      </p>}
    </div>
  </DividedList>;
}

/** Links "OAuth & Permissions" in `text` to that page of the Slack app's settings. */
function linkOAuthPermissions(text: string, appId?: string | null) {
  const label = 'OAuth & Permissions';
  const at = text.indexOf(label);
  if (at < 0) return text;
  const href = appId ? `${SLACK_APPS}/${encodeURIComponent(appId)}/oauth` : SLACK_APPS;
  return <>{text.slice(0, at)}<a className="underline" href={href} target="_blank" rel="noreferrer">{label}</a>{text.slice(at + label.length)}</>;
}

export function SlackSettings({ orgId, projects }: { orgId: string; projects: { id: string; name: string }[] }) {
  const queryClient = useQueryClient();
  // The last answer shows at once and the read below refreshes it (settings-cache.ts).
  const cacheKey = settingsKey('chat', 'slack', orgId);
  const [settings, setSettings] = useState<Settings | null>(() => cachedSettings<Settings>(cacheKey));
  const [loadError, setLoadError] = useState('');
  const [retryable, setRetryable] = useState(false);
  const formErrorId = useId();
  const [mode, setMode] = useState<Mode>(null);
  // Set once the update has opened Slack's allow page, so the token form is not a second submit.
  const [updateConsent, setUpdateConsent] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const mounted = useRef(true);
  // The provider's redirect sets `chatInstall=unverified` when Slack sent back an install Hamster did not start.
  // `chatInstall=stale`: a consent link that expired or was already used, so nothing changed.
  const [installNote] = useState(() => new URLSearchParams(window.location.search).get('chatInstall'));
  useEffect(() => {
    if (!installNote) return;
    const url = new URL(window.location.href);
    url.searchParams.delete('chatInstall');
    window.history.replaceState(window.history.state, '', url);
  }, [installNote]);
  useEffect(() => { rememberSettings(cacheKey, settings); }, [cacheKey, settings]);

  const load = useCallback((signal?: AbortSignal) => loadChat<{ manifest: unknown }>(orgId, 'slack', signal)
    .then(data => { if (mounted.current) { setSettings(data); setLoadError(''); } })
    .catch(err => { if (mounted.current && !signal?.aborted) { if (isAccessRefusal(err)) setSettings(null); setLoadError(userMessage(err)); setRetryable(isTransientError(err)); } }), [orgId]);
  // A reload the person did not start (focus, timer) keeps what is on screen when it fails.
  const reload = useCallback(() => loadChat<{ manifest: unknown }>(orgId, 'slack')
    .then(data => { if (mounted.current) setSettings(data); })
    .catch(err => { if (mounted.current && isAccessRefusal(err)) { setSettings(null); setLoadError(userMessage(err)); setRetryable(false); } }), [orgId]);

  useEffect(() => {
    mounted.current = true;
    const controller = new AbortController();
    void load(controller.signal);
    // Setup finishes in Slack: coming back to this tab shows where it stands.
    const refresh = () => { if (document.visibilityState === 'visible') void reload(); };
    document.addEventListener('visibilitychange', refresh);
    return () => { mounted.current = false; controller.abort(); document.removeEventListener('visibilitychange', refresh); };
  }, [load, reload]);

  // Allow, and the Request URL of an app made by hand, happen on Slack's pages, maybe in another window: each clears here without a reload.
  // An app Studio made needs no Request URL step: its first event proves it (confirmed live 2026-11-25).
  const waitingOnSlack = !!settings?.pending || (!!settings?.install && !settings.install.verifiedAt && !settings.install.verifyUrl);
  useEffect(() => {
    if (!waitingOnSlack) return;
    const timer = window.setInterval(() => { if (document.visibilityState === 'visible') void reload(); }, SETUP_POLL_MS);
    return () => window.clearInterval(timer);
  }, [waitingOnSlack, reload]);

  async function act(operation: () => Promise<void>, toastId?: string, success?: { id: string; message: () => string | null }) {
    setBusy(true); setError('');
    try { await runAction(operation, { toastId, onFormError: setError, success }); }
    finally { if (mounted.current) setBusy(false); }
  }
  const open = (next: Mode) => { setError(''); setMode(next); };

  const finishHere = settings?.install ? <>choose <b>Manage</b>, then <b>Replace credentials</b></> : <>choose <b>Connect</b></>;
  const unverifiedNote = installNote === 'unverified' ? <p role="status" className="m-0 text-sm">
    The install started in Slack, so Hamster did not save it. To finish it, {finishHere} here.
  </p> : installNote === 'stale' ? <p role="status" className="m-0 text-sm">
    That Slack link is no longer valid, so nothing changed.{settings?.install ? null : <> To connect Slack, choose <b>Connect</b> here.</>}
  </p> : null;
  const workInSlack = !!settings?.install && !settings.install.tokenRefused;
  const section = (children: ReactNode) => <SettingsSection
    label={workInSlack ? 'Work in Slack' : 'Slack'}
    description={workInSlack ? `${PRODUCT_NAME} posts updates and decisions to these channels. Your team can reply, accept or reject without leaving Slack.` : undefined}
  >{unverifiedNote ? <div className="grid gap-3">{unverifiedNote}{children}</div> : children}</SettingsSection>;
  if (!settings && loadError) return section(<div role="alert" className="flex flex-wrap items-center gap-3 text-sm text-destructive"><span>{loadError}</span>{retryable && <Button size="sm" variant="secondary" onClick={() => { setLoadError(''); void load(); }}>Try again</Button>}</div>);
  if (!settings) return <SettingsSkeleton label="Loading Slack settings" />;
  // An answer without the app's setup (an older or broken server) shows a message, never a crash.
  if (!settings.setup) return section(<p role="alert" className="text-destructive">Slack settings are unavailable. Reload the page.</p>);

  const { install, pending } = settings;
  const manifest = JSON.stringify(settings.setup.manifest, null, 2);
  const appName = (settings.setup.manifest as { display_information?: { name?: string } } | null)?.display_information?.name || 'the app';
  const unavailable = !settings.available && <span role="alert" className="text-sm text-destructive">Credential storage is not set up on this instance, so a Slack app cannot be connected yet. Ask the people who run this installation to set it up. <SetupGuideLink section="slack-teams-and-project-secrets">How to set up credential storage</SetupGuideLink></span>;

  const start = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const token = String(new FormData(event.currentTarget).get('configToken') ?? '').trim();
    const flow = authorizeInPopup(
      startChatApp(orgId, 'slack', token).then(({ authorizeUrl }) => authorizeUrl),
      () => { void load(); },
    );
    void act(async () => { await flow; });
  };
  const update = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const token = String(new FormData(event.currentTarget).get('configToken') ?? '').trim();
    let told = false;
    const finish = async () => {
      const data = await loadChat<{ manifest: unknown }>(orgId, 'slack');
      if (!mounted.current) return;
      setSettings(data);
      // Still waiting on Allow, or the manifest did not land: the form stays the way back.
      if (data.pending || data.install?.updateAvailable) {
        if (data.pending) setUpdateConsent(false);
        return;
      }
      if (told) return;
      told = true;
      setUpdateConsent(false);
      setMode(null);
      void queryClient.invalidateQueries({ queryKey: slackThreadListQueryKey(orgId), exact: true });
      void queryClient.invalidateQueries({ queryKey: slackAlignmentChannelQueryKey(orgId), exact: true });
      toast.success('Slack app updated.', { id: 'slack:update' });
    };
    const flow = authorizeInPopup(
      updateChatApp(orgId, 'slack', token).then(({ authorizeUrl }) => {
        if (!authorizeUrl) {
          void finish();
          return null;
        }
        // The token is spent. Allowing in the popup finishes it; the form is not a second step.
        if (mounted.current) {
          setUpdateConsent(true);
          setMode(null);
        }
        void load();
        return authorizeUrl;
      }),
      () => { void finish(); },
    );
    void act(async () => { await flow; });
  };
  const resume = () => {
    sendOnboardingEvent('slack_setup_started', { orgId });
    const flow = authorizeInPopup(resumeChatApp(orgId, 'slack').then(({ authorizeUrl }) => authorizeUrl), () => { void load(); });
    void act(async () => { await flow; }, 'slack:resume');
  };
  const connect = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    sendOnboardingEvent('slack_setup_started', { orgId });
    const values = new FormData(event.currentTarget);
    void act(async () => {
      const saved = await connectChat<{ manifest: unknown }>(orgId, 'slack', {
        botToken: String(values.get('botToken') ?? '').trim(), signingSecret: String(values.get('signingSecret') ?? '').trim(),
      });
      void queryClient.invalidateQueries({ queryKey: slackThreadListQueryKey(orgId), exact: true });
      void queryClient.invalidateQueries({ queryKey: slackAlignmentChannelQueryKey(orgId), exact: true });
      if (mounted.current) { setSettings(saved); setMode(null); }
    });
  };

  const formError = error && <p id={formErrorId} role="alert" className="text-sm text-destructive">{error}</p>;
  const credentials = <form className={formClass} aria-label="Slack app credentials" aria-describedby={error ? formErrorId : undefined} onSubmit={connect}>
    <Field label="Bot User OAuth Token"><Input id="slack-bot-token" name="botToken" type="password" required autoComplete="off" placeholder="xoxb-…" disabled={busy || !settings.available} /></Field>
    <Field label="Signing Secret"><Input id="slack-signing-secret" name="signingSecret" type="password" required autoComplete="off" disabled={busy || !settings.available} /></Field>
    {formError}
    <SettingsActions busy={busy} disabled={!settings.available} busyLabel="Checking with Slack…" submitLabel={install ? 'Replace' : 'Connect'} onCancel={() => open(install ? 'manage' : null)} />
  </form>;

  const manifestContent = <Textarea aria-label="App manifest" readOnly rows={10} value={manifest} className="font-mono text-xs" onFocus={event => event.currentTarget.select()} />;
  const manifestActions = <div className="flex flex-wrap gap-2">
      <CopyValue value={manifest} label="Manifest" displayValue="Copy manifest" toastId="slack:copy:Manifest" />
      {external(install?.verifyUrl ?? `${SLACK_APPS}?new_app=1`, 'Open Slack', 'ghost')}
  </div>;
  const manifestControls = <div className="grid gap-2">
    {manifestActions}
    <EvidenceDialog label="Show the manifest">{manifestContent}</EvidenceDialog>
  </div>;

  const requestUrl = <CopyCode text={settings.requestUrl} what="Request URL" />;

  const manual = <ol className={stepsClass}>
    <li><span className="grid gap-2"><span>In Slack, choose <b>Create New App</b>, then <b>From a manifest</b>. Paste the manifest.</span>{manifestControls}</span></li>
    <li>Install the app. Copy its <b>Bot User OAuth Token</b> and <b>Signing Secret</b>.</li>
    <li><span className="grid gap-2"><span>Paste them here.</span>{credentials}</span></li>
  </ol>;

  // The two steps that get an app config token; the guided form adds the Slack step after them.
  const tokenSteps = <>
    <li>On <a href={SLACK_APPS} target="_blank" rel="noreferrer" className="inline-flex items-center gap-1 font-medium text-foreground underline underline-offset-4">api.slack.com/apps<ExternalLink size={12} /></a>, find <b>Your App Configuration Tokens</b>. Choose <b>Generate Token</b>.</li>
    <li>Copy the <b>Access Token</b>, not the Refresh Token. Paste it below. {PRODUCT_NAME} uses it once and keeps nothing.</li>
  </>;
  const tokenField = <Field label="Access Token"><Input id="slack-config-token" name="configToken" type="password" required autoComplete="off" placeholder="xoxe.xoxp-…" disabled={busy || !settings.available} /></Field>;

  const guided = !settings.available ? <div className="grid gap-3">{unavailable}</div> : <div className="grid gap-4">
    <p className="m-0 text-sm">{PRODUCT_NAME} makes the Slack app for you. You need an app config token.</p>
    <ol className={stepsClass}>{tokenSteps}<li>Choose <b>Continue to Slack</b>, then <b>Allow</b>.</li></ol>
    <form className={formClass} aria-label="Make the Slack app" aria-describedby={error ? formErrorId : undefined} onSubmit={start}>
      {tokenField}
      {formError}
      <SettingsActions busy={busy} disabled={!settings.available} busyLabel="Making the app…" submitLabel="Continue to Slack" onCancel={() => open(null)} />
    </form>
    <Button size="sm" type="button" variant="link" className="justify-self-start p-0" onClick={() => open('manual')}>Set up by hand instead</Button>
  </div>;

  const pendingRow = pending && <DetailRow icon={<SlackGlyph size={16} />} title="Waiting for you in Slack"
    meta={pending.failure ? <span role="alert" className="text-destructive">{pending.failure}</span> : 'Choose Allow in Slack. This page updates by itself. Closed the Slack window? Choose Continue in Slack.'}
    actions={<>
      <Button size="sm" disabled={busy} onClick={resume}>Continue in Slack</Button>
      <Button size="sm" variant="ghost" disabled={busy} onClick={() => void act(async () => { const saved = await cancelChatApp<{ manifest: unknown }>(orgId, 'slack'); if (mounted.current) setSettings(saved); }, 'slack:cancel')}>Cancel</Button>
    </>} />;

  if (!install) return section(<DividedList card>
    {pendingRow || <DetailRow icon={<SlackGlyph size={16} />} title="Not connected"
      meta={settings.available ? `People ask ${PRODUCT_NAME} from Slack and answer its questions there.` : unavailable}
      actions={!mode && settings.available && <Button size="sm" onClick={() => open('setup')}>Connect</Button>}
      panel={mode === 'setup' ? guided : mode === 'manual' ? <div className="grid gap-4">{settings.available ? manual : unavailable}</div> : null} />}
  </DividedList>);

  const workspaceName = install.workspaceName || `Slack workspace ${install.workspaceId ?? ''}`.trim();
  const appSetup = <>
    <div className="grid gap-1"><span className="text-sm font-medium">Request URL</span><span className="text-xs text-muted-foreground">Under Event Subscriptions in your Slack app.</span>{requestUrl}</div>
    <div className="grid gap-1"><span className="text-sm font-medium">App manifest</span>{manifestActions}{manifestContent}</div>
  </>;
  const updateNotes = install.updateAvailable && install.updateNotes.length > 0
    ? <ul className="m-0 list-disc pl-5 text-sm text-muted-foreground">{install.updateNotes.map(note => <li key={note}>{note}</li>)}</ul>
    : install.updateAvailable
      ? <p className="m-0 text-sm text-muted-foreground">Slack scopes and event settings stay in sync with {PRODUCT_NAME}.</p>
      : null;
  const updateVersion = install.updateAvailable
    ? <p className="m-0 text-sm">App version {install.appVersion} → {install.manifestVersion}.</p>
    : null;
  const manageForm = mode === 'update' ? <div className="grid gap-2"><span className="text-sm font-medium">Update the Slack app</span>{updateVersion}{updateNotes}<p className="m-0 text-sm text-muted-foreground">{PRODUCT_NAME} needs a short-lived Slack app configuration token to push the new manifest. Your thread list channel and linked people stay as they are.</p><ol className={stepsClass}>{tokenSteps}<li>Choose <b>Update</b>. Slack may ask you to allow the app again.</li></ol>
      <form className={formClass} aria-label="Update the Slack app" aria-describedby={error ? formErrorId : undefined} onSubmit={update}>{tokenField}{formError}
        <SettingsActions busy={busy} busyLabel="Updating…" submitLabel="Update" onCancel={() => open('manage')} />
      </form></div>
    : mode === 'replace' ? <div className="grid gap-2"><span className="text-sm font-medium">Replace credentials</span><span className="text-sm text-muted-foreground">After you reinstall the app or change its signing secret. Linked people stay.</span>{credentials}</div>
    : mode === 'disconnect' ? <ConfirmInline label="Disconnect Slack" message="Disconnect Slack? The app stops answering and everyone's Slack link ends." confirmLabel="Disconnect" busy={busy}
      onConfirm={() => void act(async () => { await disconnectChat(orgId, 'slack'); queryClient.removeQueries({ queryKey: slackThreadListQueryKey(orgId), exact: true }); queryClient.removeQueries({ queryKey: slackAlignmentChannelQueryKey(orgId), exact: true }); if (mounted.current) { setSettings({ ...settings, install: null }); setMode(null); } }, 'slack:remove')} onCancel={() => open('manage')} />
    : null;
  // An app Studio made needs neither the Request URL nor the manifest. An app made by hand keeps them in its advanced viewer.
  const advanced = !install.verifyUrl && mode ? <EvidenceDialog label="Advanced: Request URL and manifest">{appSetup}</EvidenceDialog> : null;

  // ponytail: verifyUrl is set only for an app Studio made; Slack sends it events without a Verify step.
  const reachable = !!install.verifiedAt || !!install.verifyUrl;
  // Slack refuses the bot token: one warning replaces the healthy row, the hints and channel routing.
  const refused = !!install.tokenRefused;
  const manageHints = (mode === 'manage' || advanced || (!mode && (install.updateAvailable || (!reachable && !refused) || (reachable && !refused && projects.length > 0 && install.linkedPeople === 0)))) ? <div className="grid gap-3">
    {mode === 'manage' && <div className="flex flex-wrap gap-2">
      {install.updateAvailable && !pending && !updateConsent && <Button size="sm" variant="outline" disabled={busy} onClick={() => open('update')}>Update the Slack app</Button>}
      <Button size="sm" variant="secondary" disabled={busy} onClick={() => open('replace')}>Replace credentials</Button>
      <Button size="sm" variant="secondary" disabled={busy} onClick={() => open('disconnect')}>Disconnect</Button>
    </div>}
    {mode === 'manage' && install.appId && <span className="text-xs text-muted-foreground">
      Slack app ID{' '}
      <a href={`${SLACK_APPS}/${encodeURIComponent(install.appId)}`} target="_blank" rel="noreferrer" className="inline-flex items-center gap-1 font-mono text-foreground underline underline-offset-4">{install.appId}<ExternalLink size={12} aria-hidden="true" /></a>
    </span>}
    {advanced}
    {install.updateAvailable && !mode && !pending && !updateConsent && <div role="status" className="grid gap-2 text-sm">
      <div className="flex flex-wrap items-center gap-2">
        <span>Update available</span>
        <span className="text-muted-foreground">(v{install.appVersion} → v{install.manifestVersion})</span>
        <Button size="sm" variant="outline" onClick={() => open('update')}>Update</Button>
      </div>
      {updateNotes}
    </div>}
    {!reachable && !refused && !mode && <div role="status" className="grid gap-2 text-sm">
      <span>In your Slack app, save this Request URL under <b>Event Subscriptions</b>.</span>{requestUrl}
    </div>}
    {reachable && !refused && projects.length > 0 && install.linkedPeople === 0 && !mode && <div role="status" className="grid gap-2 text-sm">
      <span><b>Next:</b> message {appName} in Slack, or add it to a channel.</span>
    </div>}
  </div> : null;
  if (refused) return section(<div className="grid gap-3">
    <DividedList card>
      <DetailRow icon={<SlackGlyph size={16} />} title={workspaceName}
        meta={<span role="alert" className="text-destructive">Slack no longer accepts this app. <a className="underline" href={install.reinstallUrl ?? SLACK_APPS} target="_blank" rel="noreferrer">Reinstall it in Slack</a>, then choose <b>Replace credentials</b>.</span>}
        actions={<>{!mode && <Button size="sm" disabled={busy} onClick={() => open('replace')}>Replace credentials</Button>}<Button size="sm" variant="secondary" disabled={busy} aria-expanded={mode !== null} onClick={() => open(mode ? null : 'manage')}>{mode ? 'Close' : 'Manage'}</Button></>}
        panel={manageForm}>
        {manageHints}
      </DetailRow>
      {pendingRow}
    </DividedList>
  </div>);
  return section(<div className="grid gap-3">
    <SlackWorkCard
      key={orgId}
      orgId={orgId}
      appName={appName}
      appId={install.appId}
      projects={projects}
      busy={busy}
      workspaceName={workspaceName}
      linkedPeople={install.linkedPeople}
      reachable={reachable}
      manageOpen={mode !== null}
      manageLabel={mode ? 'Close' : 'Manage'}
      onManage={() => open(mode ? null : 'manage')}
      manageBody={manageForm ? <div className="rounded-lg border bg-surface-control p-4">{manageForm}</div> : null}
      hints={!reachable || manageHints ? <>
        {!reachable && <StatusPill tone="attention">Needs one step: verify in Slack</StatusPill>}
        {manageHints}
      </> : null}
      onTokenRefused={reload}
      onUpdate={() => open('update')}
    />
    {pendingRow && <DividedList card>{pendingRow}</DividedList>}
  </div>);
}
