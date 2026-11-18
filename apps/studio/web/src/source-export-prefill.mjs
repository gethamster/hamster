const KINDS = ['github', 'gitlab', 'bitbucket', 'gitea'];

/**
 * The export form values a Source settings link carries: `#settings/projects/<id>/source?export=<kind>&remote=<address>`.
 * Returns null for any other link, an unknown host kind, or an address that is not https without a user name or password.
 * The link only fills the form. The person still enters the access token and saves.
 */
export function exportPrefill(hash) {
  const at = hash.indexOf('?');
  if (at < 0) return null;
  const query = new URLSearchParams(hash.slice(at + 1));
  const kind = query.get('export') ?? '';
  const remote = (query.get('remote') ?? '').trim();
  if (!KINDS.includes(kind)) return null;
  let address;
  try { address = new URL(remote); } catch { return null; }
  if (address.protocol !== 'https:' || address.username || address.password || !address.hostname) return null;
  return { kind, remote };
}

/** The host a token goes to, as the person should check it. Empty while the address is not complete. */
export function exportHost(remote) {
  try {
    const address = new URL(remote.trim());
    return address.protocol === 'https:' ? address.host : '';
  } catch { return ''; }
}

// Settings rewrites its hash when it opens, before the export form mounts, so the link is kept here
// as the page loads and each time the hash changes.
// ponytail: kept until the next link or reload, so reopening Source shows the same filled form; clear on save if that annoys.
let link = '';
const keep = () => { if (/^#settings\/projects\/[^/]+\/source\?/.test(location.hash)) link = location.hash; };
if (typeof window !== 'undefined') { keep(); window.addEventListener('hashchange', keep); }

/** The export form values of the last Source settings link followed, when that link was for this project. */
export function linkedExport(projectPath, hash = link) {
  const project = /^#settings\/projects\/([^/]+)\//.exec(hash)?.[1];
  return project && projectPath.includes(`/${project}/`) ? exportPrefill(hash) : null;
}
