import { useProjectSelection } from "./components/useProjectSelection";
import { gitHubCallbackPage, gitHubCallbackPending, restoreChiefGitHubReturnHash } from './github';
import { toast } from "./components/ui/sonner";
import { leavesSettingsToPageBeneath, recordSettingsLinkReturn, settingsPageFromHash, settingsProjectFromHash, settingsTabFromHash, type SettingsPage, type SettingsTab } from "./settings-route";
import { pendingProviderConnectionKey } from "./auth/identity-client";
import { conversationContent, conversationMessages, conversationResource, conversationRows, reconcileConversations, conversationForRecord } from "./conversations.mjs";
import { readThreadGroup, saveThreadGroup } from "./list-preferences.mjs";
import { statusGroup, statusGroupOrder, statusTone, threadListPresentation, threadRows } from "./thread-list-presentation.mjs";
import { acceptedThreadObservations, mergeThreadList, newerThread, summaryOf } from "./thread-list-merge.mjs";
import { pollActivity } from "./activity-poll.mjs";
import type { ConversationNode, ThreadDetail, ThreadSummary } from "./thread-shapes";
import { THREAD_SLOT } from "./thread-shapes";
import type { Compose } from "./RowActionDialog";
import { runAction } from "./run-action";
import { ThreadTable, type ThreadSort, type ThreadTableRow } from "./ThreadTable";
import { EmptyList } from "./components/EmptyList";
import { DEFAULT_THREAD_FILTER, ThreadInbox } from "./ThreadInbox";
import { type PinTarget, type Section } from "./PinButton";
import { useFirstModelChoice } from "./useFirstModelChoice";
import { ThreadActivityRead, useThreadActivityStatus } from "./useThreadActivityStatus";
import { ThreadActivityIndicator } from "./components/ThreadActivityIndicator";
import { lazy, Suspense, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { MessageCircle } from "lucide-react";
import { Button } from "@/components/ui/button";
import { WorkspaceNavigation, type PrefetchableSection } from "./components/WorkspaceNavigation";
import { CreateProjectDialog } from "./components/CreateProjectDialog";
import { PageShell } from "./components/PageShell";
import { PageContent } from "./components/PageContent";
import { PageHeader } from "./components/PageHeader";
import { StatusPill } from "./components/StatusPill";
import { ThreadBackButton } from "./components/ThreadNavigation";
import { LoadingPulse } from "./components/LoadingPulse";
import { StandaloneLoadingShell } from "./components/LoadingShell";
import { THREAD_PAGE_SIZE, THREAD_POLL_LIMIT, mergePolledPage, pollLimit, readCachedList, threadListUrl, writeCachedList } from "./thread-list-cache.mjs";
import { tabCache } from "./tab-cache.mjs";
import { TabCacheBoundary } from "./components/TabCacheBoundary";
import { filterByOwner, filterThreads, pickStatuses, sortThreads, threadRoute } from "./threads.mjs";
import { useQueryClient } from "@tanstack/react-query";
import { ApiError, request, requestConditional, command as apiCommand, resendCommand } from "./api";
import { observeThreadRead, retryThreadMessage, sendThreadMessage } from "./thread-message-send";
import { trackThreadRequest } from "./thread-requests.mjs";
import { wakeForThread } from "./chief-wake";
import { deliveryAgentTakes } from "./work-summary-text.mjs";
import { ThreadScopeContext, UncertainLinesContext, useUncertainLines, type UncertainScope } from "./thread-action";
import { useAuth } from "./auth/AuthBoundary";
import { releasesRoute } from "./managed-releases";
import { loadChanges, navigateReleases, releaseLocation } from "./release-changes";
import { releasesChangesKey, settingsQueryKey, signalsQueryKey, threadDetailKey } from "./workspace-query-keys.mjs";
import { applyOptimisticThreadClosure } from "./optimistic-ui.mjs";
import { isSignalsHash, signalsHash, signalsRoute } from "./signals.mjs";
import { isKnowledgeHash, knowledgeRoute } from "./knowledge.mjs";
import { isSystemHash, systemHash, systemRoute } from "./system-route.mjs";
import { currentRouteUrl, effectiveHash, hashUrl, navigate, normalizeLegacyHashInPlace, parseCanonicalPath, subscribeNavigation, threadUrl } from "./navigation.mjs";
import { projectOrganization, settingsLinkPage, settingsOrganization } from "./project-selection.mjs";
import { useIntelligence } from "./agent-intelligence";
import { IntelligenceInbox, pendingInbox } from "./IntelligenceInbox";
import { failedReadOutcome, isAccessRefusal, userMessage } from "./api-errors.mjs";
import { useFirstRun } from "./first-run";
import { loadAgentConnections, saveBrowserOnlyChoice, type AgentConnectionsData } from "./agent-connections";
import { loadSlackDirectMessages, type SlackDirectMessages } from "./chat";
import {
  clearPendingInviteConnect,
  hasPendingInviteConnect,
  isAgentOrSlackConnected,
  shouldShowPostInviteModal,
  shouldShowSidebarConnect,
} from "./post-invite-connect.mjs";
// The index's registry stays in its lazy chunk; App only needs to know the hash is the index's.
const isIndexHash = (hash: string) => /^#dev\/components(?:\?|$)/.test(hash);
const threadScope = (threadId: string): UncertainScope => ({ kind: "thread", threadId });
const McpAppsIndex = lazy(() => import("./McpAppsIndex").then(module => ({ default: module.McpAppsIndex })));
const loadSignals = () => import("./SignalsPage");
const loadReleases = () => import("./ManagedReleases");
const loadKnowledge = () => import("./KnowledgePage");
const loadSystem = () => import("./SystemConversation");
const SignalsPage = lazy(() => loadSignals().then(module => ({ default: module.SignalsPage })));
const ManagedReleases = lazy(() => loadReleases().then(module => ({ default: module.ManagedReleases })));
const KnowledgePage = lazy(() => loadKnowledge().then(module => ({ default: module.KnowledgePage })));
const SettingsPanel = lazy(() => import("./SettingsPanel").then(module => ({ default: module.SettingsPanel })));
const SystemConversation = lazy(() => loadSystem().then(module => ({ default: module.SystemConversation })));
const HostedDashboard = lazy(() => import("./auth/HostedDashboard").then(module => ({ default: module.HostedDashboard })));
const SharedDocument = lazy(() => import("./SharedDocument").then(module => ({ default: module.SharedDocument })));
const DecisionRequest = lazy(() => import("./DecisionRequest").then(module => ({ default: module.DecisionRequest })));
const EmailConfirmations = lazy(() => import("./EmailConfirmations").then(module => ({ default: module.EmailConfirmations })));
const ChatLink = lazy(() => import("./ChatLink").then(module => ({ default: module.ChatLink })));
const GlobalSearchDialog = lazy(() => import("./chief/GlobalSearchDialog").then(module => ({ default: module.GlobalSearchDialog })));
const FirstProject = lazy(() => import("./FirstProject").then(module => ({ default: module.FirstProject })));
const FirstModel = lazy(() => import("./FirstModel").then(module => ({ default: module.FirstModel })));
const PostInviteConnectModal = lazy(() => import("./PostInviteConnectModal").then(module => ({ default: module.PostInviteConnectModal })));
const RowActionDialog = lazy(() => import("./RowActionDialog").then(module => ({ default: module.RowActionDialog })));
const loadDetail = () => import("./ThreadDetail");
const Detail = lazy(() => loadDetail().then(module => ({ default: module.Detail })));

const ScreenFallback = <StandaloneLoadingShell label="Loading…" />;
const SurfaceFallback = <PageContent fill><LoadingPulse label="Loading…" /></PageContent>;

function RetainedPage({ active, children }: { active: boolean; children: ReactNode }) {
  const [visited, setVisited] = useState(active);
  useEffect(() => { if (active) setVisited(true); }, [active]);
  return active || visited
    ? <div hidden={!active} inert={!active} style={{ display: active ? "contents" : "none" }}>{children}</div>
    : null;
}

export default function App() {
  const { session } = useAuth();
  const [documentId, setDocumentId] = useState(() => new URLSearchParams(window.location.hash.slice(1)).get("document"));
  const [decisionId, setDecisionId] = useState(() => new URLSearchParams(window.location.hash.slice(1)).get("decision"));
  const [emails, setEmails] = useState(() => window.location.hash === "#email");
  const [chatLink, setChatLink] = useState(() => new URLSearchParams(window.location.hash.slice(1)).get("chatLink"));
  const [designIndex, setDesignIndex] = useState(() => isIndexHash(window.location.hash));
  useEffect(() => {
    const route = () => {
      const parameters = new URLSearchParams(window.location.hash.slice(1));
      setDocumentId(parameters.get("document"));
      setDecisionId(parameters.get("decision"));
      setEmails(window.location.hash === "#email");
      setChatLink(parameters.get("chatLink"));
      setDesignIndex(isIndexHash(window.location.hash));
    };
    window.addEventListener("hashchange", route);
    return () => window.removeEventListener("hashchange", route);
  }, []);
  if (emails) return <Suspense fallback={ScreenFallback}><EmailConfirmations /></Suspense>;
  if (chatLink) return <Suspense fallback={ScreenFallback}><ChatLink key={chatLink} token={chatLink} /></Suspense>;
  if (designIndex) return <Suspense fallback={ScreenFallback}><McpAppsIndex /></Suspense>;
  if (session.federationMode === 'dashboard') return <Suspense fallback={ScreenFallback}><HostedDashboard /></Suspense>;
  if (decisionId !== null) return <Suspense fallback={ScreenFallback}><DecisionRequest key={decisionId} decisionId={decisionId} /></Suspense>;
  // A kept copy this build cannot render drops the tab's kept copies once, instead of blanking the app.
  return documentId === null
    ? <TabCacheBoundary><WorkspaceApp /></TabCacheBoundary>
    : <Suspense fallback={ScreenFallback}><SharedDocument key={documentId} documentId={documentId} /></Suspense>;
}

function WorkspaceApp() {
  const { session } = useAuth();
  const queryClient = useQueryClient();
  // Restore any `#system` Chief conversation hash before reading `gitHubCallbackPending()` or `effectiveHash()`.
  useState(() => restoreChiefGitHubReturnHash());
  const [settingsOpen, setSettingsOpen] = useState(() => !releasesRoute(effectiveHash()) && (gitHubCallbackPending() || new URLSearchParams(window.location.search).has('identityConnected') || new URLSearchParams(window.location.search).has('identityConnectionError') || Boolean(sessionStorage.getItem(pendingProviderConnectionKey)) || settingsPageFromHash() !== null));
  const [settingsMounted, setSettingsMounted] = useState(settingsOpen);
  useEffect(() => { if (settingsOpen) setSettingsMounted(true); }, [settingsOpen]);
  const [settingsInitialPage, setSettingsInitialPage] = useState<SettingsPage | undefined>(() => gitHubCallbackPending() ? gitHubCallbackPage() : new URLSearchParams(window.location.search).has('identityConnected') || new URLSearchParams(window.location.search).has('identityConnectionError') || sessionStorage.getItem(pendingProviderConnectionKey) ? 'security' : settingsLinkPage(session.organizations, effectiveHash(), settingsPageFromHash()) || undefined);
  const [settingsInitialProjectId, setSettingsInitialProjectId] = useState<string | undefined>(() => settingsProjectFromHash() ?? undefined);
  const [settingsInitialTab, setSettingsInitialTab] = useState<SettingsTab | undefined>(() => settingsTabFromHash() ?? undefined);
  const [section,setSection] = useState<Section | "System" | "Knowledge" | "Signals">(() => {
    const hash = effectiveHash();
    return releasesRoute(hash) ? "Releases" : isSignalsHash(hash) ? "Signals" : (!hash || hash === "#" || isSystemHash(hash)) ? "System" : isKnowledgeHash(hash) ? "Knowledge" : "Threads";
  });

  const [orgId,setOrgId] = useState(() => {
    const hash = effectiveHash();
    const parsedPath = parseCanonicalPath(window.location.pathname, window.location.search);
    const pathProject = parsedPath && "project" in parsedPath ? parsedPath.project : null;
    return settingsOrganization(session.organizations, hash) || projectOrganization(session.projects, releasesRoute(hash)?.projectId || settingsProjectFromHash() || knowledgeRoute(hash).project || systemRoute(hash).project || pathProject || new URLSearchParams(hash.slice(1)).get("project") || new URLSearchParams(window.location.search).get("project")) || session.organizations[0]?.id || "";
  });
  const organizationGeneration = useRef(0);
  const availableProjects = useMemo(() => session.projects.filter(project => project.orgId === orgId && !project.archived), [session.projects, orgId]);
  const [projectId, setProjectId] = useProjectSelection(orgId, availableProjects);
  // The list holds the open project's threads: a later page belongs to the project it was asked for (`listScope`).
  const listScope = `${orgId}:${projectId}`;
  const listScopeRef = useRef(listScope); listScopeRef.current = listScope;
  // The tab's saved first page is read here, not in an effect: the first render then already knows the
  // open thread's row and shows it (with its saved detail) instead of a moment of the list page.
  const [items,setItems] = useState<ThreadSummary[]>(()=>orgId?readCachedList({getItem:key=>sessionStorage.getItem(`studio:${session.user.id}:${key}`)},orgId,projectId):[]);
  const itemsRef = useRef(items); itemsRef.current = items;
  // The rows the table shows, which a failure reads: under Open it holds none of the finished rows `items` keeps.
  const shownRef = useRef(0);
  // Whether a poll answered for this organization; until then the list shows the tab cache.
  const loadedRef = useRef(false);
  // The list holds summaries; the open thread's full detail (messages, members, records) is read on its own.
  const [detail,setDetail] = useState<ThreadDetail|null>(null);
  const detailRef = useRef(detail); detailRef.current = detail;
  // Details already read on this page, shown at once when their thread opens again while its own poll refreshes them.
  const detailCache = useRef(new Map<string,ThreadDetail>());
  // The open thread's detail is also kept for this tab, so a reload shows it at once while its first read refreshes it.
  const tab = useMemo(()=>tabCache(session.user.id),[session.user.id]);
  useEffect(()=>{if(detail){detailCache.current.set(detail.id,detail);tab.write(THREAD_SLOT,detail.id,detail);}},[detail]);
  const keptDetail=(id:string):ThreadDetail|null=>{
    const kept=detailCache.current.get(id)
      ?? queryClient.getQueryData<ThreadDetail>(threadDetailKey(orgId,projectId,session.user.id,id))
      ?? tab.read<ThreadDetail>(THREAD_SLOT,id);
    return kept?.orgId===orgId?kept:null;
  };
  const [nextCursor,setNextCursor] = useState<string|null>(null);
  const [loadingMore,setLoadingMore] = useState(false);
  // The ref is the only guard that closes the window between two loaders asking in one commit, before `loadingMore` renders.
  const loadingMoreRef = useRef(false);
  // Threads this page created, in order; a list poll keeps the ones created after it was issued.
  const [loading,setLoading] = useState(true);
  const [loaded,setLoaded] = useState(false);
  // The list's failed read, said in the list area: a refusal (which also clears the rows, wherever they came from), or any failure
  // while nothing is listed. "Try again" restarts the poll (`listAttempt`); a good poll clears it.
  const [listFailure,setListFailure] = useState<{message:string;refused:boolean}|null>(null);
  // The open list's failed page under Open: it says why in place until a page loads or the person tries again, and its Try
  // again asks that page; the poll of the first page leaves it alone.
  const [openFailure,setOpenFailure]=useState<string|null>(null);
  const [listAttempt,setListAttempt] = useState(0);
  // The open thread's failed read that shows in place of it: a refusal, or any failure while nothing of it is shown. `route` is the read's `activityRoute`.
  const [readFailure,setReadFailure] = useState<{route:string;message:string;refused:boolean}|null>(null);
  // The uncertain outcomes of no-form actions, by scope and action (`thread-action.tsx`).
  const uncertain = useUncertainLines();
  const [navigationKey,setNavigationKey] = useState(0);
  const [query,setQuery] = useState("");
  const [filter,setFilter] = useState<string[]>(DEFAULT_THREAD_FILTER);
  const openOnly=filter.length===1&&filter[0]==="open";
  const [group,setGroupState] = useState(()=>readThreadGroup(window.localStorage));
  const setGroup=(value:string)=>{setGroupState(value);saveThreadGroup(window.localStorage,value);};
  // The message a list row's Nudge or Send for review is about to send, and the rows nudged since the list loaded.
  const [compose,setCompose] = useState<Compose|null>(null);
  const [composeMounted,setComposeMounted] = useState(false);
  useEffect(()=>{if(compose)setComposeMounted(true);},[compose]);
  const [nudged,setNudged] = useState<ReadonlySet<string>>(new Set());
  const [owners,setOwners] = useState<string[]>([]);
  const [sort,setSort] = useState<ThreadSort>({key:"updated",direction:"desc"});
  const [selected,setSelected] = useState<string|null>(()=>threadRoute(effectiveHash()).thread);
  useEffect(() => {
    if (section === "Threads" && selected) void loadDetail();
  }, [section, selected]);
  const [chiefConversationId,setChiefConversationId] = useState<string|null>(()=>systemRoute(effectiveHash()).conversation);
  const threadsActive=section==="Threads";
  const chiefActive=section==="System";
  const [chiefThreadScope,setChiefThreadScope]=useState<string|null>(null);
  const firstRun = useFirstRun(session.user.id, orgId, projectId, chiefActive || threadsActive);
  const firstModel = useFirstModelChoice(session.user.id, !!session.canManageInstance);
  const [connectData, setConnectData] = useState<AgentConnectionsData | null>(null);
  const [connectSlack, setConnectSlack] = useState<SlackDirectMessages | null>(null);
  const [connectModalOpen, setConnectModalOpen] = useState(false);
  const [connectModalMounted, setConnectModalMounted] = useState(false);
  useEffect(() => { if (connectModalOpen) setConnectModalMounted(true); }, [connectModalOpen]);
  const [browserOnlyBusy, setBrowserOnlyBusy] = useState(false);
  const refreshConnectStatus = useMemo(() => async (signal?: AbortSignal) => {
    if (!orgId) return;
    const [connectionsResult, slackResult] = await Promise.all([
      queryClient.fetchQuery({
        queryKey: settingsQueryKey('', '', session.user.id, 'agent-connections'),
        queryFn: ({ signal: querySignal }) => loadAgentConnections(querySignal ?? signal),
        staleTime: 30_000,
        retry: false,
      }).catch(() => null),
      queryClient.fetchQuery({
        queryKey: settingsQueryKey(orgId, '', session.user.id, 'slack-dm'),
        queryFn: ({ signal: querySignal }) => loadSlackDirectMessages(orgId, querySignal ?? signal),
        staleTime: 30_000,
        retry: false,
      }).catch(() => null),
    ]);
    if (signal?.aborted) return;
    if (connectionsResult) setConnectData(connectionsResult);
    setConnectSlack(slackResult);
    return { connectionsResult, slackResult };
  }, [orgId, queryClient, session.user.id]);
  useEffect(() => {
    if (!orgId) { setConnectData(null); setConnectSlack(null); return; }
    const controller = new AbortController();
    void refreshConnectStatus(controller.signal).then(loaded => {
      if (controller.signal.aborted || !loaded?.connectionsResult) return;
      const pendingInvite = hasPendingInviteConnect(window.sessionStorage);
      if (!pendingInvite) return;
      clearPendingInviteConnect(window.sessionStorage);
      if (shouldShowPostInviteModal({
        pendingInvite,
        mcpUrl: loaded.connectionsResult.mcpUrl,
        connections: loaded.connectionsResult.connections,
        orgId,
        slack: loaded.slackResult,
        browserOnlyOrgIds: loaded.connectionsResult.browserOnlyOrgIds,
      })) {
        setConnectModalOpen(true);
      }
    });
    return () => controller.abort();
  }, [orgId, refreshConnectStatus]);
  const showSidebarConnect = shouldShowSidebarConnect({
    mcpUrl: connectData?.mcpUrl,
    connections: connectData?.connections,
    orgId,
    slack: connectSlack,
    browserOnlyOrgIds: connectData?.browserOnlyOrgIds,
  });
  const agentOrSlackConnected = isAgentOrSlackConnected({
    connections: connectData?.connections,
    orgId,
    slack: connectSlack,
  });
  const currentOrgName = session.organizations.find(org => org.id === orgId)?.name || "";
  async function chooseBrowserOnly() {
    if (!orgId || browserOnlyBusy) return;
    setBrowserOnlyBusy(true);
    try {
      await runAction(async () => {
        await saveBrowserOnlyChoice(orgId, true);
        setConnectData(current => current ? {
          ...current,
          browserOnlyOrgIds: [...new Set([...(current.browserOnlyOrgIds ?? []), orgId])],
        } : current);
        setConnectModalOpen(false);
      }, {
        toastId: "connect:browser-only",
        describe: failure => userMessage(failure, "Could not save your preference. Try again."),
      });
    } finally {
      setBrowserOnlyBusy(false);
    }
  }
  const canCreateProject = session.organizations.some(org => org.id === orgId && org.canManageOrganization);
  const [createProjectOpen, setCreateProjectOpen] = useState(false);
  const [createdProject, setCreatedProject] = useState<{ id: string; openChief: boolean } | null>(null);
  function switchProject(id: string) {
    setProjectId(id);
    if (section === "Threads") backToThreads();
    if (section === "System") { setChiefConversationId(null); navigate(hashUrl(systemHash())); }
    if (section === "Signals") navigate(hashUrl(signalsHash(signalsRoute(effectiveHash()).view, "", { project: id })));
    if (section === "Knowledge") navigate(hashUrl(`knowledge&project=${encodeURIComponent(id)}`));
    if (section === "Releases") navigateReleases(id, { change: null, file: null });
  }
  useEffect(() => {
    normalizeLegacyHashInPlace();
  }, []);
  useEffect(() => {
    if (!createdProject || !availableProjects.some(project => project.id === createdProject.id)) return;
    if (createdProject.openChief) {
      setProjectId(createdProject.id);
      setSection("System");
      setChiefConversationId(null);
      navigate(hashUrl(systemHash()));
    } else {
      switchProject(createdProject.id);
    }
    setCreatedProject(null);
  }, [createdProject, availableProjects, setProjectId]);
  const [archiveReleaseProject, setArchiveReleaseProject] = useState(() =>
    releasesRoute(effectiveHash())?.projectId || "");
  const releaseProject = session.projects.some(project => project.id === archiveReleaseProject && project.orgId === orgId && project.archived)
    ? archiveReleaseProject : projectId;

  const pageContext = `${session.user.id}:${orgId}:${projectId}`;
  const openReleases = () => {
    // On Releases with an item open, the remembered route is the current URL and fires no navigation: return to the list instead.
    const open = section === "Releases" ? releaseLocation() : null;
    if (open && (open.change || open.file || open.imported || open.build)) navigateReleases(releaseProject, { change: null, file: null, imported: false, build: null });
    else navigate(pageRoutes.current.Releases);
  };
  const threadListActive=threadsActive&&!selected;
  const summariesActive=threadListActive||(chiefActive&&chiefThreadScope===pageContext);
  // With nothing else reading the list, an uncertain pin gets one read of its own, so its line does not outlast the doubt. It is
  // the newest line's `after`: a line that replaces another one during its read gets the next read.
  const pinsAfter=summariesActive?[]:uncertain.lines.flatMap(line=>line.scope.kind==="pins"&&line.after!==null?[line.after]:[]);
  const settlePins=pinsAfter.length?Math.max(...pinsAfter):null;
  const pageRoutes = useRef({ context: pageContext, Knowledge: hashUrl("#knowledge"), Signals: hashUrl("#signals"), Releases: hashUrl("#releases") });
  if (pageRoutes.current.context !== pageContext) {
    pageRoutes.current = { context: pageContext, Knowledge: hashUrl("#knowledge"), Signals: hashUrl("#signals"), Releases: hashUrl("#releases") };
  }
  useEffect(() => {
    const remember = () => {
      if (pageRoutes.current.context !== pageContext) return;
      const hash = effectiveHash();
      const url = currentRouteUrl();
      if (isKnowledgeHash(hash)) pageRoutes.current.Knowledge = url;
      if (isSignalsHash(hash)) pageRoutes.current.Signals = url;
      if (releasesRoute(hash)) pageRoutes.current.Releases = url;
    };
    remember();
    return subscribeNavigation(remember);
  }, [pageContext]);
  useEffect(() => {
    const select = () => {
      const hash = effectiveHash();
      const route = releasesRoute(hash);
      setArchiveReleaseProject(route?.projectId || "");
      if (!route) return;
      if (route.projectId && availableProjects.some(project => project.id === route.projectId)) setProjectId(route.projectId);
      if (window.location.hash.startsWith('#settings')) {
        const nextHash = route.projectId ? `#releases?project=${encodeURIComponent(route.projectId)}` : '#releases';
        navigate(hashUrl(nextHash), { replace: true });
      }
    };
    select();
    return subscribeNavigation(select);
  }, [availableProjects, setProjectId]);
  useEffect(() => {
    const select = () => {
      const route = systemRoute(effectiveHash());
      if (route.project && route.project !== projectId && availableProjects.some(project => project.id === route.project)) setProjectId(route.project);
    };
    select();
    return subscribeNavigation(select);
  }, [availableProjects, projectId, setProjectId]);
  const [recordTarget,setRecordTarget] = useState<PinTarget|null>(()=>{
    const { thread, doc } = threadRoute(effectiveHash());
    return thread && doc ? { section: "Artifacts", threadId: thread, id: doc, title: "" } : null;
  });
  const listCache={getItem:(key:string)=>sessionStorage.getItem(`studio:${session!.user.id}:${key}`),setItem:(key:string,value:string)=>sessionStorage.setItem(`studio:${session!.user.id}:${key}`,value)};
  const listUrl=(limit:number,cursor?:string|null)=>threadListUrl({orgId,projectId,limit,cursor});
  // The list loads whenever the organization or the project changes. The tab's last first page of the project shows at once; the first fetch replaces it.
  const listedOrganization=useRef<string|null>(null);
  const listEtagRef = useRef<{ url: string; etag: string } | null>(null);
  useEffect(()=>{
    loadedRef.current=false;
    listEtagRef.current=null;
    const cached=orgId?readCachedList(listCache,orgId,projectId):[];
    itemsRef.current=cached;setItems(cached);setNextCursor(null);setLoading(true);setLoaded(false);setListFailure(null);
    // A fresh list asks for its pages again, Try again included.
    setOpenFailure(null);
    // A project change keeps the details read so far; an organization change drops them.
    if(listedOrganization.current!==null&&listedOrganization.current!==orgId){detailCache.current.clear();queryClient.clear();}
    listedOrganization.current=orgId;
    if(!orgId)setLoading(false);
  },[orgId,projectId,queryClient]);
  useEffect(()=>{
    listEtagRef.current=null;
  },[listAttempt]);
  useEffect(()=>{
    // Chief consumes live summaries only while structured child references are visible.
    if(!orgId||(!summariesActive&&settlePins===null&&loadedRef.current))return;
    return pollActivity({
      live:summariesActive,
      generation:signal=>{
        // A response belongs to the organization it was read for.
        const scope=orgId;
        return async()=>{
          // Skip live background polls while the tab is hidden; visibilitychange resumes immediately.
          if(summariesActive&&document.hidden)return;
          const poll=uncertain.listPollIssued();
          try {
            // A poll refreshes every loaded thread, within the server's page limit.
            const limit=pollLimit(loadedRef.current?itemsRef.current.length:0);
            const url=listUrl(limit);
            const cachedEtag=loadedRef.current&&listEtagRef.current?.url===url?listEtagRef.current.etag:null;
            const result=await requestConditional<{threads:ThreadSummary[];nextCursor:string|null}|ThreadSummary[]>(url,cachedEtag,{signal});
            if(signal.aborted)return;
            if(result.status===304){
              if(result.etag)listEtagRef.current={url,etag:result.etag};
              threadActivity.touchList(scope);
              uncertain.listPolled(poll);
              return;
            }
            listEtagRef.current=result.etag?{url,etag:result.etag}:null;
            const response=result.data;
            const polled=Array.isArray(response)?response:response.threads??[], cursor=Array.isArray(response)?null:response.nextCursor??null;
            const previous=itemsRef.current, beyond=previous.length>limit;
            const next=mergeThreadList(previous,mergePolledPage(loadedRef.current?previous:[],polled,limit),[]);
            observeList(acceptedThreadObservations(previous,polled),scope,polled);
            itemsRef.current=next;setItems(next);writeCachedList(listCache,orgId,projectId,next);
            if(!beyond)setNextCursor(cursor);
            loadedRef.current=true;setLoading(false);setLoaded(true);setListFailure(null);
            uncertain.listPolled(poll);
          } catch(error){
            if(signal.aborted)return;
            listEtagRef.current=null;
            threadActivity.failList(error,scope);setLoading(false);
            failedList(error,false);
          }
        };
      },
      // Inactive summaries still populate the list once, even from a hidden tab.
      begin:refresh=>{if(!summariesActive||!document.hidden)void refresh();},
    });
  },[orgId,projectId,summariesActive,settlePins,listAttempt]);
  /** A failed read of the list, by the house rule: a refusal replaces the rows (and the tab's cached copy) with its reason; with
   * nothing listed, the reason shows in their place; otherwise a read the person did not start says nothing (its activity reads
   * as out of date) and one they started toasts. Resolves whether it toasted. */
  function failedList(error:unknown,started:boolean){
    const outcome=failedReadOutcome(error,{shown:shownRef.current>0,started});
    if(outcome==="refused"){itemsRef.current=[];setItems([]);setNextCursor(null);writeCachedList(listCache,orgId,projectId,[]);}
    if(outcome==="refused"||outcome==="in-place")setListFailure({message:userMessage(error),refused:outcome==="refused"});
    return outcome==="toast";
  }
  /** `started`: the person pressed Load more, so its failure toasts over the list; a load the list started itself says nothing; a refusal replaces the list.
   * A load under Open with nothing shown belongs to the open list: its failure reads in place, where the table holds nothing else. */
  async function loadMore(started=false){
    // Two loaders can ask for the same page in one render (a narrowed list and the open scan), so the guard is the ref.
    if(!nextCursor||loadingMoreRef.current)return;
    loadingMoreRef.current=true;
    const generation=organizationGeneration.current, requested=listScope;
    const stale=()=>generation!==organizationGeneration.current||requested!==listScopeRef.current;
    setLoadingMore(true);
    const scope=orgId;
    try{
      const response=await request<{threads:ThreadSummary[];nextCursor:string|null}>(listUrl(THREAD_PAGE_SIZE,nextCursor));
      if(stale())return;
      const accepted=acceptedThreadObservations(itemsRef.current,response.threads,true);
      observeList(accepted,scope,response.threads);
      itemsRef.current=[...itemsRef.current,...accepted];setItems(itemsRef.current);
      setNextCursor(response.nextCursor);
      toast.dismiss("threads:load-more");
      // A page that loads answers the open list's failure: every loader reads from the failed position while it is up.
      setOpenFailure(null);
    }catch(error){
      if(stale())return;
      threadActivity.failList(error,scope);
      // Under Open with nothing shown, a failed page is the open list's failure, pressed or scanned, and its Try again asks
      // that page; a refusal falls through to the house rule, which clears the rows and the tab's cached copy.
      if(!isAccessRefusal(error)&&openOnly&&!shownRef.current){setOpenFailure(userMessage(error));return;}
      if(failedList(error,started))toast.error(userMessage(error),{id:"threads:load-more"});
    }finally{loadingMoreRef.current=false;setLoadingMore(false);}
  }
  useEffect(()=>{
    const route=(event:{oldURL:string;newURL:string})=>{
      normalizeLegacyHashInPlace();
      const hash = effectiveHash();
      const releases = releasesRoute(hash);
      if (releases) {
        const targetOrganization = projectOrganization(session.projects, releases.projectId);
        if (targetOrganization) setOrgId(targetOrganization);
        setSettingsOpen(false); setSection("Releases"); setSelected(null); setChiefConversationId(null);
        return;
      }
      // Settings links open the modal; leaving one closes it. Returning to the page beneath skips re-routing, so its state (e.g. a draft) survives.
      const settings=settingsPageFromHash();
      if(settings!==null){
        recordSettingsLinkReturn(effectiveHash(new URL(event.oldURL)));
        const targetProject = settingsProjectFromHash();
        const targetTab = settingsTabFromHash();
        const targetOrganization = settingsOrganization(session.organizations, hash) || projectOrganization(session.projects, targetProject);
        if(targetOrganization)setOrgId(targetOrganization);
        setSettingsInitialPage(settingsLinkPage(session.organizations, hash, settings)||undefined);setSettingsInitialProjectId(targetProject??undefined);setSettingsInitialTab(targetTab??undefined);setSettingsOpen(true);return;
      }
      if(settingsPageFromHash(new URL(event.oldURL).hash)!==null){setSettingsOpen(false);setSettingsInitialPage(undefined);setSettingsInitialProjectId(undefined);setSettingsInitialTab(undefined);}
      if(leavesSettingsToPageBeneath(event))return;
      if(isKnowledgeHash(hash)){const targetOrganization=projectOrganization(session.projects,knowledgeRoute(hash).project);if(targetOrganization)setOrgId(targetOrganization);}
      const system = systemRoute(hash);
      if(isSystemHash(hash)){const targetOrganization=projectOrganization(session.projects,system.project);if(targetOrganization)setOrgId(targetOrganization);}
      const nextThread = threadRoute(hash);
      setSelected(nextThread.thread);
      setRecordTarget(nextThread.thread && nextThread.doc ? { section: "Artifacts", threadId: nextThread.thread, id: nextThread.doc, title: "" } : null);
      setChiefConversationId(isSystemHash(hash) ? system.conversation : null);
      setSection(isSignalsHash(hash)?"Signals":(!hash || hash === "#" || isSystemHash(hash))?"System":isKnowledgeHash(hash)?"Knowledge":"Threads");};
    return subscribeNavigation(route);
  },[session.projects, session.organizations]);
  // Rows, navigation and pins read the summaries only, so a row is the same whether or not its thread is open.
  const conversations = useMemo(()=>{
    const graph=reconcileConversations([],items);
    const byRecordId = new Map<string, string>();
    for (const node of graph) if (node.object?.recordId) byRecordId.set(node.object.recordId, node.id);
    for(const item of items)for(const discussion of item.discussions) graph.push({id:discussion.id,ownerId:item.id,parentId:(discussion.parentId ? byRecordId.get(discussion.parentId) : undefined)||discussion.parentId||item.id,title:discussion.title,object:null,recordIds:[],handoff:discussion.handoff,messages:conversationMessages(discussion)});
    return graph;
  },[items]);
  const itemById = useMemo(() => new Map(items.map(item => [item.id, item])), [items]);
  const conversationById = useMemo(() => new Map(conversations.map(node => [node.id, node])), [conversations]);
  const artifactConversationByKey = useMemo(() => {
    const map = new Map<string, ConversationNode>();
    for (const node of conversations) {
      if (node.object?.recordId) map.set(`${node.ownerId}:${node.object.recordId}`, node);
    }
    return map;
  }, [conversations]);
  const node = selected ? conversationById.get(selected) : undefined;
  const openId:string|null=node?.ownerId??selected;
  const openIdRef = useRef<string|null>(openId); openIdRef.current = openId;
  // A detail read for another thread (or none open) is dropped before it is shown.
  if(detail&&detail.id!==openId)setDetail(openId?keptDetail(openId):null);
  if(!detail&&openId){const kept=keptDetail(openId);if(kept)setDetail(kept);}
  // Leaving a thread leaves its uncertain lines behind: they are said only while the person is on it.
  const [linesThread,setLinesThread] = useState<string|null>(openId);
  if(linesThread!==openId){setLinesThread(openId);uncertain.onThread(openId);}
  const listed = openId ? itemById.get(openId) : undefined;
  const thread=detail&&detail.id===openId?detail:undefined;
  const detailNode=useMemo(()=>{
    if(!thread||node)return undefined;
    const summary=summaryOf(thread);
    const graph=reconcileConversations([],[summary]);
    for(const discussion of summary.discussions)graph.push({id:discussion.id,ownerId:summary.id,parentId:graph.find(item=>item.object?.recordId===discussion.parentId)?.id||discussion.parentId||summary.id,title:discussion.title,object:null,recordIds:[],handoff:discussion.handoff,messages:conversationMessages(discussion)});
    return graph.find(item=>item.id===selected)??graph.find(item=>item.id===thread.id);
  },[thread,node,selected]);
  const activeNode=node??detailNode;
  const detailConversations=useMemo(
    ()=>detailNode&&!conversations.some(item=>item.id===detailNode.id)?[...conversations,detailNode]:conversations,
    [conversations,detailNode],
  );
  // A link to an unlisted child conversation, a search or a filter loads further pages, so
  // each covers every thread as one whole list did.
  // Open, the default, loads pages as the list needs them; any other narrowing loads them all.
  const narrowed=!!query.trim()||filter.length>0&&!openOnly||owners.length>0;
  useEffect(()=>{if(section==="Threads"&&(selected&&!activeNode&&!readFailure||narrowed)&&loaded&&nextCursor&&!loadingMore)void loadMore();},[section,selected,activeNode,readFailure,narrowed,loaded,nextCursor,loadingMore]);
  const activityRoute = `${orgId}:${threadsActive}:${openId ?? ""}`;
  const threadActivity = useThreadActivityStatus(thread, orgId);
  function activityRootPresentations(graph:ConversationNode[],rows:ThreadSummary[]){
    const nodeMap = new Map(graph.map(node => [node.id, node]));
    const rowMap = new Map(rows.map(owner => [owner.id, owner]));
    return conversationRows(graph,rows,session.user.id)
      .filter(row=>row.id===row.ownerId&&row.parentId===null)
      .map(row=>({row,node:nodeMap.get(row.id)!,owner:rowMap.get(row.ownerId)!}));
  }
  function observeList(rows:ThreadSummary[],scope:string,returnedRawRows:ThreadSummary[]){
    threadActivity.observeList(activityRootPresentations(reconcileConversations([],rows),rows),scope,returnedRawRows);
  }
  const activityPresentations=useMemo(()=>activityRootPresentations(conversations,items),[conversations,items,session.user.id]);
  function getThreadActivity(id:string){
    const presentation=activityPresentations.find(presentation=>presentation.owner.id===id);
    return presentation?threadActivity.listStatus(presentation):threadActivity.missingListStatus(id);
  }
  // The open conversation's content (its full transcript, an artifact's body, a release's records) comes from the detail.
  const conversation=useMemo(()=>activeNode&&thread?conversationContent(activeNode,thread):activeNode,[activeNode,thread]);
  const openProjectId = listed?.projectId ?? thread?.projectId;
  useEffect(() => { if (section === "Threads" && openProjectId) setProjectId(openProjectId); }, [section, openId, openProjectId, setProjectId]);
  useEffect(() => {
    if (section === "Threads" && thread?.orgId && thread.orgId !== orgId && session.organizations.some(org => org.id === thread.orgId)) {
      setOrgId(thread.orgId);
    }
  }, [section, thread?.orgId, orgId, session.organizations]);
  const actualConversationId=(conversation?.conversationId || (conversation?.object?.kind==="artifact" ? thread?.records.artifacts.find(record=>record.id===conversation.object?.recordId)?.conversationId : conversation?.id===thread?.id ? thread?.conversationId : undefined)) ?? undefined;
  const contextResource=conversation?conversationResource(conversation):undefined;
  const workIntelligence=useIntelligence(orgId,contextResource,actualConversationId,{active:threadsActive&&!!thread});
  function backToThreads(){setSelected(null);setChiefConversationId(null);setSection("Threads");navigate(hashUrl("threads"),{replace:true});}
  const pins:PinTarget[]=useMemo(()=>items.flatMap(item=>[
    ...(item.pinned?[{section:"Threads" as const,threadId:item.id,id:item.id,title:item.title}]:[]),
    ...item.records.artifacts.filter(record=>record.pinned).map(record=>record.id).flatMap(id=>{const node=artifactConversationByKey.get(`${item.id}:${id}`);return node?[{section:"Threads" as const,threadId:item.id,id:node.id,title:node.title}]:[]})
    ,...item.discussions.filter(discussion=>discussion.pinned).map(discussion=>({section:"Threads" as const,threadId:item.id,id:discussion.id,title:discussion.title}))
  ]),[items,artifactConversationByKey]);
  const pinnedIds = useMemo(() => new Set(pins.map(pin => pin.id)), [pins]);
  const inProject = (item: ThreadSummary) => (item.projectId || "") === projectId;
  const projectThreadIds = useMemo(() => new Set(items.filter(inProject).map(item => item.id)), [items, projectId]);
  const availablePins = useMemo(
    () => pins.filter(target => target.section === "Threads" && projectThreadIds.has(target.threadId) && conversationById.has(target.id)),
    [pins, projectThreadIds, conversationById],
  );
  const navigationGeneration = organizationGeneration.current;
  function openThread(id:string){if(navigationGeneration !== organizationGeneration.current)return;toast.dismiss("threads:open");setNavigationKey(value=>value+1);setSection("Threads");setSelected(id);setRecordTarget(null);navigate(threadUrl({thread:id}));}
  function openRecord(ownerId:string,kind:string,id:string){
    // A thread's document opens in that thread's side panel, beside its timeline (`selectedRecordId`), not as a
    // conversation of its own.
    if(kind==="artifact"&&conversations.some(node=>node.id===ownerId)){openThread(ownerId);setRecordTarget({section:"Artifacts",threadId:ownerId,id,title:""});return;}
    const node=conversationForRecord(conversations,ownerId,kind,id);
    if(!node){toast.error("This object is not available.",{id:"threads:open"});return;}
    openThread(node.id);setRecordTarget({section:kind==="artifact"?"Artifacts":kind==="prototype"?"Prototypes":"Releases",threadId:ownerId,id,title:node.title});
  }
  /** Pins or unpins `target` from `scope` (the open thread's header, or the pins), as a no-form action of that scope. */
  async function pin(target:PinTarget,scope:UncertainScope){
    const node=conversations.find(node=>node.id===target.id);
    const id=node?.ownerId||target.threadId;
    await uncertain.run(scope,()=>dispatch(id,pins.some(pin=>pin.id===target.id)?"unpin":"pin",node && conversationResource(node)!==id?{resourceId:conversationResource(node)}:{}),{toastId:"threads:pin"});
  }
  function openPin(target:PinTarget){if(target.section==="Threads")openThread(target.id);else openRecord(target.threadId,target.section==="Artifacts"?"artifact":target.section==="Prototypes"?"prototype":"release",target.id);}
  /** A read of a thread settles its sent messages whose copy it holds, before a merge may keep
   * an older detail (see `observeThreadRead`). */
  function settleSent(next:ThreadDetail){
    for(const node of conversations)if(node.ownerId===next.id)observeThreadRead(next.id,node.id,conversationContent(node,next).messages,session.user.id);
  }
  /** A full thread from a command, a re-read or a create: the list shows its summary, and the open
   * thread shows it (`opening` seeds it, so a new thread opens without a read). An older response never wins.
   * A thread that is not open takes it into its cached detail, which is what shows when it opens
   * again: in the same step as a sent message's bubble may end, so no detail that can be shown
   * lacks a copy the bubble stood for. */
  function applyThread(next:ThreadDetail,opening=false){
    threadActivity.observe(next);
    const cached=detailCache.current.get(next.id);
    if(cached)detailCache.current.set(next.id,newerThread(cached,next));
    settleSent(next);
    const place=(list:ThreadSummary[])=>{const listed=list.find(item=>item.id===next.id);return listed?list.map(item=>item===listed?newerThread(item,summaryOf(next,listed)):item):[summaryOf(next),...list];};
    itemsRef.current=place(itemsRef.current);setItems(place);
    setDetail(previous=>previous?.id===next.id?newerThread(previous,next):opening?next:previous);
  }
  /** The version a command on the thread expects: the newer of its list row and its open detail. */
  function commandVersion(id:string){
    const listedThread=itemsRef.current.find(item=>item.id===id);
    const open=detailRef.current?.id===id?detailRef.current:undefined;
    const current=open&&listedThread?newerThread<{version:number}>(listedThread,open):open||listedThread;
    return current?.version;
  }
  /** Applies a command's answer, issued just now; a refusal marks the activity read failed, and a 409 re-reads the thread. */
  async function applied(id:string,sent:Promise<ThreadDetail>):Promise<ThreadDetail>{
    try{
      const next=await trackThreadRequest(id,sent);
      applyThread(next);return next;
    }catch(error){
      threadActivity.fail(id,error);
      if(error instanceof ApiError&&error.status===409)applyThread(await trackThreadRequest(id,request<ThreadDetail>(`/api/v1/threads/${encodeURIComponent(id)}`)));
      throw error;
    }
  }
  function dispatch(id:string,action:string,payload:Record<string,unknown>={}):Promise<ThreadDetail>{
    if(action==="close"||action==="reopen"){
      const previousItem=itemsRef.current.find(item=>item.id===id);
      const previousDetail=detailRef.current?.id===id?detailRef.current:undefined;
      const previousCached=detailCache.current.get(id);
      const actor={id:session.user.id,name:session.user.name};
      if(previousItem){
        const optimisticSummary=applyOptimisticThreadClosure(previousItem,action,payload,actor);
        const nextItems=itemsRef.current.map(item=>item.id===id?optimisticSummary:item);
        itemsRef.current=nextItems;
        setItems(nextItems);
      }
      if(previousDetail){
        const optimisticDetail=applyOptimisticThreadClosure(previousDetail,action,payload,actor);
        setDetail(optimisticDetail);
      }
      if(previousCached){
        detailCache.current.set(id,applyOptimisticThreadClosure(previousCached,action,payload,actor));
      }
      return applied(id,apiCommand(id,commandVersion(id),action,payload)).catch(error=>{
        if(previousItem){
          const restored=itemsRef.current.map(item=>item.id===id?previousItem:item);
          itemsRef.current=restored;
          setItems(restored);
        }
        if(previousDetail)setDetail(current=>current?.id===id?previousDetail:current);
        if(previousCached)detailCache.current.set(id,previousCached);
        throw error;
      });
    }
    return applied(id,apiCommand(id,commandVersion(id),action,payload));
  }
  function prefetchThread(id:string){
    const ownerId=conversationById.get(id)?.ownerId??id;
    void loadDetail();
    if(!orgId||keptDetail(ownerId))return;
    const scopeOrg=orgId;
    const key=threadDetailKey(orgId,projectId,session.user.id,ownerId);
    void queryClient.prefetchQuery({
      queryKey:key,
      staleTime:30_000,
      queryFn:async({signal})=>{
        const next=await request<ThreadDetail>(`/api/v1/threads/${encodeURIComponent(ownerId)}`,{signal});
        if(next.orgId===scopeOrg){
          detailCache.current.set(next.id,next);
          if(openIdRef.current===next.id){
            setDetail(previous=>previous?.id===next.id?newerThread(previous,next):next);
          }
        }
        return next;
      },
    });
  }
  function prefetchSection(target:PrefetchableSection){
    if(target==="Releases"){
      void loadReleases();
      if(orgId&&releaseProject){
        void queryClient.prefetchQuery({
          queryKey:releasesChangesKey(orgId,releaseProject,session.user.id),
          staleTime:5_000,
          queryFn:({signal})=>loadChanges(orgId,releaseProject,signal),
        });
      }
    }else if(target==="Signals"){
      void loadSignals();
      const proj=session.projects.find(item=>item.id===projectId&&item.orgId===orgId);
      if(orgId&&projectId&&proj?.telemetryConfigured){
        const url=`/api/v1/organizations/${encodeURIComponent(orgId)}/projects/${encodeURIComponent(projectId)}/telemetry/sources`;
        void queryClient.prefetchQuery({
          queryKey:signalsQueryKey(orgId,projectId,session.user.id,url),
          staleTime:30_000,
          queryFn:({signal})=>request(url,{signal}),
        });
      }
    }else if(target==="Knowledge"){
      void loadKnowledge();
    }else if(target==="System"){
      void loadSystem();
    }
  }
  const listItems=useMemo(
    ()=>threadRows(conversationRows(conversations,items,session.user.id))
      .filter(row => projectThreadIds.has(row.ownerId))
      .map(row=>({...row,pinned:pinnedIds.has(row.id),...threadListPresentation(row,conversationById.get(row.id)!,itemById.get(row.ownerId)!)})),
    [conversations,items,session.user.id,projectThreadIds,pinnedIds,conversationById,itemById],
  );
  type ListItem=typeof listItems[number];
  const matchingIds=new Set<string>(filterByOwner(filterThreads(listItems,filter,query),owners).map(row=>row.id));
  const visible:ListItem[]=sortThreads(listItems.filter(row=>matchingIds.has(row.id)),sort);
  shownRef.current=visible.length;
  // While no loaded thread is open, the Open list keeps loading pages until one is, the list ends, or it has read 500 threads
  // on its own; past that a further page waits for the person's Load more.
  const capped=openOnly&&!visible.length&&items.length>=THREAD_POLL_LIMIT&&!!nextCursor&&!query.trim()&&!owners.length;
  const findingOpen=section==="Threads"&&openOnly&&!visible.length&&loaded&&!!nextCursor&&!listFailure&&!openFailure&&!capped;
  // The scan asks the next page whenever it is the reader and nothing is in flight. Nothing is claimed: a load that settles
  // re-runs this through `loadingMore` and `nextCursor`, so it asks again after a page it was not holding, and a page it fails
  // on stops it through `openFailure` alone.
  useEffect(()=>{if(!findingOpen||loadingMore||loadingMoreRef.current)return;void loadMore(false);},[findingOpen,loadingMore,nextCursor]);
  const searchingOpen=findingOpen;
  // "Mine" is always offered; the other choices are the people and agents who own a listed thread.
  const ownerOptions=[{value:session.user.id,label:"Mine"},...[...new Map(listItems.filter(row=>row.creatorId&&row.creatorId!==session.user.id).map(row=>[row.creatorId!,row.creator||"Unknown"])).entries()].map(([value,label])=>({value,label})).sort((a,b)=>a.label.localeCompare(b.label))];
  function sortBy(key:ThreadSort["key"]){setSort(current=>current.key===key?{key,direction:current.direction==="asc"?"desc":"asc"}:{key,direction:key==="updated"?"desc":"asc"});}
  const grouped:Map<string,ListItem[]>=visible.reduce((result:Map<string,ListItem[]>,item)=>{const label=group==="Status"?statusGroup(item.statusKey):"";result.set(label,[...(result.get(label)||[]),item]);return result;},new Map());
  const groupLabels=group==="Status"?statusGroupOrder(grouped):[...grouped.keys()];
  /** Opens what Nudge or Send for review would send, filled in, for the member to read, edit and confirm (`RowActionDialog`). */
  async function rowAction(row:ThreadTableRow){
    const action=row.action;const project=items.find(item=>item.id===row.id)?.projectId;
    if(!action||!project)return;
    if(action.kind==="send_for_review"){
      const change=`/api/v1/admin/organizations/${orgId}/projects/${project}/releases/changes/${encodeURIComponent(`thread:${row.id}:${action.repositoryId}`)}`;
      // The change as it would be named now: its own title and description, else the thread's name.
      const current=await request<{title?:string|null;description?:string|null}>(change).catch(()=>null);
      setCompose({heading:"Send for review",summary:"This is how the change will read for reviewers. Edit it if you like.",sendLabel:"Send for review",
        fields:[{key:"title",label:"Title",value:current?.title||row.title,maxLength:200},{key:"description",label:"Description",value:current?.description||"",maxLength:1000,multiline:true,placeholder:"What changed, why, and how you checked it (2–4 lines)."}],
        send:async values=>{
          await request(`${change}/review`,{method:"POST",body:JSON.stringify({operationId:crypto.randomUUID(),headSha:action.head,title:values.title,description:values.description})});
          setListAttempt(attempt=>attempt+1);
        }});
      return;
    }
    const name=action.recipientName||"them";
    setCompose({heading:`Nudge ${name}`,summary:"Your message goes on the thread, and to them in Slack if they get updates there.",sendLabel:"Send nudge",
      fields:[{key:"note",label:"Message",value:`Hi ${name.split(" ")[0]}, this thread is waiting on you${row.detail?`: ${row.detail}`:""}. Could you take a look when you can?`,maxLength:500,multiline:true}],
      send:async values=>{
        const {alreadySent}=await request<{alreadySent:boolean}>(`/api/v1/threads/${encodeURIComponent(row.id)}/nudge`,{method:"POST",body:JSON.stringify({recipientId:action.recipientId,note:values.note})});
        // Not sent: the dialog stays open with the message, and the row isn't marked as nudged.
        if(alreadySent)throw new Error("You nudged them in the last 24 hours, so this wasn’t sent.");
        setNudged(current=>new Set(current).add(row.id));
      }});
  }
  // Threads start in a conversation with Chief, which decides whether one starts; Studio has no page that opens one.
  // Cmd+K (Ctrl+K) opens Studio-wide search from any page.
  const [searchOpen,setSearchOpen]=useState(false);
  const [searchMounted,setSearchMounted]=useState(false);
  useEffect(()=>{if(searchOpen)setSearchMounted(true);},[searchOpen]);
  useEffect(()=>{
    const onKey=(event:KeyboardEvent)=>{if((event.metaKey||event.ctrlKey)&&!event.altKey&&!event.shiftKey&&event.key.toLowerCase()==="k"){event.preventDefault();setSearchOpen(true);}};
    window.addEventListener("keydown",onKey);return()=>window.removeEventListener("keydown",onKey);
  },[]);
  function openChief(conversationId: string | null = null) {
    const nextUrl = hashUrl(systemHash({ conversation: conversationId }));
    setSection("System");
    setSelected(null);
    setRecordTarget(null);
    setChiefConversationId(conversationId);
    navigate(nextUrl);
  }
  function syncChiefConversation(conversationId: string | null) {
    setChiefConversationId(conversationId);
    const hash = effectiveHash();
    if (hash && hash !== "#" && !isSystemHash(hash)) return;
    navigate(hashUrl(systemHash({ conversation: conversationId })));
  }
  return (
    <UncertainLinesContext.Provider value={uncertain}>
    <div className="app-shell has-navigation">
      {settingsMounted && <Suspense fallback={null}><SettingsPanel orgId={orgId} projectId={projectId} open={settingsOpen} onOpenChange={open => { setSettingsOpen(open); if (!open) { setSettingsInitialPage(undefined); setSettingsInitialProjectId(undefined); setSettingsInitialTab(undefined); } }} initialPage={settingsInitialPage} initialProjectId={settingsInitialProjectId} initialTab={settingsInitialTab} /></Suspense>}
      {searchMounted && <Suspense fallback={null}><GlobalSearchDialog open={searchOpen} onOpenChange={setSearchOpen} orgId={orgId} projectId={projectId} threads={items} onOpenThread={openThread} onOpenConversation={id => openChief(id)} /></Suspense>}
      <WorkspaceNavigation
        orgId={orgId}
        projects={availableProjects}
        projectId={projectId}
        onProjectChange={switchProject}
        onCreateProject={canCreateProject ? () => setCreateProjectOpen(true) : undefined}
        onOrganizationChange={id => {
          if (!session.organizations.some(org => org.id === id) || id === orgId) return;
          organizationGeneration.current += 1;
          setOrgId(id);
          setItems([]);
          setNextCursor(null);
          setLoading(true);
          setSelected(null);
          setChiefConversationId(null);
          setRecordTarget(null);
          uncertain.clear();
          setQuery("");
          setSection("Threads");
          navigate(hashUrl("threads"), { replace: true });
        }}
        onSettings={() => setSettingsOpen(true)}
        onKnowledge={() => { navigate(pageRoutes.current.Knowledge); }}
        onSignals={() => { setSection("Signals"); setSelected(null); navigate(pageRoutes.current.Signals); }}
        signalsActive={section === "Signals"}
        onReleases={session.canManageInstance || session.organizations.find(org => org.id === orgId)?.canManageOrganization || session.projects.find(project => project.id === projectId)?.canReadGit ? openReleases : undefined}
        releasesActive={section === "Releases"}
        systemActive={section === "System"}
        threadsActive={section === "Threads" && !availablePins.some(target => selected === target.id)}
        knowledgeActive={section === "Knowledge"}
        pins={availablePins.map((target) => {
          const node = conversationById.get(target.id);
          const thread = itemById.get(node?.ownerId || target.threadId)!;
          return {
            target,
            title: node?.title || thread.title,
            description: "",
            active: section === "Threads" && selected === target.id,
          };
        })}
        onSystem={() => openChief()}
        onThreads={() => {
          navigate(hashUrl("threads"), { replace: true });
          setSection("Threads");
          setSelected(null);
          setChiefConversationId(null);
          setRecordTarget(null);
        }}
        onOpenPin={openPin}
        onUnpin={target => void pin(target, { kind: "pins" })}
        onPrefetchSection={prefetchSection}
        connectPrompt={showSidebarConnect ? {
          onConnect: () => setConnectModalOpen(true),
          onBrowserOnly: () => void chooseBrowserOnly(),
          busy: browserOnlyBusy,
        } : undefined}
      />
      {canCreateProject && (
        <CreateProjectDialog
          open={createProjectOpen}
          onOpenChange={setCreateProjectOpen}
          orgId={orgId}
          onCreated={id => setCreatedProject({ id, openChief: false })}
        />
      )}
      {connectModalMounted && connectData?.connectGuideUrl && (
        <Suspense fallback={null}>
        <PostInviteConnectModal
          open={connectModalOpen}
          onOpenChange={open => {
            setConnectModalOpen(open);
            if (!open) void firstRun.refetch();
          }}
          orgId={orgId}
          orgName={currentOrgName}
          connectGuideUrl={connectData.connectGuideUrl}
          slack={connectSlack}
          connected={agentOrSlackConnected}
          onPoll={async () => { await refreshConnectStatus(); }}
        />
        </Suspense>
      )}
      <PageShell
        screenKey={`${section}:${selected || "list"}:${recordTarget?.id || ""}`}
      >
        {firstModel.needed === undefined && !session.projects.length ? <PageContent fill><LoadingPulse label="Loading setup…" /></PageContent>
        : firstModel.needed ? <Suspense fallback={SurfaceFallback}><FirstModel userId={session.user.id} onDone={firstModel.finish} /></Suspense> : !availableProjects.length ? <Suspense fallback={SurfaceFallback}><FirstProject key={orgId} orgId={orgId} onCreated={id => setCreatedProject({ id, openChief: true })} /></Suspense> : <>
        <RetainedPage key={`signals:${session.user.id}:${orgId}:${projectId}`} active={section === "Signals"}><Suspense fallback={SurfaceFallback}><SignalsPage orgId={orgId} active={section === "Signals"} /></Suspense></RetainedPage>
        <RetainedPage key={`releases:${session.user.id}:${orgId}:${releaseProject}`} active={section === "Releases"}><Suspense fallback={SurfaceFallback}><ManagedReleases orgId={orgId} projectId={releaseProject} active={section === "Releases"} /></Suspense></RetainedPage>

        {projectId && <RetainedPage key={`system:${orgId}:${projectId}`} active={section === "System"}><Suspense fallback={SurfaceFallback}><SystemConversation firstRun={firstRun.data} connectData={connectData} onSourceSaved={() => { void firstRun.refetch(); }} onBrowserOnly={() => void chooseBrowserOnly()} browserOnlyBusy={browserOnlyBusy} active={section === "System"} orgId={orgId} projectId={projectId} threads={items} getThreadActivity={getThreadActivity} onThreadReferencesChange={has=>setChiefThreadScope(has?pageContext:null)} onOpenThread={openThread} onOpenSearch={() => setSearchOpen(true)} routeConversationId={chiefConversationId} onConversationChange={syncChiefConversation} onConversationLoaded={conversation => { if (conversation.orgId && conversation.orgId !== orgId && session.organizations.some(org => org.id === conversation.orgId)) setOrgId(conversation.orgId); if (conversation.projectId && conversation.projectId !== projectId && availableProjects.some(project => project.id === conversation.projectId)) setProjectId(conversation.projectId); }} /></Suspense></RetainedPage>}
        <RetainedPage key={`knowledge:${session.user.id}:${orgId}`} active={section === "Knowledge"}><Suspense fallback={SurfaceFallback}><KnowledgePage orgId={orgId} active={section === "Knowledge"} /></Suspense></RetainedPage>
        {section === "Threads" && !selected && (
          <ThreadInbox query={query} onQuery={setQuery} filter={filter} onFilter={next => setFilter(previous => pickStatuses(previous, next))} group={group} onGroup={setGroup} ownerOptions={ownerOptions} owners={owners} onOwners={setOwners} onAskChief={() => openChief()}
            sort={sort.key} onSort={key => setSort({ key: key as ThreadSort["key"], direction: key === "updated" ? "desc" : "asc" })}>
              {visible.length > 0 && <ThreadTable sort={sort} onSort={sortBy} onOpen={openThread} onPrefetch={prefetchThread} onAction={rowAction} nudged={nudged}
                orgId={orgId} command={id => (action, payload) => dispatch(id, action, payload ?? {})}
                groups={groupLabels.map(label => ({ label, rows: (grouped.get(label) || []).map(t => {
                  const owner=itemById.get(t.ownerId);
                  // A successful end reads as the list status (Done, Closed…), never the activity's raw outcome ("Execution complete"); a failure keeps its label.
                  const activity=owner?.teamWork?.activity&&(!t.statusKey||t.statusKey==="in_progress")&&!["completed","stopped","merged"].includes(owner.teamWork.activity.reason)?threadActivity.listStatus({row:t,node:conversationById.get(t.id)!,owner}):null;
                  return {id:t.id,title:t.title,status:t.status,statusKey:t.statusKey,detail:t.detail,action:t.action,statusContext:t.statusContext,closed:t.closed,state:t.state,creator:t.creator,updatedAt:t.updatedAt,activity:activity?.label?<ThreadActivityIndicator surface="list" {...activity}/>:undefined,canClose:owner?.closure?.canClose,projectId:owner?.projectId};
                }) }))} />}
              {/* A failure reads in place where the table shows no rows: a refusal, nothing loaded, or an Open list holding only finished rows. */}
              {listFailure && (listFailure.refused || !visible.length) && <EmptyList role="alert" message={listFailure.message} action={{ label: "Try again", onClick: () => setListAttempt(attempt => attempt + 1) }} />}
              {/* A page the open scan failed on says why in place, and Try again asks for it again; the poll of the first page never clears it. */}
              {openFailure && openOnly && !listFailure && !visible.length && <EmptyList role="alert" message={openFailure} action={{ label: "Try again", onClick: () => { setOpenFailure(null); if(nextCursor)void loadMore(true); else setListAttempt(attempt => attempt + 1); } }} />}
              {/* The open scan stops at the server's page limit and says how far it read; Load more below reads on. */}
              {capped && !listFailure && !openFailure && <EmptyList message={`No open threads in the latest ${items.length}.`} action={{ label: "Show all statuses", onClick: () => setFilter([]) }} />}
              {(loading && !visible.length || searchingOpen) && <LoadingPulse label="Loading threads…" />}
              {/* Open with nothing open showing is the scan's list: it reads the pages, and the list asks for nothing on its own beside it, so
                  the stop at 500 and a failed page leave the rest to the person. A press still reads, and every other list keeps its own loading. */}
              {nextCursor && <LoadMore busy={loadingMore} automatic={!openOnly || !!visible.length} onLoad={started => void loadMore(started)} />}
              {/* Empty states describe a list that loaded; a failed list shows its reason above, and the poll keeps retrying. */}
              {loaded && !nextCursor && !listFailure && !(openFailure&&openOnly) && !visible.length && (openOnly && listItems.length
                ? <EmptyList message={query.trim() || owners.length ? "No matching open threads." : "No open threads."} action={{ label: "Show all statuses", onClick: () => setFilter([]) }} />
                : listItems.length
                ? <EmptyList message="No matching threads." action={{ label: "Reset filters", onClick: () => { setQuery(""); setFilter(DEFAULT_THREAD_FILTER); setOwners([]); } }} />
                : <EmptyList message="No threads yet. Threads start when you ask Chief." action={{ label: "Ask Chief", onClick: () => openChief() }} />)}
          </ThreadInbox>
        )}
        {composeMounted && <Suspense fallback={null}><RowActionDialog compose={compose} onClose={()=>setCompose(null)} /></Suspense>}
        {/* The open thread is read whether or not its row is in the loaded list. */}
        {threadsActive && openId && <ThreadActivityRead key={activityRoute} id={openId}
          onRead={(next, ticket) => {
            threadActivity.observe(next);
            settleSent(next);
            setDetail(previous => previous?.id === next.id ? newerThread(previous, next) : next);
            setReadFailure(null);
            toast.dismiss("threads:open-read");
            uncertain.threadRead(next.id, ticket);
          }}
          onNotModified={(id, ticket) => {
            threadActivity.touch(id);
            setReadFailure(null);
            toast.dismiss("threads:open-read");
            uncertain.threadRead(id, ticket);
          }}
          onFailure={(id, error, started) => {
            threadActivity.fail(id, error);
            // The read made on opening the thread is the person's: over a cached detail its failure toasts, once. The polls that
            // follow say nothing over the thread; a refusal, or a failure with nothing of it shown, takes its place.
            const outcome = failedReadOutcome(error, { shown: detailRef.current?.id === id, started });
            // A refusal drops every kept copy, so a reload does not show the thread again.
            if (outcome === "refused") { detailCache.current.delete(id); tab.forget(THREAD_SLOT, id); }
            if (outcome === "toast") toast.error(userMessage(error), { id: "threads:open-read" });
            else if (outcome !== "silent") setReadFailure({ route: activityRoute, message: userMessage(error), refused: outcome === "refused" });
          }}
        />}
        {section === "Threads" && selected && (
          <section className="detail-pane">
            {readFailure?.route === activityRoute && (readFailure.refused || !thread) ? (
              <InPlaceOfThread role="alert" message={readFailure.message} onBack={backToThreads} />
            ) : thread && conversation ? (
              <ThreadScopeContext.Provider value={threadScope(thread.id)}>
              <Suspense fallback={listed && activeNode ? <SeededThreadDetail node={activeNode} summary={listed} nodes={conversations} onOpenThread={openThread} /> : <PageContent fill><LoadingPulse label="Loading thread…" /></PageContent>}>
              <Detail
                firstRun={connectData ? firstRun.data : undefined} connectGuideUrl={connectData?.connectGuideUrl} browserOnly={connectData?.browserOnlyOrgIds?.includes(thread.orgId)}
                activity={threadActivity.status}
                key={conversation.id}
                inbox={<IntelligenceInbox conversationId={actualConversationId} inputs={workIntelligence.inputs} onReplied={workIntelligence.refresh} onWriting={deliveryAgentTakes(thread.teamWork)?undefined:()=>wakeForThread(thread.id)}/>}
                needsYou={pendingInbox(workIntelligence).inputs.length>0}
                agent={workIntelligence.agent}
                selectedRecordId={
                  recordTarget && (conversation.recordIds.includes(recordTarget.id)
                    || (recordTarget.section === "Artifacts" && recordTarget.threadId === thread.id && conversation.id === thread.id))
                    ? recordTarget.id
                    : undefined
                }
                navigationKey={navigationKey}
                conversation={conversation}
                conversations={detailConversations}
                navigationNodes={detailConversations}
                onOpenThread={openThread}
                onOpenRecord={(kind, id) =>
                  openRecord(thread.id, kind, id)
                }
                onCreateChild={async (title, handoff) => {
                  const next = await dispatch(thread.id, "create_discussion", {title,handoff,parentId:conversationResource(conversation)});
                  const discussion = next.discussions?.at(-1);
                  if (discussion) openThread(discussion.id);
                }}
                onMessage={(text, files) => {
                  const resource=conversationResource(conversation);
                  const sent=sendThreadMessage(thread.id,conversation!.id,{text,files,resourceId:resource!==thread.id?resource:undefined,expectedVersion:commandVersion(thread.id)});
                  return sent&&applied(thread.id,sent);
                }}
                onResend={() => {
                  const sent=retryThreadMessage(thread.id,conversation!.id);
                  return sent&&applied(thread.id,sent);
                }}
                onRetryMessage={async message => {
                  try { applyThread(await trackThreadRequest(thread.id,resendCommand(thread.id,message))); }
                  catch (error) { threadActivity.fail(thread.id,error); throw error; }
                }}
                onSend={async (destinationId, text) => { await dispatch(conversations.find(node=>node.id===destinationId)?.ownerId||thread.id,"forward_message", {destinationId:conversationResource(conversations.find(node=>node.id===destinationId)),text,sourceId:conversationResource(conversation)}); }}
                currentUserId={session!.user.id}
                activeProjectId={projectId}
                projects={session!.projects.filter(project=>project.orgId===orgId)}
                thread={thread}
                pinned={pins.some(
                  (p) => p.section === "Threads" && p.id === (conversation!.object && conversation!.object.kind!=="artifact"?thread.id:conversation!.id),
                )}
                togglePin={() =>
                  void pin({
                    section: "Threads",
                    threadId: conversation!.id,
                    id: conversation!.object && conversation!.object.kind!=="artifact"?thread.id:conversation!.id,
                    title: conversation!.object && conversation!.object.kind!=="artifact"?thread.title:conversation!.title,
                  }, threadScope(thread.id))
                }
                command={(action,payload) => dispatch(thread.id,action,payload)}
              />
              </Suspense>
              </ThreadScopeContext.Provider>
            ) : listed && activeNode ? (
              <SeededThreadDetail node={activeNode} summary={listed} nodes={conversations} onOpenThread={openThread} />
            ) : (
              <PageContent fill><LoadingPulse label="Loading thread…" /></PageContent>
            )}
          </section>
        )}
        </>}
      </PageShell>
    </div>
    </UncertainLinesContext.Provider>
  );
}

/** Immediate header seeded from the Threads list summary while GET /api/v1/threads/:id loads. */
function SeededThreadDetail({ node, summary, nodes, onOpenThread }: {
  node: ConversationNode;
  summary: ThreadSummary;
  nodes: { id: string; title: string; parentId: string | null }[];
  onOpenThread: (id: string) => void;
}) {
  const { session } = useAuth();
  // The session's name is current after a rename; the list summary may still hold the old one.
  const project = session.projects.find(item => item.id === summary.projectId)?.name || summary.project;
  const status = summary.teamWork?.attention?.status;
  const statusLabel = status?.label || summary.stage || summary.state;
  const meta = [project, summary.creator].filter(Boolean).join(" · ");
  return (
    <article className="thread-detail flow-detail flex h-full min-h-0 flex-1 flex-col">
      <PageContent width="full" className="conversation-header shrink-0">
        <PageHeader
          title={node.title || summary.title}
          leading={
            <ThreadBackButton
              current={nodes.find(item => item.id === node.id) || node}
              nodes={nodes}
              onOpen={onOpenThread}
              flush
            />
          }
          actions={
            <div className="flex items-center gap-2 text-xs text-muted-foreground">
              {meta && <span className="hidden truncate sm:inline">{meta}</span>}
              {statusLabel && <StatusPill tone={statusTone(status?.key, status?.closed)}>{statusLabel}</StatusPill>}
            </div>
          }
        />
      </PageContent>
      <section className="conversation flex min-h-0 flex-1 flex-col" aria-label="Conversation">
        <PageContent fill><LoadingPulse label="Loading thread…" /></PageContent>
      </section>
    </article>
  );
}

/** What stands in place of a thread or record that cannot be shown, with the way back to the list. */
function InPlaceOfThread({message,role,onBack}:{message:string;role:"alert"|"status";onBack:()=>void}) {
  return <PageContent><p role={role}>{message}</p><Button variant="ghost" onClick={onBack}>Back to threads</Button></PageContent>;
}

/** Loads the next page as it nears the viewport, unless another loader reads the pages (`automatic`: the open scan is reading);
 * the button also loads it directly (`started`: the person pressed it). */
function LoadMore({busy,onLoad,automatic=true}:{busy:boolean;onLoad:(started:boolean)=>void;automatic?:boolean}) {
  const ref=useRef<HTMLButtonElement>(null);
  const load=useRef(onLoad); load.current=onLoad;
  useEffect(()=>{
    const element=ref.current;
    if(!automatic||!element||typeof IntersectionObserver==="undefined")return;
    const observer=new IntersectionObserver(entries=>{if(entries.some(entry=>entry.isIntersecting))load.current(false);},{rootMargin:"400px"});
    observer.observe(element);
    return ()=>observer.disconnect();
  },[automatic]);
  return <Button ref={ref} variant="ghost" onClick={()=>onLoad(true)} disabled={busy}>{busy?"Loading…":"Load more threads"}</Button>;
}
