import { useCallback, useEffect, useId, useMemo, useRef, useState, type FormEvent, type ReactNode } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { ChevronDown, ChevronRight, ExternalLink } from 'lucide-react';
import { SlackGlyph } from './components/brand-glyphs';
import { Button, buttonVariants } from './components/ui/button';
import { Input } from './components/ui/input';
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
import { OriginFeedback } from './SlackOriginFeedback';
import { isAccessRefusal, isTransientError, userMessage } from './api-errors.mjs';
import { runAction } from './run-action';
import { authorizeInPopup } from './authorization-window.mjs';
import { apiSession } from './api';
import { cancelChatApp, connectChat, disconnectChat, loadChat, loadChatAlignmentChannel, loadChatThreadList, resumeChatApp, saveChatAlignmentChannel, saveChatThreadList, startChatApp, updateChatApp, type ChatSettings, type ChatThreadList, type ProjectThreadListChannel, type ProjectThreadListMode } from './chat';
import { SetupGuideLink } from './components/SetupGuideLink';
import { settingsQueryKey } from './workspace-query-keys.mjs';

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

const MISSING_CHANNEL_LABEL = 'Saved channel the app is not in';

function formatChannelLabel(option: { id: string; name: string }): string {
  const name = option.name.trim();
  if (!name || name === MISSING_CHANNEL_LABEL || name.startsWith('#')) return name;
  return `#${name}`;
}

/** Normalizes a project override against the active default channel so a choice matching the default stores as inherit. */
function normalizeProjectDraft(draft: ProjectChannelDraft | undefined, defaultChannel: string): ProjectChannelDraft {
  if (!draft || draft.mode === 'default') return { mode: 'default', channel: '' };
  if (draft.mode === 'off') return defaultChannel === '' ? { mode: 'default', channel: '' } : draft;
  if (draft.mode === 'channel' && draft.channel) {
    return draft.channel === defaultChannel ? { mode: 'default', channel: '' } : draft;
  }
  return { mode: 'default', channel: '' };
}

/** Encodes a project's effective choice as a deduplicated plain channel value (`'off'` or `'channel:<id>'`). */
function encodeEffectiveProjectChoice(draft: ProjectChannelDraft | undefined, defaultChannel: string): string {
  const normalized = normalizeProjectDraft(draft, defaultChannel);
  if (normalized.mode === 'off') return 'off';
  if (normalized.mode === 'channel' && normalized.channel) return `channel:${normalized.channel}`;
  return defaultChannel ? `channel:${defaultChannel}` : 'off';
}

/** Decodes a plain channel `<select>` value back into an override (or inherit when it matches `defaultChannel`). */
function decodeEffectiveProjectChoice(value: string, defaultChannel: string): ProjectChannelDraft {
  const defaultValue = defaultChannel ? `channel:${defaultChannel}` : 'off';
  if (value === defaultValue) return { mode: 'default', channel: '' };
  if (value === 'off') return { mode: 'off', channel: '' };
  if (value.startsWith('channel:')) return { mode: 'channel', channel: value.slice('channel:'.length) };
  return { mode: 'default', channel: '' };
}

function projectOverridesFromResponse(items: ProjectThreadListChannel[] | undefined): Record<string, ProjectChannelDraft> {
  const map: Record<string, ProjectChannelDraft> = {};
  for (const item of items ?? []) {
    if (item.mode === 'off') map[item.projectId] = { mode: 'off', channel: '' };
    else if (item.mode === 'channel' && item.channel) map[item.projectId] = { mode: 'channel', channel: item.channel };
  }
  return map;
}

function sameProjectOverrides(
  a: Record<string, ProjectChannelDraft>,
  b: Record<string, ProjectChannelDraft>,
  projects: { id: string }[],
  defaultA: string,
  defaultB: string,
): boolean {
  for (const project of projects) {
    const left = normalizeProjectDraft(a[project.id], defaultA);
    const right = normalizeProjectDraft(b[project.id], defaultB);
    if (left.mode !== right.mode || left.channel !== right.channel) return false;
  }
  return true;
}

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

function ThreadListChannel({ orgId, appName, projects, busy, act }: {
  orgId: string;
  appName: string;
  projects: { id: string; name: string }[];
  busy: boolean;
  act: (
    operation: () => Promise<void>,
    toastId?: string,
    success?: { id: string; message: () => string | null },
  ) => Promise<unknown>;
}) {
  const queryClient = useQueryClient();
  const threadListQueryKey = useMemo(() => slackThreadListQueryKey(orgId), [orgId]);
  const threadListQuery = useQuery<ChatThreadList>({
    queryKey: threadListQueryKey,
    queryFn: ({ signal }) => loadChatThreadList(orgId, signal),
    staleTime: 60_000,
    retry: false,
  });
  const data = threadListQuery.data;
  const [channel, setChannel] = useState(() => data?.channel ?? '');
  const [saved, setSaved] = useState(() => data?.channel ?? '');
  const [projectDrafts, setProjectDrafts] = useState<Record<string, ProjectChannelDraft>>(
    () => projectOverridesFromResponse(data?.projectChannels),
  );
  const [savedProjects, setSavedProjects] = useState<Record<string, ProjectChannelDraft>>(
    () => projectOverridesFromResponse(data?.projectChannels),
  );
  const [overridesOpen, setOverridesOpen] = useState(
    () => Object.keys(projectOverridesFromResponse(data?.projectChannels)).length > 0,
  );
  const [refreshError, setRefreshError] = useState('');
  const [refreshing, setRefreshing] = useState(false);
  const alive = useRef(true);
  const hydrated = useRef(Boolean(data));
  const channelRef = useRef(channel);
  const savedRef = useRef(saved);
  const projectDraftsRef = useRef<Record<string, ProjectChannelDraft>>(projectDrafts);
  const savedProjectsRef = useRef<Record<string, ProjectChannelDraft>>(savedProjects);
  const projectsRef = useRef(projects);
  const names = useRef(new Map<string, string>());
  channelRef.current = channel;
  savedRef.current = saved;
  projectDraftsRef.current = projectDrafts;
  savedProjectsRef.current = savedProjects;
  projectsRef.current = projects;

  useEffect(() => {
    alive.current = true;
    return () => { alive.current = false; };
  }, []);

  useEffect(() => {
    if (!data) return;
    for (const option of data.options ?? []) names.current.set(option.id, option.name);
    const nextSaved = data.channel ?? '';
    const previousSaved = savedRef.current;
    const nextSavedProjects = projectOverridesFromResponse(data.projectChannels);
    const previousSavedProjects = savedProjectsRef.current;
    setSaved(nextSaved);
    setSavedProjects(nextSavedProjects);
    setRefreshError('');
    if (Object.keys(nextSavedProjects).length > 0) setOverridesOpen(true);
    // A choice the admin has not saved stays put. First load and post-save replace the draft.
    if (!hydrated.current || channelRef.current === previousSaved) setChannel(nextSaved);
    if (
      !hydrated.current ||
      sameProjectOverrides(
        projectDraftsRef.current,
        previousSavedProjects,
        projectsRef.current,
        previousSaved,
        previousSaved,
      )
    ) {
      setProjectDrafts(nextSavedProjects);
    }
    hydrated.current = true;
  }, [data]);

  const options = data ? (data.options ?? []) : null;
  const optionsError = refreshError || (threadListQuery.error ? userMessage(threadListQuery.error) : (data?.optionsError ?? ''));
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

  const refresh = () => {
    setRefreshing(true);
    setRefreshError('');
    void loadChatThreadList(orgId, undefined, { refresh: true })
      .then(fresh => {
        if (!alive.current) return;
        queryClient.setQueryData(threadListQueryKey, fresh);
      })
      .catch(err => {
        if (!alive.current) return;
        setRefreshError(userMessage(err));
      })
      .finally(() => { if (alive.current) setRefreshing(false); });
  };
  const multiProject = projects.length > 1;
  const showProjectOverrides = multiProject || Object.keys(savedProjects).length > 0;
  const save = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const next = channel.trim();
    const overridesPayload = showProjectOverrides
      ? projects
          .map(project => {
            const draft = normalizeProjectDraft(projectDrafts[project.id], next);
            return {
              projectId: project.id,
              mode: draft.mode,
              channel: draft.mode === 'channel' ? draft.channel : null,
            };
          })
          .filter(entry => entry.mode !== 'default')
      : undefined;
    // The action id is dismissed a frame after success, so the confirmation uses its own id.
    let said = '';
    void act(async () => {
      const result = await saveChatThreadList(orgId, next || null, overridesPayload);
      if (!alive.current) return;
      const value = result.channel ?? '';
      const nextOverrides = projectOverridesFromResponse(result.projectChannels);
      setChannel(value);
      setSaved(value);
      if (showProjectOverrides) {
        setProjectDrafts(nextOverrides);
        setSavedProjects(nextOverrides);
      }
      const anyActive = Boolean(value) || Object.values(nextOverrides).some(entry => entry.mode === 'channel' && entry.channel);
      said = anyActive ? 'Two-way sync saved.' : 'Two-way sync turned off.';
      await queryClient.invalidateQueries({ queryKey: threadListQueryKey, exact: true });
    }, 'slack:thread-list', { id: 'slack:thread-list:saved', message: () => said || null });
  };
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
    extras.push({ id, name: names.current.get(id) || MISSING_CHANNEL_LABEL });
  }
  const allChannels = [...extras, ...listed];
  const invite = appName && appName !== 'the app'
    ? <code className="text-xs">/invite @{appName}</code>
    : '/invite';
  const unchanged = channel === saved && (!showProjectOverrides || sameProjectOverrides(projectDrafts, savedProjects, projects, channel, saved));
  const anyDraftChannel = channel !== '' || (showProjectOverrides && projects.some(project => {
    const normalized = normalizeProjectDraft(projectDrafts[project.id], channel);
    return normalized.mode === 'channel' && normalized.channel !== '';
  }));
  const needsProject = projects.length === 0 && anyDraftChannel;
  const overrideCount = projects.filter(project => normalizeProjectDraft(projectDrafts[project.id], channel).mode !== 'default').length;
  return <form className="grid" aria-label="Two-way sync channel" onSubmit={save}>
    <SettingsRow label="Two-way sync" htmlFor="slack-thread-list" description={<>
      {multiProject
        ? 'Sync all projects with a private channel by default. Slack replies post as comments.'
        : 'Sync threads with a private channel. Slack replies post as comments.'}
      {projects.length === 0 && <span className="mt-1 block">Create a project in Hamster before turning on two-way sync.</span>}
      {optionsError && <span role="alert" className="mt-1 block text-destructive">{optionsError}</span>}
      {problem && <span role="alert" className="mt-1 block text-destructive">{problem}</span>}
      {!problem && unlinked > 0 && <span className="mt-1 block">
        {unlinked === 1
          ? '1 unlinked member can read but not comment — mention the app to link.'
          : `${unlinked} unlinked members can read but not comment — mention the app to link.`}
      </span>}
      {!optionsError && options !== null && options.length === 0 && <span className="mt-1 block">
        Invite the app to a private channel with {invite}, then Refresh.
      </span>}
    </>} control={<div className="flex flex-wrap items-center gap-2">
      <select id="slack-thread-list" value={channel} disabled={busy || (projects.length === 0 && !saved)} onChange={event => setChannel(event.target.value)}
        className="h-9 max-w-64 rounded-lg border bg-surface-control px-2 text-sm">
        <option value="">Off</option>
        {allChannels.map(option => <option key={option.id} value={option.id}>{formatChannelLabel(option)}</option>)}
      </select>
      <Button size="sm" type="button" variant="outline" disabled={busy || refreshing} aria-busy={refreshing} onClick={refresh}>Refresh</Button>
    </div>} />
    {showProjectOverrides && (projects.length > 0 || Object.keys(savedProjects).length > 0) && <div className="px-(--card-inset) pb-3.5">
      <button type="button" aria-expanded={overridesOpen} onClick={() => setOverridesOpen(open => !open)}
        className="inline-flex items-center gap-1.5 text-xs font-medium text-muted-foreground hover:text-foreground">
        {overridesOpen ? <ChevronDown size={14} aria-hidden="true" /> : <ChevronRight size={14} aria-hidden="true" />}
        <span>Route specific projects to different channels</span>
        {overrideCount > 0 && <span className="rounded-full bg-surface-control px-1.5 py-0.5 text-xs font-normal text-foreground">{overrideCount} custom</span>}
      </button>
      {overridesOpen && <div className="mt-2.5 grid gap-2" role="region" aria-label="Route specific projects to different channels">
        <p className="m-0 text-xs text-muted-foreground">A project&apos;s own channel is that project&apos;s default. Chief searches every project the conversation can read.</p>
        <div className="divide-y rounded-lg border bg-surface-control/40">
          {projects.map(project => {
            const draft = projectDrafts[project.id];
            const meta = projectMeta[project.id];
            const savedMatch =
              encodeEffectiveProjectChoice(draft, channel) ===
              encodeEffectiveProjectChoice(savedProjects[project.id], saved);
            return <div key={project.id} className="grid gap-1 px-3 py-2.5">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <label htmlFor={`slack-thread-list-project-${project.id}`} className="text-sm font-medium">{project.name}</label>
                <select
                  id={`slack-thread-list-project-${project.id}`}
                  aria-label={`${project.name} channel`}
                  value={encodeEffectiveProjectChoice(draft, channel)}
                  disabled={busy}
                  onChange={event => {
                    const nextDraft = decodeEffectiveProjectChoice(event.target.value, channel);
                    setProjectDrafts(current => {
                      const copy = { ...current };
                      if (nextDraft.mode === 'default') delete copy[project.id];
                      else copy[project.id] = nextDraft;
                      return copy;
                    });
                  }}
                  className="h-8 max-w-56 rounded-lg border bg-surface-control px-2 text-sm"
                >
                  <option value="off">Off</option>
                  {allChannels.map(option => <option key={option.id} value={`channel:${option.id}`}>{formatChannelLabel(option)}</option>)}
                </select>
              </div>
              {savedMatch && meta?.problem && <span role="alert" className="text-xs text-destructive">{meta.problem}</span>}
              {savedMatch && !meta?.problem && (meta?.unlinked ?? 0) > 0 && <span className="text-xs text-muted-foreground">
                {meta?.unlinked === 1 ? '1 unlinked member in this channel.' : `${meta?.unlinked} unlinked members in this channel.`}
              </span>}
            </div>;
          })}
        </div>
      </div>}
    </div>}
    <div className="flex flex-wrap items-center justify-end gap-2 border-t px-(--card-inset) py-3">
      <Button size="sm" type="submit" disabled={busy || unchanged || needsProject}>Save changes</Button>
    </div>
  </form>;
}

function AlignmentChannel({ orgId, appName, projects, busy, act }: {
  orgId: string;
  appName: string;
  projects: { id: string; name: string }[];
  busy: boolean;
  act: (
    operation: () => Promise<void>,
    toastId?: string,
    success?: { id: string; message: () => string | null },
  ) => Promise<unknown>;
}) {
  const queryClient = useQueryClient();
  const alignmentQueryKey = useMemo(() => slackAlignmentChannelQueryKey(orgId), [orgId]);
  const alignmentQuery = useQuery<ChatThreadList>({
    queryKey: alignmentQueryKey,
    queryFn: ({ signal }) => loadChatAlignmentChannel(orgId, signal),
    staleTime: 60_000,
    retry: false,
  });
  const data = alignmentQuery.data;
  const [channel, setChannel] = useState(() => data?.channel ?? '');
  const [saved, setSaved] = useState(() => data?.channel ?? '');
  const [projectDrafts, setProjectDrafts] = useState<Record<string, ProjectChannelDraft>>(
    () => projectOverridesFromResponse(data?.projectChannels),
  );
  const [savedProjects, setSavedProjects] = useState<Record<string, ProjectChannelDraft>>(
    () => projectOverridesFromResponse(data?.projectChannels),
  );
  const [overridesOpen, setOverridesOpen] = useState(
    () => Object.keys(projectOverridesFromResponse(data?.projectChannels)).length > 0,
  );
  const [refreshError, setRefreshError] = useState('');
  const [refreshing, setRefreshing] = useState(false);
  const alive = useRef(true);
  const hydrated = useRef(Boolean(data));
  const channelRef = useRef(channel);
  const savedRef = useRef(saved);
  const projectDraftsRef = useRef<Record<string, ProjectChannelDraft>>(projectDrafts);
  const savedProjectsRef = useRef<Record<string, ProjectChannelDraft>>(savedProjects);
  const projectsRef = useRef(projects);
  const names = useRef(new Map<string, string>());
  channelRef.current = channel;
  savedRef.current = saved;
  projectDraftsRef.current = projectDrafts;
  savedProjectsRef.current = savedProjects;
  projectsRef.current = projects;

  useEffect(() => {
    alive.current = true;
    return () => { alive.current = false; };
  }, []);

  useEffect(() => {
    if (!data) return;
    for (const option of data.options ?? []) names.current.set(option.id, option.name);
    const nextSaved = data.channel ?? '';
    const previousSaved = savedRef.current;
    const nextSavedProjects = projectOverridesFromResponse(data.projectChannels);
    const previousSavedProjects = savedProjectsRef.current;
    setSaved(nextSaved);
    setSavedProjects(nextSavedProjects);
    setRefreshError('');
    if (Object.keys(nextSavedProjects).length > 0) setOverridesOpen(true);
    if (!hydrated.current || channelRef.current === previousSaved) setChannel(nextSaved);
    if (
      !hydrated.current ||
      sameProjectOverrides(
        projectDraftsRef.current,
        previousSavedProjects,
        projectsRef.current,
        previousSaved,
        previousSaved,
      )
    ) {
      setProjectDrafts(nextSavedProjects);
    }
    hydrated.current = true;
  }, [data]);

  const options = data ? (data.options ?? []) : null;
  const optionsError = refreshError || (alignmentQuery.error ? userMessage(alignmentQuery.error) : (data?.optionsError ?? ''));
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

  const refresh = () => {
    setRefreshing(true);
    setRefreshError('');
    void loadChatAlignmentChannel(orgId, undefined, { refresh: true })
      .then(fresh => {
        if (!alive.current) return;
        queryClient.setQueryData(alignmentQueryKey, fresh);
      })
      .catch(err => {
        if (!alive.current) return;
        setRefreshError(userMessage(err));
      })
      .finally(() => { if (alive.current) setRefreshing(false); });
  };
  const multiProject = projects.length > 1;
  // Always allow explicit per-project overrides when at least one project exists so a
  // single-project org with a restricted project can bind an explicit private channel.
  const showProjectOverrides = projects.length > 0 || Object.keys(savedProjects).length > 0;
  const save = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const next = channel.trim();
    const overridesPayload = showProjectOverrides
      ? projects
          .map(project => {
            const draft = normalizeProjectDraft(projectDrafts[project.id], next);
            return {
              projectId: project.id,
              mode: draft.mode,
              channel: draft.mode === 'channel' ? draft.channel : null,
            };
          })
          .filter(entry => entry.mode !== 'default')
      : undefined;
    let said = '';
    void act(async () => {
      const result = await saveChatAlignmentChannel(orgId, next || null, overridesPayload);
      if (!alive.current) return;
      const value = result.channel ?? '';
      const nextOverrides = projectOverridesFromResponse(result.projectChannels);
      setChannel(value);
      setSaved(value);
      if (showProjectOverrides) {
        setProjectDrafts(nextOverrides);
        setSavedProjects(nextOverrides);
      }
      const anyActive = Boolean(value) || Object.values(nextOverrides).some(entry => entry.mode === 'channel' && entry.channel);
      said = anyActive ? 'Alignment / Decisions channel saved.' : 'Alignment / Decisions channel turned off.';
      await queryClient.invalidateQueries({ queryKey: alignmentQueryKey, exact: true });
    }, 'slack:alignment-channel', { id: 'slack:alignment-channel:saved', message: () => said || null });
  };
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
    extras.push({ id, name: names.current.get(id) || MISSING_CHANNEL_LABEL });
  }
  const allChannels = [...extras, ...listed];
  const invite = appName && appName !== 'the app'
    ? <code className="text-xs">/invite @{appName}</code>
    : '/invite';
  const unchanged = channel === saved && (!showProjectOverrides || sameProjectOverrides(projectDrafts, savedProjects, projects, channel, saved));
  const anyDraftChannel = channel !== '' || (showProjectOverrides && projects.some(project => {
    const normalized = normalizeProjectDraft(projectDrafts[project.id], channel);
    return normalized.mode === 'channel' && normalized.channel !== '';
  }));
  const needsProject = projects.length === 0 && anyDraftChannel;
  const overrideCount = projects.filter(project => normalizeProjectDraft(projectDrafts[project.id], channel).mode !== 'default').length;
  return <form className="grid" aria-label="Alignment / Decisions channel" onSubmit={save}>
    <SettingsRow label="Alignment / Decisions channel" htmlFor="slack-alignment-channel" description={<>
      {multiProject
        ? 'Post team-wide decision proposals to a private channel by default. Plain replies mirror as comments; approvers click Accept or Reject.'
        : 'Post team-wide decision proposals to a private channel. Plain replies mirror as comments; approvers click Accept or Reject.'}
      {projects.length === 0 && <span className="mt-1 block">Create a project in Hamster before turning on an alignment channel.</span>}
      {optionsError && <span role="alert" className="mt-1 block text-destructive">{optionsError}</span>}
      {problem && <span role="alert" className="mt-1 block text-destructive">{problem}</span>}
      {!problem && unlinked > 0 && <span className="mt-1 block">
        {unlinked === 1
          ? '1 unlinked member in this channel — they cannot decide or comment until linked, and restricted projects will fail closed.'
          : `${unlinked} unlinked members in this channel — they cannot decide or comment until linked, and restricted projects will fail closed.`}
      </span>}
      {!optionsError && options !== null && options.length === 0 && <span className="mt-1 block">
        Invite the app to a private channel with {invite}, then Refresh.
      </span>}
    </>} control={<div className="flex flex-wrap items-center gap-2">
      <select id="slack-alignment-channel" value={channel} disabled={busy || (projects.length === 0 && !saved)} onChange={event => setChannel(event.target.value)}
        className="h-9 max-w-64 rounded-lg border bg-surface-control px-2 text-sm">
        <option value="">Off</option>
        {allChannels.map(option => <option key={option.id} value={option.id}>{formatChannelLabel(option)}</option>)}
      </select>
      <Button size="sm" type="button" variant="outline" disabled={busy || refreshing} aria-busy={refreshing} onClick={refresh}>Refresh</Button>
    </div>} />
    {showProjectOverrides && (projects.length > 0 || Object.keys(savedProjects).length > 0) && <div className="px-(--card-inset) pb-3.5">
      <button type="button" aria-expanded={overridesOpen} onClick={() => setOverridesOpen(open => !open)}
        className="inline-flex items-center gap-1.5 text-xs font-medium text-muted-foreground hover:text-foreground">
        {overridesOpen ? <ChevronDown size={14} aria-hidden="true" /> : <ChevronRight size={14} aria-hidden="true" />}
        <span>Route specific projects to different channels</span>
        {overrideCount > 0 && <span className="rounded-full bg-surface-control px-1.5 py-0.5 text-xs font-normal text-foreground">{overrideCount} custom</span>}
      </button>
      {overridesOpen && <div className="mt-2.5 grid gap-2" role="region" aria-label="Route specific projects to different alignment channels">
        <p className="m-0 text-xs text-muted-foreground">Restricted projects require a dedicated private channel where every human is linked and holds project read access.</p>
        <div className="divide-y rounded-lg border bg-surface-control/40">
          {projects.map(project => {
            const draft = projectDrafts[project.id];
            const meta = projectMeta[project.id];
            const savedMatch =
              encodeEffectiveProjectChoice(draft, channel) ===
              encodeEffectiveProjectChoice(savedProjects[project.id], saved);
            return <div key={project.id} className="grid gap-1 px-3 py-2.5">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <label htmlFor={`slack-alignment-project-${project.id}`} className="text-sm font-medium">{project.name}</label>
                <select
                  id={`slack-alignment-project-${project.id}`}
                  aria-label={`${project.name} alignment channel`}
                  value={encodeEffectiveProjectChoice(draft, channel)}
                  disabled={busy}
                  onChange={event => {
                    const nextDraft = decodeEffectiveProjectChoice(event.target.value, channel);
                    setProjectDrafts(current => {
                      const copy = { ...current };
                      if (nextDraft.mode === 'default') delete copy[project.id];
                      else copy[project.id] = nextDraft;
                      return copy;
                    });
                  }}
                  className="h-8 max-w-56 rounded-lg border bg-surface-control px-2 text-sm"
                >
                  <option value="off">Off</option>
                  {allChannels.map(option => <option key={option.id} value={`channel:${option.id}`}>{formatChannelLabel(option)}</option>)}
                </select>
              </div>
              {savedMatch && meta?.problem && <span role="alert" className="text-xs text-destructive">{meta.problem}</span>}
              {savedMatch && !meta?.problem && (meta?.unlinked ?? 0) > 0 && <span className="text-xs text-muted-foreground">
                {meta?.unlinked === 1 ? '1 unlinked member in this channel.' : `${meta?.unlinked} unlinked members in this channel.`}
              </span>}
            </div>;
          })}
        </div>
      </div>}
    </div>}
    <div className="flex flex-wrap items-center justify-end gap-2 border-t px-(--card-inset) py-3">
      <Button size="sm" type="submit" disabled={busy || unchanged || needsProject}>Save changes</Button>
    </div>
  </form>;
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

  const section = (children: ReactNode) => <SettingsSection label="Slack">{children}</SettingsSection>;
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
  return section(<div className="grid gap-3">
    <DividedList card>
      <DetailRow icon={<SlackGlyph size={16} />} title={reachable
          ? <span className="flex w-full min-w-0 items-center gap-x-2">
              <span className="min-w-0 truncate">{workspaceName}</span>
              <span className="inline-flex shrink-0 items-center gap-1 font-normal whitespace-nowrap text-muted-foreground">
                <span className="size-1.5 shrink-0 rounded-full bg-success" aria-hidden="true" />
                {linked}
              </span>
            </span>
          : workspaceName}
        meta={reachable ? undefined : <StatusPill tone="attention">Needs one step: verify in Slack</StatusPill>}
        actions={<Button size="sm" variant="secondary" disabled={busy} aria-expanded={mode !== null} onClick={() => open(mode ? null : 'manage')}>{mode ? 'Close' : 'Manage'}</Button>}
        panel={manageForm}>
        {(mode === 'manage' || advanced || (!mode && (install.updateAvailable || !reachable || (reachable && (install.projectId || projects.length > 0) && install.linkedPeople === 0)))) && <div className="grid gap-3">
          {mode === 'manage' && <div className="flex flex-wrap gap-2">
            {install.updateAvailable && !pending && !updateConsent && <Button size="sm" variant="outline" disabled={busy} onClick={() => open('update')}>Update the Slack app</Button>}
            <Button size="sm" variant="secondary" disabled={busy} onClick={() => open('replace')}>Replace credentials</Button>
            <Button size="sm" variant="secondary" disabled={busy} onClick={() => open('disconnect')}>Disconnect</Button>
          </div>}
          {advanced}
          {install.updateAvailable && !mode && !pending && !updateConsent && <div role="status" className="grid gap-2 text-sm">
            <div className="flex flex-wrap items-center gap-2">
              <span>Update available</span>
              <span className="text-muted-foreground">(v{install.appVersion} → v{install.manifestVersion})</span>
              <Button size="sm" variant="outline" onClick={() => open('update')}>Update</Button>
            </div>
            {updateNotes}
          </div>}
          {!reachable && !mode && <div role="status" className="grid gap-2 text-sm">
            <span>In your Slack app, save this Request URL under <b>Event Subscriptions</b>.</span>{requestUrl}
          </div>}
          {reachable && (install.projectId || projects.length > 0) && install.linkedPeople === 0 && !mode && <div role="status" className="grid gap-2 text-sm">
            <span><b>Next:</b> message {appName} in Slack, or add it to a channel:</span>
            <CopyCode text={`/invite @${appName}`} what="Command" />
          </div>}
        </div>}
      </DetailRow>
      {pendingRow}
    </DividedList>
    <DividedList as="div" card>
      <ThreadListChannel key={orgId} orgId={orgId} appName={appName} projects={projects} busy={busy} act={act} />
      <AlignmentChannel key={`align:${orgId}`} orgId={orgId} appName={appName} projects={projects} busy={busy} act={act} />
      <OriginFeedback orgId={orgId} />
    </DividedList>
  </div>);
}
