# Studio
Studio owns the human workspace, authentication, PostgreSQL state, and resource permissions. Its React frontend talks to a Rust/Axum backend; headless Adam owns agent sessions, model execution, tools, streaming, and conversation history. The native System application runs Discovery and Delivery in OpenShell through Adam; Releases owns promotion and Signals owns findings. The retained Run bridge supports historical reads and recorded-request reconciliation; fresh legacy Build requests are rejected.

The frontend was extracted from `gethamster/system` dashboard at `2ca35d2` and retains its shared components. Workspace mutations use scoped commands and durable receipts.

Standalone local accounts do not require the Dashboard or Google. See [independent local sign-in](docs/local.md#independent-local-sign-in) for first setup and existing-account enrollment. External account connections remain optional.

[Source connections](docs/source.md) describes project repository enrollment and its credential boundary.

Build and check the source with `./scripts/check.sh`. Follow [the local runtime runbook](docs/local-runtime.md) to start the two isolated candidates and qualify browser, policy, document, and delivery behavior. The [implementation contract](docs/implementation.md) records API boundaries. [External-agent integration](docs/agent-integrations.md) documents connection grants, OAuth configuration, the private Adam adapter, and client qualification gates.

Runtime configuration, service credentials, model tokens, databases, image locks, and smoke transcripts live outside this repository. Local smoke identities do not prove Google sign-in; a working preview does not prove a verified release. The runbook keeps those qualification gates separate.

The server is a standalone Cargo project in `server/`, with its original lockfile and `studio` executable identity. Run `cargo build --manifest-path server/Cargo.toml --locked` from this directory. The Docker build context is `apps/studio`. Existing `STUDIO_*` configuration, cookies, storage keys, deployment names, and installation scopes remain compatible. System is now the development source for this application.

Subscription sign-in (Settings → Providers) sends the providers' own OAuth requests from Studio; it runs no provider client. Claude (`server/src/providers/oauth_claude.rs`) makes the request `claude setup-token` makes: the member opens Claude's page, pastes the `<code>#<state>` it shows, and Studio exchanges it at `platform.claude.com` for a one-year, inference-only token. Codex (`oauth_codex.rs`) makes Codex's device-code login at `auth.openai.com` and saves the tokens in the `auth.json` shape Codex writes. Cursor (`oauth_cursor.rs`) polls `api2.cursor.sh`. Each file keeps its provider's client ID, URLs and scope in one place and names the client version they were copied from. When a provider changes its sign-in, copy the new values from that client and update its test.

Error telemetry reports the source revision Studio was built from. The image build writes it to `/usr/local/bin/studio.revision` after compiling, so a commit that changes no backend input reuses the cached compile, and the `build_studio` native payload carries it as `studio/bin/studio.revision`. The Standalone root (oss-sre `scripts/release-system-components.py`) and the distribution archive (`scripts/package-distribution.py`) write `bin/studio.revision` from their qualified source commit. Studio reads that file beside its executable once at startup, and it takes precedence over a compile-time stamp; builds that compile Studio directly (`scripts/native-local-darwin-build.py`, `scripts/native-host-amd64-build.py`) stamp `GIT_SHA` at compile time instead.

Claude's client returns a sign-in to a loopback listener on the Studio host, which only a browser on that host can reach. When Studio's public origin is not loopback, Studio sends the member to the client's paste-code sign-in instead, and the member pastes the code from Claude's page into Settings → Providers. Local installations keep the loopback sign-in.



Managed build setup and private service wiring: [Managed Releases](docs/managed-releases.md).
