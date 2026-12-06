import { useEffect, useRef, useState } from "react";
import { CheckCircle2, ChevronDown, ChevronRight, ExternalLink, FolderGit2, RefreshCw } from "lucide-react";
import { ApiError } from "../api";
import { authorizeInPopup } from "../authorization-window.mjs";
import { failedReadOutcome, userMessage } from "../api-errors.mjs";
import { Button, buttonVariants } from "../components/ui/button";
import { RepositoryPicker, type PickedRepository } from "../components/RepositoryPicker";
import {
  connectGitHubInstallations,
  linkGitHubAccount,
  loadGitHubAccount,
  loadGitHubProject,
  selectProjectRepositories,
  type GitHubAccountData,
  type GitHubNextStep,
  type GitHubOrganizationData,
} from "../github";
import { sendOnboardingEvent } from "../onboarding-beacon";
import { PRODUCT_NAME } from "../product-name.mjs";
import { runAction } from "../run-action";

function isWaitingForGitHub(step: GitHubNextStep | null | undefined, now: number) {
  return step?.action === "wait_for_device_approval" && (!step.codeExpiresAt || Date.parse(step.codeExpiresAt) > now);
}

type ReadOnlyFallback = {
  account: GitHubAccountData | null;
  provider?: string;
  githubConnected?: boolean;
  appConfigured?: boolean | null;
  installUrl?: string | null;
  canConnectInstallations?: boolean;
  repositories?: { fullName: string; baseBranch?: string }[];
  newRepository?: { account: string; installationId: number; createUrl: string }[];
};

function readInitial(output?: Record<string, unknown>): ReadOnlyFallback {
  if (!output) return { account: null };
  const repositories = Array.isArray(output.repositories)
    ? output.repositories.flatMap(item =>
        item && typeof item === "object" && typeof (item as { fullName?: unknown }).fullName === "string"
          ? [{ fullName: (item as { fullName: string }).fullName, baseBranch: typeof (item as { baseBranch?: unknown }).baseBranch === "string" ? (item as { baseBranch: string }).baseBranch : undefined }]
          : [],
      )
    : undefined;
  const newRepository = Array.isArray(output.newRepository)
    ? output.newRepository.flatMap(item =>
        item && typeof item === "object" && typeof (item as { account?: unknown }).account === "string" && typeof (item as { createUrl?: unknown }).createUrl === "string"
          ? [{
              account: (item as { account: string }).account,
              installationId: typeof (item as { installationId?: unknown }).installationId === "number" ? (item as { installationId: number }).installationId : 0,
              createUrl: (item as { createUrl: string }).createUrl,
            }]
          : [],
      )
    : undefined;
  return {
    account: null,
    provider: typeof output.provider === "string" ? output.provider : undefined,
    githubConnected: typeof output.githubConnected === "boolean" ? output.githubConnected : undefined,
    appConfigured: typeof output.appConfigured === "boolean" ? output.appConfigured : undefined,
    installUrl: typeof output.installUrl === "string" ? output.installUrl : undefined,
    canConnectInstallations: typeof output.canConnectInstallations === "boolean" ? output.canConnectInstallations : undefined,
    repositories,
    newRepository,
  };
}

function ConnectedIndicator({ label = "Connected" }: { label?: string }) {
  return (
    <span className="flex shrink-0 items-center gap-1.5 text-green-600 dark:text-green-500">
      <CheckCircle2 className="size-4 shrink-0" aria-hidden />
      <span className="text-xs leading-none font-medium">{label}</span>
    </span>
  );
}

const CARD_SHELL = "mt-2 w-full overflow-hidden rounded-lg border border-border bg-card text-foreground";
const ROW_BASE = "flex w-full items-center gap-3 px-3.5 py-3 text-left";
const ROW_INTERACTIVE = `${ROW_BASE} transition-colors hover:bg-muted/60 focus-visible:bg-muted/60 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring`;

/**
 * Inline GitHub connect and repository-selection card rendered directly inside a Web Chief
 * conversation (modeled on the native chat connect chip), so users complete GitHub setup
 * without ever leaving chat for Settings.
 */
export function ChiefGitHubCard({
  orgId,
  projectId,
  initialOutput,
}: {
  orgId: string;
  projectId: string;
  initialOutput?: Record<string, unknown>;
}) {
  const initial = readInitial(initialOutput);
  const [data, setData] = useState<GitHubOrganizationData | null>(null);
  const [fallback, setFallback] = useState<ReadOnlyFallback | null>(null);
  const [expanded, setExpanded] = useState(false);
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState("");
  const [error, setError] = useState("");
  const [loadError, setLoadError] = useState("");
  const mounted = useRef(true);
  const pending = useRef(false);
  const loading = useRef<AbortController | null>(null);

  const canConnect = initial.canConnectInstallations ?? true;

  async function refresh() {
    loading.current?.abort();
    const controller = new AbortController();
    loading.current = controller;
    try {
      const next = await loadGitHubProject(orgId, projectId, controller.signal);
      if (!mounted.current || controller.signal.aborted) return;
      setData(next);
      setFallback(null);
      setLoadError("");
    } catch (cause) {
      if (!mounted.current || controller.signal.aborted) return;
      if (cause instanceof ApiError && cause.status === 403) {
        try {
          const account = await loadGitHubAccount(controller.signal);
          if (!mounted.current || controller.signal.aborted) return;
          setData(null);
          setFallback({ ...readInitial(initialOutput), account });
          setLoadError("");
          return;
        } catch (accountError) {
          if (!mounted.current || controller.signal.aborted) return;
          setLoadError(userMessage(accountError));
          return;
        }
      }
      if (failedReadOutcome(cause, { shown: !!data || !!fallback, started: false }) !== "toast") {
        setLoadError(userMessage(cause));
      }
    }
  }

  useEffect(() => {
    mounted.current = true;
    void refresh();
    const onFocus = () => {
      if (document.visibilityState === "visible" && !pending.current) void refresh();
    };
    window.addEventListener("focus", onFocus);
    document.addEventListener("visibilitychange", onFocus);
    return () => {
      mounted.current = false;
      loading.current?.abort();
      window.removeEventListener("focus", onFocus);
      document.removeEventListener("visibilitychange", onFocus);
    };
  }, [orgId, projectId]);

  async function act(operation: () => Promise<string | void>, toastId?: string) {
    if (pending.current) return;
    pending.current = true;
    setBusy(true);
    setError("");
    setNotice("");
    let message: string | void = "";
    try {
      const outcome = await runAction(
        async () => {
          message = await operation();
        },
        {
          toastId,
          onFormError: text => {
            if (mounted.current) setError(text);
          },
        },
      );
      if (outcome === "ok" && mounted.current && message) setNotice(message);
    } finally {
      pending.current = false;
      if (mounted.current) setBusy(false);
    }
  }

  function connectInstallations() {
    sendOnboardingEvent("github_setup_started", { orgId, projectId });
    const flow = authorizeInPopup(
      connectGitHubInstallations(orgId).then(({ redirectUrl }) => redirectUrl),
      () => {
        void refresh();
      },
    );
    void act(async () => {
      await flow;
      return "GitHub installations connected.";
    }, "chief-github:connect-installations");
  }

  function connectPersonalAccount() {
    const flow = authorizeInPopup(
      linkGitHubAccount().then(({ redirectUrl }) => redirectUrl),
      () => {
        void refresh();
      },
    );
    void act(async () => {
      await flow;
      return "Your GitHub account is connected.";
    }, "chief-github:connect-account");
  }

  if (initial.provider === "our_git") {
    return (
      <section data-chief-github-card aria-label="Built-in Git" className={CARD_SHELL}>
        <div className={ROW_BASE}>
          <FolderGit2 className="size-5 shrink-0 text-muted-foreground" aria-hidden />
          <div className="flex min-w-0 flex-1 flex-col gap-0.5">
            <span className="text-sm leading-snug font-medium">Built-in Git connected</span>
            <span className="text-xs leading-relaxed text-muted-foreground">
              {initial.repositories?.length ? initial.repositories.map(r => r.fullName).join(", ") : `Code is hosted in ${PRODUCT_NAME} Built-in Git.`}
            </span>
          </div>
          <ConnectedIndicator />
        </div>
      </section>
    );
  }

  if (!data && !fallback) {
    return (
      <section data-chief-github-card aria-label="GitHub" className={CARD_SHELL} aria-busy={!loadError}>
        <div className={ROW_BASE}>
          <FolderGit2 className="size-5 shrink-0 text-muted-foreground" aria-hidden />
          <div className="flex min-w-0 flex-1 flex-col gap-0.5">
            <span className="text-sm leading-snug font-medium">
              {loadError ? "Could not load GitHub status" : "Checking GitHub connection…"}
            </span>
            {loadError && <span className="text-xs leading-relaxed text-destructive">{loadError}</span>}
          </div>
          {loadError && (
            <Button type="button" size="sm" variant="secondary" onClick={() => void refresh()}>
              Try again
            </Button>
          )}
        </div>
      </section>
    );
  }

  // Non-manager fallback: member cannot select project repositories (no Merge Git) but can link their own GitHub account.
  if (fallback) {
    const account = fallback.account;
    const configured = account?.configured ?? fallback.appConfigured ?? false;
    const connectedRepos = fallback.repositories ?? [];
    const linked = Boolean(account?.account);
    return (
      <section data-chief-github-card aria-label="GitHub" className={CARD_SHELL} aria-busy={busy}>
        {configured && !linked ? (
          <button
            type="button"
            disabled={busy}
            onClick={connectPersonalAccount}
            className={ROW_INTERACTIVE}
            aria-label="Connect GitHub"
          >
            <FolderGit2 className="size-5 shrink-0 text-muted-foreground" aria-hidden />
            <div className="flex min-w-0 flex-1 flex-col gap-0.5">
              <span className="text-sm leading-snug font-medium">Connect your GitHub account</span>
              <span className="text-xs leading-relaxed text-muted-foreground">
                {fallback.githubConnected === false
                  ? "Ask an organization admin to connect GitHub installations for this project."
                  : "Authorize GitHub to push branches and pull requests as yourself."}
              </span>
            </div>
            <ChevronRight className="size-4 shrink-0 text-muted-foreground" aria-hidden />
          </button>
        ) : (
          <div className={ROW_BASE}>
            <FolderGit2 className="size-5 shrink-0 text-muted-foreground" aria-hidden />
            <div className="flex min-w-0 flex-1 flex-col gap-0.5">
              <span className="text-sm leading-snug font-medium">
                {!configured ? "GitHub is not configured" : linked ? "GitHub account connected" : "GitHub repositories"}
              </span>
              <span className="text-xs leading-relaxed text-muted-foreground">
                {!configured
                  ? account?.unusable ?? `This ${PRODUCT_NAME} installation has no GitHub app configured.`
                  : connectedRepos.length > 0
                    ? connectedRepos.map(r => `${r.fullName}${r.baseBranch ? ` (${r.baseBranch})` : ""}`).join(", ")
                    : "Ask a member with Merge Git permission on this project to select its repositories."}
              </span>
            </div>
            {configured && linked && <ConnectedIndicator />}
          </div>
        )}
        {(notice || error) && (
          <div className="border-t border-border px-3.5 py-2">
            {notice && <p role="status" className="m-0 text-xs text-muted-foreground">{notice}</p>}
            {error && <p role="alert" className="m-0 text-xs text-destructive">{error}</p>}
          </div>
        )}
      </section>
    );
  }

  const current = data!.projectRepositories.filter(r => r.projectId === projectId);
  const choices = [
    ...data!.repositories.map(r => ({
      installationId: r.installationId,
      id: r.id,
      fullName: r.fullName,
      defaultBranch: r.defaultBranch,
      locked: undefined as string | undefined,
    })),
    ...current
      .filter(r => !data!.repositories.some(item => item.id === r.id))
      .map(r => ({
        installationId: r.installationId,
        id: r.id,
        fullName: r.fullName,
        defaultBranch: r.baseBranch ?? r.defaultBranch,
        locked: `chosen by ${r.binder ?? "a former member"}`,
      })),
  ];
  const owner = (key: string) => choices.find(r => String(r.id) === key)?.installationId;
  const now = Date.now();
  const waiting = !!data!.githubWaitingAuthorizations?.some(
    item => item.organizationId === orgId && isWaitingForGitHub(item.githubNextStep, now),
  );
  const needsInstallation =
    data!.installations.length === 0 ||
    current.some(r => r.waiting === "installation_not_connected" || r.waiting === "installation_gone");
  const canOpenPicker = !data!.repositoriesUnavailable && choices.length > 0;
  const isReady = data!.configured && !needsInstallation && !data!.linkToListRepositories && current.length > 0;
  const newRepoAccounts = data!.installations.filter(
    (item, index, all) => item.newRepositoryUrl && all.findIndex(other => other.account === item.account) === index,
  );

  async function save(chosen: PickedRepository[]) {
    const installationId = chosen.length ? owner(chosen[0].key) : undefined;
    const repositories = chosen.map(({ key, branch }) => {
      const repository = choices.find(r => String(r.id) === key);
      if (!repository || installationId === undefined) {
        throw new Error("Reload the repository list before saving.");
      }
      return { installationId, repositoryId: repository.id, baseBranch: branch };
    });
    const saved = await selectProjectRepositories(orgId, projectId, repositories);
    await refresh();
    setExpanded(false);
    return saved.repositories.length
      ? `Connected ${saved.repositories.join(", ")}.`
      : "Cleared project repository selection.";
  }

  // Primary card headline & subtitle, matching the native chat connect chip language.
  const primaryLine = !data!.configured
    ? "GitHub is not configured"
    : needsInstallation
      ? `Connect GitHub to authorize ${PRODUCT_NAME}`
      : data!.linkToListRepositories
        ? "Connect your GitHub account"
        : isReady
          ? "GitHub connected"
          : `Choose the repositories ${PRODUCT_NAME} works on`;

  const descriptionLine = !data!.configured
    ? data!.unusable ?? `This ${PRODUCT_NAME} installation has no GitHub app configured.`
    : needsInstallation
      ? `Install the GitHub app on the account that owns your code${canConnect ? ", then connect it here" : ""}.`
      : data!.linkToListRepositories
        ? "Authorize GitHub to see the repositories you can push to."
        : isReady
          ? current.map(r => `${r.fullName} (${r.baseBranch ?? r.defaultBranch})`).join(", ")
          : data!.repositoriesUnavailable
            ? "Some installations’ repositories could not be loaded from GitHub."
            : "Select existing repositories or create a new repository on GitHub.";

  // Single-click top row behavior when there is one clear primary action.
  const topRowAction =
    data!.configured && data!.linkToListRepositories
      ? connectPersonalAccount
      : data!.configured && !needsInstallation && canOpenPicker
        ? () => {
            setError("");
            setExpanded(open => !open);
          }
        : undefined;

  const topRowContent = (
    <>
      <FolderGit2 className="size-5 shrink-0 text-muted-foreground" aria-hidden />
      <div className="flex min-w-0 flex-1 flex-col gap-0.5">
        <span className="line-clamp-2 text-sm leading-snug font-medium text-foreground">{primaryLine}</span>
        <span className="line-clamp-2 text-xs leading-relaxed text-muted-foreground">{descriptionLine}</span>
      </div>
      {isReady && <ConnectedIndicator />}
      {topRowAction && (
        expanded
          ? <ChevronDown className="size-4 shrink-0 text-muted-foreground" aria-hidden />
          : <ChevronRight className="size-4 shrink-0 text-muted-foreground" aria-hidden />
      )}
    </>
  );

  return (
    <section data-chief-github-card aria-label="GitHub" className={CARD_SHELL} aria-busy={busy}>
      {topRowAction ? (
        <button
          type="button"
          disabled={busy}
          onClick={topRowAction}
          aria-expanded={!data!.linkToListRepositories ? expanded : undefined}
          className={ROW_INTERACTIVE}
        >
          {topRowContent}
        </button>
      ) : (
        <div className={ROW_BASE}>{topRowContent}</div>
      )}

      {data!.configured && needsInstallation && (
        <div className="flex flex-wrap items-center gap-2 border-t border-border px-3.5 py-2.5">
          {data!.installUrl && (
            <Button
              size="sm"
              variant="outline"
              role="link"
              nativeButton={false}
              disabled={busy}
              onClick={() => sendOnboardingEvent("github_setup_started", { orgId, projectId })}
              render={<a href={data!.installUrl} target="_blank" rel="noopener noreferrer" />}
            >
              Install on GitHub
              <ExternalLink size={13} />
            </Button>
          )}
          {!waiting && canConnect && (
            <Button type="button" size="sm" disabled={busy} onClick={connectInstallations}>
              Connect GitHub
            </Button>
          )}
          {!canConnect && (
            <span className="text-xs text-muted-foreground">An organization admin connects GitHub installations.</span>
          )}
          <Button
            type="button"
            size="sm"
            variant="ghost"
            aria-label="Refresh GitHub status"
            title="Refresh GitHub status"
            disabled={busy}
            onClick={() => void refresh()}
          >
            <RefreshCw size={14} />
          </Button>
        </div>
      )}

      {data!.configured && expanded && canOpenPicker && (
        <div className="border-t border-border px-3.5 py-3">
          <RepositoryPicker
            legend="Select GitHub repositories"
            busy={busy}
            repositories={choices.map(r => ({
              key: String(r.id),
              fullName: r.fullName,
              defaultBranch: r.defaultBranch,
              locked: r.locked,
            }))}
            initial={current.map(r => ({ key: String(r.id), branch: r.baseBranch ?? r.defaultBranch }))}
            compatible={(chosenKey, nextKey) => owner(chosenKey) === owner(nextKey)}
            notes={
              <p className="text-xs text-muted-foreground">
                Repositories for one project come from one GitHub account. Don’t see a repository?{" "}
                <Button
                  type="button"
                  variant="link"
                  size="sm"
                  className="h-auto p-0 text-xs"
                  disabled={busy}
                  onClick={connectPersonalAccount}
                >
                  Reconnect GitHub
                </Button>{" "}
                to refresh what you can choose.
              </p>
            }
            onSave={chosen => void act(() => save(chosen), "chief-github:select")}
            onCancel={() => {
              setExpanded(false);
              setError("");
            }}
          />
        </div>
      )}

      {data!.configured && !needsInstallation && newRepoAccounts.length > 0 && (!isReady || expanded) && (
        <div className="flex flex-wrap items-center gap-2 border-t border-border px-3.5 py-2.5 text-xs text-muted-foreground">
          <span>Starting fresh?</span>
          {newRepoAccounts.map(item => (
            <a
              key={item.id}
              className={buttonVariants({ size: "sm", variant: "outline" })}
              href={item.newRepositoryUrl!}
              target="_blank"
              rel="noopener noreferrer"
            >
              New repository on {item.account}
              <ExternalLink size={13} />
            </a>
          ))}
          <span>{PRODUCT_NAME} adds a first commit to an empty repository.</span>
          <Button
            type="button"
            size="sm"
            variant="ghost"
            aria-label="Refresh GitHub status"
            title="Refresh GitHub status"
            disabled={busy}
            onClick={() => void refresh()}
          >
            <RefreshCw size={14} />
          </Button>
        </div>
      )}

      {(loadError || error || notice) && (
        <div className="grid gap-1 border-t border-border px-3.5 py-2">
          {loadError && <p role="alert" className="m-0 text-xs text-destructive">{loadError}</p>}
          {error && <p role="alert" className="m-0 text-xs text-destructive">{error}</p>}
          {notice && <p role="status" className="m-0 text-xs text-muted-foreground">{notice}</p>}
        </div>
      )}
    </section>
  );
}
