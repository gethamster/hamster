import { jobsFor } from "./jobs.mjs";

// The local prototype has one current user; teammates are never selectable identities.
export let currentUserId = "";
export function setCurrentUserId(id) { currentUserId = id || ""; }

export function canCurrentUserApproveRelease(thread) {
  const user = thread.members.find((member) => member.id === currentUserId);
  if (!user || thread.phase !== "review" || thread.approvedRevision !== thread.revision) return false;
  const jobs = jobsFor(thread);
  if (jobs.secondApprover) return !jobs.signoffs.some((signoff) => signoff.actor === currentUserId);
  return thread.members.some((member) => member.role === "reviewer")
    ? user.role === "reviewer"
    : user.role === "owner";
}
