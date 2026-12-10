export type Preparation = {
  repositoryId: string;
  /** `owner/name`; older Studios leave it out. */
  repository?: string;
  workspace: string;
  ecosystem: string;
  platform: string;
  buildId: string;
  status: { logTail?: string; build?: { state?: string }; result?: { outcome?: { status?: string; reason?: string; code?: string } } };
};

/** What a cache means for new threads, in the order a person should look at them. */
export type PreparationState = "failed" | "preparing" | "unsupported" | "ready";
export const STATES: PreparationState[] = ["failed", "preparing", "unsupported", "ready"];
export const STATE_LABELS: Record<PreparationState, string> = { failed: "Failed", preparing: "Preparing", unsupported: "Not supported", ready: "Ready" };

const ecosystems: Record<string, string> = { node: "Node.js", python: "Python", rust: "Rust", go: "Go" };
const platforms: Record<string, string> = { "linux/arm64": "Linux ARM64", "linux/amd64": "Linux x86-64" };
export const ecosystemLabel = (item: Preparation) => ecosystems[item.ecosystem] ?? item.ecosystem;
export const platformLabel = (item: Preparation) => platforms[item.platform] ?? item.platform;
export const folderLabel = (item: Preparation) => item.workspace === "." ? "Repository root" : item.workspace;
export const preparationKey = (item: Preparation) => `${item.repositoryId}/${item.workspace}/${item.ecosystem}/${item.platform}`;

export function preparationState(item: Preparation): PreparationState {
  const outcome = item.status.result?.outcome?.status;
  if ((outcome ?? item.status.build?.state) === "failed") return "failed";
  if (outcome === "succeeded") return "ready";
  if (outcome === "unsupported") return "unsupported";
  return "preparing";
}

export type PreparationGroup = { id: string; name: string; items: Preparation[]; counts: Record<PreparationState, number> };

const emptyCounts = (): Record<PreparationState, number> => ({ failed: 0, preparing: 0, unsupported: 0, ready: 0 });

export function countStates(items: Preparation[]) {
  return items.reduce((counts, item) => { const state = preparationState(item); return { ...counts, [state]: counts[state] + 1 }; }, emptyCounts());
}

/** Caches matching the chosen state and every word of the search, grouped by repository (by name), each group's
 * caches in state order and then as the server listed them. */
export function groupPreparations(items: Preparation[], state: PreparationState | "all", search: string): PreparationGroup[] {
  const words = search.toLowerCase().split(/\s+/).filter(Boolean);
  const matches = (item: Preparation) => {
    if (state !== "all" && preparationState(item) !== state) return false;
    const text = [item.repository ?? item.repositoryId, ecosystemLabel(item), folderLabel(item), platformLabel(item), STATE_LABELS[preparationState(item)]].join(" ").toLowerCase();
    return words.every(word => text.includes(word));
  };
  const groups = new Map<string, Preparation[]>();
  for (const item of items.filter(matches)) groups.set(item.repositoryId, [...(groups.get(item.repositoryId) ?? []), item]);
  const rank = (item: Preparation) => STATES.indexOf(preparationState(item));
  return [...groups].map(([id, group]) => ({
    id, name: group[0].repository ?? id,
    items: group.map((item, index) => ({ item, index })).sort((a, b) => rank(a.item) - rank(b.item) || a.index - b.index).map(({ item }) => item),
    counts: countStates(group),
  })).sort((a, b) => a.name.localeCompare(b.name));
}
