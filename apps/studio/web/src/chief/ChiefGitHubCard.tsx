import { useEffect, useRef, useState, type ReactNode } from "react";
import { CheckCircle2, ExternalLink, FolderGit2 } from "lucide-react";
import { request } from "../api";
import { useAuth } from "../auth/AuthBoundary";
import { authorizeInPopup } from "../authorization-window.mjs";
import { isAccessRefusal, userMessage } from "../api-errors.mjs";
import { Button } from "../components/ui/button";
import { Input } from "../components/ui/input";
import { RepositoryPicker, type PickedRepository } from "../components/RepositoryPicker";
import {
  connectGitHubInstallations, connectGitHubUrl, gitHubConnectionErrorMessage, linkGitHubAccount, loadGitHubAccount, loadGitHubProject, loadGitHubRepositoryBranches, selectProjectRepositories, takeChiefGitHubReturnError,
  type GitHubAccountData, type GitHubNextStep, type GitHubOrganizationData, type GitHubProjectRepository,
} from "../github";
import { sendOnboardingEvent } from "../onboarding-beacon";
import { PRODUCT_NAME } from "../product-name.mjs";
import type { NewGitHubRepository } from "../agent-events";
import { runAction } from "../run-action";

/** What the viewer can do: choose the project's repositories (`project`), or only link their own account (`member`). */
type View = { kind: "project"; data: GitHubOrganizationData } | { kind: "member"; account: GitHubAccountData };

const waitingForGitHub = (step: GitHubNextStep | null | undefined, now: number) =>
  step?.action === "wait_for_device_approval" && (!step.codeExpiresAt || Date.parse(step.codeExpiresAt) > now);

/** GitHub's new-repository page for an account, with the name the person gave filled in. */
function newRepositoryUrl(url: string, name?: string) {
  if (!name) return url;
  const page = new URL(url);
  page.searchParams.set("name", name);
  return page.toString();
}

/** One short line per repository that gets no GitHub access, in the Source settings' words. */
function waitingLine(repository: GitHubProjectRepository) {
  switch (repository.waiting) {
    case "installation_gone": return `GitHub no longer has the app installed for ${repository.fullName}. Install it again.`;
    case "installation_not_connected": return `No member reaches the GitHub installation of ${repository.fullName}. A member who can push to it connects their GitHub account.`;
    case "binder_gone": return `The member who added ${repository.fullName} is no longer in ${PRODUCT_NAME}. Select it again to bind it to yourself.`;
    case "binder_not_linked": return `The member who added ${repository.fullName} must connect their GitHub account.`;
    case "binder_must_reconnect": return `The member who added ${repository.fullName} must reconnect their GitHub account once.`;
    default: return null;
  }
}

/**
 * The GitHub step Chief points to, done in the chat: install and connect the GitHub app, link the
 * viewer's own account, and choose the project's repositories. It reads and saves through the same
 * endpoints as Source settings, as the person viewing it, and refreshes when the page gets focus
 * back, as when an authorization popup closes, and when Chief's turn returns another Source
 * result (`revision`). With `newRepository` (the person named one to Chief), GitHub's
 * new-repository page opens with the name filled in, and the repository is ready to save once
 * GitHub shares it with the app.
 */
export function ChiefGitHubCard({
  orgId,
  projectId,
  provider,
  sourceReady,
  ourGitCreationAvailable,
  openPicker,
  newRepository: named,
  revision,
  onSaved,
  onSelectionSaved,
}: {
  orgId: string;
  projectId: string;
  provider?: string;
  sourceReady?: boolean;
  ourGitCreationAvailable?: boolean;
  openPicker?: boolean;
  newRepository?: NewGitHubRepository;
  revision?: number;
  onSaved?: (savedRepos: string[]) => void;
  /** Called once a Save is confirmed, while the card shows what was saved and its next step. */
  onSelectionSaved?: (savedRepos: string[]) => void;
}) {
  const { session } = useAuth();
  const canConnect = !!session.organizations.find(org => org.id === orgId)?.canManageOrganization;
  const [view, setView] = useState<View | null>(null);
  const [loadError, setLoadError] = useState("");
  const [refreshing, setRefreshing] = useState(false);
  // `null`: follow `openPicker` default; `true`/`false`: explicitly opened/dismissed by the viewer.
  const [picking, setPicking] = useState<boolean | null>(null);
  const [creatingOurGit, setCreatingOurGit] = useState(false);
  const [repoName, setRepoName] = useNamedRepository(named?.name);
  const [baseBranch, setBaseBranch] = useState("main");
  const createOpId = useRef<string | null>(null);
  const [createdRepo, setCreatedRepo] = useState<{ name: string; branch: string } | null>(null);
  const [continuedCreatedRepo, setContinuedCreatedRepo] = useState(false);
  const [savedRepos, setSavedRepos] = useState<string[]>([]);
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState("");
  const [error, setError] = useState("");
  const mounted = useRef(true);
  const pending = useRef(false);
  const pendingNewRepo = useRef(false);
  const wantFresh = useRef(false);
  const loading = useRef<AbortController | null>(null);
  // The read in flight, and whether it re-reads GitHub. Focus, visibility and the popup's return
  // all ask at once: one read answers them, and only a fresh ask replaces a cached one.
  const reading = useRef<{ fresh: boolean; done: Promise<View | undefined> } | null>(null);
  // What Save chose, shown at once while the server confirms it.
  const [saving, setSaving] = useState<{ fullName: string; branch: string }[] | null>(null);

  useEffect(() => {
    const returnedError = takeChiefGitHubReturnError();
    if (returnedError) setError(returnedError);
  }, []);

  function refresh(options?: { fresh?: boolean }): Promise<View | undefined> {
    const fresh = Boolean(options?.fresh || wantFresh.current);
    const inFlight = reading.current;
    if (inFlight && (inFlight.fresh || !fresh)) return inFlight.done;
    const done = read(fresh).finally(() => { if (reading.current?.done === done) reading.current = null; });
    reading.current = { fresh, done };
    return done;
  }

  async function read(fresh: boolean): Promise<View | undefined> {
    loading.current?.abort();
    const controller = new AbortController();
    loading.current = controller;
    const { signal } = controller;
    if (mounted.current) setRefreshing(true);
    try {
      const next: View = await loadGitHubProject(orgId, projectId, signal, { refresh: fresh }).then(
        data => ({ kind: "project" as const, data }),
        async failure => {
          if (!isAccessRefusal(failure)) throw failure;
          return { kind: "member" as const, account: await loadGitHubAccount(signal) };
        },
      );
      if (!mounted.current || signal.aborted) return;
      if (fresh) wantFresh.current = false;
      setView(next);
      setLoadError("");
      return next;
    } catch (failure) {
      if (mounted.current && !signal.aborted) setLoadError(userMessage(failure));
    } finally {
      if (mounted.current && loading.current === controller) setRefreshing(false);
    }
  }

  useEffect(() => {
    if (openPicker) setPicking(null);
  }, [openPicker, revision]);

  useEffect(() => {
    mounted.current = true;
    if (provider === "our_git") return;
    void refresh();
    const onFocus = () => {
      if (document.visibilityState === "visible" && !pending.current) {
        if (pendingNewRepo.current) {
          pendingNewRepo.current = false;
          wantFresh.current = true;
          setPicking(true);
        }
        void refresh();
      }
    };
    window.addEventListener("focus", onFocus);
    document.addEventListener("visibilitychange", onFocus);
    return () => {
      mounted.current = false;
      loading.current?.abort();
      reading.current = null;
      window.removeEventListener("focus", onFocus);
      document.removeEventListener("visibilitychange", onFocus);
    };
  // A new `revision` (another Source result in the turn) reads again in place, keeping the card mounted.
  }, [orgId, projectId, provider, revision]);

  async function act(operation: () => Promise<string | void>, toastId: string) {
    if (pending.current) return;
    pending.current = true;
    setBusy(true); setError(""); setNotice(""); setSavedRepos([]);
    let said: string | void = "";
    try {
      const outcome = await runAction(async () => { said = await operation(); }, { toastId, onFormError: text => { if (mounted.current) setError(text); } });
      if (outcome === "ok" && mounted.current && said) setNotice(said);
    } finally {
      pending.current = false;
      if (mounted.current) setBusy(false);
    }
  }

  /** OAuth flows open in the authorization popup: its Studio landing reports success or an error code over BroadcastChannel and closes. */
  function authorize(
    url: string | Promise<string>,
    toastId: string,
    onDone: (result?: { type: "done" } | { type: "error"; code: string; scope?: string }) => void = result => { void refresh(result?.type === "done" ? { fresh: true } : undefined); },
    options?: { closeOnReturn?: boolean },
  ) {
    wantFresh.current = true;
    const flow = authorizeInPopup(url, result => {
      if (result?.type === "error") {
        if (mounted.current) setError(gitHubConnectionErrorMessage(result.code, result.scope === "organization"));
        void refresh({ fresh: true });
        return;
      }
      onDone(result);
    }, window, options);
    void act(async () => { await flow; }, toastId);
  }
  // GitHub's install and Configure pages: GitHub sends the person back only from an install, or from
  // Configure after Save with "Redirect on update" on. Coming back here closes the window either way.
  const installPage = { closeOnReturn: true };
  // One action for both cases: GitHub authorization connects an app that is already installed,
  // and otherwise continues to GitHub's install page in the same popup.
  const connectGitHub = () => {
    sendOnboardingEvent("github_setup_started", { orgId, projectId });
    const connected = view?.kind === "project" ? view.data.installations.length : 0;
    authorize(connectGitHubInstallations(orgId).then(r => connectGitHubUrl(r, connected)), "chief-github:connect", () => { void refresh({ fresh: true }); }, installPage);
  };
  // Refreshes access to the installations the member already reaches: authorization only, no install page.
  const reconnectInstallations = () => authorize(connectGitHubInstallations(orgId).then(r => r.redirectUrl), "chief-github:connect");
  const manageRepositories = () => {
    sendOnboardingEvent("github_setup_started", { orgId, projectId });
    const fallbackInstallUrl = view?.kind === "project" ? view.data.installUrl : null;
    authorize(
      connectGitHubInstallations(orgId).then(r => r.connectUrl ?? r.installUrl ?? fallbackInstallUrl ?? r.redirectUrl),
      "chief-github:connect",
      () => { void refresh({ fresh: true }); },
      installPage,
    );
  };
  const linkAccount = () => authorize(linkGitHubAccount().then(r => r.redirectUrl), "chief-github:account");

  async function createOurGitRepository() {
    const name = repoName.trim();
    const branch = baseBranch.trim() || "main";
    const base = `/api/v1/admin/organizations/${orgId}/projects/${projectId}/source`;
    const operationId = (createOpId.current ??= crypto.randomUUID());
    const created = await request<{ repositoryId: string }>(`${base}/our-git/create`, {
      method: "POST",
      body: JSON.stringify({ operationId, name, baseBranch: branch }),
    });
    await request(`${base}/our-git/selection`, {
      method: "PUT",
      body: JSON.stringify({ repositoryId: created.repositoryId }),
    });
    if (mounted.current) {
      setCreatedRepo({ name, branch });
      onSelectionSaved?.([name]);
      setContinuedCreatedRepo(false);
      setCreatingOurGit(false);
      createOpId.current = null;
    }
    return "Built-in Git repository created and connected.";
  }

  if (createdRepo) {
    return <Card title="Built-in Git" description={`${createdRepo.name} · ${createdRepo.branch}`} status={<Connected />}>
      {!continuedCreatedRepo && onSaved && <Section className="flex flex-wrap items-center justify-between gap-2">
        <p role="status" className="m-0 text-xs text-muted-foreground">Built-in Git repository created and connected.</p>
        <Button type="button" size="sm" disabled={busy} onClick={() => { setContinuedCreatedRepo(true); onSaved([createdRepo.name]); }}>Continue with Chief</Button>
      </Section>}
    </Card>;
  }
  if (provider === "our_git") {
    if (sourceReady === false) {
      return <Card title="Built-in Git" description="This project’s Built-in Git repository is currently unavailable." status={<span className="shrink-0 text-xs font-medium text-destructive">Unavailable</span>} />;
    }
    return <Card title="Built-in Git" description={`This project keeps its code in ${PRODUCT_NAME}.`} status={<Connected />} />;
  }
  const feedback = (loadError || error || notice) && <Section>
    {loadError && <p role="alert" className="m-0 text-xs text-destructive">{loadError}</p>}
    {error && <p role="alert" className="m-0 text-xs text-destructive">{error}</p>}
    {notice && <div className="flex flex-wrap items-center justify-between gap-2">
      <p role="status" className="m-0 text-xs text-muted-foreground">{notice}</p>
      {savedRepos.length > 0 && onSaved && <Button type="button" size="sm" disabled={busy} onClick={() => {
        const repos = savedRepos;
        setSavedRepos([]);
        onSaved(repos);
      }}>Continue with Chief</Button>}
    </div>}
  </Section>;
  const builtInGitSection = ourGitCreationAvailable && view?.kind !== "member" && (
    creatingOurGit ? <Section>
      <form className="grid gap-2.5" onSubmit={event => { event.preventDefault(); void act(createOurGitRepository, "chief-source:our-git-create"); }}>
        <div className="grid gap-2 sm:grid-cols-2">
          <label className="grid gap-1 text-xs font-medium text-foreground">
            <span>Repository name</span>
            <Input required placeholder="my-project" maxLength={64} pattern="[a-zA-Z0-9][a-zA-Z0-9_\-]*" value={repoName} onChange={event => { setRepoName(event.target.value); createOpId.current = null; }} disabled={busy} />
          </label>
          <label className="grid gap-1 text-xs font-medium text-foreground">
            <span>Base branch</span>
            <Input required value={baseBranch} onChange={event => { setBaseBranch(event.target.value); createOpId.current = null; }} disabled={busy} />
          </label>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          <Button type="submit" size="sm" disabled={busy}>{busy ? "Creating…" : "Create and use repository"}</Button>
          <Button type="button" size="sm" variant="ghost" disabled={busy} onClick={() => { setCreatingOurGit(false); setError(""); }}>Cancel</Button>
        </div>
      </form>
    </Section> : <Section className="flex flex-wrap items-center justify-between gap-2">
      <div className="min-w-0">
        <p className="m-0 text-xs font-medium text-foreground">Or use Built-in Git</p>
        <p className="m-0 text-xs text-muted-foreground">Host code in {PRODUCT_NAME} with no GitHub account required.</p>
      </div>
      <Button type="button" size="sm" variant="outline" disabled={busy} onClick={() => { setError(""); setCreatingOurGit(true); }}>Create repository</Button>
    </Section>
  );
  if (!view) {
    return <Card title={loadError ? "Source status unavailable" : "Checking Source…"} busy={!loadError || refreshing}
      description={loadError && <span role="alert" className="text-destructive">{loadError}</span>}
      status={loadError && <Button type="button" size="sm" variant="secondary" disabled={refreshing || busy} onClick={() => void refresh()}>Try again</Button>}>
      {loadError && builtInGitSection}
      {loadError && error && <Section><p role="alert" className="m-0 text-xs text-destructive">{error}</p></Section>}
    </Card>;
  }
  const configured = view.kind === "project" ? view.data.configured : view.account.configured;
  if (!configured) {
    const unusable = view.kind === "project" ? view.data.unusable : view.account.unusable;
    const retryable = Boolean(unusable && /try again/i.test(unusable));
    const retryButton = retryable ? <Button type="button" size="sm" variant="secondary" disabled={busy || refreshing} onClick={() => void refresh()}>Try again</Button> : undefined;
    if (builtInGitSection) {
      return <Card busy={busy || refreshing} title="Built-in Git or GitHub" description={unusable ?? `GitHub is not set up on this ${PRODUCT_NAME} installation yet. You can create a Built-in Git repository here.`} status={retryButton}>
        {builtInGitSection}
        {feedback}
      </Card>;
    }
    return <Card busy={busy || refreshing} title={retryable ? "GitHub is unavailable" : "GitHub is not set up"} description={unusable ?? `An administrator of this ${PRODUCT_NAME} installation sets up the GitHub app.`} status={retryButton} />;
  }

  if (view.kind === "member") {
    const account = view.account.account;
    const login = account?.login;
    const needsReconnect = Boolean(account?.relinkToMint || account?.relinkToList);
    const memberDescription = account?.relinkToMint
      ? "Reconnect your GitHub account once. Until you do, repositories you added get no GitHub access."
      : account?.relinkToList
        ? "Reconnect your GitHub account once to list the repositories you can choose."
        : "A member who manages this project’s repositories chooses them.";
    return <Card busy={busy} title={login ? `GitHub account ${login}` : "Connect your GitHub account"}
      description={memberDescription}
      status={needsReconnect
        ? <Button type="button" size="sm" disabled={busy} onClick={linkAccount}>Reconnect</Button>
        : login
          ? <Connected />
          : <Button type="button" size="sm" disabled={busy} onClick={linkAccount}>Connect</Button>}>
      {feedback}
    </Card>;
  }

  const data = view.data;
  const now = Date.now();
  const current = data.projectRepositories.filter(r => r.projectId === projectId);
  const choices = [
    ...data.repositories.map(r => ({ installationId: r.installationId, id: r.id, fullName: r.fullName, defaultBranch: r.defaultBranch, locked: undefined as string | undefined })),
    ...current.filter(r => !data.repositories.some(item => item.id === r.id))
      .map(r => ({ installationId: r.installationId, id: r.id, fullName: r.fullName, defaultBranch: r.baseBranch ?? r.defaultBranch, locked: `chosen by ${r.binder ?? "a former member"}` })),
  ];
  const owner = (key: string) => choices.find(r => String(r.id) === key)?.installationId;
  const approvals = data.githubWaitingAuthorizations?.filter(item => item.organizationId === orgId && waitingForGitHub(item.githubNextStep, now)) ?? [];
  const needsInstallation = data.installations.length === 0 || current.some(r => r.waiting === "installation_not_connected" || r.waiting === "installation_gone");
  const canPick = choices.length > 0;
  // A chosen repository that gets no GitHub access is not connected: the person sees why and can choose again.
  const ready = !needsInstallation && !data.linkToListRepositories && current.length > 0 && !current.some(r => r.waiting);
  // The repository the person named to Chief, once GitHub shares it with the app: chosen in the picker, ready to save.
  // Only from the account of the repositories already chosen: a project's repositories come from one account.
  const fresh = named?.name ? choices.find(r => !current.some(item => item.id === r.id)
    && current.every(item => item.installationId === r.installationId)
    && r.fullName.toLowerCase() === `${named.owner ?? r.fullName.split("/")[0]}/${named.name}`.toLowerCase()) : undefined;
  const openPickerActive = picking ?? Boolean(openPicker);
  const picker = !saving && ((openPickerActive && canPick) || !!fresh || (!ready && !needsInstallation && !data.linkToListRepositories && canPick));
  const waitingWarnings = current.filter(r => !waitingForGitHub(r.nextStep, now)).flatMap(r => waitingLine(r) ?? []);
  // Nothing shared yet: GitHub's install page also shares more repositories with an installed app.
  const noneShared = !needsInstallation && !data.linkToListRepositories && !data.repositoriesUnavailable && !choices.length;
  // Another account's install and connect, offered from the picker while no other GitHub step is on screen.
  const canAdd = !needsInstallation && !approvals.length;
  const accounts = data.installations.filter((item, index, all) => item.newRepositoryUrl && all.findIndex(other => other.account === item.account) === index);
  // The account the person named, when it is connected; otherwise the project's active installation when repos are already connected; otherwise every connected account.
  const owned = accounts.filter(item => item.account.toLowerCase() === named?.owner?.toLowerCase());
  const activeInstallationIds = new Set(current.map(r => r.installationId));
  const activeAccounts = current.length > 0 && !named?.owner
    ? accounts.filter(item => activeInstallationIds.has(item.id))
    : [];
  const newRepositoryAccounts = owned.length ? owned : activeAccounts.length ? activeAccounts : accounts;
  const needsMemberRelink = current.some(r => r.waiting === "binder_must_reconnect" || r.waiting === "binder_not_linked");
  const reconnectAction = canConnect && !needsMemberRelink ? reconnectInstallations : linkAccount;

  async function save(chosen: PickedRepository[]) {
    const installationId = chosen.length ? owner(chosen[0].key) : undefined;
    const repositories = chosen.map(({ key, branch }) => {
      const repository = choices.find(r => String(r.id) === key);
      if (!repository || installationId === undefined) throw new Error("Reload the repository list before saving.");
      return { installationId, repositoryId: repository.id, baseBranch: branch };
    });
    // Shown as connected at once; the server's answer confirms it or puts the picker back.
    setSaving(chosen.map(({ key, branch }) => {
      const repository = choices.find(r => String(r.id) === key)!;
      return { fullName: repository.fullName, branch: branch || repository.defaultBranch };
    }));
    setPicking(false);
    let saved: Awaited<ReturnType<typeof selectProjectRepositories>>;
    try {
      saved = await selectProjectRepositories(orgId, projectId, repositories);
    } catch (failure) {
      if (mounted.current) { setSaving(null); setPicking(true); }
      throw failure;
    }
    if (mounted.current) setSavedRepos(saved.repositories);
    if (saved.repositories.length) onSelectionSaved?.(saved.repositories);
    // The saved choice is on screen; the read that shows the server's state follows without holding it.
    void refresh().finally(() => { if (mounted.current) setSaving(null); });
    return saved.repositories.length ? `Saved ${saved.repositories.join(", ")}.` : "No repositories selected.";
  }

  const title = saving ? "GitHub connected"
    : needsInstallation ? "Connect GitHub"
    : data.linkToListRepositories ? "Connect your GitHub account"
    : ready ? "GitHub connected"
    : "Select repositories";
  const description = saving ? saving.map(r => `${r.fullName} · ${r.branch}`).join(", ")
    : needsInstallation ? (canConnect
    ? `Install and authorize the ${PRODUCT_NAME} GitHub App to share repositories.`
    : `Install the ${PRODUCT_NAME} GitHub App to share repositories.`)
    : data.linkToListRepositories ? "Connect your own GitHub account to list the repositories you can push to."
    : ready ? current.map(r => `${r.fullName} · ${r.baseBranch ?? r.defaultBranch}`).join(", ")
    : noneShared ? "No repositories are shared with the GitHub app yet. Share some on GitHub, or install the app on another account."
    : null;
  const status = saving
    ? busy ? <span role="status" className="text-xs text-muted-foreground">Saving…</span> : <Connected />
    : ready
    ? <><Connected />{!picker && canPick && <Button type="button" size="sm" variant="ghost" disabled={busy} onClick={() => { setError(""); setNotice(""); setSavedRepos([]); setPicking(true); }}>Change</Button>}</>
    // Connect GitHub also links the member's account, so it is the one action until the app is installed.
    // With nothing shared yet, the same header action opens GitHub's page to share repositories.
    : needsInstallation && canConnect && !approvals.length ? <Button type="button" size="sm" disabled={busy} onClick={connectGitHub}>Connect</Button>
    : noneShared && canConnect && !approvals.length ? <Button type="button" size="sm" disabled={busy} onClick={manageRepositories}>Connect</Button>
    : data.linkToListRepositories ? <Button type="button" size="sm" disabled={busy} onClick={linkAccount}>Connect</Button>
    : undefined;

  const installActions = <Section className="grid gap-2">
    <div className="flex flex-wrap items-center gap-2">
      {data.installUrl && <Button type="button" size="sm" variant="outline" nativeButton={false} role="link" disabled={busy}
        onClick={() => { wantFresh.current = true; sendOnboardingEvent("github_setup_started", { orgId, projectId }); }}
        render={<a href={data.installUrl} target="_blank" rel="noopener noreferrer" />}>Install on GitHub<ExternalLink aria-hidden /></Button>}
      <span className="text-xs text-muted-foreground">An organization admin connects GitHub installations.</span>
    </div>
  </Section>;

  const pickerFooterStart = <>
    {canAdd && (canConnect
      ? <Button type="button" variant="link" size="sm" className="h-auto p-0 text-xs text-muted-foreground hover:text-foreground hover:no-underline" disabled={busy} onClick={manageRepositories}>+ Add repos</Button>
      : data.installUrl && <a href={data.installUrl} target="_blank" rel="noopener noreferrer"
          onClick={() => { wantFresh.current = true; sendOnboardingEvent("github_setup_started", { orgId, projectId }); }}
          className="inline-flex items-center gap-1 text-xs font-medium text-muted-foreground transition-colors hover:text-foreground">+ Add repos<ExternalLink className="size-3" aria-hidden /></a>)}
    {!named && newRepositoryAccounts.length === 1 && <a href={newRepositoryUrl(newRepositoryAccounts[0].newRepositoryUrl!)} target="_blank" rel="noopener noreferrer"
      onClick={() => { pendingNewRepo.current = true; }}
      className="inline-flex items-center gap-1 text-xs font-medium text-muted-foreground transition-colors hover:text-foreground">New repo<ExternalLink className="size-3" aria-hidden /></a>}
    {!named && newRepositoryAccounts.length > 1 && newRepositoryAccounts.map(item => <a key={item.id} href={newRepositoryUrl(item.newRepositoryUrl!)} target="_blank" rel="noopener noreferrer"
      onClick={() => { pendingNewRepo.current = true; }}
      className="inline-flex items-center gap-1 text-xs font-medium text-muted-foreground transition-colors hover:text-foreground">New on {item.account}<ExternalLink className="size-3" aria-hidden /></a>)}
    {!(needsInstallation && !approvals.length) && <Button type="button" variant="link" size="sm" className="h-auto p-0 text-xs text-muted-foreground hover:text-foreground hover:no-underline" disabled={busy || refreshing} onClick={() => void refresh({ fresh: true })}>{refreshing ? "Refreshing…" : "Refresh"}</Button>}
    {!(needsInstallation && !approvals.length) && <Button type="button" variant="link" size="sm" className="h-auto p-0 text-xs text-muted-foreground hover:text-foreground hover:no-underline" disabled={busy} onClick={reconnectAction}>Reconnect</Button>}
  </>;

  return <Card busy={busy || refreshing} title={title} description={description} status={status}>
    {approvals.map(item => <Section key={item.organizationId}><p role="status" className="m-0 text-xs">{item.githubNextStepAdvice}</p></Section>)}
    {(needsInstallation || noneShared) && !canConnect && !approvals.length && installActions}
    {(data.repositoriesUnavailable || waitingWarnings.length > 0) && <Section className="grid gap-1.5">
      {data.repositoriesUnavailable && <div className="flex flex-wrap items-center justify-between gap-2">
        <p role="alert" className="m-0 text-xs text-destructive">Some installations’ repositories couldn’t be loaded from GitHub.</p>
        <Button type="button" size="sm" variant="secondary" disabled={busy || refreshing} onClick={() => void refresh()}>Try again</Button>
      </div>}
      {waitingWarnings.map(line => <p key={line} role="alert" className="m-0 text-xs text-destructive">{line}</p>)}
    </Section>}
    {!saving && named && !fresh && !needsInstallation && newRepositoryAccounts.length > 0 && <Section className="grid gap-2">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="min-w-0 flex-1">
          <p className="m-0 text-xs font-medium text-foreground">
            {named.name ? <>Create <code className="rounded bg-muted px-1 py-0.5 font-mono text-xs">{named.name}</code> on GitHub</> : "Create a new repository on GitHub"}
          </p>
          <p className="m-0 text-xs text-muted-foreground">Create it on GitHub, then choose it here. {PRODUCT_NAME} adds a first commit to an empty repository.</p>
        </div>
        <div className="flex flex-wrap items-center gap-1.5">
          {newRepositoryAccounts.map(item => <Button key={item.id} type="button" size="sm" variant={picker ? "outline" : "default"} nativeButton={false} role="link"
            render={<a href={newRepositoryUrl(item.newRepositoryUrl!, named.name)} target="_blank" rel="noopener noreferrer" onClick={() => { pendingNewRepo.current = true; }} />}>
            {named.name ? `Create ${named.name} on ${item.account}` : `New repository on ${item.account}`}<ExternalLink aria-hidden /></Button>)}
        </div>
      </div>
      {!(picker && canPick) && canAdd && <div className="flex flex-wrap items-center gap-3 text-xs text-muted-foreground">
        {canConnect
          ? <Button type="button" variant="link" size="sm" className="h-auto p-0 text-xs text-muted-foreground hover:text-foreground hover:no-underline" disabled={busy} onClick={manageRepositories}>Don’t see it? Share with app</Button>
          : data.installUrl && <a href={data.installUrl} target="_blank" rel="noopener noreferrer"
              onClick={() => { wantFresh.current = true; sendOnboardingEvent("github_setup_started", { orgId, projectId }); }}
              className="inline-flex items-center gap-1 text-xs font-medium text-muted-foreground transition-colors hover:text-foreground">Don’t see it? Share with app<ExternalLink className="size-3" aria-hidden /></a>}
      </div>}
    </Section>}
    {picker && canPick && <RepositoryPicker embedded key={fresh ? fresh.id : "current"} legend="GitHub repositories for this project" busy={busy}
      repositories={choices.map(r => ({ key: String(r.id), fullName: r.fullName, defaultBranch: r.defaultBranch, locked: r.locked }))}
      initial={[...current.map(r => ({ key: String(r.id), branch: r.baseBranch ?? r.defaultBranch })), ...(fresh ? [{ key: String(fresh.id), branch: fresh.defaultBranch }] : [])]}
      compatible={(chosen, next) => owner(chosen) === owner(next)}
      loadBranches={key => {
        const repo = choices.find(r => String(r.id) === key);
        if (!repo) return Promise.resolve({ branches: [], empty: true });
        return loadGitHubRepositoryBranches(orgId, projectId, repo.installationId, repo.id);
      }}
      footerStart={pickerFooterStart}
      onSave={chosen => void act(() => save(chosen), "chief-github:select")}
      onCancel={current.length > 0 && ready && !fresh ? () => { setPicking(false); setError(""); } : undefined} />}
    {!saving && !ready && current.length === 0 && builtInGitSection}
    {feedback}
  </Card>;
}

function Connected() {
  return <span className="flex shrink-0 items-center gap-1.5 text-xs font-medium text-green-600 dark:text-green-500">
    <CheckCircle2 className="size-4" aria-hidden />Connected
  </span>;
}

/** A band under the card's heading. `className` replaces its default stacked layout. */
function Section({ className = "grid gap-1", children }: { className?: string; children: ReactNode }) {
  return <div className={`border-t border-border px-3.5 py-2.5 ${className}`}>{children}</div>;
}

/** The Built-in Git name field, filled with the repository the person named to Chief. The card stays
 * mounted through Chief's turn, so a later result that names one fills it in too. */
function useNamedRepository(named: string | undefined) {
  const [name, setName] = useState(named ?? "");
  const [seeded, setSeeded] = useState(named);
  if (named !== seeded) {
    setSeeded(named);
    if (named) setName(named);
  }
  return [name, setName] as const;
}

function Card({ title, description, status, busy = false, children }: { title: string; description?: ReactNode; status?: ReactNode; busy?: boolean; children?: ReactNode }) {
  return <section data-chief-github-card aria-label="Source" aria-busy={busy} className="mt-2 w-full overflow-hidden rounded-lg border border-border bg-card text-foreground">
    <div className="flex flex-wrap items-center gap-3 px-3.5 py-3">
      <FolderGit2 className="size-5 shrink-0 text-muted-foreground" aria-hidden />
      <div className="flex min-w-0 flex-1 flex-col gap-0.5">
        <span className="text-sm leading-snug font-medium">{title}</span>
        {description && <span className="text-xs leading-relaxed wrap-anywhere text-muted-foreground">{description}</span>}
      </div>
      {status && <div className="flex shrink-0 items-center gap-2">{status}</div>}
    </div>
    {children}
  </section>;
}
