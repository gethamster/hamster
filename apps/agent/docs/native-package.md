# Native application package

`scripts/package.sh` builds a native executable from a new authored source
snapshot, runs that executable's `adam-compile`, and packages both in a tarball.
It uses direct Cargo commands and an allowlisted environment; it does not load
development env files or copy an existing `.adam` directory. Provider access,
Studio credentials, runtime databases and private configuration are excluded.
Python 3.9 or later and the native Rust toolchain are required to build; Python
3.9 or later is also required by the verification and launch helper.

Build from the reviewed clean commit after repository checks pass:

```sh
./scripts/package.sh --output /absolute/release-output
```

The default package uses the release profile, Studio execution profile, ChatGPT
provider, exact `gpt-6.1-sol` model and 32,768-token context window. Select the
reviewed `--execution-profile`, `--model-provider`, `--model-id` and `--context-window` when
producing a different installation profile. The model identifier has no fallback.
`--model-provider openrouter` selects `https://openrouter.ai/api/v1` and defaults
to `openai/gpt-oss-120b`. `--model-provider tuara` selects
`https://tuara.com/router/v1` and retains the default `google/gemini-4-argon`.
Both accept an explicit model ticker or `provider/model` identifier through
`--model-id`. Each native provider uses its own credential name:
`OPENROUTER_API_KEY` or `TUARA_API_KEY`. OpenShell supplies placeholders for the
selected gateway-owned provider. A direct host installation supplies credentials
through private runtime configuration; credentials are excluded from authored
and compiled packages. Installation migrates `STUDIO_TUARA_API_KEY` and
`FOUNDRY_TUARA_API_KEY` input to `TUARA_API_KEY`, rejecting conflicting values.
Retained older executables keep their original environment.
Settings connection selection does not rewrite a compiled model: build the
package with the desired provider and model before activation.
The existing native call-budget wrapper still governs these requests. Strict
token accounting is unsupported by this gateway adapter and fails closed.
A `strict_tokens` budget cannot run on these routers: the wrapper refuses it
before reserving or sending a model call. Installation never downgrades it to
`bounded_calls`; bounded byte/call budgets retain their durable reservation,
deadline and revocation checks.
Package startup with synthetic credentials does not establish Argon capacity,
real model execution, or tool-signature replay; qualify those against the exact
published Adam dependency and assembled application before activation.

Studio's OpenShell deployment uses `--sandbox-backend openshell
--execution-profile studio --model-provider vertex`, which defaults to
`gemini-4-hydrogen` and the native Google Vertex transport. An explicit
`--model-id` also accepts `gemini-4-carbon` and `gemini-4-argon`. Runtime startup requires
`SYSTEM_AGENT_NATIVE_BUDGETS=1` and the public operator settings
`SYSTEM_AGENT_VERTEX_PROJECT`, `SYSTEM_AGENT_VERTEX_LOCATION`, and
`SYSTEM_AGENT_VERTEX_SERVICE_ACCOUNT`. The operator supplies the project and
attached service account; the native model uses location `global`.
Every provider send obtains a short-lived OAuth access token from GCE metadata
for that named attached account, after checking its identity and cloud-platform
scope. Metadata requests disable proxies and redirects and validate token expiry;
inference uses an explicit HTTP client that also disables proxies and redirects.
The official Google endpoint is derived from the operator's project and location;
the model cannot override it. This provider does not use ADC files, web OAuth
credentials, model secrets, or credentials belonging to another provider.

Vertex requires a finite `bounded_calls` policy tied to its current model
connection. Interactive calls also reserve and settle their byte and provider
usage receipts; neither an unmetered policy nor an unsupported strict token
policy can activate this provider. GCE owns credential refresh, and cloud access
tokens remain in the native agent process outside sandbox guests.

`--profile dev --allow-dirty` is available for local package qualification; these
flags do not make a development package release evidence. Sources changing during
the build cause packaging to fail. `--target-dir` selects a build cache; no
arbitrary prebuilt executable can be supplied. `--stage-dir` keeps the staged
source at a stable path between builds and rewrites only files whose content
changed, so Cargo does not recompile crates whose sources did not change. The executable records
the stage path, so use one stage directory per execution configuration and per
target directory, as `scripts/managed-agent.py` does. Without it, each build
stages into a new temporary directory.

Local Rust dependencies must be inside the authored snapshot. The shared sandbox
network profile crate lives under `extensions/sandbox-network-profile`, so it is
transported with the native application instead of importing a sibling repository
path. The native check script builds an isolated copy through the same staging
function and runs that copy's actual `adam-compile`, reusing the selected Cargo
cache without a model invocation.

Bedrock packages preserve `--model-provider bedrock` and the exact model or US
inference profile ID, such as `us.anthropic.claude-sonnet-4-6`. Descriptor
compilation needs no AWS credentials or broker secret. Runtime startup separately
requires the configured hosted broker before the Agent can serve; the broker
owns AWS credentials and model requests.

The archive contains:

- `bin/system-agent` and `bin/native_package.py`.
- `bin/system-agent.revision`: the source commit, one line, written after compiling.
  The agent and the thread owner read it once at startup, and `/version`, the trace
  records and the owner's alerts report it. No build stamps the commit into the
  executable, so a commit that changes no agent code leaves the executable, the
  deployment ID, the application revision and the sandbox agent's digest as they were.
  The owner writes its own commit beside the agent it delivers into a sandbox at each
  start, as `/sandbox/.system-agent/bin/system-agent.revision`. A Mac takes that agent
  from a component of its own, so there the file is not written. Packages built before
  the file have none, and stay valid.
- `app/` with Cargo manifests/lockfile, Rust application and authored native
  agents, extensions, and eval sources from the build snapshot.
- Fresh `app/.adam/compile/` and `app/.adam/discovery/` artifacts, including
  compiled skill workspace resources.
- `manifest.json` and `manifest.schema.json` describing exact source, platform,
  SDK, binary and compiler identities. The resolved Adam git revision and version
  come from `Cargo.lock`, and the compiler generator version must agree.

The application revision is `source:<SHA-256 of the authored path/hash map>`.
The Git commit and dirty status are recorded separately, as are generated
extension artifacts. The native deployment ID follows Adam's owning contract:
`build:<first 32 hex characters of SHA-256(sourceGraphHash:binaryHash)>`.
The source graph is the validated compiler metadata discovery hash, covering the
compiled manifest, discovery manifest, diagnostics, and module map. The compiled
manifest hash remains a separately verified artifact; it is not the SDK's build
identity input when compiler metadata exists. These identities serve different
purposes and are never interchangeable.

Verify the archive checksum against the trusted release record before extracting
it. The adjacent `.sha256` file provides an integrity checksum; neither this file
nor the manifest is a signature or an independent trust root. Extract into a new
installation directory, then verify the complete inventory:

```sh
python3 /absolute/install/bin/native_package.py verify --package /absolute/install
python3 scripts/package_smoke.py --package /absolute/install
```

The smoke uses synthetic local credentials (a public binding without credentials
for Vertex), a fresh private state directory and
a loopback startup probe. It makes no model invocation, uses no owner credential,
and does not qualify provider or delivery execution. It verifies an actual frozen
native launch, compares the SDK's actual startup deployment identity with the
package manifest, and rejects a wrong owning revision, changed binary/source/compiler
artifacts, an altered private runtime snapshot, and unlisted configuration. Linux
packages require their linked system TLS libraries; macOS packages use the native
platform libraries. Native packages are qualified for their recorded Rust target,
OS and architecture; they are not cross-platform archives.

Load private runtime configuration into the environment through the operator's
existing mechanism. Do not pass credentials on the command line or put an env
file in the install. Set `SYSTEM_AGENT_STATE_DIR` to an absolute private directory
outside the install (0700). Set the owning
`ADAM_STUDIO_ORGANIZATION_EXECUTION_JSON` application revision to the exact
manifest application revision. Its application ID must be `system-agent`; the
helper fails before serving if any configured organization disagrees.

```sh
python3 /absolute/install/bin/native_package.py launch \
  --package /absolute/install -- --host 127.0.0.1 --port 17511
```

The launcher verifies package hashes and compiler/source/SDK/platform identities
on every launch, then verifies or installs the exact application snapshot under
`STATE_DIR/applications/<nativeDeploymentId>/<application revision>/app`. Package
files stay unchanged. Packages that share a binary and compiled source graph but
differ in other authored files have the same deployment identity, so the
application revision keeps their snapshots apart across updates and rollbacks.
Adam's OAuth vault, sandbox and other runtime state stay in that private runtime
application. Frozen compiled/discovery files remain read-only and are checked
again before every launch. The helper enforces `ADAM_FROZEN_ARTIFACTS=1`, the exact
runtime app root, process working directory, and the packaged model execution
settings. Bundled SDK sandbox cache writes therefore stay in the private runtime
application even when the operator starts the launcher from the install directory. It rejects command
arguments that replace the root or select development deployment ownership.

A sealed package is the one case in which the launcher does not read every package
file again. The release image build writes the SHA-256 of `manifest.json` to
`<package>.seal` beside the package directory (`/opt/system-native.seal`) and fails
if the launcher would not accept it. The launcher accepts the seal when all of this
is true: the seal names the package's manifest; root owns the seal, the package
directory, the manifest and every listed file and directory; no group or other user
may write them; the launcher does not run as root; and the package is on a file
system mounted read-only, as in a container with a read-only root. The agent then
cannot have changed the package, and the launcher takes the file hashes from the
manifest. Every other check runs unchanged, a file the manifest does not list is
still read and refused, and the private application snapshot under `STATE_DIR` is
read in full at every launch. Reason: reading the 150 MB package took most of the
start on an instance with a tenth of a CPU, and the agent does not serve while it
starts.

What a sealed launch no longer finds: a change that root, or a damaged disk, made to
the executable, the sandbox archive or the manifest schema after the image was built.
A package without an accepted seal is read in full as before: an archive unpacked on
a host, a container whose root file system is writable, and the images built from
`discovery/`.

The launcher is the first process of a container, which gets no default action for
SIGTERM. From the first lines of a launch it records a stop request and exits with
status 143 at its next step, never while it installs the application snapshot. A
request that arrives while the Python interpreter itself starts is still lost, and so
is one that arrives after the launcher has handed over to the executable and before
the server handles signals.

`ADAM_DB` defaults to `STATE_DIR/native-adam.db`, keeping the workflow database
separate from the immutable package and stable across deployments. An explicit
absolute external database path is supported. Each deployment gets a separate
OAuth vault and sandbox namespace. The launcher neither migrates previous OAuth
state nor admits prior native runs automatically. Only an operator-reviewed
`ADAM_COMPATIBLE_DEPLOYMENTS_JSON` supplied through private configuration admits
exact prior deployment IDs under Adam's existing contract.

The sandbox lifecycle owner forwards this same optional installation setting into
workspace and thread boot environments. `cargo dev` passes an explicitly configured
value to that owner; omission retains current-build-only ownership. Review the
prior build's workflow code and persisted step contract before admitting its exact
ID. Retaining a workspace database alone does not authorize the new binary to
resume its old runs. Project variables cannot override this installation setting.

A package metadata correction must not create a new workflow owner or discard an
installed vault. If an earlier candidate used the compiled manifest hash to label
its state directory, retain that immutable package as evidence. At an operator
quiescence barrier, verify that its binary and compiler snapshot are unchanged,
then move its complete private application directory to the corrected SDK build
namespace, preserving the OAuth database/key, sandbox state, and file modes.
Keep the existing external workflow database and application revision. Do not
copy a live SQLite database, create a replacement session, or grant a deployment
alias to conceal an incorrect package label. This is an explicit installation
repair; the launcher does not relocate prior state automatically.

The packaging script does not publish. Current GitHub checks run the existing
credential-free authored-source checks and Rust formatting. They do not compile
the application or qualify model execution. Run `./scripts/check.sh`, package
startup, and the relevant browser/model journeys locally before merging.

Automated native release builds are deferred during local qualification. No Adam
read token is required for the current PR checks. Adam remains a pinned private
source dependency; local builds use the developer's existing repository access,
which is separate from credentials for a running Adam agent or model provider.

The existing `scripts/release_check.py` publication helpers remain available for
future release qualification. Publishing requires a clean main commit, matching
Cargo versions and Adam pins, and verified packages for both Apple Silicon and
Linux. Local startup or lightweight GitHub checks alone do not establish that a
release is qualified. No tag-triggered workflow publishes native artifacts now.

## System repository ownership

Native source now lives in `apps/agent` in the System repository. Its Cargo project
and lockfile remain independent. Run application scripts from any working directory
by passing their absolute paths; the builder finds the application beside the script.
The containing System checkout must be clean for release builds. The root System
distribution publishes native packages together with its other verified resources;
the legacy native publication helper rejects separate publication.

Private state, the workflow database, and the observation spool must be outside
both the immutable install and any containing checkout. Resolved sibling application
paths and symlink aliases are checked before the launcher writes a runtime snapshot.
A rebuild may produce a new native deployment identity even when authored source
is identical. Retained sessions use the existing explicit compatibility mechanism.
