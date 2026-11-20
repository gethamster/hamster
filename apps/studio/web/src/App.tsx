import { useProjectSelection } from "./components/useProjectSelection";
import { compareTypeGroups, hierarchyNavigation, recordTypeGroup, threadTypeGroup } from "./thread-hierarchy-navigation.mjs";
import { gitHubCallbackPage, gitHubCallbackPending } from './github';
import { toast } from "./components/ui/sonner";
import { parseThreadCommand } from "./thread-command.mjs";
import { projectThreadList, readThreadListPreference, saveThreadListPreference } from "./thread-list-view.mjs";
import { SettingsPanel, leavesSettingsToPageBeneath, settingsPageFromHash, settingsProjectFromHash, type SettingsPage } from "./SettingsPanel";
import { pendingProviderConnectionKey } from "./auth/identity-client";
import { conversationContent, conversationMessages, conversationResource, conversationRows, reconcileConversations, conversationForRecord } from "./conversations.mjs";
import { descriptionLine, recordAttentionState, recordStateLabels, recordStatusGroup, statusGroupOrder, threadListPresentation } from "./thread-list-presentation.mjs";
import { acceptedThreadObservations, mergeThreadList, newerThread, summaryOf } from "./thread-list-merge.mjs";
import { pollActivity } from "./activity-poll.mjs";
import type { ConversationNode, ThreadDetail, ThreadSummary } from "./thread-shapes";
import { THREAD_SLOT } from "./thread-shapes";
import { withinTextLimit } from "./text-limit.mjs";
import { ListRow } from "./components/ListRow";
import { EmptyList } from "./components/EmptyList";
import { ListPanel } from "./components/ListPanel";
import { NewThreadPage } from "./NewThreadPage";
import { type PinTarget, type Section } from "./PinButton";
import { SystemConversation } from "./SystemConversation";
import { FirstProject } from "./FirstProject";
import { Detail } from "./ThreadDetail";
import { ThreadActivityRead, useThreadActivityStatus } from "./useThreadActivityStatus";
import { ThreadActivityIndicator } from "./components/ThreadActivityIndicator";
import { lazy, Suspense, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { FileText, MessageCircle, AppWindow, Rocket, Plus } from "lucide-react";
import { Button } from "@/components/ui/button";
import { WorkspaceNavigation } from "./components/WorkspaceNavigation";
import { PageShell } from "./components/PageShell";
import { PageContent } from "./components/PageContent";
import { ListDisplay } from "./components/ListDisplay";
import { SearchInput } from "./components/SearchInput";
import { LoadingPulse } from "./components/LoadingPulse";
import { THREAD_PAGE_SIZE, mergePolledPage, pollLimit, readCachedList, writeCachedList } from "./thread-list-cache.mjs";
import { tabCache } from "./tab-cache.mjs";
import { TabCacheBoundary } from "./components/TabCacheBoundary";
import { filterThreads } from "./threads.mjs";
import { ApiError, request, post, command as apiCommand, resendCommand, operationId } from "./api";
import { observeThreadRead, retryThreadMessage, sendThreadMessage } from "./thread-message-send";
import { trackThreadRequest } from "./thread-requests.mjs";
import { preferenceSaved } from "./run-action";
import { ThreadScopeContext, UncertainLinesContext, useUncertainLines, type UncertainScope } from "./thread-action";
import { useAuth } from "./auth/AuthBoundary";
import { SharedDocument } from "./SharedDocument";
import { SignalsPage } from "./SignalsPage";
import { ManagedReleases } from "./ManagedReleases";
import { releasesRoute } from "./managed-releases";
import { navigateReleases } from "./release-changes";
import { isSignalsHash, signalsHash, signalsRoute } from "./signals.mjs";
import { KnowledgePage } from "./KnowledgePage";
import { isKnowledgeHash, knowledgeRoute } from "./knowledge.mjs";
import { projectOrganization } from "./project-selection.mjs";
import { DecisionRequest } from "./DecisionRequest";
import { useIntelligence } from "./agent-intelligence";
import { IntelligenceInbox, pendingInbox } from "./IntelligenceInbox";
import { IntelligenceRecordView, intelligenceRecordIcon } from "./IntelligenceRecords";
import { EmailConfirmations } from "./EmailConfirmations";
import { ChatLink } from "./ChatLink";
import { HostedDashboard } from "./auth/HostedDashboard";
import { failedReadOutcome, userMessage } from "./api-errors.mjs";
// The index's registry stays in its lazy chunk; App only needs to know the hash is the index's.
const isIndexHash = (hash: string) => /^#dev\/components(?:\?|$)/.test(hash);
const threadScope = (threadId: string): UncertainScope => ({ kind: "thread", threadId });
const McpAppsIndex = lazy(() => import("./McpAppsIndex").then(module => ({ default: module.McpAppsIndex })));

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
  if (emails) return <EmailConfirmations />;
  if (chatLink) return <ChatLink key={chatLink} token={chatLink} />;
  if (designIndex) return <Suspense><McpAppsIndex /></Suspense>;
  if (session.federationMode === 'dashboard') return <HostedDashboard />;
  if (decisionId !== null) return <DecisionRequest key={decisionId} decisionId={decisionId} />;
  // A kept copy this build cannot render drops the tab's kept copies once, instead of blanking the app.
  return documentId === null ? <TabCacheBoundary><WorkspaceApp /></TabCacheBoundary> : <SharedDocument key={documentId} documentId={documentId} />;
}

function WorkspaceApp() {
  const { session } = useAuth();
  const [settingsOpen, setSettingsOpen] = useState(() => !releasesRoute(window.location.hash) && (gitHubCallbackPending() || new URLSearchParams(window.location.search).has('identityConnected') || new URLSearchParams(window.location.search).has('identityConnectionError') || Boolean(sessionStorage.getItem(pendingProviderConnectionKey)) || settingsPageFromHash() !== null));
  const [settingsInitialPage, setSettingsInitialPage] = useState<SettingsPage | undefined>(() => gitHubCallbackPending() ? gitHubCallbackPage() : new URLSearchParams(window.location.search).has('identityConnected') || new URLSearchParams(window.location.search).has('identityConnectionError') || sessionStorage.getItem(pendingProviderConnectionKey) ? 'security' : settingsPageFromHash() || undefined);
  const [settingsInitialProjectId, setSettingsInitialProjectId] = useState<string | undefined>(() => settingsProjectFromHash() ?? undefined);
  const [section,setSection] = useState<Section | "System" | "Knowledge" | "Signals">(releasesRoute(window.location.hash) ? "Releases" : isSignalsHash(window.location.hash) ? "Signals" : window.location.hash === "#system" ? "System" : isKnowledgeHash(window.location.hash) ? "Knowledge" : "Threads");

  const [orgId,setOrgId] = useState(() => projectOrganization(session.projects, releasesRoute(window.location.hash)?.projectId || settingsProjectFromHash() || knowledgeRoute(window.location.hash).project) || session.organizations[0]?.id || "");
  const organizationGeneration = useRef(0);
  // The tab's saved first page is read here, not in an effect: the first render then already knows the
  // open thread's row and shows it (with its saved detail) instead of a moment of the list page.
  const [items,setItems] = useState<ThreadSummary[]>(()=>orgId?readCachedList({getItem:key=>sessionStorage.getItem(`studio:${session.user.id}:${key}`)},orgId):[]);
  const itemsRef = useRef(items); itemsRef.current = items;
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
    const kept=detailCache.current.get(id)??tab.read<ThreadDetail>(THREAD_SLOT,id);
    return kept?.orgId===orgId?kept:null;
  };
  const [nextCursor,setNextCursor] = useState<string|null>(null);
  const [loadingMore,setLoadingMore] = useState(false);
  // Threads this page created, in order; a list poll keeps the ones created after it was issued.
  const createdRef = useRef<string[]>([]);
  const [loading,setLoading] = useState(true);
  const [loaded,setLoaded] = useState(false);
  const [pending,setPending] = useState(false);
  // The list's failed read, said in the list area: a refusal (which also clears the rows, wherever they came from), or any failure
  // while nothing is listed. "Try again" restarts the poll (`listAttempt`); a good poll clears it.
  const [listFailure,setListFailure] = useState<{message:string;refused:boolean}|null>(null);
  const [listAttempt,setListAttempt] = useState(0);
  // The open thread's failed read that shows in place of it: a refusal, or any failure while nothing of it is shown. `route` is the read's `activityRoute`.
  const [readFailure,setReadFailure] = useState<{route:string;message:string;refused:boolean}|null>(null);
  // The uncertain outcomes of no-form actions, by scope and action (`thread-action.tsx`).
  const uncertain = useUncertainLines();
  const [navigationKey,setNavigationKey] = useState(0);
  const [query,setQuery] = useState("");
  const [filter,setFilter] = useState<string[]>([]);
  const [group,setGroup] = useState("None");
  const [selected,setSelected] = useState<string|null>(()=>new URLSearchParams(window.location.hash.slice(1)).get("thread"));
  const [creating,setCreating] = useState(false);
  const [nativeRecordId,setNativeRecordId]=useState<string|null>(()=>new URLSearchParams(window.location.hash.slice(1)).get("record"));
  const threadsActive=section==="Threads";
  const chiefActive=section==="System";
  const [chiefThreadScope,setChiefThreadScope]=useState<string|null>(null);
  const intelligence=useIntelligence(orgId,undefined,undefined,{active:threadsActive});
  const [idea,setIdea] = useState("");
  const [createError,setCreateError] = useState("");
  const availableProjects = useMemo(() => session.projects.filter(project => project.orgId === orgId && !project.archived), [session.projects, orgId]);
  const [projectId, setProjectId] = useProjectSelection(orgId, availableProjects);
  const [createdProjectId, setCreatedProjectId] = useState("");
  useEffect(() => {
    if (!createdProjectId || !availableProjects.some(project => project.id === createdProjectId)) return;
    setProjectId(createdProjectId);
    setCreatedProjectId("");
    setSection("System");
    window.location.hash = "system";
  }, [createdProjectId, availableProjects, setProjectId]);
  const [archiveReleaseProject, setArchiveReleaseProject] = useState(() =>
    releasesRoute(window.location.hash)?.projectId || "");
  const releaseProject = session.projects.some(project => project.id === archiveReleaseProject && project.orgId === orgId && project.archived)
    ? archiveReleaseProject : projectId;

  const pageContext = `${session.user.id}:${orgId}:${projectId}`;
  const summariesActive=threadsActive||(chiefActive&&chiefThreadScope===pageContext);
  const pageRoutes = useRef({ context: pageContext, Knowledge: "#knowledge", Signals: "#signals", Releases: "#releases" });
  if (pageRoutes.current.context !== pageContext) {
    pageRoutes.current = { context: pageContext, Knowledge: "#knowledge", Signals: "#signals", Releases: "#releases" };
  }
  useEffect(() => {
    const remember = () => {
      if (pageRoutes.current.context !== pageContext) return;
      const hash = window.location.hash;
      if (isKnowledgeHash(hash)) pageRoutes.current.Knowledge = hash;
      if (isSignalsHash(hash)) pageRoutes.current.Signals = hash;
      if (releasesRoute(hash)) pageRoutes.current.Releases = hash;
    };
    remember();
    window.addEventListener("hashchange", remember);
    return () => window.removeEventListener("hashchange", remember);
  }, [pageContext]);
  useEffect(() => {
    const select = () => {
      const route = releasesRoute(window.location.hash);
      setArchiveReleaseProject(route?.projectId || "");
      if (!route) return;
      if (route.projectId && availableProjects.some(project => project.id === route.projectId)) setProjectId(route.projectId);
      if (window.location.hash.startsWith('#settings')) {
        const hash = route.projectId ? `#releases?project=${encodeURIComponent(route.projectId)}` : '#releases';
        history.replaceState(history.state, '', `${location.pathname}${location.search}${hash}`);
      }
    };
    select();
    window.addEventListener('hashchange', select);
    return () => window.removeEventListener('hashchange', select);
  }, [availableProjects, setProjectId]);
  const [recordTarget,setRecordTarget] = useState<PinTarget|null>(null);
  const userStorage={getItem:(key:string)=>localStorage.getItem(`studio:${session!.user.id}:${key}`),setItem:(key:string,value:string)=>localStorage.setItem(`studio:${session!.user.id}:${key}`,value)};
  const [listPreference,setListPreference] = useState(()=>readThreadListPreference(()=>userStorage));

  function changeListPreference(patch:{type?:string | string[]}) {
    const next={...listPreference,...patch};setListPreference(next);
    preferenceSaved(saveThreadListPreference(()=>userStorage,next), "prefs:list-display", "Display preferences could not be saved.");
  }
  const listCache={getItem:(key:string)=>sessionStorage.getItem(`studio:${session!.user.id}:${key}`),setItem:(key:string,value:string)=>sessionStorage.setItem(`studio:${session!.user.id}:${key}`,value)};
  const listUrl=(limit:number,cursor?:string|null)=>`/api/v1/threads?orgId=${encodeURIComponent(orgId)}&limit=${limit}${cursor?`&cursor=${encodeURIComponent(cursor)}`:""}`;
  useEffect(()=>{
    // The tab's last first page shows at once; the first fetch replaces it.
    loadedRef.current=false;
    setItems(orgId?readCachedList(listCache,orgId):[]);setNextCursor(null);detailCache.current.clear();setLoading(true);setLoaded(false);setListFailure(null);createdRef.current=[];
    if(!orgId)setLoading(false);
  },[orgId]);
  useEffect(()=>{
    // Chief consumes live summaries only while structured child references are visible.
    if(!orgId||(!summariesActive&&loadedRef.current))return;
    return pollActivity({
      live:summariesActive,
      generation:signal=>{
        // A response belongs to the organization it was read for.
        const scope=orgId;
        return async()=>{
          const poll=uncertain.listPollIssued();
          try {
            const issued=createdRef.current.length;
            // A poll refreshes every loaded thread, within the server's page limit.
            const limit=pollLimit(loadedRef.current?itemsRef.current.length:0);
            const response=await request<{threads:ThreadSummary[];nextCursor:string|null}|ThreadSummary[]>(listUrl(limit),{signal});
            const polled=Array.isArray(response)?response:response.threads??[], cursor=Array.isArray(response)?null:response.nextCursor??null;
            if(!signal.aborted){
              const previous=itemsRef.current, beyond=previous.length>limit;
              const next=mergeThreadList(previous,mergePolledPage(loadedRef.current?previous:[],polled,limit),createdRef.current.slice(issued));
              observeList(acceptedThreadObservations(previous,polled),scope,polled);
              itemsRef.current=next;setItems(next);writeCachedList(listCache,orgId,next);
              if(!beyond)setNextCursor(cursor);
              loadedRef.current=true;setLoading(false);setLoaded(true);setListFailure(null);
              uncertain.listPolled(poll);
            }
          } catch(error){
            if(signal.aborted)return;
            threadActivity.failList(error,scope);setLoading(false);
            failedList(error,false);
          }
        };
      },
      // Inactive summaries still populate the list once, even from a hidden tab.
      begin:refresh=>{if(!summariesActive||!document.hidden)void refresh();},
    });
  },[orgId,threadsActive,chiefActive,summariesActive,listAttempt]);
  /** A failed read of the list, by the house rule: a refusal replaces the rows (and the tab's cached copy) with its reason; with
   * nothing listed, the reason shows in their place; otherwise a read the person did not start says nothing (its activity reads
   * as out of date) and one they started toasts. Resolves whether it toasted. */
  function failedList(error:unknown,started:boolean){
    const outcome=failedReadOutcome(error,{shown:itemsRef.current.length>0,started});
    if(outcome==="refused"){itemsRef.current=[];setItems([]);setNextCursor(null);writeCachedList(listCache,orgId,[]);}
    if(outcome==="refused"||outcome==="in-place")setListFailure({message:userMessage(error),refused:outcome==="refused"});
    return outcome==="toast";
  }
  /** `started`: the person pressed Load more, so its failure toasts over the list; a load the list started itself says nothing; a refusal replaces the list. */
  async function loadMore(started=false){
    if(!nextCursor||loadingMore)return;
    const generation=organizationGeneration.current;
    setLoadingMore(true);
    const scope=orgId;
    try{
      const response=await request<{threads:ThreadSummary[];nextCursor:string|null}>(listUrl(THREAD_PAGE_SIZE,nextCursor));
      if(generation!==organizationGeneration.current)return;
      const accepted=acceptedThreadObservations(itemsRef.current,response.threads,true);
      observeList(accepted,scope,response.threads);
      itemsRef.current=[...itemsRef.current,...accepted];setItems(itemsRef.current);
      setNextCursor(response.nextCursor);
      toast.dismiss("threads:load-more");
    }catch(error){
      if(generation!==organizationGeneration.current)return;
      threadActivity.failList(error,scope);
      if(failedList(error,started))toast.error(userMessage(error),{id:"threads:load-more"});
    }finally{setLoadingMore(false);}
  }
  useEffect(()=>{
    const route=(event:HashChangeEvent)=>{
      const releases = releasesRoute(window.location.hash);
      if (releases) {
        const targetOrganization = projectOrganization(session.projects, releases.projectId);
        if (targetOrganization) setOrgId(targetOrganization);
        setSettingsOpen(false); setSection("Releases"); setCreating(false); setSelected(null); setNativeRecordId(null);
        return;
      }
      // Settings links open the modal; leaving one closes it. Returning to the page beneath skips re-routing, so its state (e.g. a draft) survives.
      const settings=settingsPageFromHash();
      if(settings!==null){
        const targetProject = settingsProjectFromHash();
        const targetOrganization = projectOrganization(session.projects, targetProject);
        if(targetOrganization)setOrgId(targetOrganization);
        setSettingsInitialPage(settings||undefined);setSettingsInitialProjectId(targetProject??undefined);setSettingsOpen(true);return;
      }
      if(settingsPageFromHash(new URL(event.oldURL).hash)!==null){setSettingsOpen(false);setSettingsInitialPage(undefined);setSettingsInitialProjectId(undefined);}
      if(leavesSettingsToPageBeneath(event))return;
      if(isKnowledgeHash(window.location.hash)){const targetOrganization=projectOrganization(session.projects,knowledgeRoute(window.location.hash).project);if(targetOrganization)setOrgId(targetOrganization);}
      setNativeRecordId(new URLSearchParams(window.location.hash.slice(1)).get("record"));setSelected(new URLSearchParams(window.location.hash.slice(1)).get("thread"));setSection(isSignalsHash(window.location.hash)?"Signals":window.location.hash === "#system"?"System":isKnowledgeHash(window.location.hash)?"Knowledge":"Threads");setCreating(false);};
    window.addEventListener("hashchange",route);return()=>window.removeEventListener("hashchange",route);
  },[session.projects]);
  // Rows, navigation and pins read the summaries only, so a row is the same whether or not its thread is open.
  const conversations = useMemo(()=>{
    const graph=reconcileConversations([],items);
    for(const item of items)for(const discussion of item.discussions) graph.push({id:discussion.id,ownerId:item.id,parentId:graph.find(node=>node.object?.recordId===discussion.parentId)?.id||discussion.parentId||item.id,title:discussion.title,object:null,recordIds:[],handoff:discussion.handoff,messages:conversationMessages(discussion)});
    return graph;
  },[items]);
  const node=conversations.find(node=>node.id===selected);
  const openId:string|null=node?.ownerId??null;
  // A detail read for another thread (or none open) is dropped before it is shown.
  if(detail&&detail.id!==openId)setDetail(openId?keptDetail(openId):null);
  if(!detail&&openId){const kept=keptDetail(openId);if(kept)setDetail(kept);}
  // Leaving a thread leaves its uncertain lines behind: they are said only while the person is on it.
  const [linesThread,setLinesThread] = useState<string|null>(openId);
  if(linesThread!==openId){setLinesThread(openId);uncertain.onThread(openId);}
  // A link to a thread beyond the loaded pages, a search or a filter loads further pages, so
  // each covers every thread as one whole list did.
  const narrowed=!!query.trim()||filter.length>0||listPreference.type!=="all"&&!(Array.isArray(listPreference.type)&&!listPreference.type.length);
  useEffect(()=>{if(section==="Threads"&&(selected&&!node||narrowed)&&loaded&&nextCursor&&!loadingMore)void loadMore();},[section,selected,node,narrowed,loaded,nextCursor,loadingMore]);
  const listed=items.find(item=>item.id===openId);
  const thread=detail&&detail.id===openId?detail:undefined;
  const activityRoute = `${orgId}:${threadsActive}:${selected ?? ""}`;
  const threadActivity = useThreadActivityStatus(thread, orgId);
  function activityRootPresentations(graph:ConversationNode[],rows:ThreadSummary[]){
    return conversationRows(graph,rows,session.user.id)
      .filter(row=>row.id===row.ownerId&&row.parentId===null)
      .map(row=>({row,node:graph.find(node=>node.id===row.id)!,owner:rows.find(owner=>owner.id===row.ownerId)!}));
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
  const conversation=useMemo(()=>node&&thread?conversationContent(node,thread):node,[node,thread]);
  useEffect(() => { if (section === "Threads" && listed?.projectId) setProjectId(listed.projectId); }, [section, listed?.id, listed?.projectId, setProjectId]);
  const nativeRecord=intelligence.records.find(record=>record.id===nativeRecordId);
  const actualConversationId=(conversation?.conversationId || (conversation?.object?.kind==="artifact" ? thread?.records.artifacts.find(record=>record.id===conversation.object?.recordId)?.conversationId : conversation?.id===thread?.id ? thread?.conversationId : undefined)) ?? undefined;
  const contextResource=conversation?conversationResource(conversation):undefined;
  const workIntelligence=useIntelligence(orgId,contextResource,actualConversationId,{active:threadsActive&&!!thread});
  const visibleNativeRecords=intelligence.records.filter(record=>{
    const types = Array.isArray(listPreference.type) ? listPreference.type : listPreference.type === "all" ? [] : [listPreference.type];
    if(types.length && !types.some((type: string) => type === "goal" ? ["goal","measure"].includes(record.kind) : type === "initiative" && record.kind === "initiative")) return false;
    const state = record.data?.state;
    if(filter.length && !filter.some(value => value === "Working" ? state === "active" : value === "Done" && ["achieved","abandoned"].includes(state))) return false;
    return `${record.title} ${record.body||""}`.toLowerCase().includes(query.toLowerCase());
  });
  function openNativeRecord(id:string){setNativeRecordId(id);setSelected(null);setCreating(false);setSection("Threads");window.location.hash=new URLSearchParams({record:id}).toString();}
  function backToThreads(){setNativeRecordId(null);setSelected(null);setCreating(false);setSection("Threads");history.replaceState(null,"",window.location.pathname);}
  function openIntelligenceSource(id:string){
    if(intelligence.records.some(record=>record.id===id)){openNativeRecord(id);return;}
    const owner=items.find(item=>item.id===id||item.records.artifacts.some(record=>record.id===id||record.documentId===id));
    if(owner){const artifact=owner.records.artifacts.find(record=>record.id===id||record.documentId===id);if(artifact)openRecord(owner.id,"artifact",artifact.id);else openThread(owner.id);}
    else window.location.hash=new URLSearchParams({document:id}).toString();
  }
  const navigationNodes=hierarchyNavigation(conversations,items);
  const pins:PinTarget[]=items.flatMap(item=>[
    ...(item.pinned?[{section:"Threads" as const,threadId:item.id,id:item.id,title:item.title}]:[]),
    ...item.records.artifacts.filter(record=>record.pinned).map(record=>record.id).flatMap(id=>{const node=conversations.find(node=>node.ownerId===item.id&&node.object?.recordId===id);return node?[{section:"Threads" as const,threadId:item.id,id:node.id,title:node.title}]:[]})
    ,...item.discussions.filter(discussion=>discussion.pinned).map(discussion=>({section:"Threads" as const,threadId:item.id,id:discussion.id,title:discussion.title}))
  ]);
  const inProject = (item: ThreadSummary) => (item.projectId || "") === projectId;
  const projectThreadIds = new Set(items.filter(inProject).map(item => item.id));
  const availablePins=pins.filter(target=>target.section==="Threads"&&projectThreadIds.has(target.threadId)&&conversations.some(node=>node.id===target.id));
  const navigationGeneration = organizationGeneration.current;
  function openThread(id:string){if(navigationGeneration !== organizationGeneration.current)return;toast.dismiss("threads:open");setNativeRecordId(null);setNavigationKey(value=>value+1);setSection("Threads");setCreating(false);setSelected(id);setRecordTarget(null);window.location.hash=new URLSearchParams({thread:id}).toString();}
  function openRecord(ownerId:string,kind:string,id:string){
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
    return applied(id,apiCommand(id,commandVersion(id),action,payload));
  }
  const listItems=conversationRows(conversations,items,session.user.id).filter(row => projectThreadIds.has(row.ownerId)).map(row=>({...row,pinned:pins.some(pin=>pin.id===row.id),...threadListPresentation(row,conversations.find(node=>node.id===row.id)!,items.find(item=>item.id===row.ownerId)!)}));
  type ListItem=typeof listItems[number];
  const matchingIds=new Set<string>(filterThreads(listItems,filter,query).map(row=>row.id));
  const visible:ListItem[]=projectThreadList(listItems,listPreference.type,matchingIds).map((entry:{row:ListItem})=>entry.row);
  const grouped:Map<string,ListItem[]>=visible.reduce((result:Map<string,ListItem[]>,item)=>{const label=group==="Status"?item.status:group==="Type"?threadTypeGroup(item):"";result.set(label,[...(result.get(label)||[]),item]);return result;},new Map());
  // Goals and initiatives join the chosen groups (their type, or their status); otherwise they follow the threads.
  const recordGroup=group==="Type"?recordTypeGroup:group==="Status"?recordStatusGroup:null;
  const statusRanking=new Map<string,{state?:string}[]>(grouped);
  if(recordGroup===recordStatusGroup)for(const record of visibleNativeRecords){const label=recordStatusGroup(record);statusRanking.set(label,[...(statusRanking.get(label)||[]),{state:recordAttentionState(record)}]);}
  const groupLabels=group==="Status"?statusGroupOrder(statusRanking):group==="Type"?[...new Set([...grouped.keys(),...(recordGroup?visibleNativeRecords.map(recordTypeGroup):[])])].sort(compareTypeGroups):[...grouped.keys()];
  const nativeRow=(record:any)=><ListRow key={record.id} icon={intelligenceRecordIcon(record.kind)} title={record.title} subtitle={descriptionLine(record.body,record.title)} trailing={recordStateLabels[record.data?.state as keyof typeof recordStateLabels]??""} onClick={()=>openNativeRecord(record.id)}/>;
  function startThread(){setNativeRecordId(null);setIdea("");setCreateError("");history.replaceState(null,"",window.location.pathname);setSection("Threads");setCreating(true);setSelected(null);setRecordTarget(null);}
  // One request to start a thread keeps its operation ID until it succeeds, so trying it again after an
  // unknown outcome returns the thread the first attempt created; a changed request gets a new ID.
  const createOperation = useRef<{request:string;id:string}|null>(null);
  async function create(attachmentIds:string[]=[]){
    if(pending)return;
    const generation = organizationGeneration.current;
    try{
      const parsed=parseThreadCommand(idea);
      if(!withinTextLimit(parsed.idea))throw new Error("Keep the idea to 4,000 bytes or fewer.");
      setPending(true);setCreateError("");
      const body={orgId,projectId:projectId||undefined,idea:parsed.idea,threadKind:parsed.threadKind,...(attachmentIds.length?{attachmentIds}:{})};
      const request=JSON.stringify(body);
      if(createOperation.current?.request!==request)createOperation.current={request,id:operationId()};
      const next=await post<ThreadDetail>("/api/v1/threads",{...body,operationId:createOperation.current.id});createOperation.current=null;if(generation !== organizationGeneration.current)return;createdRef.current.push(next.id);applyThread(next,true);openThread(next.id);setQuery("");setFilter([]);setIdea("");
    }
    catch(error){if(generation === organizationGeneration.current)setCreateError(userMessage(error));}finally{if(generation === organizationGeneration.current)setPending(false);}
  }
  return (
    <UncertainLinesContext.Provider value={uncertain}>
    <div className="app-shell has-navigation">
      <SettingsPanel orgId={orgId} projectId={projectId} open={settingsOpen} onOpenChange={open => { setSettingsOpen(open); if (!open) { setSettingsInitialPage(undefined); setSettingsInitialProjectId(undefined); } }} initialPage={settingsInitialPage} initialProjectId={settingsInitialProjectId} />
      <WorkspaceNavigation
        orgId={orgId}
        projects={availableProjects}
        projectId={projectId}
        onProjectChange={id => { setProjectId(id); if (section === "Threads") backToThreads(); if (section === "Signals") window.location.hash = signalsHash(signalsRoute(window.location.hash).view, "", { project: id }); if (section === "Knowledge") window.location.hash = `knowledge&project=${encodeURIComponent(id)}`; if (section === "Releases") navigateReleases(id, { change: null, file: null }); }}
        onOrganizationChange={id => {
          if (!session.organizations.some(org => org.id === id) || id === orgId) return;
          organizationGeneration.current += 1;
          setPending(false);
          setOrgId(id);
          setItems([]);
          setNextCursor(null);
          setLoading(true);
          setSelected(null);
          setNativeRecordId(null);
          setCreating(false);
          setRecordTarget(null);
          setIdea("");
          uncertain.clear();
          setQuery("");
          setSection("Threads");
          history.replaceState(null, "", window.location.pathname);
        }}
        onSettings={() => setSettingsOpen(true)}
        onKnowledge={() => { window.location.hash = pageRoutes.current.Knowledge; }}
        creating={creating}
        onSignals={() => { setSection("Signals"); setCreating(false); setSelected(null); setNativeRecordId(null); window.location.hash=pageRoutes.current.Signals; }}
        signalsActive={section === "Signals"}
        onReleases={session.canManageInstance || session.organizations.find(org => org.id === orgId)?.canManageOrganization || session.projects.find(project => project.id === projectId)?.canReadGit ? () => { window.location.hash = pageRoutes.current.Releases; } : undefined}
        releasesActive={section === "Releases"}
        systemActive={section === "System"}
        threadsActive={section === "Threads" && !availablePins.some(target => !creating && selected === target.id)}
        knowledgeActive={section === "Knowledge"}
        pins={availablePins.map((target) => {
          const node = conversations.find((node) => node.id === target.id);
          const thread = items.find(
            (item) => item.id === (node?.ownerId || target.threadId),
          )!;
          return {
            target,
            title: node?.title || thread.title,
            description: "",
            active: !creating && section === "Threads" && selected === target.id,
          };
        })}
        onNewThread={() => startThread()}
        onSystem={() => {
          window.location.hash = "system";
          setSection("System");
          setSelected(null);
          setNativeRecordId(null);
          setCreating(false);
          setRecordTarget(null);
        }}
        onThreads={() => {
          history.replaceState(null, "", window.location.pathname);
          setSection("Threads");
          setSelected(null);
          setNativeRecordId(null);
          setCreating(false);
          setRecordTarget(null);
        }}
        onOpenPin={openPin}
        onUnpin={target => void pin(target, { kind: "pins" })}
      />
      <PageShell
        screenKey={`${section}:${creating ? "new" : nativeRecordId || selected || "list"}:${recordTarget?.id || ""}`}
      >
        {!availableProjects.length ? <FirstProject key={orgId} orgId={orgId} onCreated={setCreatedProjectId} /> : <>
        <RetainedPage key={`signals:${session.user.id}:${orgId}:${projectId}`} active={section === "Signals"}><SignalsPage orgId={orgId} active={section === "Signals"} /></RetainedPage>
        <RetainedPage key={`releases:${session.user.id}:${orgId}:${releaseProject}`} active={section === "Releases"}><PageContent><ManagedReleases orgId={orgId} projectId={releaseProject} active={section === "Releases"} /></PageContent></RetainedPage>

        {projectId && <SystemConversation key={`${orgId}:${projectId}`} active={section === "System"} orgId={orgId} projectId={projectId} threads={items} getThreadActivity={getThreadActivity} onThreadReferencesChange={has=>setChiefThreadScope(has?pageContext:null)} onOpenThread={openThread} onConnectAgent={() => { setSettingsInitialPage("agents"); setSettingsOpen(true); }} />}
        <RetainedPage key={`knowledge:${session.user.id}:${orgId}:${projectId}`} active={section === "Knowledge"}><KnowledgePage orgId={orgId} active={section === "Knowledge"} /></RetainedPage>
        {section === "Threads" && !creating && !listed && !nativeRecordId && (
          <ListPanel
            className="thread-inbox"
            title="Threads"
            actions={<><Button variant="ghost" size="icon" aria-label="New thread" onClick={() => startThread()} disabled={!orgId}><Plus size={18} /></Button></>}
            search={
              <SearchInput
                label="Search threads"
                value={query}
                onChange={setQuery}
              />
            }
            filters={[
              { ariaLabel: "Filter thread status", singularLabel: "Status", pluralLabel: "Statuses", values: filter, onChange: setFilter,
                options: ["Needs you", "Pinned", "Working", "Done"].map(value => ({ value, label: value })) },
              { ariaLabel: "Filter thread type", singularLabel: "Type", pluralLabel: "Types",
                values: Array.isArray(listPreference.type) ? listPreference.type : listPreference.type === "all" ? [] : [listPreference.type],
                onChange: type => changeListPreference({type}), options: [{value:"goal",label:"Goals"},{value:"initiative",label:"Initiatives"},{value:"work",label:"Briefs"}] }
            ]}
            toolbarActions={
              <ListDisplay group={group} onGroup={setGroup}
                groups={["None", "Status", "Type"].map(value => ({ value, label: value }))} />
            }
          >
            <div className="thread-list">
              {groupLabels.map(label => [label, grouped.get(label) || []] as [string, typeof visible]).map(([label, rows]) => <section key={label} className="thread-list-group">
              {label && <h2>{label}</h2>}
              {rows.map(t => {
                const kind = t.object?.kind;
                const Icon = kind === "artifact" ? FileText : kind === "prototype" ? AppWindow : kind === "release" ? Rocket : MessageCircle;
                const owner=items.find(item=>item.id===t.ownerId);
                const root=t.id===t.ownerId&&t.parentId===null;
                const activity=root&&owner?.teamWork?.activity?threadActivity.listStatus({row:t,node:conversations.find(node=>node.id===t.id)!,owner}):null;
                return (
                  <ListRow key={t.id}
                    icon={<Icon size={20} aria-hidden="true" />}
                    title={t.title}
                    subtitle={t.description}
                    trailing={activity?.label?<ThreadActivityIndicator surface="list" {...activity}/>:t.status}
                    onClick={() => openThread(t.id)}
                  />
                );
              })}
              {recordGroup && visibleNativeRecords.filter(record => recordGroup(record) === label).map(nativeRow)}
              </section>)}
              {!recordGroup && visibleNativeRecords.length > 0 && <section className="thread-list-group">
                {visibleNativeRecords.map(nativeRow)}
              </section>}
              {intelligence.error&&<EmptyList role="alert" message={intelligence.error} />}
              {listFailure && (listFailure.refused || !items.length) && <EmptyList role="alert" message={listFailure.message} action={{ label: "Try again", onClick: () => setListAttempt(attempt => attempt + 1) }} />}
              {loading && !items.length && <LoadingPulse label="Loading threads…" />}
              {nextCursor && <LoadMore busy={loadingMore} onLoad={started => void loadMore(started)} />}
              {/* Empty states describe a list that loaded; a failed list shows its reason above, and the poll keeps retrying. */}
              {loaded && !listFailure && !visible.length && !visibleNativeRecords.length && (listItems.length || intelligence.records.length
                ? <EmptyList message="No matching threads." action={{ label: "Reset filters", onClick: () => { setQuery(""); setFilter([]); setGroup("None"); changeListPreference({type: "all"}); } }} />
                : <EmptyList message="No threads yet." action={{ label: "New thread", disabled: !orgId, onClick: () => startThread() }} />)}
            </div>
          </ListPanel>
        )}
        {section==="Threads"&&nativeRecordId&&(nativeRecord?<>
          <IntelligenceRecordView orgId={orgId} record={nativeRecord} onBack={backToThreads} onOpen={openIntelligenceSource}/>
        </>:<InPlaceOfThread role="status" message="This record is unavailable." onBack={backToThreads}/>)}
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
        {section === "Threads" && (creating || listed) && (
          <section className="detail-pane">
            {creating ? (
              <NewThreadPage
                value={idea}
                onChange={value=>{setIdea(value);setCreateError("");}}
                error={createError}
                onSubmit={attachmentIds => void create(attachmentIds)}
                disabled={pending || !orgId}
                target={orgId ? {orgId, ...(projectId ? {projectId} : {})} : null}
              />
            ) : readFailure?.route === activityRoute && (readFailure.refused || !thread) ? (
              <InPlaceOfThread role="alert" message={readFailure.message} onBack={backToThreads} />
            ) : thread ? (
              <ThreadScopeContext.Provider value={threadScope(thread.id)}>
              <Detail
                activity={threadActivity.status}
                key={conversation!.id}
                inbox={<IntelligenceInbox conversationId={actualConversationId} inputs={workIntelligence.inputs} onReplied={workIntelligence.refresh}/>}
                needsYou={pendingInbox(workIntelligence).inputs.length>0}
                selectedRecordId={
                  recordTarget && conversation!.recordIds.includes(recordTarget.id)
                    ? recordTarget.id
                    : undefined
                }
                navigationKey={navigationKey}
                conversation={conversation!}
                conversations={conversations}
                navigationNodes={navigationNodes}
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
              </ThreadScopeContext.Provider>
            ) : (
              <LoadingPulse label="Loading thread…" />
            )}
          </section>
        )}
        </>}
      </PageShell>
    </div>
    </UncertainLinesContext.Provider>
  );
}

/** What stands in place of a thread or record that cannot be shown, with the way back to the list. */
function InPlaceOfThread({message,role,onBack}:{message:string;role:"alert"|"status";onBack:()=>void}) {
  return <PageContent><p role={role}>{message}</p><Button variant="ghost" onClick={onBack}>Back to threads</Button></PageContent>;
}

/** Loads the next page as it nears the viewport; the button also loads it directly (`started`: the person pressed it). */
function LoadMore({busy,onLoad}:{busy:boolean;onLoad:(started:boolean)=>void}) {
  const ref=useRef<HTMLButtonElement>(null);
  const load=useRef(onLoad); load.current=onLoad;
  useEffect(()=>{
    const element=ref.current;
    if(!element||typeof IntersectionObserver==="undefined")return;
    const observer=new IntersectionObserver(entries=>{if(entries.some(entry=>entry.isIntersecting))load.current(false);},{rootMargin:"400px"});
    observer.observe(element);
    return ()=>observer.disconnect();
  },[]);
  return <Button ref={ref} variant="ghost" onClick={()=>onLoad(true)} disabled={busy}>{busy?"Loading…":"Load more threads"}</Button>;
}
