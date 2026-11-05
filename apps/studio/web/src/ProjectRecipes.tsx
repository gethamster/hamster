import { useEffect, useRef, useState } from "react";
import { CircleAlert, CircleCheck, CircleDashed, ExternalLink, FileUp, Loader, Sparkles, TriangleAlert } from "lucide-react";
import { useAuth } from "./auth/AuthBoundary";
import { ApiError, operationId, post, request } from "./api";
import { Badge } from "./components/ui/badge";
import { Button } from "./components/ui/button";
import { DividedList } from "./components/DividedList";
import { PillPicker } from "./components/PillPicker";
import { SettingsRow, SettingsSection } from "./components/SettingsSection";
import {
  GUIDE_URL, RECIPE_PATH, TRIAL_LABEL, TRIAL_POLL_MS, decodeUpload, defaultRepository, delegatedThread, findingsOf, fixAdvice, recipeRequest,
  repositoryRecipes, trialMessage, trialPending, uploadProblem,
  type LinkedRepository, type RecipeReport, type RepositoryRecipe, type Trial,
} from "./recipe-state.mjs";
import type { SnapshotRecord } from "./snapshot-state.mjs";
import { shortCommit } from "./snapshot-state.mjs";

type Requested = { conversationId: string; repository: string; threadId: string | null };
const base = (org: string, project: string) => `/api/v1/organizations/${org}/projects/${project}/snapshots`;

/**
 * The project's linked repositories and their recipes, with the three ways to add
 * one: ask Chief to have Delivery write it, upload or paste a Dockerfile, or
 * commit it by hand (the guide).
 */
export function ProjectRecipes({ orgId, projectId, records, permitted, failed }: {
  orgId: string; projectId: string; records: SnapshotRecord[]; permitted: boolean; failed: boolean;
}) {
  const [linked, setLinked] = useState<LinkedRepository[] | null>(null);
  const [error, setError] = useState("");
  const [uploading, setUploading] = useState<string | null>(null);
  const [requested, setRequested] = useState<Requested | null>(null);
  const [asking, setAsking] = useState(false);
  const { session } = useAuth();

  useEffect(() => {
    const controller = new AbortController();
    request<{ repositories: LinkedRepository[] }>(`${base(orgId, projectId)}/repositories`, { signal: controller.signal })
      .then(listing => setLinked(listing.repositories))
      .catch(failure => { if (!controller.signal.aborted) setError((failure as Error).message); });
    return () => controller.abort();
  }, [orgId, projectId]);

  // Chief scopes and delegates the request; show the thread once it exists.
  useEffect(() => {
    if (!requested || requested.threadId) return;
    const controller = new AbortController();
    const timer = setTimeout(() => {
      request(`/api/v1/conversations/${requested.conversationId}`, { signal: controller.signal })
        .then(conversation => setRequested(current => current && { ...current, threadId: delegatedThread(conversation) }))
        .catch(() => setRequested(current => current && { ...current }));
    }, TRIAL_POLL_MS);
    return () => { clearTimeout(timer); controller.abort(); };
  }, [requested]);

  async function askChief(kind: "create" | "convert" | "add", repository: RepositoryRecipe, recipe = "", trialId = "") {
    const message = recipeRequest(kind, repository, recipe, trialId);
    if (message.error || !message.text) { setError(message.error ?? "Could not prepare the request."); return; }
    setAsking(true); setError("");
    try {
      const conversation = await post<{ id: string }>("/api/v1/conversations", { orgId, projectId, scope: "personal", operationId: operationId() });
      await post(`/api/v1/conversations/${conversation.id}/messages`, { text: message.text, operationId: operationId() });
      // Opening Chief shows this conversation.
      try { sessionStorage.setItem(`studio:${session.user.id}:${orgId}:${projectId}:chief`, conversation.id); } catch { /* storage is optional */ }
      setRequested({ conversationId: conversation.id, repository: repository.fullName, threadId: null });
      setUploading(null);
    } catch (failure) {
      setError((failure as ApiError).message || "Could not reach Chief. Try again.");
    } finally {
      setAsking(false);
    }
  }

  if (!linked) return error ? <p role="alert" className="text-sm text-destructive">{error}</p> : null;
  const repositories = repositoryRecipes(linked, records);
  const anyRecipe = repositories.some(repository => repository.recipe);
  return <SettingsSection label="Recipes" description={<>Each repository can commit its own <code>{RECIPE_PATH}</code>. The snapshot is built from the recipes on each default branch.</>}>
    {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
    {repositories.length === 0
      ? <p className="text-sm text-muted-foreground">Link a repository to this project to add a recipe.</p>
      : <DividedList as="div" card>
        {repositories.map(repository => <SettingsRow key={repository.repositoryId} label={repository.fullName}
          description={<RecipeStatus repository={repository} />}
          control={permitted && (!repository.recipe || failed) ? <div className="recipe-actions">
            {!repository.recipe && <Button variant="outline" size="sm" disabled={asking} onClick={() => void askChief("create", repository)}
              aria-label={`Create recipe for ${repository.fullName}`}><Sparkles size={14} aria-hidden="true" />Create recipe</Button>}
            <Button variant="ghost" size="sm" disabled={asking} onClick={() => setUploading(repository.repositoryId)}
              aria-label={`Upload or paste a Dockerfile for ${repository.fullName}`}><FileUp size={14} aria-hidden="true" />Upload or paste</Button>
          </div> : undefined} />)}
      </DividedList>}
    {requested && <p role="status" className="recipe-requested">
      Chief is scoping a recipe for {requested.repository}; Delivery opens the pull request.{" "}
      {requested.threadId ? <a href={`#thread=${requested.threadId}`}>Open the thread</a> : <a href="#system">Open Chief</a>}
    </p>}
    {uploading && repositories.length > 0 && <Upload key={uploading} orgId={orgId} projectId={projectId} repositories={repositories}
      initial={uploading || defaultRepository(repositories)} asking={asking}
      onClose={() => setUploading(null)} onAsk={(kind, repository, recipe, trialId) => void askChief(kind, repository, recipe, trialId)} />}
    {!anyRecipe && <p className="text-sm text-muted-foreground">
      Prefer to write it yourself? Follow the <a href={GUIDE_URL} target="_blank" rel="noreferrer">recipe guide<ExternalLink size={12} aria-hidden="true" className="inline ml-1" /></a> and
      open a pull request that adds <code>{RECIPE_PATH}</code>; merging it builds the snapshot.</p>}
  </SettingsSection>;
}

function RecipeStatus({ repository }: { repository: RepositoryRecipe }) {
  if (!repository.recipe) return <span className="recipe-status"><CircleDashed size={14} aria-hidden="true" />No recipe</span>;
  const commit = shortCommit(repository.commit);
  return <span className="recipe-status"><CircleCheck size={14} aria-hidden="true" />Recipe{commit && <> · in the current snapshot from {commit}</>}</span>;
}

type Phase =
  | { kind: "editing" }
  | { kind: "checking" }
  | { kind: "checked"; report: RecipeReport }
  | { kind: "trial"; report: RecipeReport; trial: Trial | null; error: string };

function Upload({ orgId, projectId, repositories, initial, asking, onClose, onAsk }: {
  orgId: string; projectId: string; repositories: RepositoryRecipe[]; initial: string; asking: boolean;
  onClose: () => void; onAsk: (kind: "convert" | "add", repository: RepositoryRecipe, recipe: string, trialId?: string) => void;
}) {
  const [repositoryId, setRepositoryId] = useState(initial);
  const [text, setText] = useState("");
  const [problem, setProblem] = useState("");
  const [phase, setPhase] = useState<Phase>({ kind: "editing" });
  const mounted = useRef(true);
  useEffect(() => () => { mounted.current = false; }, []);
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
        const started = await post<{ trial: Trial }>(`${base(orgId, projectId)}/trials`, { runtime: "standard", repositoryId: repository.repositoryId, recipe: text });
        if (mounted.current) setPhase({ kind: "trial", report, trial: started.trial, error: "" });
      } catch (failure) {
        if (mounted.current) setPhase({ kind: "trial", report, trial: null, error: trialMessage(failure as ApiError) });
      }
    } catch (failure) {
      if (mounted.current) { setPhase({ kind: "editing" }); setProblem((failure as ApiError).message || "Could not check the Dockerfile."); }
    }
  }

  const report = phase.kind === "checked" || phase.kind === "trial" ? phase.report : null;
  const { errors, warnings } = findingsOf(report);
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
      className="w-full resize-y rounded-lg border border-input bg-transparent px-3 py-2 font-mono text-xs outline-none"
      onChange={event => edit(event.target.value)} />
    {problem && <p role="alert" className="text-sm text-destructive">{problem}</p>}
    <div className="recipe-actions">
      <Button size="sm" disabled={phase.kind === "checking" || (phase.kind === "trial" && trialPending(trial))} onClick={() => void check()}>
        {phase.kind === "checking" ? <><Loader size={14} aria-hidden="true" className="snapshot-spin" />Checking…</> : "Check and try it"}</Button>
    </div>
    {report && !report.ok && <div className="recipe-findings" role="alert" aria-label="Recipe check">
      <p className="recipe-verdict"><CircleAlert size={14} aria-hidden="true" />This isn't a sandbox recipe yet.</p>
      {advice.length > 0 && <ul>{advice.map(line => <li key={line}>{line}</li>)}</ul>}
      <Findings title="Problems" items={errors} />
      <p className="text-sm">Delivery can rewrite it for you and open a pull request for {repository.fullName}.</p>
      <div className="recipe-actions"><Button size="sm" disabled={asking} onClick={() => onAsk("convert", repository, text)}>
        <Sparkles size={14} aria-hidden="true" />Convert this for me</Button></div>
    </div>}
    {report && warnings.length > 0 && <Findings title="Suggestions" items={warnings} />}
    {phase.kind === "trial" && <TrialState trial={trial} error={phase.error} repository={repository} asking={asking}
      onAdd={() => trial && onAsk("add", repository, text, trial.id)} onConvert={() => onAsk("convert", repository, text)} />}
  </section>;
}

function Findings({ title, items }: { title: string; items: { code: string; line?: number; message: string }[] }) {
  if (items.length === 0) return null;
  return <div className="recipe-finding-list"><p className="text-xs text-muted-foreground">{title}</p>
    <ul>{items.map((finding, index) => <li key={`${finding.code}:${index}`}>{finding.line ? `Line ${finding.line}: ` : ""}{finding.message}</li>)}</ul></div>;
}

function TrialState({ trial, error, repository, asking, onAdd, onConvert }: {
  trial: Trial | null; error: string; repository: RepositoryRecipe; asking: boolean; onAdd: () => void; onConvert: () => void;
}) {
  if (error) return <p role="alert" className="text-sm text-destructive">The recipe passed the check. {error}</p>;
  if (!trial) return <p role="status" className="text-sm"><Loader size={14} aria-hidden="true" className="snapshot-spin inline" /> Starting a trial build…</p>;
  const failed = trial.status === "failed";
  const passed = trial.status === "passed";
  return <div className="recipe-trial" aria-label="Trial build">
    <p role="status" className="recipe-verdict">
      <Badge variant={failed ? "destructive" : passed ? "secondary" : "outline"} className="snapshot-badge" data-state={trial.status}>
        {failed ? <CircleAlert aria-hidden="true" /> : passed ? <CircleCheck aria-hidden="true" /> : <Loader aria-hidden="true" className="snapshot-spin" />}
        {TRIAL_LABEL[trial.status]}</Badge>
      {passed ? " The trial build passed: the recipe builds and its offline check works. Threads keep the current snapshot until it is on the default branch."
        : failed ? " The trial build failed. The log shows why."
        : " Trial build: the recipe is built and checked offline without changing the snapshot threads use."}
    </p>
    {trial.logTail && <div className="snapshot-log-wrap"><p className="snapshot-log-label" id="trial-log-label">Trial log, last lines</p>
      <pre className="snapshot-log" tabIndex={0} role="region" aria-labelledby="trial-log-label">{trial.logTail}</pre></div>}
    {passed && <div className="recipe-actions"><Button size="sm" disabled={asking} onClick={onAdd}>Add to repository</Button>
      <span className="text-xs text-muted-foreground">Delivery commits it to {repository.fullName} and opens a pull request as you.</span></div>}
    {failed && <div className="recipe-actions"><Button size="sm" variant="outline" disabled={asking} onClick={onConvert}>
      <TriangleAlert size={14} aria-hidden="true" />Have Delivery fix it</Button></div>}
  </div>;
}
