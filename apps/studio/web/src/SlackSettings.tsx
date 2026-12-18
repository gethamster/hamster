import { useCallback, useEffect, useId, useMemo, useRef, useState, type FormEvent, type ReactNode } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { ChevronDown, ChevronRight, ExternalLink } from 'lucide-react';
import { SlackGlyph } from './components/brand-glyphs';
import { Button, buttonVariants } from './components/ui/button';
import { Input } from './components/ui/input';
import { NativeSelect } from './components/ui/native-select';
import { toast } from './components/ui/sonner';
import { Field, formClass } from './admin/AdminControls';
import { SettingsRow, SettingsSection, SettingsActions } from './components/SettingsSection';
import { DividedList } from './components/DividedList';
import { DetailRow } from './components/DetailRow';
import { ConfirmInline } from './components/ConfirmInline';
import { sendOnboardingEvent } from './onboarding-beacon';
import { SettingsSkeleton } from './components/SettingsSkeleton';
import { cachedSettings, rememberSettings, settingsKey } from './settings-cache';
import { ProjectPicker } from './components/ProjectPicker';
import { StatusPill } from './components/StatusPill';
import { CopyValue } from './components/CopyValue';
import { EvidenceDialog } from './components/EvidenceDialog';
import { Textarea } from './components/ui/textarea';
import { isAccessRefusal, isTransientError, userMessage } from './api-errors.mjs';
import { runAction } from './run-action';
import { authorizeInPopup } from './authorization-window.mjs';
import { apiSession } from './api';
import { cancelChatApp, connectChat, disconnectChat, loadChat, loadChatAlignmentChannel, loadChatThreadList, resumeChatApp, saveChatAlignmentChannel, saveChatThreadList, startChatApp, updateChatApp, type ChatSettings, type ChatThreadList, type ProjectThreadListMode } from './chat';
import { SetupGuideLink } from './components/SetupGuideLink';
import { settingsQueryKey } from './workspace-query-keys.mjs';
import {
  MISSING_CHANNEL_LABEL,
  SAVED_CHANNEL_LABEL,
  applyProjectOverrideChange,
  buildChannelRoutingOverrides,
  encodeEffectiveProjectChoice,
  formatChannelLabel,
  normalizeProjectDraft,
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

function ChannelRoutingSection({
  kind,
  orgId,
  appName,
  projects,
  busy,
  refreshing,
  queryKey,
  data,
  queryError,
  blocked,
  onSavingChange,
  onSaveFailed,
}: {
  kind: ChannelRoutingKind;
  orgId: string;
  appName: string;
  projects: { id: string; name: string }[];
  busy: boolean;
  refreshing: boolean;
  queryKey: readonly unknown[];
  data: ChatThreadList | undefined;
  /** This section's own read failed (not a Slack refusal). It shows here only. */
  queryError: unknown;
  /** Slack refused. The card shows why once; every section keeps its saved choice, read only. */
  blocked: boolean;
  onSavingChange: (saving: boolean) => void;
  /** A save failed: Slack may have refused the token, which the install row then shows. */
  onSaveFailed: () => void;
}) {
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
  const [overridesOpen, setOverridesOpen] = useState(
    () => Object.keys(projectOverridesFromResponse(data?.projectChannels)).length > 0,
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
    if (Object.keys(nextSavedProjects).length > 0) setOverridesOpen(true);
    if (!savingRef.current) {
      setChannel(nextSaved);
      setProjectDrafts(nextSavedProjects);
    }
  }, [data]);

  const options = data ? (data.options ?? []) : null;
  const problem = data?.problem ?? '';
  const unlinked = data?.unlinked ?? 0;
  const projectMeta = useMemo(() => {
    const nextMeta: Record<string, { problem?: string; unlinked?: number }> = {};
    for (const item of data?.projectChannels ?? []) {
      if (item.problem || (item.unlinked ?? 0) > 0) {
        nextMeta[item.projectId] = { problem: item.problem, unlinked: item.unlinked };
      }
    }
    return nextMeta;
  }, [data?.projectChannels]);

  const multiProject = projects.length > 1;
  // For Alignment / Decisions channel, always allow explicit per-project overrides when at least one project
  // exists so a single-project org with a restricted project can bind an explicit private channel.
  const showProjectOverrides = isAlignment
    ? projects.length > 0 || Object.keys(savedProjects).length > 0
    : multiProject || Object.keys(savedProjects).length > 0;

  const saveFn = isAlignment ? saveChatAlignmentChannel : saveChatThreadList;
  const isSaving = savingField !== null;

  async function persist(fieldKey: string, nextChannel: string, nextProjects: Record<string, ProjectChannelDraft>) {
    if (savingRef.current || busy) return;
    const previousChannel = savedRef.current;
    const previousProjects = savedProjectsRef.current;
    const overridesPayload = showProjectOverrides
      ? buildChannelRoutingOverrides(projects, nextProjects, nextChannel)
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
        isAlignment ? 'Alignment channel saved.' : 'Two-way sync channel saved.',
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
  const allChannels = [...extras, ...listed];
  const invite = appName && appName !== 'the app'
    ? <code className="text-xs">/invite @{appName}</code>
    : '/invite';
  const overrideCount = projects.filter(project => normalizeProjectDraft(projectDrafts[project.id], channel).mode !== 'default').length;

  const sectionLabel = isAlignment ? 'Alignment / Decisions channel' : 'Two-way sync channel';
  const rowLabel = isAlignment ? 'Alignment / Decisions channel' : 'Two-way sync';
  const selectId = isAlignment ? 'slack-alignment-channel' : 'slack-thread-list';
  const projectSelectIdPrefix = isAlignment ? 'slack-alignment-project' : 'slack-thread-list-project';
  const projectRegionLabel = isAlignment
    ? 'Route specific projects to different alignment channels'
    : 'Route specific projects to different channels';

  return <section className="grid" aria-label={sectionLabel}>
    <SettingsRow label={rowLabel} htmlFor={selectId} description={<>
      {isAlignment
        ? (multiProject
            ? 'Post team-wide decision proposals to a private channel by default. Plain replies mirror as comments; approvers click Accept or Reject.'
            : 'Post team-wide decision proposals to a private channel. Plain replies mirror as comments; approvers click Accept or Reject.')
        : (multiProject
            ? 'Sync all projects with a private channel by default. Slack replies post as comments.'
            : 'Sync threads with a private channel. Slack replies post as comments.')}
      {projects.length === 0 && <span className="mt-1 block">
        {isAlignment
          ? 'Create a project in Hamster before turning on an alignment channel.'
          : 'Create a project in Hamster before turning on two-way sync.'}
      </span>}
      {loadError && <span role="alert" className="mt-1 block text-destructive">{loadError}</span>}
      {saveError?.field === 'default' && <span role="alert" className="mt-1 block text-destructive">{saveError.message}</span>}
      {problem && <span role="alert" className="mt-1 block text-destructive">{problem}</span>}
      {!problem && unlinked > 0 && <span className="mt-1 block">
        {isAlignment
          ? (unlinked === 1
              ? '1 unlinked member in this channel — they cannot decide or comment until linked, and restricted projects will fail closed.'
              : `${unlinked} unlinked members in this channel — they cannot decide or comment until linked, and restricted projects will fail closed.`)
          : (unlinked === 1
              ? '1 unlinked member can read but not comment — mention the app to link.'
              : `${unlinked} unlinked members can read but not comment — mention the app to link.`)}
      </span>}
      {!readOnly && options !== null && options.length === 0 && <span className="mt-1 block">
        Invite the app to a private channel with {invite}, then Refresh channels.
      </span>}
    </>} control={<div className="flex flex-wrap items-center gap-2">
      <SaveStatus fieldKey="default" savingField={savingField} />
      <NativeSelect
        id={selectId}
        value={channel}
        disabled={readOnly || busy || isSaving || refreshing || (projects.length === 0 && !saved)}
        onChange={event => {
          const nextChannel = event.target.value.trim();
          if (nextChannel === savedRef.current) return;
          void persist('default', nextChannel, savedProjectsRef.current);
        }}
        className="max-w-64"
      >
        <option value="">Off</option>
        {allChannels.map(option => <option key={option.id} value={option.id}>{formatChannelLabel(option)}</option>)}
      </NativeSelect>
    </div>} />
    {showProjectOverrides && (projects.length > 0 || Object.keys(savedProjects).length > 0) && <div className="px-(--card-inset) pb-3.5">
      <button type="button" aria-expanded={overridesOpen} onClick={() => setOverridesOpen(open => !open)}
        className="inline-flex items-center gap-1.5 text-xs font-medium text-muted-foreground hover:text-foreground">
        {overridesOpen ? <ChevronDown size={14} aria-hidden="true" /> : <ChevronRight size={14} aria-hidden="true" />}
        <span>Route specific projects to different channels</span>
        {overrideCount > 0 && <span className="rounded-full bg-surface-control px-1.5 py-0.5 text-xs font-normal text-foreground">{overrideCount} custom</span>}
      </button>
      {overridesOpen && <div className="mt-2.5 grid gap-2" role="region" aria-label={projectRegionLabel}>
        <p className="m-0 text-xs text-muted-foreground">
          {isAlignment
            ? 'Restricted projects require a dedicated private channel where every human is linked and holds project read access.'
            : "A project's own channel is that project's default. Chief searches every project the conversation can read."}
        </p>
        <div className="divide-y rounded-lg border bg-surface-control/40">
          {projects.map(project => {
            const fieldKey = `project:${project.id}`;
            const draft = projectDrafts[project.id];
            const meta = projectMeta[project.id];
            const savedMatch =
              encodeEffectiveProjectChoice(draft, channel) ===
              encodeEffectiveProjectChoice(savedProjects[project.id], saved);
            return <div key={project.id} className="grid gap-1 px-3 py-2.5">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <label htmlFor={`${projectSelectIdPrefix}-${project.id}`} className="text-sm font-medium">{project.name}</label>
                <div className="flex flex-wrap items-center gap-2">
                  <SaveStatus fieldKey={fieldKey} savingField={savingField} />
                  <NativeSelect
                    size="sm"
                    id={`${projectSelectIdPrefix}-${project.id}`}
                    aria-label={isAlignment ? `${project.name} alignment channel` : `${project.name} channel`}
                    value={encodeEffectiveProjectChoice(draft, channel)}
                    disabled={readOnly || busy || isSaving || refreshing}
                    onChange={event => {
                      const nextProjects = applyProjectOverrideChange(
                        savedProjectsRef.current,
                        project.id,
                        event.target.value,
                        savedRef.current,
                      ) as Record<string, ProjectChannelDraft>;
                      void persist(fieldKey, savedRef.current, nextProjects);
                    }}
                    className="max-w-56"
                  >
                    <option value="off">Off</option>
                    {allChannels.map(option => <option key={option.id} value={`channel:${option.id}`}>{formatChannelLabel(option)}</option>)}
                  </NativeSelect>
                </div>
              </div>
              {saveError?.field === fieldKey && <span role="alert" className="text-xs text-destructive">{saveError.message}</span>}
              {savedMatch && meta?.problem && <span role="alert" className="text-xs text-destructive">{meta.problem}</span>}
              {savedMatch && !meta?.problem && (meta?.unlinked ?? 0) > 0 && <span className="text-xs text-muted-foreground">
                {meta?.unlinked === 1 ? '1 unlinked member in this channel.' : `${meta?.unlinked} unlinked members in this channel.`}
              </span>}
            </div>;
          })}
        </div>
      </div>}
    </div>}
  </section>;
}

/** Links "OAuth & Permissions" in `text` to that page of the Slack app's settings. */
function linkOAuthPermissions(text: string, appId?: string | null) {
  const label = 'OAuth & Permissions';
  const at = text.indexOf(label);
  if (at < 0) return text;
  const href = appId ? `${SLACK_APPS}/${encodeURIComponent(appId)}/oauth` : SLACK_APPS;
  return <>{text.slice(0, at)}<a className="underline" href={href} target="_blank" rel="noreferrer">{label}</a>{text.slice(at + label.length)}</>;
}

function SlackChannelRouting({ orgId, appName, appId, projects, busy, onTokenRefused, onUpdate }: {
  orgId: string;
  appName: string;
  /** The Slack app's ID, when known: a missing permission links to its OAuth & Permissions page. */
  appId?: string | null;
  projects: { id: string; name: string }[];
  busy: boolean;
  /** Slack refused the bot token while listing channels: the install row then shows the warning. */
  onTokenRefused: () => void;
  /** Opens the Update the Slack app form, for a permission only a newer manifest adds. */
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
  // Both sections read the same Slack connection, so a refusal shows once for the card.
  // A read that failed for another reason shows in its own section only.
  const refused = [threadListQuery.data, alignmentQuery.data].find(data => data?.optionsError);
  const blocked = !!refused;
  const problem = refreshError || (refused?.optionsError ?? '');
  const action = refreshError ? undefined : refused?.optionsAction;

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

  return <DividedList as="div" card>
    <SettingsRow
      label="Channel routing"
      description={<>
        Choose which private Slack channels receive thread syncs and team-wide decision cards.
        {problem && <span role="alert" className="mt-1 block text-destructive">{action === 'permissions' ? linkOAuthPermissions(problem, appId) : problem}</span>}
      </>}
      control={<div className="flex flex-wrap items-center gap-2">
        {action === 'update' && <Button size="sm" type="button" disabled={busy} onClick={onUpdate}>Update the Slack app</Button>}
        <Button
          size="sm"
          type="button"
          variant="outline"
          disabled={busy || refreshing || anySaving}
          aria-busy={refreshing}
          onClick={refreshAll}
        >
          Refresh channels
        </Button>
      </div>}
    />
    <ChannelRoutingSection
      key={`thread-list:${orgId}`}
      kind="thread-list"
      orgId={orgId}
      appName={appName}
      projects={projects}
      busy={busy}
      refreshing={refreshing}
      queryKey={threadListQueryKey}
      data={threadListQuery.data}
      queryError={threadListQuery.error}
      blocked={blocked}
      onSavingChange={handleSavingChange}
      onSaveFailed={onTokenRefused}
    />
    <ChannelRoutingSection
      key={`alignment:${orgId}`}
      kind="alignment-channel"
      orgId={orgId}
      appName={appName}
      projects={projects}
      busy={busy}
      refreshing={refreshing}
      queryKey={alignmentQueryKey}
      data={alignmentQuery.data}
      queryError={alignmentQuery.error}
      blocked={blocked}
      onSavingChange={handleSavingChange}
      onSaveFailed={onTokenRefused}
    />
  </DividedList>;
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
  const [projectId, setProjectId] = useState(projects[0]?.id ?? '');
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
  const section = (children: ReactNode) => <SettingsSection label="Slack">{unverifiedNote ? <div className="grid gap-3">{unverifiedNote}{children}</div> : children}</SettingsSection>;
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
      startChatApp(orgId, 'slack', token, projectId || projects[0]?.id || undefined).then(({ authorizeUrl }) => authorizeUrl),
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
    <li>Copy the <b>Access Token</b>, not the Refresh Token. Paste it below. Hamster uses it once and keeps nothing.</li>
  </>;
  const tokenField = <Field label="Access Token"><Input id="slack-config-token" name="configToken" type="password" required autoComplete="off" placeholder="xoxe.xoxp-…" disabled={busy || !settings.available} /></Field>;

  const guided = !settings.available ? <div className="grid gap-3">{unavailable}</div> : <div className="grid gap-4">
    <p className="m-0 text-sm">Hamster makes the Slack app for you. You need an app config token.</p>
    <ol className={stepsClass}>{tokenSteps}<li>Choose <b>Continue to Slack</b>, then <b>Allow</b>.</li></ol>
    <form className={formClass} aria-label="Make the Slack app" aria-describedby={error ? formErrorId : undefined} onSubmit={start}>
      {tokenField}
      {projects.length > 1 && <Field label="Project"><ProjectPicker variant="field" projects={projects} value={projectId} onChange={setProjectId} /></Field>}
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
      meta={settings.available ? 'People ask Hamster from Slack and answer its questions there.' : unavailable}
      actions={!mode && settings.available && <Button size="sm" onClick={() => open('setup')}>Connect</Button>}
      panel={mode === 'setup' ? guided : mode === 'manual' ? <div className="grid gap-4">{settings.available ? manual : unavailable}</div> : null} />}
  </DividedList>);

  const linked = install.linkedPeople === 0 ? 'No one linked yet' : install.linkedPeople === 1 ? '1 person linked' : `${install.linkedPeople} people linked`;
  const workspaceName = install.workspaceName || `Slack workspace ${install.workspaceId ?? ''}`.trim();
  const appSetup = <>
    <div className="grid gap-1"><span className="text-sm font-medium">Request URL</span><span className="text-xs text-muted-foreground">Under Event Subscriptions in your Slack app.</span>{requestUrl}</div>
    <div className="grid gap-1"><span className="text-sm font-medium">App manifest</span>{manifestActions}{manifestContent}</div>
  </>;
  const updateNotes = install.updateAvailable && install.updateNotes.length > 0
    ? <ul className="m-0 list-disc pl-5 text-sm text-muted-foreground">{install.updateNotes.map(note => <li key={note}>{note}</li>)}</ul>
    : install.updateAvailable
      ? <p className="m-0 text-sm text-muted-foreground">Slack scopes and event settings stay in sync with Hamster.</p>
      : null;
  const updateVersion = install.updateAvailable
    ? <p className="m-0 text-sm">App version {install.appVersion} → {install.manifestVersion}.</p>
    : null;
  const manageForm = mode === 'update' ? <div className="grid gap-2"><span className="text-sm font-medium">Update the Slack app</span>{updateVersion}{updateNotes}<p className="m-0 text-sm text-muted-foreground">Hamster needs a short-lived Slack app configuration token to push the new manifest. Your thread list channel and linked people stay as they are.</p><ol className={stepsClass}>{tokenSteps}<li>Choose <b>Update</b>. Slack may ask you to allow the app again.</li></ol>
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
  // Slack refuses the bot token: one warning replaces the healthy row, the hints and Channel routing.
  const refused = !!install.tokenRefused;
  return section(<div className="grid gap-3">
    <DividedList card>
      <DetailRow icon={<SlackGlyph size={16} />} title={reachable && !refused
          ? <span className="flex w-full min-w-0 items-center gap-x-2">
              <span className="min-w-0 truncate">{workspaceName}</span>
              <span className="inline-flex shrink-0 items-center gap-1 font-normal whitespace-nowrap text-muted-foreground">
                <span className="size-1.5 shrink-0 rounded-full bg-success" aria-hidden="true" />
                {linked}
              </span>
            </span>
          : workspaceName}
        meta={refused ? <span role="alert" className="text-destructive">Slack no longer accepts this app. <a className="underline" href={install.reinstallUrl ?? SLACK_APPS} target="_blank" rel="noreferrer">Reinstall it in Slack</a>, then choose <b>Replace credentials</b>.</span> : reachable ? undefined : <StatusPill tone="attention">Needs one step: verify in Slack</StatusPill>}
        actions={<>{refused && !mode && <Button size="sm" disabled={busy} onClick={() => open('replace')}>Replace credentials</Button>}<Button size="sm" variant="secondary" disabled={busy} aria-expanded={mode !== null} onClick={() => open(mode ? null : 'manage')}>{mode ? 'Close' : 'Manage'}</Button></>}
        panel={manageForm}>
        {(mode === 'manage' || advanced || (!mode && (install.updateAvailable || (!reachable && !refused) || (reachable && !refused && (install.projectId || projects.length > 0) && install.linkedPeople === 0)))) && <div className="grid gap-3">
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
          {reachable && !refused && (install.projectId || projects.length > 0) && install.linkedPeople === 0 && !mode && <div role="status" className="grid gap-2 text-sm">
            <span><b>Next:</b> message {appName} in Slack, or add it to a channel:</span>
            <CopyCode text={`/invite @${appName}`} what="Command" />
          </div>}
        </div>}
      </DetailRow>
      {pendingRow}
    </DividedList>
    {!refused && <SlackChannelRouting key={orgId} orgId={orgId} appName={appName} appId={install.appId} projects={projects} busy={busy} onTokenRefused={reload} onUpdate={() => open('update')} />}
  </div>);
}
