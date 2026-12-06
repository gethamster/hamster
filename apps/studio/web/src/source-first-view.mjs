/**
 * The provider Source settings opens on. A project with repositories opens on its provider. An
 * empty project opens on Built-in Git when it already holds Built-in Git repositories or an
 * unfinished creation; otherwise on GitHub when the GitHub app is set up here, so people do not
 * take the Built-in Git import form for the way to connect GitHub. Without a usable GitHub app it
 * opens on Built-in Git where this installation can create a repository.
 * @param {{provider: 'github'|'our_git', repositories: unknown[], ourGitAvailable: boolean, ourGitCreationAvailable?: boolean, ourGitRepositories: unknown[], ourGitCreations?: unknown[]}} source
 * @param {boolean} githubReady the GitHub app is configured and usable for this project
 * @returns {'github'|'our_git'}
 */
export function firstView(source, githubReady) {
  if (source.repositories.length || !source.ourGitAvailable) return source.provider;
  if (source.ourGitRepositories.length || source.ourGitCreations?.length) return 'our_git';
  if (githubReady) return 'github';
  return source.ourGitCreationAvailable ? 'our_git' : source.provider;
}
