export const projectSelectionKey = (userId, orgId) => `studio.project:${JSON.stringify([userId, orgId])}`;
export function availableProject(selected, projects) {
  return projects.some(project => project.id === selected) ? selected : projects[0]?.id || "";
}
/** The organization of the project a link names, so opening the link switches to it; undefined when the session has no such project. */
export const projectOrganization = (projects, projectId) => projects.find(project => project.id === projectId)?.orgId;
const namedOrganization = hash => {
  const query = /^#settings(?:\/[^?]*)?\?(.*)$/.exec(hash);
  return query ? new URLSearchParams(query[1]).get("organization") : null;
};
/** The organization a Settings link names with `?organization=`, so opening it switches there; undefined unless the session belongs to it. */
export const settingsOrganization = (organizations, hash) => organizations.find(organization => organization.id === namedOrganization(hash))?.id;
/** The page a Settings link opens: Appearance when it names an organization the session does not belong to, never the current organization's page under that link. */
export const settingsLinkPage = (organizations, hash, page) => namedOrganization(hash) && !settingsOrganization(organizations, hash) ? "appearance" : page;
