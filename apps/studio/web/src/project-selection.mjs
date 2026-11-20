export const projectSelectionKey = (userId, orgId) => `studio.project:${JSON.stringify([userId, orgId])}`;
export function availableProject(selected, projects) {
  return projects.some(project => project.id === selected) ? selected : projects[0]?.id || "";
}
/** The organization of the project a link names, so opening the link switches to it; undefined when the session has no such project. */
export const projectOrganization = (projects, projectId) => projects.find(project => project.id === projectId)?.orgId;
