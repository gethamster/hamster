# Source connections

Studio owns project repository connections and records the repositories that threads check out.
Managed Releases remains optional and does not authorize source access.
The interface calls this instance’s Git hosting **Built-in Git**. Existing API paths
and source records retain `our-git` and `our_git`.

In Settings, **Instance → Source** configures the GitHub App, and
**Organization → Source** connects GitHub installations. **Personal → Source**
manages your GitHub account and Built-in Git access tokens. **Project → Source**
manages repositories, imports, and remote repositories for the selected project.
The Project switcher also selects the project for Dependencies, Variables and
secrets, and Telemetry.
Members who cannot administer the organization see Dependencies and Telemetry, and
Source when they hold Merge Git in the project.
Organization → Projects manages the projects themselves. Project page links
(`#settings/projects/<id>/<page>`) select their project when opened or reloaded.

Installation administrators can select **Manage App** below the connected
installations. Creating an App with no organization uses the administrator's
personal GitHub account; the new App is public. Changing Apps requires no
connected installations or members. Disconnecting GitHub for everyone removes
project repository selections as well as installation and member connections.
Review the confirmation before continuing, then reconnect GitHub and choose
project repositories again.
Disconnecting one installation also removes its project repository selections.

`GET /api/v1/admin/organizations/{org}/projects/{project}/source` reports the
current provider and repository selection. For Our Git it also reports each
connection’s revision and availability state, without credential values or
broker provider names. The endpoint requires Merge Git in the project.

## GitHub setup from chat

An organization administrator can connect GitHub with `update github/installations`.
A member who can merge Git changes in the project then chooses repositories with
`update source/repositories`. Each member authorizes
their own GitHub identity even when another member has already connected the
organization's installation. Any member links their own account with
`update github/account` by browser link, which finishes only in a browser signed in to
Studio as that member; an admin of this instance may also use a device code. It never
connects an installation. An admin's device code links whichever GitHub account approves
it. A link made by device code while any member could start one stays until it is unlinked.

`read source` and `read source/repositories` report the member's device
authorization progress independently of that installation. All authorization
guidance comes from the same decision, including selected-repository binder
recovery. Unknown member authorization calls for retrying the read, regardless of
the device row. With known authorization, a waiting attempt reports waiting and
its absolute expiry, without starting another attempt or returning its code or link.
Expired and failed attempts need new authorization only when the member is known
to be missing authorization; `githubDeviceDetail` retains the failure context.
Retained `githubConnectionError` URLs do not open or reroute settings or override the current authorization guidance.

Device attempts use the existing per-organization, per-member storage for their
handle, absolute expiry and progress; no new schema is added. In each organization a member
has one waiting code at a time: a personal link starts nothing while that member's install
code waits there, and an install replaces a waiting personal code and links the account too,
so an admin's guidance offers the install while only a personal code waits. A personal
link's stored handle carries a `link:` mark, which no holder issues. A Studio that predates
it redeems nothing with that row: in key mode (tested) it never claims the row, since it
claims only handles it holds; in access mode it sends the marked handle to sandbox access,
which answers that it holds none, and leaves the row unredeemed until its 60-second claim
lease lapses and a current Studio claims it. The public `userCode` and `verificationUri` are returned only once, by the
live authorization-start response, and are not persisted. Another process or a
Studio restart can report waiting and absolute expiry but cannot redisplay them.
If the person has the original code and verification URI, use them; otherwise wait
until the attempt finishes or expires. Missing display metadata must never instruct
restarting authorization while the attempt is still waiting.
The stored expiry and the start response use the same absolute deadline, anchored
before the request to GitHub, including any later connection-pool wait.
Readers can show expired after the approval deadline while an accepted redemption
is finalizing; a successful settlement of the same waiting handle reports connected.
The secret device code stays in the GitHub App holder's memory, not in Studio's SQL
metadata. Key-mode processes claim only handles they hold; Access-mode processes
can redeem through the remote holder. A missing local secret never ends an attempt.
Claims reserve a 60-second lease and renew it every 20 seconds through redemption
and finalization. Healthy renewal prevents overlapping claims; if renewal fails or
stalls beyond the lease, the original work continues unfenced and another worker
can claim the same handle. Nothing fences or cancels that work.
Pending approval returns to the current polling interval. Any process may expire
a waiting row after its approval deadline only once its claim lease has lapsed.
While the same handle remains waiting, an accepted redemption records its actual
finalization outcome, connected or failed, even after the approval deadline.
If its lease lapses and another worker expires the attempt first, the unfenced
finalization can still write the credential, but its settlement and connected notice
are suppressed. The person sees an expired attempt and can start a new one.
In key mode, restarting the holder loses the secret; the attempt cannot complete
and expires after its deadline and last lease lapse.
A new attempt replaces the previous one for that organization and member.
Successful settlement removes the attempt, and normal cleanup removes old attempts.

The updated holder increases its interval by five seconds for every GitHub `slow_down`
and enforces it before contacting GitHub, including for older Studio clients.
An older holder does not have the new in-flight guard. Studio keeps the returned
interval in the existing `poll_seconds` field; `next_poll_at` represents either the
next scheduled poll or an active claim's lease. An older holder that sends no interval
leaves Studio's existing pace unchanged; adaptive feedback needs the holder upgrade too.
Plain pending polls stay quiet; other OAuth outcomes log a safe result
code and the interval, never an approval code, secret, token or handle.
The Access-mode holder is the separately released `sandbox-access` executable;
upgrading Studio alone does not replace its compiled GitHub authority.

Failure notification delivery never blocks a replacement code: before each send
and retry, Studio checks the stored handle, effective progress and absolute expiry
against the failure being delivered. A replaced attempt is dropped while the row
shows its replacement; currency can only be checked while a matching row exists.
Success is emitted at handle-matched settlement without a durable marker. Once the
row is gone, delayed or retried success cannot be distinguished as the latest
attempt's outcome. No notification lock or database transaction is held across
delivery; a request already in flight when its attempt changes is not recalled.
Personal identity callbacks retain their personal purpose: they never become
installation recovery because the member is an administrator. Personal failure
notifications keep the member's existing cross-organization subscriptions and
include no organization's pending device code or verification link.

A rejected repository selection includes an authorization `refreshStep` only when
the member's repository reach is missing or stale. Input errors, including more
than ten repositories or a nonexistent base branch, require correcting the
selection, not reauthorizing GitHub. A repository not listed because GitHub did not
list its account on that call is not called out of reach: the refusal names the
account, asks to call again when GitHub was unavailable or else to follow that
account's step in `unreachableAccounts`, and asks for no new authorization.

If the member who bound a selected repository was deleted, an authorized
member can claim that repository by naming it again in one
`update source/repositories` call. Studio checks that member's current
GitHub access before changing the binding. A surviving binder is never replaced
by repeating the selection, and the bot still requires a nonempty selection.

## Git permissions

Git access uses Studio's normal role and project grants. In **Settings →
Organization → Roles**, select **Read Git**, **Write Git**, or **Merge Git**
when defining a role. Choose the project in Settings’ **Project** selector,
then assign the role to a person or group in **Organization → Access**.
Project access does not offer roles that include **Manage organization**.
Guests receive direct access to work artifacts, not projects.
View and Manage access let a member open the selected project's Access page. Granting or revoking a role additionally requires delegation authority for every permission in that role; changing inheritance requires the broader delegation ceiling.
People, Groups, and Roles still require **Manage organization**.
Inherited organization grants are visible but cannot be changed on this page.
Organization grants inherit into projects; explicit denials, grant expiration,
and suspended membership apply to Git as they do to other project operations.

| Permission | Operations |
| --- | --- |
| Read Git | Clone, fetch, browse repository content, and read Source changes |
| Write Git | Push branches (not the base branch, `threads/*` or tags), and accept or reject thread changes in Releases |
| Merge Git | Approve reviewed Source changes or imported revisions, which merges them into the base branch |

Grant Read Git alongside Write Git and Merge Git when a person needs the full
workflow. The base branch is the one the repository was enrolled or created with
(`main` unless chosen otherwise). **People push branches; only changes move the base
branch** (decision `c54d5743`). A person with Write Git pushes any branch except:

- the base branch: it moves when a person with Merge Git approves a change. Only an
  Admin of a project that connects the repository (Merge Git and Manage access) may
  still push a fast-forward update to it directly; Studio forwards that push with the
  merger credential. A dedicated Our Git settings page is the likely future home of
  this choice.
- `threads/*`: reserved for delivery sandboxes.
- tags and any ref outside `refs/heads/`: Releases manages them.

Studio refuses such a push before forwarding any ref, in Git's own report, so Git
shows the reason, for example `! [remote rejected] main -> main (The base branch
changes only through a change. Push another branch, then raise it as a change on its
thread.)`. Every push checks the current project grants. A branch named `main` in a
repository whose base branch differs is an ordinary branch. Studio refuses any push
that deletes the base branch, whatever the pusher's grants; in a repository Studio
never enrolled, it refuses deleting `main`. Coding sessions push only thread branches:
a push with the delivery credential (`STUDIO_OUR_GIT_DELIVERY_TOKEN` or
`STUDIO_OUR_GIT_ENROLL_TOKEN`, under any name the Git service has for it) may create or
update branches named exactly
`threads/<thread id>`, and Hamster opens changes from them. Studio refuses any other ref,
a branch below a thread's branch included, and any deletion, in Git's own report.
Other installation services keep their host-level authority.
A thread's own sign-in (`hot_`) is for one repository. Studio checks it itself, as it checks
a member's, and forwards the request with the delivery credential. It reads the repository,
and while the thread's work goes on it creates or updates `threads/<thread id>` there and
nothing else. Each authorized push keeps `git.push.authorized` with `threadId`. Studio
stores its SHA-256 hash; the token itself is only at the sandbox gateway, under the
repository's variable. It ends when the thread's sandbox is deleted. Like a member's token,
it works only where `/git/` reaches Studio's own route.

At its start Studio asks its Git service who the delivery credential is, and logs one
warning when neither setting is there, when the Git service knows no name for a
credential, when that name is not in `STUDIO_GIT_SERVICE_PRINCIPALS_JSON`, or when it is
also in `STUDIO_GIT_MERGE_SERVICE_PRINCIPALS_JSON`. The warning names the setting, never
its value. The start does not wait for the answer.

On repositories Studio creates, the Git host also refuses deleting the base
branch, force-pushing any branch, and any write to `threads/*` except by the
delivery and Source principals (`system-source-no-delete`,
`system-source-no-force`, `system-source-threads`); protected tag rewrites remain
prohibited by the Git host. GitHub retains its existing authorization.

An Admin's direct push does not create a Source approval record. Review the imported
revision through Source before using it with managed Releases.

### Members' Git credentials

A member signs Git in with a **Git access token**: a personal, expiring token that
Studio issues and checks itself, on every install. It starts with `hog_`, so secret
scanners and log redaction can find it, and Studio stores only its SHA-256 hash. It
carries no rights of its own: each Git request uses the member's current project
rights in every project that connects the repository, and its ceiling (`read` or
`write`) can only lower them. A role change, a denial, a suspension or a removal
applies at the next request. Revoking it, or its expiry, makes the next request
answer 401, so Git asks its credential helper again.

Git sends it as HTTP Basic (any user name, the token as password) or as a Bearer
credential. Studio forwards the request to the Git service with an installation
credential, never the member's token: `read` for fetches, and `member` for pushes.
Studio derives the `member` token from `STUDIO_OUR_GIT_MERGE_TOKEN` and gives it
only to the Git service it runs, as a write principal in no service list and no
rule's bypass, so the Git service itself refuses it the base branch and `threads/*`.
A Git service Studio does not run takes `STUDIO_OUR_GIT_MEMBER_TOKEN` from its
operator; until it has one, members' pushes go on as `delivery`, still under
Studio's checks.

- **Issue.** The agent kit's Git helper uses OAuth 2.0 with PKCE: client
  `hamster-git`, a loopback redirect on any port, resource `<origin>/git`, scope
  `git:write` or `git:read`, and an optional `label` naming the machine. The member
  approves on Studio's consent page; `/oauth/token` returns the token, valid 30
  days, with `scope` and `expires_in`. A member can also select **Create access token**
  under **Settings → Personal → Source → Built-in Git access**
  (`POST /api/v1/git-connections` with `label`, `ceiling` and `expiresInDays` 7 or
  30); the token is shown once. A member holds at most 20 active Git connections and
  creates at most 10 an hour. No MCP route issues or returns one.
- **Issue on a machine with no browser.** An SSH box or a container uses the OAuth
  2.0 device authorization grant (RFC 8628) with the same client, resource and scopes.
  `POST /oauth/device_authorization` (form: `client_id=hamster-git`, `scope`,
  `resource`, optional `label`) returns `device_code`, `user_code` (eight consonants
  shown as `BCDF-GHJK`), `verification_uri` (`<origin>/device`),
  `verification_uri_complete`, `expires_in` 600 and `interval` 5. The machine prints the
  address and the code, and polls `/oauth/token` with `grant_type`
  `urn:ietf:params:oauth:grant-type:device_code`, `client_id` and `device_code`. Until
  the member answers, it gets `authorization_pending`; a poll sooner than `interval`
  gets `slow_down` and five more seconds. The member opens the address in any browser,
  signs in, and sees the code, the machine's label, the address it asked from and how
  long ago, the access asked for and the 30-day life; they allow or deny. Allowed, the
  next poll returns the same `hog_` token as the browser sign-in, once. Denied or past
  10 minutes, the poll gets `access_denied` or `expired_token`. Studio stores both
  codes only as hashes. One client address gets at most 10 codes a minute, the
  instance holds at most 1,000 open requests, and a member can try at most 10 codes a
  minute on the approval page. The authorization server metadata names
  `device_authorization_endpoint`.
- **List and revoke.** `GET /api/v1/git-connections` lists the member's own
  (`label`, `ceiling`, `createdAt`, `expiresAt`, `lastUsedAt`, `lastUsedAddress`,
  `status`, `issuedBy`) with `gitUrl`. `DELETE /api/v1/git-connections/<id>` revokes
  one; `DELETE /api/v1/git-connections?memberId=<id>` revokes all of a member's, for an
  admin (Manage access) of one of that member's organizations. `POST /oauth/revoke`
  (RFC 7009, `token=<token>`) revokes the presented token.
- **Audit.** Each organization the member belongs to records
  `git.credential.issued`, `git.credential.revoked` and `git.credential.used` (at most
  once a minute per connection, with the client address and read or write); each
  authorized push keeps `git.push.authorized` with `gitConnectionId`.
- **Limits.** After 20 failed Git token checks in a minute from one client address,
  Studio answers 429 to every Git token from it until the minute ends.

ZITADEL remains the identity and tenant-membership authority. Fine-grained Git
permissions remain in Studio's role model. Each human Git authorization checks
the current verified ZITADEL identity and Studio grant, including revocation;
an email-domain allowlist alone does not grant project access.

Studio serves `/git/` itself. It authorizes each request, then forwards it to the
Git service on loopback, so an installation needs no Git rules in its edge: the
edge passes `/git/` to Studio like any other path. A clone or push is large and
slow, so on `/git/` the edge must allow large request bodies, must not buffer
requests or responses, and must allow a transfer to run for an hour. Without `STUDIO_GIT_AUTH_URL`
Studio answers `/git/` with 404. Pushes use the canonical
`/git/<owner>/<repository>.git` form.

Studio can also start the Git service itself. `STUDIO_OUR_GIT_PROGRAM` names the
service program; the Studio image sets it. Where `STUDIO_GIT_AUTH_URL` is also set,
Studio starts it as its own child process on the address in
`STUDIO_GIT_AUTH_URL`, gives it the `source`, `delivery` and `read` principals from
`STUDIO_OUR_GIT_MERGE_TOKEN`, `STUDIO_OUR_GIT_DELIVERY_TOKEN` and
`STUDIO_OUR_GIT_READ_TOKEN`, and the `member` principal of members' pushes
([Members' Git credentials](#members-git-credentials)), and starts it again when it stops. The service reads
its storage settings (`WALGIT__STORE__*`, `WALGIT__CACHE__*`) from Studio's
environment. Keep its cache directory on disk, not in memory.

The service shares Studio's memory limit, and a container that reaches its limit
is stopped whole. Studio therefore stops the service when the container's memory
that cannot be dropped reaches 80% of the limit, and lets at most two Git transfers
run per repository at once. While the service restarts, `/git/` answers 503. This
guard is not absolute: a jump to the limit in less than a fifth of a second still
stops the container. Give Studio room for the service: a 400 MB push used about
430 MiB.

The Git service starts its answer to an accepted push before it has read the whole
upload. nginx stops sending an upload once the answer starts, so Studio holds an
accepting answer until it has forwarded the upload. A refusal goes back at once.

An edge that already applies [the authorization configuration](../deploy/git-access.nginx.conf)
keeps working for credentials the Git service issues: Studio still serves the two
internal routes that file calls. Do not add that file to a new installation. A
member's Git connection works only through Studio's own `/git/` route, because the
edge passes the member's token on to the Git service, which does not know it. The
edge's check therefore answers 403 to a `hog_` token (not 401, which would make Git's
helper sign in again in a loop). Move such an installation with
[Moving an edge-routed Git service to Studio's route](#moving-an-edge-routed-git-service-to-studios-route). Set `STUDIO_GIT_AUTH_URL` to the Git service's loopback
`/_auth/me` URL and `STUDIO_BOOTSTRAP_ORGANIZATION_ID` to the owning organization.
`STUDIO_GIT_SERVICE_PRINCIPALS_JSON` explicitly lists existing installation
service principals whose Git credentials retain their host-level authority.
Never put human email addresses in that list. Studio verifies the original
credential with the private Git service rather than trusting caller-supplied
identity headers. Keep the Git service private so clients cannot bypass Studio. Authorization failures deny the operation.

The receive-pack route also passes through Studio, which reads only the bounded
Git command prelude and streams the pack unchanged. Configure the existing
`STUDIO_OUR_GIT_MERGE_TOKEN` and list its authenticated service principal in
`STUDIO_GIT_MERGE_SERVICE_PRINCIPALS_JSON`. This separate service list names
installation principals allowed to merge, not people. Keep the host's base-branch
create and update rule restricted to those merger services, remove human bypass
lists, and give no principal a bypass for deleting the base branch. Repositories
Studio created before its `system-source-no-delete` rule existed carry a
`system-source-main` rule that also lists `delete` with the merger bypass. After
it starts, Studio replaces exactly those rules with the ones repository creation now
sets, using `STUDIO_OUR_GIT_MERGE_TOKEN`. That includes rules written for a Source
principal the installation has since rotated away from; Studio logs the previous
principal. In the same way, repositories created before `system-source-threads`
existed gain that rule once. It preserves any other policy an operator changed and logs the
repository. A repository it cannot check stays unchecked: Studio logs a warning
and retries it every minute until the check succeeds. That happens when the host is
unreachable or refuses the credential, when `STUDIO_OUR_GIT_MERGE_TOKEN` is missing
or invalid, and when the repository's stored remote cannot be parsed. The last two
are configuration errors to fix.
An Admin's base-branch push uses that merger credential only after the current
Write Git, Merge Git and Manage access checks. Studio records the human actor and ref
commands as an authorized attempt; the Git receive result determines whether
the push actually succeeded. Other host protections still evaluate normally.
The merger principal must not bypass protected refs beyond the base branch.

Where an edge still carries the nginx rules, install the receive-pack proxy before
any broader canonical-repository nginx regex, route both URL families through it,
and keep request buffering disabled.
Compressed receive-pack bodies and malformed or oversized command preludes
are rejected; the Git pack itself is streamed.

### Moving an edge-routed Git service to Studio's route

Some installations run the Git service themselves, route `/git/` to it in their edge
with the authorization configuration above, and let the Git service sign people in
with its own OIDC sign-in and personal access tokens. Members' Git connections are the
common path on every install. The move keeps everyone's current access at each step:

1. **Give the Git service the `member` principal.** Add a write principal named
   `member` (not admin, in no policy bypass) to the Git service's token list, with a
   new random token. Set the same token as `STUDIO_OUR_GIT_MEMBER_TOKEN` for Studio.
   Do not list `member` in `STUDIO_GIT_SERVICE_PRINCIPALS_JSON`. Check that
   `STUDIO_OUR_GIT_READ_TOKEN` names a read principal. Restart both.
2. **Route `/git/` to Studio.** Remove the edge's `location /git/` block and its
   receive-pack location, so `/git/` reaches Studio like any other path. A Standalone
   release that routes `/git/` to Studio itself does this. Studio then checks every
   request: a token the Git service issued is still asked of the Git service
   (`/_auth/me`), so existing personal tokens keep working, and a `hog_` token is
   checked by Studio and forwarded as `read` or `member`.
3. **Move people.** Each member installs the agent kit, whose Git helper signs in in
   the browser (or with the device sign-in on a machine without one), or creates a Git
   credential in Settings → Personal → Source → Built-in Git access. The Git connections list shows who has moved.
4. **Retire the Git service's own sign-in.** When nobody depends on a personal token
   any more, switch the Git service back to token mode
   and remove the edge locations that serve its sign-in and token pages. Its personal
   tokens then fail with 401 and Git asks for a credential again. Service principals
   and the paths they use do not change.

Upgrading does not expand existing roles or grant Git access automatically.
An organization administrator assigns the desired role to existing members.

## Our Git enrollment

Our Git enrollment is available to organization administrators through
`POST /api/v1/admin/organizations/{org}/projects/{project}/source/our-git`.
The request contains `operationId` (UUID), `fullName` (`owner/repository`),
`baseBranch`, and `token`. Keep the operation ID and public configuration fixed
when retrying. A completed retry returns the existing repository identity.

An installation that holds an Our Git credential (`STUDIO_OUR_GIT_MERGE_TOKEN` or
`STUDIO_OUR_GIT_ENROLL_TOKEN`) serves Our Git under `/git/` on its public origin
(`STUDIO_PUBLIC_ORIGIN`), and Studio resolves every repository and API path
beneath that base. `STUDIO_OUR_GIT_URL` names another base URL instead, with no
credentials, query, or fragment, as local development does for its own Our Git
host. Without a credential or that setting the installation has no Our Git. `STUDIO_OUR_GIT_ALLOWED_IPS` optionally
supplies a JSON list of exact service IP addresses. Plain HTTP requires explicit
private addresses. Loopback, link-local, wildcard, and multicast addresses are
not valid credential destinations. Existing sandbox-access configuration must
point to an OpenShell installation supporting the `our-git` provider profile.

A local installation's public origin is on loopback, which thread sandboxes cannot
reach. `STUDIO_GIT_LISTEN` names a private address and port of this machine on the
container network the sandboxes use, such as `192.168.139.3:17411` (OrbStack's
`bridge100` on a Mac, `docker0` on Linux). Studio then opens a second listener
there that serves only `/git/`, with the same checks as `/git/` on its own
listener; every other path answers 404. With a loopback public origin and no
`STUDIO_OUR_GIT_URL`, that listener is the Our Git base, and its address is the
one a sandbox's credential may reach unless `STUDIO_OUR_GIT_ALLOWED_IPS` says
otherwise. Studio refuses a wildcard, loopback, link-local or public address for
it, and runs without the listener when it cannot bind it. The native installer
sets it when the machine has such a bridge.


Source lists read the native Our Git branch and commit-metadata APIs. Studio's
own Our Git traffic (these API reads, and every Git fetch and `ls-remote` it
runs with an installation credential) goes to an internal address when there
is one, not out through the public origin and back. With a loopback
`STUDIO_GIT_AUTH_URL`, that address is the Git service's loopback origin, which
`/git/` on the public origin forwards to. The operator may instead set
`STUDIO_OUR_GIT_API_URL` to a private origin ending in `/`, or to the public
Our Git base to turn the internal route off. Studio logs the route it uses
once at start ("Studio reaches Our Git internally"). Either applies only to repositories whose stored
origin matches the installation's Our Git base. Stored repository identities and
URLs remain canonical: Git rewrites the address per command. Plain HTTP for the
internal address is limited to loopback. It must serve the same repositories and
enforce the same bearer authentication. Studio's own pushes go to `/git/` on its
own listener over loopback instead, so the receive checks still
guard the base branch and move the refs version that Releases lists read.

Each list refresh reads current branch heads and performs the existing live
permission checks, once per repository for a list. Immutable commit-parent edges are
held in a process-local cache of at most 64 MiB (least recently read first) and saved
in `source_commit_edges`, so a restart or another replica loads them instead of reading
the history from Our Git again. A read that times out keeps what it learned. Studio reads
at most 200,000 commits of one repository. An edge is never updated: its sha names it.
Each push through Studio's `/git/` route raises a per-repository version in
`source_repository_refs` (once before the push is forwarded, once when its response ends).
A list poll reads that version first. If it matches the version of the last list for the
same repository, base branch, and threads, and that list is under 30 seconds old, the poll
asks Our Git nothing. A push through Studio shows in the next poll after its response
ends. A change to Our Git that does not pass through Studio shows within 30 seconds.
Review, submission, and approval continue to fetch and verify exact Git revisions.

Enrollment verifies that the credential can read the requested branch before
storing it through OpenShell. PostgreSQL contains public connection metadata and
provider identities; responses never include the token. A failed or interrupted
enrollment retains its operation identity and can be retried. Source providers
are excluded from model-provider listing and selection.

Enrollment does not select the repository, attach it to a thread, or approve a
merge. Those Source operations are separate. Source settings exposes connection,
selection, submission review, and approval.

`PUT /api/v1/admin/organizations/{org}/projects/{project}/source/our-git/selection`
replaces the selection using `{ "repositoryIds": ["UUID"] }`. Send an empty list to
clear the selection. The single-repository request `{ "repositoryId": "UUID" }`
adds that repository to the selection or changes its base branch when the same
repository is already selected through another enrollment. Each repository has
one base branch within a selection.

A project uses its selected Our Git repositories, or its GitHub repositories
when the Our Git selection is empty. Source settings opens on the active
provider. Saving a GitHub selection clears the Our Git selection. Chief and
threads use the project’s current selection to find repositories as needed.

When the installation configures `STUDIO_OUR_GIT_ENROLL_TOKEN`, Source settings
lists the Our Git repositories that credential can see, through
`GET .../source/our-git/available` (Merge Git in the project). Choose
repositories and their base branches, then save the selection. Studio enrolls
any newly selected repository with installation access. The list leaves out, and
installation access refuses, a repository under another organization's own owner
(`system-<organization id>`); repositories under any other owner are the
installation's and every organization may connect them. **Create
repository** creates a new one. A member with Merge Git in the project chooses,
creates and connects repositories. A repository that no project of the
organization has connected yet goes to the first project that connects it; a
repository another project already owns also needs Merge Git in that project.
Only administrators enroll a repository directly through `POST .../source/our-git`
(with a delivery token), and only administrators connect GitHub installations or
export a repository to another host.
`POST .../source/our-git/installation` follows the member rule above.

## Import from another Git host

A project needs no GitHub connection. An organization administrator can start
its Our Git repository as a copy of a repository on GitHub, GitLab, Bitbucket,
Gitea or Forgejo: `POST …/source/our-git/create` takes an optional `from` with
`kind`, `remote` (the repository's HTTPS address) and `token` (an access token
that can read it). Studio copies the branch named by `baseBranch`, with its
history, into the new repository. Studio reads the branch with the token before
it creates anything, so a wrong address, branch or token leaves no repository.
The address rules are the same as for an export. The token is used for this one
copy and is not stored. To keep the other host updated after each merge, connect
it as an export target; the Settings form offers this in the same step.

The copy runs inside the request, for at most ten minutes for each of the fetch
and the push. If the copy fails after the repository was reserved, import again
with a new name; an unfinished repository that is resumed gets a first commit,
not the copy.

## Export to another Git host

A Built-in Git repository can keep a remote copy on GitHub, GitLab, Bitbucket,
Gitea or Forgejo. In project Source settings, select **Connect remote** under
**Remote repositories**. When a managed thread submits a change for review, Studio
pushes its branch there and opens a remote pull request. Review and merge in Studio.
Studio then pushes the base branch to the remote with the same commits,
fast-forward only. It never reads changes back from the remote.

An organization administrator connects the copy with
`PUT /api/v1/admin/organizations/{org}/projects/{project}/source/our-git/repositories/{repository}/export`.
The request contains `kind` (`github`, `gitlab`, `bitbucket` or `gitea`; use
`gitea` for Forgejo), `remote` (the repository's HTTPS address, with no
credential in it) and `token` (an access token that can write to that
repository). Studio reads the repository with the token before it stores
anything, so a wrong address, or a token that cannot read the repository, is
refused at once. A token that can read but not write is found at the first push,
which reports `failed`. `DELETE` on the same
path removes the copy's connection and revokes the stored token; the repository
on the other host is not changed.

An organization administrator's agent can set up the same flow through the System
MCP. By default the access token does not pass through chat or the MCP.
`create source/our-git/repositories?key=<key>` creates a repository in Our Git
with a first commit, enrolls it and selects it, as the Source settings "Create
repository" flow does. `update source/export?kind=<host>&remote=<address>` with
no body checks the host kind and the address with the same rules as the request
above, but without a token and without contacting the other host.
It stores nothing, and returns `connectUrl`: the Source settings page with the
export form filled in (`#settings/projects/{project}/source?export=<kind>&remote=<address>`).
The person checks the host shown, pastes the token and saves; the form never
submits itself. The agent then waits with `read source?wait=export&remote=<address>`,
which holds up to 45 seconds until the copy is `current`, `failed` or `diverged`.
A person who prefers to paste the token in chat can: the same call with the token
as body runs the request above for the selected repository. The agent says first
that the token then stays in the chat's history. A token for the address already
connected replaces the stored one; another address is refused until the export
is removed, so one call cannot move the team's export.
`update source/export/removal` removes the connection as `DELETE` does. These paths name
no repository, so they refuse while the project has more than one; the changes on
`settings/project/source` name one. An agent can set `mirror_only`,
but the person turns on `two_way` in Settings. After an
agent submits a change in an Our Git repository with no copy, the result carries
an `exportOffer`; a change submitted before the copy is connected gets its pull
request once the copy exists.

The token is kept in the app secret store, encrypted in Studio's database with
the install's key, as
[Build variables and secrets](managed-releases.md#build-variables-and-secrets) describes. An installation
without that store reports `exportAvailable: false` in the Source status and
refuses the request. Studio accepts only a host whose every address is public,
and connects Git to the address it checked. Only the selected repository of a
project that is not archived is pushed. A hosted tenant's Studio reaches
public addresses on port 443 only, so a host on another port works only on an
installation with open outbound access. For a Git host on a developer's own
machine, `STUDIO_DEV_SOURCE_EXPORT=loopback` admits a loopback address, and only
while Studio itself is bound to a loopback address with a local origin.

The Source status lists each copy under `exports` with its `state`:

- `pending`: connected, and the first push has not finished.
- `current`: the other host has the newest merged revision.
- `failed`: the push did not complete. Studio tries again after one minute, then
  waits twice as long after each failure, up to about one hour. Check the address
  and that the token can write. Saving the target again starts a push at once.
- `diverged`: the branch on the other host has commits that Our Git does not
  have. Automatic pushes stay fast-forward only and never force-push. An
  organization administrator can recover by running an explicit force-sync
  (`POST /api/v1/admin/organizations/{org}/projects/{project}/source/our-git/repositories/{repository}/export/force-sync`,
  or **Force-sync from Hamster** in Source settings) to overwrite the diverged
  remote base branch with Our Git's current tip (audited as
  `source.export.force_sync`), or by removing those commits on the other host.
  Studio tries fast-forward again every ten minutes.

### Pull requests on the other host

When a change is submitted for approval, Studio pushes the thread's branch
(`threads/<thread>`) to the other host and opens a pull request there into the
base branch. The pull request is a copy for people who work on that host. Its
text links to the thread, and the change in Supabuild shows `url`, the pull
request's address. Review, approval and merge stay in Supabuild; Studio reads
nothing back from the pull request.

- A new submission of the same thread updates the same branch and pull request.
- A rejected change closes its pull request.
- After the merge in Supabuild, the base branch push brings the same commits to
  the other host. GitHub, GitLab and Bitbucket Cloud then show the pull request as
  merged. Gitea, Forgejo and Bitbucket Server receive a merge comment with the
  merge commit (and Gitea, Forgejo, or a still-open Bitbucket Server PR are
  closed/declined).

The token must be able to write pull requests as well as repository contents.
Studio calls the host's own API with it: `api.github.com` for GitHub, `/api/v3`
on a GitHub Enterprise host, `/api/v4` (including relative URL path prefixes on
self-hosted instances) on a GitLab host, `api.bitbucket.org` for Bitbucket
Cloud, `/rest/api/1.0/projects/{project}/repos/{repo}` for Bitbucket Server /
Data Center (`/scm/<project>/<repo>.git` or `/projects/<project>/repos/<repo>`
addresses), and paginated `/api/v1` calls on a Gitea or Forgejo host. A call that
fails is tried again after one minute, then with longer waits up to about one
hour. Replacing or removing the export target leaves the pull requests on the
old host as they are.

Protect the base branch on the other host so that only the token can write to
it. Do not merge the pull request there: a commit that only the other host has
makes the copy `diverged`. A commit that reaches Our Git outside a Supabuild merge is pushed with the
next merge.

### Export bare cache

Studio keeps a per-repository bare Git cache so base-branch and pull-request
exports fetch incrementally from Our Git without persisting credentials or
remote URLs in `.git/config`.

- **Location:** `STUDIO_SOURCE_EXPORT_CACHE_DIR` when set; otherwise
  `<STUDIO_DATA_DIR>/source-export-cache`; otherwise a sibling
  `source-export-cache` directory beside `WALGIT__CACHE__DIR` (keeping the cache
  on the same persistent volume as Our Git's cache); otherwise
  `<temp_dir>/studio-source-export-cache`.
- **Periodic compaction:** Under each repository's exclusive lock, Studio runs
  `git gc --prune=now --quiet` (with a 120-second timeout and no credentials in
  its environment) every 25 exports (`STUDIO_SOURCE_EXPORT_CACHE_GC_EVERY`) or
  24 hours (`STUDIO_SOURCE_EXPORT_CACHE_GC_INTERVAL_SECS`). A compaction failure
  logs a warning and never fails the export push.
- **Size cap, orphan pruning, and idle eviction:** A background maintenance
  sweep runs on startup, every 5 minutes
  (`STUDIO_SOURCE_EXPORT_CACHE_SWEEP_INTERVAL_SECS`), and at most once per
  minute after exports. On startup and every 5-minute sweep, Studio queries
  Postgres for active, selected, unarchived export targets and immediately
  prunes any orphaned cache directories not in that set (skipping orphan
  pruning cleanly if the database query fails so transient errors never wipe
  live caches). The sweep then evicts repositories idle for 7 days
  (`STUDIO_SOURCE_EXPORT_CACHE_IDLE_TTL_SECS`), followed by
  least-recently-used repositories until total size is at or below 2 GiB
  (`STUDIO_SOURCE_EXPORT_CACHE_MAX_BYTES`, accepting plain bytes or `K`/`M`/`G`
  / `KiB`/`MiB`/`GiB` suffixes). Eviction skips any repository holding an
  in-flight export lock. Studio also removes a repository's cache immediately
  when its export target is disconnected, the repository is deselected or
  revoked, the project switches to GitHub, or the project is archived. An
  evicted repository re-initializes its cache transparently on the next export.

## Commit authorship

Thread commits are authored as the member who started the thread, for both
providers. A member with a linked GitHub account commits as their GitHub
`id+login@users.noreply.github.com` identity, so Our Git commits mirrored to
GitHub attribute to the same account. Otherwise Studio uses the member's name
and email. Without either, Our Git commits use `System delivery`. On GitHub,
the thread pushes its branch and opens the pull request with that member's own
GitHub account, so they need write access to the repository on GitHub; Studio
asks GitHub whether that member can push to each repository the thread lists.
A delivery run checks that before it checks out repositories, and checks the
thread's existing checkouts again at the first turn of every round. When the
member can push to none of the repositories it would work on, because they lack
write access, have no linked GitHub account, or the GitHub App's installation no
longer includes the repository, the run stops before the work and asks the
member. Otherwise the session's task names each repository they cannot push to,
with that reason. Studio waits at most 10 seconds for GitHub's answers; then it
lists the repositories without a push answer, the work runs, and a refused push is
reported as blocked. So the check can add up to 10 seconds to the first turn of a
round on a thread that already has checkouts. Where sandbox access holds the
GitHub App, each list spends one call from this instance's GitHub window, which
token rotation and account linking also use. A team whose members cannot have
write access on GitHub can use Our Git with a copy on GitHub instead.

## Merged revisions

`POST /api/v1/admin/organizations/{org}/projects/{project}/source/github/refresh`
reads the project's selected GitHub branches using repository-scoped App tokens.
Only a completed pull request whose final merge commit is the branch tip can
produce an observation. The repository ID, branch, commit, tree, PR reference,
and merge time are retained together. Duplicate observations keep one identity;
conflicting evidence cannot replace it. The request reports repositories that
could not be read so they can be retried without losing successful records.

`GET /api/v1/admin/organizations/{org}/projects/{project}/source/merged-revisions`
returns the 50 most recently observed revisions. Both operations require
organization administration. They work independently of managed Releases and
never modify source refs or start a build.

## Our Git review and merge

The operator configures `STUDIO_OUR_GIT_MERGE_TOKEN` for the Source service and
`STUDIO_OUR_GIT_READ_TOKEN` for release source reads. Configure the Git host so
only the Source principal can advance the selected base branch, and reject
non-fast-forward updates. Delivery's OpenShell token must not have that bypass;
the release token must be read-only. These service credentials never enter a
thread environment. Existing repositories and their stricter policies are retained.
Repository creation is available in Source settings when the installation also
configures `STUDIO_OUR_GIT_DELIVERY_TOKEN`.

A Thread lists current project repositories and checks out only the ones it
needs under `/sandbox/repos`. Each checkout uses its repository’s base branch
and has a local `threads/<thread UUID>` branch. Chief can inspect connected
repositories through its read-only research tools.

Push the Thread branch in each changed repository. A fresh checkout starts the
branch from the current base branch; a resumed Thread tracks its pushed branch.

**Releases → Changes** lists each Thread branch with only its own changes: the
file list, line counts, and patch compare its head with the merge base of the
branch and the current base branch, never with the base branch's tip, so commits
that reached the base after the Thread started do not appear as removals. This
applies to held changes too.

A change's patch and line counts are kept in `source_change_patches` by
repository, head commit, base commit and format, when the branch is raised or
submitted, when Studio brings a submitted Thread up to date, or on the first
review that reads them from Our Git. A merged
change's review then reads no Git. A merged Thread change has nothing of its
own to show and keeps no row; an available one is kept against its base, which
is where it last met it.

Whether a change's head still merges is kept in `source_change_landings`, one
row per head, with the base commit it was read at and the one merge base Git
found. Every Studio replica reads it. While the base branch is still at that
commit, a review reads only the branch heads (Our Git's API, no objects). When
the base moved on, Studio reads the base's history from Our Git's API. If the
base still contains the old base commit and gained none of the head's own
commits, the merge base is unchanged: Studio fetches only the base, the head
and the merge base, without file contents, and merges them again with
`merge-tree --merge-base`. Without a kept check, or when it no longer holds, the
candidate is the commit nearest the head that the base's history holds, shown the
same way. Only when the history Studio may read can't show one merge base (for
example after criss-cross merges, which leave two) does it read the branch in
full, once. The Source worker's pass settles raised changes the same way.

A held Thread change is read, and brought up to date, the same way: Studio shows the
merge base of the Thread head and the base from Our Git's history, fetches those
three commits without their history or file contents, merges them with
`merge-tree --merge-base`, and pushes the merge commit from there. The reader's
read and the Source worker's pass both do so, and both keep the merge commit's
review, so its first open downloads nothing. An available Thread whose review is
not kept yet is read from its base and head alone. A Thread whose held submission
names an earlier head is read in full, since whether the Thread moved on from that
head is a question of history.

A missing row is read from Git again, so rows can be deleted at any time.
Studio deletes, every hour and in batches of 500, patches of an older format,
patches older than 30 days that no submission names, and landings written
more than 30 days ago.

**Accept** submits the exact head for review. The API is
`POST .../source/our-git/submissions` with `operationId`, `threadId`,
`repositoryId`, and `headSha` (Releases uses
`POST .../releases/changes/{id}/review`). A single-repository Thread can omit
`repositoryId`. Source verifies the advertised head and that it includes the
current base, and freezes the base, head, and tree. `GET` on the same collection
lists submissions; `GET .../submissions/{id}` shows the frozen diff. Approve with
`POST .../submissions/{id}/approve` and the exact `headSha`. Reading requires
Read Git, accepting requires Write Git, and approval requires Merge Git on
the project. A delivery push does not approve itself.

A member's connected agent can take the same steps through the System MCP path
tools, with no card and without opening Studio: `read changes` and
`read changes/<changeId>` list and show changes, and
`update changes/<changeId>/submission`, `/approval` and `/rejection` (each with
`?key=<key>&head=<headSha>`) accept, approve and reject at the exact head. They
run with that member's own Read Git, Write Git and Merge Git, under the same
checks as the endpoints above, and are audited as agent operations naming the
member, the agent connection and its client, the change and its head, and the
Source operation ID. There is no separate consent and no self-approval
restriction: an agent connected as a member with Merge Git can approve, and so
merge into the base branch, a change that the same agent wrote. See
[agent integrations](agent-integrations.md#source-changes-by-path).

**Reject** (`POST .../releases/changes/{id}/reject` with `operationId` and the
exact `headSha`) is available to any member with Write Git for a Thread change
that is available, held, or awaiting approval. Studio records the rejection on
`source_submissions` (state `rejected`, `rejected_by`, `rejected_at`) with a
`source.reject` audit event, removes the change from the open list (it appears
under Completed as Rejected), and keeps the Thread branch in Our Git. Retrying
the same operation returns the same rejection. A change that is approved or
already in the base branch cannot be rejected.

### Changes raised from a member's branch

A member can raise a branch they pushed to one of the project's Our Git
repositories as a change on a Thread, without a delivery sandbox: the System MCP
path `create threads/<threadId>/changes?key=<key>&repository=<repositoryId>&branch=<branch>&head=<headSha>`
(`crate::source::raise_as_member`, `source/raise.rs`). It needs read access to the
Thread and Write Git on the project and on the repository. The repository is any
repository the project selected; the Thread needs no source binding. Source fetches
the named branch, checks it is still at `headSha` and has commits beyond the base,
and records a submission like any other (frozen base, head and tree) that also
names the branch in `source_submissions.source_branch`. It starts `pending`, or
`held` when the branch does not contain the current base. The change id is
`submission:<id>`, its `branch` is the member's branch, its `author` the member who
raised it, and it lists under **Releases → Changes** and in the Thread's
`sourceChanges`. Each raise writes a `source.raise` audit event.

The raise also keeps what the Thread page shows of the change on its row
(`source_submissions.file_stats`): the per-file line counts and the change's
`subject`, for held changes too, so reading the Thread never downloads the branch
for it. The subject is the optional `&title=` (one line, up to 200 characters), or
else the subject of the branch's first own commit: not a merge, not a commit of
another change raised on the Thread whose head this branch contains, and not a
subject a change raised earlier on the Thread already holds
(`file_stats.commitSubjects`, which names commits a branch copied rather than built
on). A series of branches built on each other is so named step by step.
`file_stats.subjectFrom` says which (`raiser` or `commits`). Raising the same head
again with a title renames the change. Changes recorded before Studio kept these,
rejected raised changes included, are counted and named once at start: the most
recently active Threads first, each Thread's changes in the order they were raised
(`source/changes/our_git_backfill.rs`). A change whose repository is no longer
connected to its project as recorded is marked (`file_stats.skipped`) and left out
of later starts; a read that finds its repository again counts it.

Approval and rejection use the same paths and permissions as any submission. The
differences come from the branch belonging to the member:

- Studio never writes to the branch. A branch behind its base is not held for
  that: when the base moves (before approval, or before an approved change
  merges), approving it still merges the approved head into the base as it is
  then. The merge worker builds the merge commit (first parent the current base,
  second the approved head) from `git merge-tree` and pushes it with a lease on
  that base; if the base moves again before the push, it builds the merge again.
  Only a conflict holds the change, with the blocker "`<branch>` conflicts with
  `<base>` in `<files>`. Merge `<base>` into `<branch>`, resolve the conflicts,
  and push: the change follows the branch." A detail read and the Source worker's pass settle it:
  a pending change that conflicts is held, and a held one that merges cleanly
  again is released (back to approved when it was approved at that head, else to
  pending). Approving a held change records the hold instead of being refused.
  The Source worker that keeps Thread branches current never writes to it.
- The change follows its branch (`source/follow.rs`). When the branch of a pending
  or held change moves, by a fast-forward or a force push, a detail read, the
  Thread summary or the Source worker's 30-second pass moves the same change to
  the new head: same id, title and description, with base, head, tree, counts,
  kept patch and merge check read again, and an approval of the earlier head
  dropped. Each move records one Thread conversation entry (a change entry with
  `state` `updated`, `previousHeadSha`, and `rewritten` when the old head is not an
  ancestor of the new one), addressed to the change's reviewers, so they and the
  Thread's followers hear of it once. Reads list the earlier heads as
  `previousHeads`. An approval that names a head the change moved past is refused
  with "`<branch>` moved to `<head>`. Approve that head." A deleted branch, or one
  with no commits beyond its base, leaves the change where it was.
- Raising the same branch on the same Thread again with a new head moves the
  same open (pending, held or not yet merging approved) change at that head and
  drops an approval of the earlier head. A partial unique index on
  `(thread_id, repository_id, source_branch)` for pending and held rows keeps one
  open change per branch.
- Merging it does not end the Thread's delivery work, and it is not exported as a
  pull request on another host.

A branch named `threads/…` is a delivery sandbox's branch and is refused. A
branch that is missing, has no commits beyond its base, or moved since `headSha`
is refused with `conflict`, and the refusal's `recovery` names the next step
(push, commit, or read the head again).

### Keeping Thread branches current

The base branch can move while a Thread works. Every 30 seconds, Studio's
persistent Source worker checks the 20 most recently updated Our Git Threads of
each active project whose turn has settled (no queued, running, or waiting work).
For a Thread branch that no longer contains the base, it merges the base into the
branch with `git merge-tree`. If there is no conflict, it creates a deterministic
merge commit (first parent the Thread head, second the base, authored by the
Source principal and dated at the later of the two) and fast-forwards
`threads/<thread>` to it with a lease on the old head. The Git host refuses
force-pushes on every branch, so Studio merges rather than rebasing the Thread's
commits. The coding session pulls the updated branch before its next push.

A pending or held submission of that head is frozen again at the new base, head,
and tree and returns to **Awaiting approval**; an approval of the earlier head
does not carry over. An approved submission is left to the merge worker. Only a
real conflict leaves the change held: its review names the conflicting paths and
the next step (ask the Thread to merge the base branch and resolve them, or
reject the change). Studio retries a conflicting Thread once its head or the base
moves.

Studio holds no database connection while it fetches or pushes Git. It reads the
submission, then lets the connection go, pushes the merge commit, and then decides
from the submission as it is now. The Git host refuses to move a branch back, so a
decision made at the old head while the push ran keeps the merge commit: an approval
still lands the approved head (the merge worker takes a Thread branch whose one new
commit is Studio's merge of the base onto that head), and a rejection keeps the
Thread branch in Our Git at the merge commit and updates the rejection record to
follow it there, so that head stays rejected. A push that loses its lease to another writer is not an error: nothing was
pushed, and the next read or pass sees the new head.

Studio's persistent Source worker records a deterministic merge identity before
pushing: a merge commit of the base as it is then and the approved head, whose
tree is the head's own or, when the base moved since the change was frozen, their
clean `git merge-tree` merge. A conflict, or a branch that moved past the approved
head by anything but Studio's own merge of the base onto it, leaves the change held. The push checks that base atomically; a base that
moved again before the push gets a new identity. A restart or uncertain push
retries the same identity; an
already applied merge is recorded without pushing again, including when the base
has moved past it since. Finalized commit and
tree evidence goes into the Source merged-revision ledger even when managed
Releases is disabled. The merge worker claims an approved change, fetches and pushes
with no database connection held, and records the result only while the change is
still approved at the head and merge identity it read; a worker that loses that race
records nothing. For Studio-managed Our Git releases, the private
`POST /internal/managed-releases/{tenant}/{project}/source-approval` readback must
confirm that exact ledger identity before a build can be queued.

## Create a repository

Choose **Create repository** in Source settings, enter a name and base branch,
and choose **Create and use repository**. Studio creates a README commit, lets
only the Source principal create or advance the base branch, prohibits deleting it
for every principal, rejects non-fast-forward updates, and
stores delivery access through the existing OpenShell provider. The UI selects
the repository after creation. Managed Releases is not required.

The operator supplies distinct authenticated principals through
`STUDIO_OUR_GIT_MERGE_TOKEN` (repository creation and policy administration) and
`STUDIO_OUR_GIT_DELIVERY_TOKEN` (delivery writes). Source derives an operation-owned
host name from the organization, requested name, and operation UUID; the user
cannot supply another host or an arbitrary repository path. The entered name is
shown in settings. Credentials never appear in the creation response or database.

`POST .../source/our-git/create` accepts `operationId` (UUID), `name`, and optional
`baseBranch` (default `main`). It reserves the operation before contacting the
host. Repeating the same request resumes or returns that repository; changing its
project, name, or branch conflicts. Creation accepts only an empty repository or
the exact initial commit for that operation, and preserves conflicting host
policies. It never overwrites another repository's contents.

Interrupted creation appears under **Finish creating a repository** after a
reload. **Resume creation** keeps the original operation identity. A lost final
response leaves the created repository available in the normal repository list.
The initial README does not itself trigger a release; subsequent approved thread
merges use the normal Source-to-Releases handoff.
