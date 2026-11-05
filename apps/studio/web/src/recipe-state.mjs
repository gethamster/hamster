// The sandbox recipe entry points on the Sandbox snapshot page: which linked
// repositories have a recipe, the limits and checks of an uploaded or pasted
// Dockerfile, trial build states, and the request Chief receives to deliver a
// recipe through a thread. Studio never stores a recipe: it reaches the
// repository through a thread whose pull request a member merges.

export const MAX_RECIPE_BYTES = 64 * 1024;
/** Chief's message limit (SystemConversation's CHIEF_MESSAGE_LIMIT_BYTES). */
export const MAX_REQUEST_BYTES = 32000;
export const TRIAL_POLL_MS = 5000;
export const RECIPE_PATH = ".system/sandbox.Dockerfile";
export const GUIDE_URL = "https://github.com/gethamster/oss-system/blob/main/apps/agent/delivery/recipe-guide.md";

const bytes = (text) => new TextEncoder().encode(text).length;

/**
 * Each linked repository with whether its default branch has a recipe and the
 * commit it contributed to the current snapshot (from the records' `sources`).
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
    return { ...repository, recipe: source?.recipe === true, commit: source?.commit ?? null };
  });
}

/** The repository the entry points start with: the first without a recipe. */
export const defaultRepository = (repositories) => (repositories.find((r) => !r.recipe) ?? repositories[0])?.repositoryId ?? "";

/** Read an uploaded file as UTF-8 text within the size limit, or explain why not. */
export function decodeUpload(buffer) {
  if (buffer.byteLength > MAX_RECIPE_BYTES) return { error: "The file is larger than 64 KiB. A recipe is a short Dockerfile." };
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
  if (bytes(text) > MAX_RECIPE_BYTES) return "The Dockerfile is larger than 64 KiB.";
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

const fence = (text) => {
  const longest = Math.max(2, ...[...text.matchAll(/`+/g)].map((m) => m[0].length));
  const ticks = "`".repeat(longest + 1);
  return `${ticks}dockerfile\n${text.replace(/\n?$/, "\n")}${ticks}`;
};

/**
 * The request Chief receives for a recipe thread. `kind`: "create" (write one),
 * "convert" (rewrite an attached Dockerfile) or "add" (commit an attached recipe
 * that passed a trial). Chief scopes and delegates it like any request; the
 * scope is accepted only with the member's approve authority.
 */
export function recipeRequest(kind, repository, recipe = "", trialId = "") {
  const name = repository.fullName;
  const title = `Add a sandbox recipe for ${name}`;
  const deliver = `Delivery follows \`system-agent recipe guide\`, checks the recipe with \`system-agent recipe check\`, proves it with a passing trial build (system_snapshot_trial) and opens a pull request that adds ${RECIPE_PATH} to ${name}.`;
  const lines = [`Please delegate one scope titled "${title}" for the repository ${name}. ${deliver}`];
  if (kind === "create") lines.push(`Write the recipe from the repository's own manifests, lockfiles and version pins.`);
  if (kind === "convert") lines.push(`Start from the Dockerfile below. It is not a sandbox recipe yet (Studio's recipe check refused it): keep its toolchain and dependency steps and rewrite them to the recipe contract. Put the Dockerfile in the scope.`, fence(recipe));
  if (kind === "add") lines.push(`Commit the recipe below unchanged; it passed Studio's recipe check${trialId ? ` and trial build ${trialId}` : ""}. Put it in the scope.`, fence(recipe));
  const text = lines.join("\n\n");
  return bytes(text) > MAX_REQUEST_BYTES
    ? { error: "The Dockerfile is too long to attach to a request. Shorten it, or ask Chief to write a recipe from scratch." }
    : { text, title };
}

/** The thread Chief's delegation started, read from the conversation's events. */
export function delegatedThread(conversation) {
  // ponytail: reads the team.delegate receipt from the conversation record by shape.
  const text = JSON.stringify(conversation?.events ?? []);
  const match = text.match(/\\?"threadId\\?"\s*:\s*\\?"([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})/);
  return match ? match[1] : null;
}
