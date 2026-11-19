/**
 * The name a person reads for a repository. An Our Git path is `system-<organization id>/<name>`,
 * and a created one ends in `-<creation id>`; both ids are dropped. Any other path, such as a
 * GitHub `owner/name`, is returned as it is. The full path stays the identifier everywhere else.
 */
export function repositoryLabel(fullName) {
  const ours = /^system-[0-9a-f]{32}\/(.+)$/.exec(fullName ?? '');
  return ours ? ours[1].replace(/-[0-9a-f]{32}$/, '') || ours[1] : fullName ?? '';
}
