// The sandbox recipe entry points on the Sandbox snapshot page: which linked
// repositories have a recipe and the project thread working on one, the limits
// and checks of an uploaded or pasted Dockerfile, and trial build states. Studio
// never stores a recipe: it reaches the repository through a project thread whose
// pull request a member merges.
import { relativeTime } from "./snapshot-state.mjs";

/** The longest Dockerfile Studio accepts: "Add to repository" attaches it to a thread request. */
export const MAX_RECIPE_BYTES = 10 * 1024;
export const TRIAL_POLL_MS = 5000;
export const RECIPE_PATH = ".system/sandbox.Containerfile";
export const GUIDE_URL = "https://github.com/gethamster/oss-system/blob/main/apps/agent/delivery/recipe-guide.md";

const bytes = (text) => new TextEncoder().encode(text).length;

/**
 * Each linked repository with whether its default branch has a recipe and the
 * commit the latest snapshot build took from it. Studio's repositories listing
 * answers this from the snapshot records' `sources`; the records loaded on the
 * page fill in for an older Studio that does not. The repository's latest recipe
 * thread (`thread`) comes from Studio as is. `recipe` is null until a build has
 * read the repository.
 */
export function repositoryRecipes(repositories, records) {
  const sources = new Map();
  for (const record of records ?? []) {
    for (const source of [...(record?.build?.sources ?? []), ...(record?.current?.sources ?? [])]) {
      if (source?.repositoryId != null && !sources.has(String(source.repositoryId))) sources.set(String(source.repositoryId), source);
    }
  }
  return (repositories ?? []).map((repository) => {
    const source = sources.get(String(repository.repositoryId));
    const recorded = typeof repository.recipe === "boolean";
    return {
      ...repository,
      // null: no build has read this repository yet, so whether it has a recipe is unknown.
      recipe: recorded ? repository.recipe : source ? source.recipe === true : null,
      commit: (recorded ? repository.commit : source?.commit) ?? null,
    };
  });
}

/** The repository the entry points start with: the first without a recipe. */
export const defaultRepository = (repositories) => (repositories.find((r) => !r.recipe) ?? repositories[0])?.repositoryId ?? "";

/** Read an uploaded file as UTF-8 text within the size limit, or explain why not. */
export function decodeUpload(buffer) {
  if (buffer.byteLength > MAX_RECIPE_BYTES) return { error: "The file is larger than 10 KiB. A recipe is a short Dockerfile." };
  try {
    const text = new TextDecoder("utf-8", { fatal: true }).decode(buffer);
    return text.includes("\0") ? { error: "The file is not a text file." } : { text };
  } catch {
    return { error: "The file is not UTF-8 text." };
  }
}

/** Why pasted text cannot be checked, or "" when it can. */
export function uploadProblem(text) {
  if (!text.trim()) return "Paste or upload a Dockerfile.";
  if (bytes(text) > MAX_RECIPE_BYTES) return "The Dockerfile is larger than 10 KiB.";
  if (text.includes("\0")) return "The Dockerfile must be text.";
  return "";
}

/** The check's findings split for display. */
export function findingsOf(report) {
  const findings = report?.findings ?? [];
  return {
    errors: findings.filter((f) => f.severity === "error"),
    warnings: findings.filter((f) => f.severity === "warning"),
  };
}

/** Plain-language advice for a refused recipe, in the order a person fixes it. */
export function fixAdvice(report) {
  if (!report || report.ok) return [];
  const codes = new Set(findingsOf(report).errors.map((f) => f.code));
  const advice = [];
  if (report.productionLike) advice.push("This looks like a Dockerfile that builds and runs your application. A sandbox recipe only prepares the tools and dependency downloads a thread needs; threads get the source by cloning the repository.");
  if (codes.has("missing-arg-base") || codes.has("not-from-base")) advice.push("Start from the thread image: the first lines are ARG BASE and FROM ${BASE}, not your own base image.");
  if (codes.has("copies-whole-tree") || codes.has("wildcard") || codes.has("bind-mount")) advice.push("Copy only the dependency files (for example package.json and package-lock.json), never the whole repository.");
  if (codes.has("changes-runtime") || codes.has("workdir")) advice.push("Remove CMD, ENTRYPOINT, USER and ENV, and end with WORKDIR /sandbox: the sandbox starts the same way for every project.");
  if (codes.has("copies-secret") || codes.has("secret-arg")) advice.push("Never put secrets in a recipe.");
  if (codes.has("sandbox-env")) advice.push("Some /etc/system/sandbox.env entries would be ignored; use your own variable names, such as cache directories.");
  return advice;
}

/** Trial states as the page shows them. */
export const TRIAL_LABEL = { requested: "Waiting for a builder", building: "Building", passed: "Passed", failed: "Failed" };
export const trialPending = (trial) => trial?.status === "requested" || trial?.status === "building";

/** A plain message for a refused trial request. */
export function trialMessage(error) {
  if (error?.status === 409) return "A build is already running for this project. Try again when it finishes.";
  if (error?.status === 429) return "This project has started too many trial builds this hour. Try again later.";
  if (error?.status === 403) return "You don't have permission to start a trial build for this project.";
  if (error?.status === 404 || error?.status === 501 || error?.status === 503) return "Trial builds are not available in this installation yet.";
  return error?.message || "Could not start a trial build. Try again.";
}

/** Why a recipe thread could not start, in plain words. */
export function recipeThreadMessage(error) {
  if (error?.status === 403) return "You don't have permission to start work on this project's recipe.";
  return error?.message || "Could not start the recipe thread. Try again.";
}

/** "Recipe thread started by Ada 3 hours ago" for a repository's latest recipe thread. */
export function threadLabel(thread, now = Date.now()) {
  if (!thread?.id) return "";
  const who = thread.startedBy?.name || "a project member";
  const when = relativeTime(thread.startedAt, now);
  return `Recipe thread started by ${who}${when ? ` ${when}` : ""}`;
}
