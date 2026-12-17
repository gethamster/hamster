export const projectSelectionKey = (userId, orgId) => `studio.project:${JSON.stringify([userId, orgId])}`;
export function availableProject(selected, projects) {
  return projects.some(project => project.id === selected) ? selected : projects[0]?.id || "";
}
/** The organization of the project a link names, so opening the link switches to it; undefined when the session has no such project. */
export const projectOrganization = (projects, projectId) => projects.find(project => project.id === projectId)?.orgId;
/** The organization a Settings link names with `?organization=`, so opening it switches there; undefined unless the session belongs to it. */
export function settingsOrganization(organizations, hash) {
  const query = hash.startsWith("#settings") ? hash.indexOf("?") : -1;
  const id = query < 0 ? null : new URLSearchParams(hash.slice(query + 1)).get("organization");
  return organizations.find(organization => organization.id === id)?.id;
}
