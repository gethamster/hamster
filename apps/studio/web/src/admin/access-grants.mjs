// The "Who has access" table: grants grouped by person or group, the filters above it and the count under it.

/** The role's shown name: an owner role reads as Owner. */
export const roleLabel = (name) => name.startsWith('Owner:') ? 'Owner' : name;

/** True when the grant has an expiry at or before `now`. */
export const isExpired = (grant, now = Date.now()) => !!grant.expires_at && new Date(grant.expires_at).getTime() <= now;

/** The role names to filter by, sorted, each once. */
export const roleOptions = (grants) => [...new Set(grants.map(grant => roleLabel(grant.roleName)))].sort((a, b) => a.localeCompare(b));

/** The grants the filters keep: inherited only when shown, and only `role` unless it is empty (All roles). */
export const filterGrants = (grants, { showInherited, role }) =>
  grants.filter(grant => (showInherited || grant.depth === 0) && (!role || roleLabel(grant.roleName) === role));

const subjectKey = (grant) => `${grant.subject_type}:${grant.subject_id}`;

/**
 * One entry per person or group, people first, each by name; inside one, direct grants first, then by role.
 * `name(grant)` and `email(grant)` give the subject's shown name and email (email may be empty).
 * @template {{ subject_type: string; subject_id: string; depth: number; roleName: string }} G
 * @param {G[]} grants
 * @param {{ name: (grant: G) => string; email?: (grant: G) => string | null | undefined }} options
 * @returns {{ key: string; isGroup: boolean; name: string; email: string; grants: G[] }[]}
 */
export function groupGrants(grants, { name, email = () => '' }) {
  const groups = new Map();
  for (const grant of grants) {
    const key = subjectKey(grant);
    const entry = groups.get(key) ?? { key, isGroup: grant.subject_type === 'group', name: name(grant), email: email(grant) || '', grants: [] };
    groups.set(key, { ...entry, grants: [...entry.grants, grant] });
  }
  return [...groups.values()]
    .map(entry => ({ ...entry, grants: [...entry.grants].sort((a, b) => a.depth - b.depth || roleLabel(a.roleName).localeCompare(roleLabel(b.roleName))) }))
    .sort((a, b) => Number(a.isGroup) - Number(b.isGroup) || a.name.localeCompare(b.name));
}

/** The footer line: totals over every grant loaded, then how many the filters show. */
export function accessSummary(grants, shown, now = Date.now()) {
  const subjects = new Set(grants.map(subjectKey));
  const groups = [...subjects].filter(key => key.startsWith('group:')).length;
  const counts = [
    [subjects.size - groups, 'person', 'people'],
    [groups, 'group', 'groups'],
    [grants.length, 'grant', 'grants'],
    [grants.filter(grant => grant.depth > 0).length, 'inherited', 'inherited'],
    [grants.filter(grant => grant.effect === 'deny').length, 'denied', 'denied'],
    [grants.filter(grant => isExpired(grant, now)).length, 'expired', 'expired'],
  ];
  return `${counts.map(([count, one, many]) => `${count} ${count === 1 ? one : many}`).join(' · ')} — showing ${shown} of ${grants.length}`;
}
