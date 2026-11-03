export const projectSelectionKey = (userId, orgId) => `studio.project:${JSON.stringify([userId, orgId])}`;
export function availableProject(selected, projects) {
  return projects.some(project => project.id === selected) ? selected : projects[0]?.id || "";
}
