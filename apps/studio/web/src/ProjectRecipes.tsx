import { useEffect, useRef, useState } from "react";
import { CircleAlert, CircleCheck, CircleDashed, ExternalLink, FileUp, GitPullRequest, Loader, Sparkles, TriangleAlert } from "lucide-react";
import { ApiError, operationId, post, request } from "./api";
import { Badge } from "./components/ui/badge";
import { Button } from "./components/ui/button";
import { DividedList } from "./components/DividedList";
import { PillPicker } from "./components/PillPicker";
import { SettingsRow, SettingsSection } from "./components/SettingsSection";
import {
  GUIDE_URL, RECIPE_PATH, TRIAL_LABEL, TRIAL_POLL_MS, decodeUpload, defaultRepository, findingsOf, fixAdvice, recipeThreadMessage,
  repositoryRecipes, threadLabel, trialMessage, trialPending, uploadProblem,
  type LinkedRepository, type RecipeReport, type RepositoryRecipe, type Trial,
} from "./recipe-state.mjs";
import type { SnapshotRecord, SnapshotRuntime } from "./snapshot-state.mjs";
import { builderProblem, relativeTime, shortCommit, threadActive } from "./snapshot-state.mjs";
import { SnapshotLog } from "./SnapshotLog";

type ThreadKind = "create" | "convert" | "add";
const base = (org: string, project: string) => `/api/v1/organizations/${org}/projects/${project}/snapshots`;

/**
 * The project's linked repositories and their recipes, with the three ways to add
 * one: a project thread in which Delivery writes it, upload or paste a Dockerfile,
 * or commit it by hand (the guide). Recipe threads are project work: everyone in
 * the project sees each repository's latest one and who started it.
 */
/**
 * `runtime`: where a trial runs, a runtime the installation has. `linked`: the
 * repositories, loaded with the snapshot listing (null until then); `onChanged`
 * reloads both after a recipe thread starts.
 */
export function ProjectRecipes({ orgId, projectId, records, linked, error: loadError, permitted, failed, runtime, sourceHref, onChanged }: {
  orgId: string; projectId: string; records: SnapshotRecord[]; linked: LinkedRepository[] | null; error: string; permitted: boolean; failed: boolean;
  runtime: SnapshotRuntime; sourceHref: string; onChanged: () => void;
}) {
  const [error, setError] = useState("");
  const [uploading, setUploading] = useState<string | null>(null);
  const [asking, setAsking] = useState(false);
  const mounted = useRef(true);
  useEffect(() => { mounted.current = true; return () => { mounted.current = false; }; }, []);

  async function startThread(kind: ThreadKind, repository: RepositoryRecipe, recipe = "", trialId = "") {
    setAsking(true); setError("");
    try {
      await post(`${base(orgId, projectId)}/recipe-threads`, {
        operationId: operationId(), kind, repositoryId: repository.repositoryId,
        ...(kind === "create" ? {} : { recipe }), ...(kind === "add" ? { trialId } : {}),
      });
      if (!mounted.current) return;
      setUploading(null);
      onChanged();
    } catch (failure) {
      if (mounted.current) setError(recipeThreadMessage(failure as ApiError));
    } finally {
      if (mounted.current) setAsking(false);
    }
  }

  if (!linked) return loadError ? <p role="alert" className="text-sm text-destructive">Couldn't load the repositories: {loadError}</p> : null;
  const repositories = repositoryRecipes(linked, records);
  const anyRecipe = repositories.some(repository => repository.recipe);
  return <SettingsSection label="Recipes" description={<>Each repository can commit its own <code>{RECIPE_PATH}</code>. The snapshot is built from the recipes on each default branch.</>}>
    {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
    {repositories.length === 0
      ? <p className="text-sm text-muted-foreground"><a className="underline underline-offset-4" href={sourceHref}>Link a repository</a> to this project to add a recipe.</p>
      : <DividedList as="div" card>
        {repositories.map(repository => <SettingsRow key={repository.repositoryId} label={repository.fullName}
          description={<RecipeStatus repository={repository} />}
          // While a recipe thread works on it, starting another would open a second pull request.
          control={permitted && (!repository.recipe || failed) && !threadActive(repository.thread) ? <div className="recipe-actions">
            {!repository.recipe && <Button variant="outline" size="sm" disabled={asking} onClick={() => void startThread("create", repository)}
              aria-label={`Create recipe for ${repository.fullName}`}><Sparkles size={14} aria-hidden="true" />Create recipe</Button>}
            <Button variant="ghost" size="sm" disabled={asking} onClick={() => setUploading(repository.repositoryId)}
              aria-label={`Upload or paste a Dockerfile for ${repository.fullName}`}><FileUp size={14} aria-hidden="true" />Upload or paste</Button>
          </div> : undefined} />)}
      </DividedList>}
    {uploading && repositories.length > 0 && <Upload key={uploading} orgId={orgId} projectId={projectId} runtime={runtime} repositories={repositories}
      initial={uploading || defaultRepository(repositories)} asking={asking}
      onClose={() => setUploading(null)} onAsk={(kind, repository, recipe, trialId) => void startThread(kind, repository, recipe, trialId)} />}
    {!anyRecipe && repositories.length > 0 && <p className="text-sm text-muted-foreground">
      Prefer to write it yourself? Follow the <a href={GUIDE_URL} target="_blank" rel="noreferrer">recipe guide<ExternalLink size={12} aria-hidden="true" className="inline ml-1" /></a> and
      open a pull request that adds <code>{RECIPE_PATH}</code>; merging it builds the snapshot.</p>}
  </SettingsSection>;
}

function RecipeStatus({ repository }: { repository: RepositoryRecipe }) {
  const commit = shortCommit(repository.commit);
  return <span className="recipe-status-lines">
    {repository.recipe
      ? <span className="recipe-status"><CircleCheck size={14} aria-hidden="true" />Recipe{commit && <> · in the current snapshot from {commit}</>}</span>
      : repository.recipe === null
        ? <span className="recipe-status"><CircleDashed size={14} aria-hidden="true" />Not checked yet: the next snapshot build reads {repository.defaultBranch ?? "the default branch"}</span>
        : <span className="recipe-status"><CircleDashed size={14} aria-hidden="true" />No recipe</span>}
    {repository.thread && <span className="recipe-status"><GitPullRequest size={14} aria-hidden="true" />
      {threadLabel(repository.thread)} · <a href={`#thread=${repository.thread.id}`} aria-label={`Open the recipe thread for ${repository.fullName}`}>Open thread</a></span>}
  </span>;
}

type Phase =
  | { kind: "editing" }
  | { kind: "checking" }
  | { kind: "checked"; report: RecipeReport }
  | { kind: "trial"; report: RecipeReport; trial: Trial | null; error: string };

function Upload({ orgId, projectId, runtime, repositories, initial, asking, onClose, onAsk }: {
  orgId: string; projectId: string; runtime: SnapshotRuntime; repositories: RepositoryRecipe[]; initial: string; asking: boolean;
  onClose: () => void; onAsk: (kind: "convert" | "add", repository: RepositoryRecipe, recipe: string, trialId?: string) => void;
}) {
  const [repositoryId, setRepositoryId] = useState(initial);
  const [text, setText] = useState("");
  const [problem, setProblem] = useState("");
  const [phase, setPhase] = useState<Phase>({ kind: "editing" });
  const mounted = useRef(true);
  // Set on every mount: React StrictMode (the dev server) unmounts and remounts effects once.
  useEffect(() => { mounted.current = true; return () => { mounted.current = false; }; }, []);
  const repository = repositories.find(r => r.repositoryId === repositoryId) ?? repositories[0];
  const trial = phase.kind === "trial" ? phase.trial : null;

  useEffect(() => {
    if (phase.kind !== "trial" || !phase.trial || !trialPending(phase.trial)) return;
    const id = phase.trial.id;
    const timer = setTimeout(() => {
      request<{ trial: Trial }>(`${base(orgId, projectId)}/trials/${id}`)
        .then(read => { if (mounted.current) setPhase(current => current.kind === "trial" ? { ...current, trial: read.trial } : current); })
        .catch(() => { if (mounted.current) setPhase(current => current.kind === "trial" ? { ...current } : current); });
    }, TRIAL_POLL_MS);
    return () => clearTimeout(timer);
  }, [phase, orgId, projectId]);

  function edit(next: string) { setText(next); setProblem(""); setPhase({ kind: "editing" }); }
  async function choose(file: File | undefined) {
    if (!file) return;
    const decoded = decodeUpload(await file.arrayBuffer());
    if (decoded.error !== undefined) { setProblem(decoded.error); return; }
    edit(decoded.text ?? "");
  }
  async function check() {
    const why = uploadProblem(text);
    if (why) { setProblem(why); return; }
    setPhase({ kind: "checking" });
    try {
      const { report } = await post<{ report: RecipeReport }>(`${base(orgId, projectId)}/recipe-check`, { recipe: text });
      if (!mounted.current) return;
      if (!report.ok) { setPhase({ kind: "checked", report }); return; }
      setPhase({ kind: "trial", report, trial: null, error: "" });
      try {
        const started = await post<{ trial: Trial }>(`${base(orgId, projectId)}/trials`, { runtime, repositoryId: repository.repositoryId, recipe: text });
        if (mounted.current) setPhase({ kind: "trial", report, trial: started.trial, error: "" });
      } catch (failure) {
        if (mounted.current) setPhase({ kind: "trial", report, trial: null, error: trialMessage(failure as ApiError) });
      }
    } catch (failure) {
      if (mounted.current) { setPhase({ kind: "editing" }); setProblem((failure as ApiError).message || "Could not check the Dockerfile."); }
    }
  }

  const report = phase.kind === "checked" || phase.kind === "trial" ? phase.report : null;
  const { errors: found, warnings } = findingsOf(report);
  // In line order, the order a person fixes them; findings without a line go last.
  const errors = [...found].sort((a, b) => (a.line ?? Infinity) - (b.line ?? Infinity));
  const advice = fixAdvice(report);
  return <section className="recipe-upload" aria-label="Upload or paste a Dockerfile">
    <div className="recipe-upload-head">
      <h3 className="text-sm font-medium">Upload or paste a Dockerfile</h3>
      <Button variant="ghost" size="sm" onClick={onClose}>Close</Button>
    </div>
    {repositories.length > 1 && <PillPicker ariaLabel="Repository" variant="field" value={repository.repositoryId} onChange={setRepositoryId}
      options={repositories.map(r => ({ value: r.repositoryId, label: `${r.fullName}${r.recipe ? " (has a recipe)" : ""}` }))} />}
    <label className="recipe-file text-sm"><span className="cursor-pointer underline underline-offset-4">Choose a file</span>
      <input type="file" className="sr-only" aria-label="Dockerfile file" onChange={event => void choose(event.target.files?.[0])} /></label>
    <textarea aria-label="Dockerfile" value={text} rows={10} spellCheck={false} autoComplete="off" placeholder={"ARG BASE\nFROM ${BASE}\n…"}
      className="recipe-textarea w-full resize-y rounded-lg border border-input bg-transparent px-3 py-2 font-mono text-xs outline-none"
      onChange={event => edit(event.target.value)} />
    {problem && <p role="alert" className="text-sm text-destructive">{problem}</p>}
    <div className="recipe-actions recipe-upload-actions">
      <Button size="sm" disabled={phase.kind === "checking" || (phase.kind === "trial" && trialPending(trial))} onClick={() => void check()}>
        {phase.kind === "checking" ? <><Loader size={14} aria-hidden="true" className="snapshot-spin" />Checking…</> : "Check and try it"}</Button>
    </div>
    {report && !report.ok && <div className="recipe-findings" role="alert" aria-label="Recipe check">
      <p className="recipe-verdict"><CircleAlert size={14} aria-hidden="true" />This isn't a sandbox recipe yet.</p>
      {advice.length > 0 && <ul>{advice.map(line => <li key={line}>{line}</li>)}</ul>}
      {advice.length > 0
        ? <details className="recipe-finding-details"><summary className="text-xs text-muted-foreground cursor-pointer">Line by line ({errors.length})</summary>
          <Findings title="" items={errors} /></details>
        : <Findings title="Problems" items={errors} />}
      <p className="text-sm">Delivery can rewrite it in a project thread and open a pull request for {repository.fullName}.</p>
      <div className="recipe-actions"><Button size="sm" disabled={asking} onClick={() => onAsk("convert", repository, text)}>
        <Sparkles size={14} aria-hidden="true" />Convert this for me</Button></div>
    </div>}
    {report && warnings.length > 0 && <Findings title="Suggestions" items={warnings} />}
    {phase.kind === "trial" && <TrialState trial={trial} error={phase.error} repository={repository} asking={asking}
      onAdd={() => trial && onAsk("add", repository, text, trial.id)} onConvert={() => onAsk("convert", repository, text)} onRetry={() => void check()} />}
  </section>;
}

function Findings({ title, items }: { title: string; items: { code: string; line?: number; message: string }[] }) {
  if (items.length === 0) return null;
  return <div className="recipe-finding-list">{title && <p className="text-xs text-muted-foreground">{title}</p>}
    <ul>{items.map((finding, index) => <li key={`${finding.code}:${index}`}>{finding.line ? `Line ${finding.line}: ` : ""}{finding.message}</li>)}</ul></div>;
}

function TrialState({ trial, error, repository, asking, onAdd, onConvert, onRetry }: {
  trial: Trial | null; error: string; repository: RepositoryRecipe; asking: boolean; onAdd: () => void; onConvert: () => void; onRetry: () => void;
}) {
  if (error) return <p role="alert" className="text-sm text-destructive">The recipe passed the check. {error}</p>;
  if (!trial) return <p role="status" className="text-sm"><Loader size={14} aria-hidden="true" className="snapshot-spin inline" /> Starting a trial build…</p>;
  const failed = trial.status === "failed";
  const passed = trial.status === "passed";
  // A builder failure is not the recipe's fault: offer a retry, not a rewrite.
  const broken = failed && builderProblem(trial.logTail);
  const since = relativeTime(trial.startedAt ?? trial.requestedAt);
  return <div className="recipe-trial" aria-label="Trial build">
    <p role="status" className="recipe-verdict">
      <Badge variant={failed ? "destructive" : passed ? "secondary" : "outline"} className="snapshot-badge" data-state={trial.status}>
        {failed ? <CircleAlert aria-hidden="true" /> : passed ? <CircleCheck aria-hidden="true" /> : <Loader aria-hidden="true" className="snapshot-spin" />}
        {TRIAL_LABEL[trial.status]}</Badge>
      {passed ? " The trial build passed: the recipe builds and its offline check works. Threads keep the current snapshot until it is on the default branch."
        : broken ? " The builder had a problem, so the trial didn't finish. Your recipe was not the cause: try again."
        : failed ? " The trial build failed. The last lines of the log show why."
        : ` Trial build${since ? `, started ${since}` : ""}: the recipe is built and checked offline without changing the snapshot threads use. This usually takes a few minutes.`}
    </p>
    {trial.logTail && <SnapshotLog label="Trial log, last lines" text={trial.logTail} />}
    {passed && <div className="recipe-actions"><Button size="sm" disabled={asking} onClick={onAdd}>Add to repository</Button>
      <span className="text-xs text-muted-foreground">A project thread commits it to {repository.fullName}; Delivery opens the pull request as you.</span></div>}
    {broken && <div className="recipe-actions"><Button size="sm" variant="outline" onClick={onRetry}>Try again</Button></div>}
    {failed && !broken && <div className="recipe-actions"><Button size="sm" variant="outline" disabled={asking} onClick={onConvert}>
      <TriangleAlert size={14} aria-hidden="true" />Have Delivery fix it</Button></div>}
  </div>;
}
