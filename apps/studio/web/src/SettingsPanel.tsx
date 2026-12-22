import { isOrganizationPage } from "./admin/admin-types";
import { canonicalSettingsPage, consumeSettingsLinkReturn, recordSettingsLinkReturn, setSettingsBeneathHash, settingsPageFromHash, settingsTabFromHash, type SettingsPage, type SettingsTab } from "./settings-route";
import { effectiveHash, syncTrackedUrl } from "./navigation.mjs";
import { settingsLinkPage } from "./project-selection.mjs";
export { canonicalSettingsPage, leavesSettingsToPageBeneath, settingsPageFromHash, settingsProjectFromHash, settingsTabFromHash, type SettingsPage, type SettingsTab } from "./settings-route";
import { lazy, Suspense, useEffect, useRef, useState, type ReactNode } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { Dialog, DialogClose, DialogContent, DialogTitle } from "@/components/ui/dialog";
import { Bell, BookOpen, Box, Package, Radio, BadgeCheck, Building2, CloudDownload, Cpu, Fingerprint, Folder, GitBranch, History, LockKeyhole, Monitor, Moon, Plug, Shield, Sun, SunMoon, UserRound, Users, Receipt, X, type LucideIcon } from "lucide-react";
import { Button } from "@/components/ui/button";
import { toast } from "@/components/ui/sonner";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { PageTabs } from "./components/PageTabs";
import { DividedList } from "./components/DividedList";
import { SettingsRow, SettingsSection } from "./components/SettingsSection";
import { SettingsLayout } from "./components/SettingsLayout";
import { LoadingPulse } from "./components/LoadingPulse";
import { setAppearance } from "./appearance.mjs";
import { canOpenProjectSource, request } from "./api";
import { loadVariables } from "./variables";
import { settingsQueryKey } from "./workspace-query-keys.mjs";
import { useHoverPrefetch } from "./hooks/useHoverPrefetch";
import { useAppearanceMode } from "./useAppearanceMode";
import { PillPicker } from "./components/PillPicker";
import { ProjectPicker } from "./components/ProjectPicker";
import { SectionLinks } from "./components/SectionLinks";
import { useAuth } from "./auth/AuthBoundary";

const loadOrganizationAdmin = () => import("./admin/OrganizationAdmin");
const loadUsagePage = () => import("./admin/UsagePage");
const loadSignInSettings = () => import("./admin/SignInSettings");
const loadInfrastructure = () => import("./Infrastructure");
const loadProjectBuildSettings = () => import("./BuildSettings");
const loadInferenceSettings = () => import("./InferenceSettings");
const loadAgentConnections = () => import("./AgentConnections");
const loadAppSecretKeys = () => import("./AppSecretKeys");
const loadSourceProviderSettings = () => import("./SourceProviderSettings");
const loadAgentProviderSettings = () => import("./IntegrationsSettings");
const loadSourceSettings = () => import("./SourceSettings");
const loadAccountSecurity = () => import("./AccountSecurity");
const loadWebSearchSettings = () => import("./WebSearchSettings");
const loadProfileSettings = () => import("./ProfileSettings");
const loadAlerts = () => import("./Alerts");
const loadTelemetrySettings = () => import("./TelemetrySettings");
const loadSystemUpdates = () => import("./SystemUpdates");
const loadProjectVariables = () => import("./ProjectVariables");
const loadDeliverySettings = () => import("./DeliverySettings");
const loadDependencyPreparations = () => import("./DependencyPreparations");
const loadKnowledgeSettings = () => import("./KnowledgeSettings");

const OrganizationAdmin = lazy(() => loadOrganizationAdmin().then(module => ({ default: module.OrganizationAdmin })));
const UsagePage = lazy(() => loadUsagePage().then(module => ({ default: module.UsagePage })));
const SignInSettings = lazy(() => loadSignInSettings().then(module => ({ default: module.SignInSettings })));
const Infrastructure = lazy(() => loadInfrastructure().then(module => ({ default: module.Infrastructure })));
const ProjectBuildSettings = lazy(() => loadProjectBuildSettings().then(module => ({ default: module.ProjectBuildSettings })));
const InferenceSettings = lazy(() => loadInferenceSettings().then(module => ({ default: module.InferenceSettings })));
const AgentConnections = lazy(() => loadAgentConnections().then(module => ({ default: module.AgentConnections })));
const AppSecretKeys = lazy(() => loadAppSecretKeys().then(module => ({ default: module.AppSecretKeys })));
const PersonalSourceSettings = lazy(() => loadSourceProviderSettings().then(module => ({ default: module.PersonalSourceSettings })));
const InstanceSourceSettings = lazy(() => loadSourceProviderSettings().then(module => ({ default: module.InstanceSourceSettings })));
const OrganizationSourceSettings = lazy(() => loadSourceProviderSettings().then(module => ({ default: module.OrganizationSourceSettings })));
const AgentProviderSettings = lazy(() => loadAgentProviderSettings().then(module => ({ default: module.AgentProviderSettings })));
const SourceSettings = lazy(() => loadSourceSettings().then(module => ({ default: module.SourceSettings })));
const AccountSecurity = lazy(() => loadAccountSecurity().then(module => ({ default: module.AccountSecurity })));
const WebSearchSettings = lazy(() => loadWebSearchSettings().then(module => ({ default: module.WebSearchSettings })));
const ProfileSettings = lazy(() => loadProfileSettings().then(module => ({ default: module.ProfileSettings })));
const Alerts = lazy(() => loadAlerts().then(module => ({ default: module.Alerts })));
const TelemetrySettings = lazy(() => loadTelemetrySettings().then(module => ({ default: module.TelemetrySettings })));
const SystemUpdates = lazy(() => loadSystemUpdates().then(module => ({ default: module.SystemUpdates })));
const ProjectVariables = lazy(() => loadProjectVariables().then(module => ({ default: module.ProjectVariables })));
const DeliverySettings = lazy(() => loadDeliverySettings().then(module => ({ default: module.DeliverySettings })));
const DependencyPreparations = lazy(() => loadDependencyPreparations().then(module => ({ default: module.DependencyPreparations })));
const KnowledgeSettings = lazy(() => loadKnowledgeSettings().then(module => ({ default: module.KnowledgeSettings })));

const TAB_LOADERS: Partial<Record<SettingsPage, () => Promise<unknown>>> = {
  "web-search": loadWebSearchSettings,
  profile: loadProfileSettings,
  source: loadSourceSettings,
  delivery: loadDeliverySettings,
  build: loadProjectBuildSettings,
  dependencies: loadDependencyPreparations,
  knowledge: loadKnowledgeSettings,
  variables: loadProjectVariables,
  telemetry: loadTelemetrySettings,
  alerts: loadAlerts,
  github: loadSourceProviderSettings,
  "github-organization": loadSourceProviderSettings,
  "personal-source": loadSourceProviderSettings,
  "instance-source": loadSourceProviderSettings,
  "organization-source": loadSourceProviderSettings,
  "organization-agents": loadAgentProviderSettings,
  integrations: loadAgentProviderSettings,
  "personal-inference": loadInferenceSettings,
  "instance-inference": loadInferenceSettings,
  providers: loadInferenceSettings,
  models: loadInferenceSettings,
  updates: loadSystemUpdates,
  secrets: loadAppSecretKeys,
  security: loadAccountSecurity,
  identity: loadOrganizationAdmin,
  "sign-in": loadSignInSettings,
  agents: loadAgentConnections,
  networks: loadInfrastructure,
  "build-providers": loadInfrastructure,
  usage: loadUsagePage,
  people: loadOrganizationAdmin,
  units: loadOrganizationAdmin,
  projects: loadOrganizationAdmin,
  groups: loadOrganizationAdmin,
  roles: loadOrganizationAdmin,
  access: loadOrganizationAdmin,
  activity: loadOrganizationAdmin,
};

type SettingsNavItem = { id: SettingsPage; label: string; icon: LucideIcon };
const personalPages: SettingsNavItem[] = [
  { id: "profile", label: "Profile", icon: UserRound },
  { id: "appearance", label: "Appearance", icon: SunMoon },
  { id: "security", label: "Security", icon: Shield },
  { id: "agents", label: "Agents", icon: Plug },
  { id: "personal-inference", label: "Inference", icon: Cpu },
  { id: "personal-source", label: "Source", icon: GitBranch },
];
const organizationPages: SettingsNavItem[] = [
  { id: "organization-agents", label: "Agents", icon: Plug },
  { id: "organization-source", label: "Source", icon: GitBranch },
  { id: "people", label: "People", icon: UserRound },
  { id: "sign-in", label: "Sign-in", icon: Fingerprint },
  { id: "units", label: "Business units", icon: Building2 },
  { id: "projects", label: "Projects", icon: Folder },
  { id: "groups", label: "Groups", icon: Users },
  { id: "roles", label: "Roles", icon: BadgeCheck },
  { id: "activity", label: "Activity", icon: History },
  { id: "usage", label: "Usage", icon: Receipt },
];
const projectPages: SettingsNavItem[] = [
  { id: "variables", label: "Variables and secrets", icon: LockKeyhole },
  { id: "source", label: "Source", icon: GitBranch },
  { id: "delivery", label: "Delivery", icon: Box },
  { id: "build", label: "Build", icon: Package },
  { id: "knowledge", label: "Knowledge", icon: BookOpen },
  { id: "telemetry", label: "Telemetry", icon: Radio },
  { id: "access", label: "Access", icon: LockKeyhole },
];
// Delivery's tabs: each keeps its own address, and the nav marks Delivery while either is open.
const deliverySections: { value: SettingsPage; label: string }[] = [
  { value: "delivery", label: "General" },
  { value: "dependencies", label: "Dependencies" },
];
const isProjectPage = (id: SettingsPage) => id === "dependencies" || projectPages.some(item => item.id === id);
const instancePages: SettingsNavItem[] = [
  { id: "alerts", label: "Alerts", icon: Bell },
  { id: "networks", label: "Networks", icon: Plug },
  { id: "instance-inference", label: "Inference", icon: Cpu },
  { id: "web-search", label: "Web search", icon: Radio },
  { id: "instance-source", label: "Source", icon: GitBranch },
  { id: "build-providers", label: "Build", icon: Package },
  { id: "updates", label: "Updates", icon: CloudDownload },
  { id: "secrets", label: "Secrets", icon: LockKeyhole },
];

// replaceState fires no hashchange, so the page under the modal keeps its own hash route.
const replaceHash = (hash: string) => { if (location.hash !== hash) { history.replaceState(history.state, "", `${location.pathname}${location.search}${hash}`); syncTrackedUrl(); } };

export function SettingsPanel({ open, onOpenChange, orgId, projectId, initialPage, initialProjectId, initialTab }: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  orgId: string;
  projectId: string;
  initialPage?: SettingsPage;
  initialProjectId?: string;
  initialTab?: SettingsTab;
}) {
  const { session } = useAuth();
  const queryClient = useQueryClient();
  const prefetchNav = useHoverPrefetch();
  const [selected, setPage] = useState<SettingsPage>(() => initialPage ? canonicalSettingsPage(initialPage) : "appearance");
  const [tab, setTab] = useState<SettingsTab | null>(() => initialTab ?? settingsTabFromHash());
  const [appliedOpen, setAppliedOpen] = useState<{ open: boolean; initialPage?: SettingsPage; initialTab?: SettingsTab }>({ open, initialPage, initialTab });
  if (open !== appliedOpen.open || initialPage !== appliedOpen.initialPage || initialTab !== appliedOpen.initialTab) {
    setAppliedOpen({ open, initialPage, initialTab });
    if (open) {
      if (initialPage) setPage(canonicalSettingsPage(initialPage));
      setTab(initialTab ?? settingsTabFromHash());
    }
  }
  const [settingsProjectId, setSettingsProjectId] = useState(initialProjectId ?? projectId);
  useEffect(() => { setSettingsProjectId(initialProjectId ?? projectId); }, [orgId, projectId, initialProjectId]);
  const mode = useAppearanceMode();
  const content = useRef<HTMLDivElement>(null);
  // Settings always sits on its own history entry, so Back closes it and the page beneath keeps its hash.
  const backOnClose = useRef(false);
  useEffect(() => {
    // A settings link followed in this tab (paste, Forward) replaced this route; remember it for close,
    // and sync page + sub-tab state even when SettingsPanel is already open on the same page slug.
    const remember = (event: HashChangeEvent) => {
      recordSettingsLinkReturn(effectiveHash(new URL(event.oldURL)));
      const nextPage = settingsLinkPage(session.organizations, window.location.hash, settingsPageFromHash());
      if (nextPage !== null) {
        if (nextPage) setPage(nextPage);
        if (nextPage === "appearance" && location.hash.split("?")[0] !== "#settings/appearance") replaceHash("#settings/appearance");
        setTab(settingsTabFromHash());
      }
    };
    window.addEventListener("hashchange", remember);
    return () => window.removeEventListener("hashchange", remember);
  }, [session.organizations]);
  useEffect(() => {
    if (!open) return;
    const fromLink = settingsPageFromHash() !== null;
    const returnedFrom = consumeSettingsLinkReturn();
    const beneath = fromLink ? returnedFrom ?? "" : effectiveHash();
    setSettingsBeneathHash(beneath);
    // Only a page that loaded straight onto a settings link has no entry beneath to go back to.
    backOnClose.current = !fromLink || returnedFrom !== null;
    if (!fromLink) { history.pushState(history.state, "", `${location.pathname}${location.search}#settings`); syncTrackedUrl(); }
    // Closing goes Back and keeps this entry's settings hash, so Forward reopens the same page.
    // Without an entry beneath (loaded on a link), close in place by restoring the hash.
    return () => { if (!backOnClose.current && settingsPageFromHash() !== null) replaceHash(beneath); };
  }, [open]);
  // The server enforces every page; the nav only hides pages the session cannot use.
  const managesOrg = !!session.organizations.find(o => o.id === orgId)?.canManageOrganization;
  const projects = session.projects.filter(p => p.orgId === orgId && !p.archived);
  const hasProject = projects.length > 0;
  // A link can name a project this session cannot see: it opens Appearance, and the next project page opens the first project.
  const unknownProject = !!settingsProjectId && !projects.some(project => project.id === settingsProjectId);
  const activeProjectId = unknownProject ? projects[0]?.id ?? "" : settingsProjectId || projects[0]?.id || "";
  const canManageAccess = !!projects.find(project => project.id === activeProjectId)?.canManageAccess;
  const canOpenSource = canOpenProjectSource(session, activeProjectId);
  const orgPages = orgId && managesOrg ? organizationPages : [];
  // Every project member reads Dependencies (a Delivery tab) and Telemetry; their actions check project permissions. Source also shows for a member who manages the project's repositories.
  const allowed = (id: SettingsPage) => !!orgId && hasProject && ((id === "access" || id === "knowledge") ? canManageAccess : id === "source" ? canOpenSource : managesOrg || id === "dependencies" || id === "telemetry");
  const deliveryTabs = deliverySections.filter(section => allowed(section.value));
  const projPages = projectPages.filter(p => p.id === "delivery" ? deliveryTabs.length > 0 : allowed(p.id));
  const instPages = instancePages.filter(p => ["web-search", "updates", "secrets", "networks", "build-providers", "instance-source"].includes(p.id) ? session.canManageInstance : true);
  // The nav's Delivery item stands for its tabs; the pages themselves are the tabs this member can use.
  const visible = [...[...personalPages, ...orgPages, ...projPages, ...instPages].map(item => item.id).filter(id => id !== "delivery"), ...deliveryTabs.map(section => section.value)];
  // A Delivery link for a member who reads only Dependencies opens Dependencies.
  const wanted: SettingsPage = selected === "delivery" && !allowed("delivery") ? deliveryTabs[0]?.value ?? selected : selected;
  const selectedProjectPage = isProjectPage(wanted);
  const legacyInference = wanted === "providers" || wanted === "models";
  const page: SettingsPage = (visible.includes(wanted) || legacyInference) && (!selectedProjectPage || !unknownProject) ? wanted : "appearance";
  const navPage = legacyInference ? "personal-inference" : page === "dependencies" ? "delivery" : page;
  const onProjectPage = isProjectPage(page);
  const destination = onProjectPage ? `projects/${encodeURIComponent(activeProjectId)}/${page}` : page;
  useEffect(() => {
    if (!open) return;
    // A link's own query (`?control=`, `?tab=`) stays while its page is open; a page change keeps only the Inference tab.
    const target = `#settings/${destination}`;
    const tabQuery = (page === "instance-inference" || page === "personal-inference") && tab ? `?tab=${tab}` : "";
    if (location.hash.split("?")[0] !== target) replaceHash(`${target}${tabQuery}`);
  }, [open, destination]);
  // Delivery opens on its first tab this member can use.
  const landing = (id: SettingsPage) => id === "delivery" ? deliveryTabs[0]?.value ?? id : id;
  const openPage = (id: SettingsPage) => { if (unknownProject) setSettingsProjectId(activeProjectId); setTab(null); setPage(landing(id)); };
  // Changing project from outside its settings opens Source when it is available.
  const chooseProject = (id: string) => {
    setSettingsProjectId(id);
    if (!onProjectPage || ((page === "access" || page === "knowledge") && !projects.find(project => project.id === id)?.canManageAccess)) {
      setPage(landing(projPages.find(item => item.id === "source")?.id ?? projPages.find(item => item.id !== "access" && item.id !== "knowledge")?.id ?? "appearance"));
    }
  };
  const prefetchPage = (id: SettingsPage) => {
    void TAB_LOADERS[id]?.().catch(() => {});
    if (!orgId) return;
    if (isOrganizationPage(id) && id !== "access") {
      const base = `/api/v1/admin/organizations/${encodeURIComponent(orgId)}`;
      void queryClient.prefetchQuery({
        queryKey: settingsQueryKey(orgId, "", session.user.id, "organization"),
        queryFn: async ({ signal }) => ({ kind: "organization" as const, data: await request(base, { signal }) }),
      });
    } else if (id === "variables" && activeProjectId) {
      void queryClient.prefetchQuery({
        queryKey: settingsQueryKey(orgId, activeProjectId, session.user.id, "variables"),
        queryFn: ({ signal }) => loadVariables(orgId, activeProjectId, signal),
      });
    }
  };
  const deliveryNav = <SectionLinks ariaLabel="Delivery sections" items={deliveryTabs} value={page} onChange={openPage} />;
  const projectPicker = (variant?: "field") => <ProjectPicker projects={projects} value={activeProjectId} onChange={chooseProject} variant={variant} />;
  const navItem = ({ id, label, icon: Icon }: SettingsNavItem) => <Button key={id} variant="ghost" aria-current={navPage === id ? "page" : undefined}
    onPointerEnter={() => prefetchNav.schedule(`settings:${id}`, () => prefetchPage(id))}
    onPointerLeave={() => prefetchNav.cancel(`settings:${id}`)}
    onFocus={() => prefetchNav.schedule(`settings:${id}`, () => prefetchPage(id))}
    onBlur={() => prefetchNav.cancel(`settings:${id}`)}
    onClick={() => { prefetchNav.cancel(`settings:${id}`); openPage(id); }}
    className="w-full min-w-0 justify-start gap-2 px-2 font-normal text-muted-foreground hover:bg-hover-solid hover:text-foreground aria-[current=page]:bg-secondary aria-[current=page]:font-medium aria-[current=page]:text-foreground aria-[current=page]:hover:bg-hover-secondary aria-[current=page]:focus-visible:bg-hover-secondary [&_svg]:opacity-80 aria-[current=page]:[&_svg]:opacity-100">
    <Icon aria-hidden="true" /><span className="min-w-0 truncate" title={label}>{label}</span></Button>;
  // Each group is a region named by its heading; Instance keeps its longer name, which tests and assistive tech already use.
  const navGroup = (label: string, items: SettingsNavItem[], picker?: ReactNode) => <section aria-labelledby={label === "Instance" ? undefined : `settings-nav-${label.toLowerCase()}`}
    aria-label={label === "Instance" ? "Instance settings" : undefined} className="settings-navigation-group grid gap-0.5">
    <h3 id={`settings-nav-${label.toLowerCase()}`} className="m-0 mb-2 px-2 text-label font-medium tracking-wider text-muted-foreground uppercase">{label}</h3>
    {picker && <div className="mb-1 [&_button]:ps-2">{picker}</div>}
    {items.map(item => navItem(item))}
  </section>;

  // Esc that a control inside already handled (an inline edit, an open row panel) does not close Settings.
  return <Dialog open={open} onOpenChange={(next, details) => {
    if (!next && details.reason === "escape-key" && details.event.defaultPrevented) { details.cancel(); return; }
    // Closing in the UI drops the entry pushed on open, so Forward cannot reopen a stale panel.
    if (!next && backOnClose.current) history.back();
    onOpenChange(next);
  }}>
    {/* Focus starts on the page itself, not on the first nav row, so no row looks selected but the current one. */}
    <DialogContent showCloseButton={false} aria-describedby={undefined} initialFocus={content}
      className="settings-panel inset-3 top-3 left-3 grid w-auto max-w-none translate-x-0 translate-y-0 grid-cols-1 grid-rows-[auto_minmax(0,1fr)] gap-0 overflow-hidden rounded-panel border bg-surface-control p-0 text-foreground ring-0 sm:inset-12 sm:max-w-none sm:grid-cols-[13rem_minmax(0,1fr)] sm:grid-rows-1">
      <aside className="min-h-0 overflow-y-auto bg-surface-page p-4 sm:px-4 sm:py-6">
        <DialogTitle className="mb-4 flex min-h-(--height-control) items-center px-2 pe-12 sm:items-start font-heading sm:pe-2 text-heading font-semibold sm:mb-6">Settings</DialogTitle>
        <nav aria-label="Settings pages" className="hidden gap-6 sm:grid">
          {navGroup("Personal", personalPages)}
          {instPages.length > 0 && navGroup("Instance", instPages)}
          {projPages.length > 0 && navGroup("Project", projPages, projectPicker())}
          {orgPages.length > 0 && navGroup("Organization", orgPages)}
        </nav>
        <div className="grid gap-2 sm:hidden">
          <PillPicker variant="field" ariaLabel="Settings page" value={navPage} onChange={value => openPage(value as SettingsPage)} options={[
            ...([["Personal", personalPages], ["Instance", instPages], ["Project", projPages], ["Organization", orgPages]] as const).flatMap(([group, items]) => items.map(item => ({ value: item.id, label: item.label, group }))),
          ]} />
          {onProjectPage && projectPicker("field")}
        </div>
      </aside>
      <div ref={content} tabIndex={-1} className="settings-content min-h-0 min-w-0 overflow-auto outline-none wrap-anywhere sm:pe-14" key={`${session.user.id}:${orgId}:${page}`}>
        <div className="mx-auto w-full max-w-4xl p-4 pt-(--settings-page-top) [--settings-page-top:var(--space-4)] sm:px-8 sm:pb-8 sm:[--settings-page-top:var(--space-6)]">
          <SettingsLayout>
            <Suspense fallback={<LoadingPulse label="Loading…" />}>
              {isOrganizationPage(page) && orgId && <OrganizationAdmin key={page === "access" ? activeProjectId : page} orgId={orgId} projectId={activeProjectId} page={page} />}
              {open && page === "web-search" && <WebSearchSettings />}
              {open && page === "updates" && <SystemUpdates />}
              {open && page === "secrets" && <AppSecretKeys />}
              {open && page === "alerts" && <Alerts onOpenAgents={() => setPage("agents")} />}
              {open && page === "profile" && <ProfileSettings />}
              {open && page === "security" && <AccountSecurity />}
              {open && page === "sign-in" && orgId && <SignInSettings orgId={orgId} />}
              {open && page === "usage" && orgId && <UsagePage orgId={orgId} />}
              {open && (page === "personal-inference" || legacyInference) && <InferenceSettings scope="personal" initialView={tab ?? (page === "models" ? "models" : "connections")} onViewChange={next => { setTab(next); replaceHash(`#settings/${destination}?tab=${next}`); }} onOpenInstance={() => openPage("instance-inference")} />}
              {open && page === "instance-inference" && <InferenceSettings scope="instance" initialView={tab ?? "connections"} onViewChange={next => { setTab(next); replaceHash(`#settings/${destination}?tab=${next}`); }} />}
              {open && page === "networks" && <Infrastructure key="networks" kind="networks" />}
              {open && page === "build-providers" && <Infrastructure key="builds" kind="builds" heading="Build" onOpenNetworks={() => setPage("networks")} />}
              {open && page === "agents" && <AgentConnections orgId={orgId} />}
              {open && page === "personal-source" && <PersonalSourceSettings />}
              {open && page === "instance-source" && <InstanceSourceSettings />}
              {open && page === "organization-source" && orgId && <OrganizationSourceSettings orgId={orgId} />}
              {open && page === "organization-agents" && orgId && <AgentProviderSettings orgId={orgId} projects={projects} />}
              {open && page === "source" && orgId && <SourceSettings orgId={orgId} projectId={activeProjectId} />}
              {open && page === "delivery" && orgId && <DeliverySettings orgId={orgId} projectId={activeProjectId} tabs={deliveryNav} />}
              {open && page === "build" && orgId && <ProjectBuildSettings orgId={orgId} projectId={activeProjectId} />}
              {open && page === "dependencies" && orgId && <DependencyPreparations key={activeProjectId} orgId={orgId} projectId={activeProjectId} tabs={deliveryNav} />}
              {open && page === "knowledge" && orgId && <KnowledgeSettings key={activeProjectId} orgId={orgId} projectId={activeProjectId} />}
              {open && page === "variables" && orgId && <ProjectVariables orgId={orgId} projectId={activeProjectId} />}
              {open && page === "telemetry" && orgId && <TelemetrySettings key={activeProjectId} orgId={orgId} projectId={activeProjectId} canManageAccess={canManageAccess} />}
              {page === "appearance" && <>
                <PanelContentHeader title="Appearance" />
                <SettingsSection>
                  <DividedList as="div" card>
                    <SettingsRow label="Mode" control={<PageTabs ariaLabel="Appearance mode" value={mode} onChange={value => {
                      let saved = false;
                      try { saved = setAppearance(value, window, document); } catch { /* reported below as not saved */ }
                      if (saved) toast.dismiss("settings:appearance"); else toast.error("Appearance changed, but could not be saved.", { id: "settings:appearance" });
                    }} items={[
                      { value: "system", label: <><Monitor size={16} />System</> },
                      { value: "light", label: <><Sun size={16} />Light</> },
                      { value: "dark", label: <><Moon size={16} />Dark</> },
                    ]} />} />
                  </DividedList>
                </SettingsSection>
              </>}
            </Suspense>
          </SettingsLayout>
          </div>
      </div>
      <DialogClose render={<Button variant="ghost" size="icon" className="absolute top-4 right-4 z-10 bg-surface-control hover:bg-hover-solid focus-visible:bg-hover-solid sm:top-6 sm:right-6" aria-label="Close settings" />}>
        <X aria-hidden="true" />
      </DialogClose>
    </DialogContent>
  </Dialog>;
}
