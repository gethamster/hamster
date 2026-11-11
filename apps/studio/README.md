# Studio
Studio owns the human workspace, authentication, PostgreSQL state, and resource permissions. Its React frontend talks to a Rust/Axum backend; headless Adam owns agent sessions, model execution, tools, streaming, and conversation history. The native System application runs Discovery and Delivery in OpenShell through Adam; Releases owns promotion and Signals owns findings. The retained Run bridge supports historical reads and recorded-request reconciliation; fresh legacy Build requests are rejected.

The frontend was extracted from `gethamster/system` dashboard at `2ca35d2` and retains its shared components. Workspace mutations use scoped commands and durable receipts.

Standalone local accounts do not require the Dashboard or Google. See [independent local sign-in](docs/local.md#independent-local-sign-in) for first setup and existing-account enrollment. External account connections remain optional.

[Source connections](docs/source.md) describes project repository enrollment and its credential boundary.

Build and check the source with `./scripts/check.sh`. Follow [the local runtime runbook](docs/local-runtime.md) to start the two isolated candidates and qualify browser, policy, document, and delivery behavior. The [implementation contract](docs/implementation.md) records API boundaries. [External-agent integration](docs/agent-integrations.md) documents connection grants, OAuth configuration, the private Adam adapter, and client qualification gates.

Runtime configuration, service credentials, model tokens, databases, image locks, and smoke transcripts live outside this repository. Local smoke identities do not prove Google sign-in; a working preview does not prove a verified release. The runbook keeps those qualification gates separate.

The server is a standalone Cargo project in `server/`, with its original lockfile and `studio` executable identity. Run `cargo build --manifest-path server/Cargo.toml --locked` from this directory. The Docker build context is `apps/studio`. Existing `STUDIO_*` configuration, cookies, storage keys, deployment names, and installation scopes remain compatible. System is now the development source for this application.

Subscription sign-in (Settings → Providers) runs the providers' official `codex` and `claude` clients. `provider-clients.json` pins each client's version, release URL and SHA-256 per Linux platform; the image build places them at `/usr/local/bin/{codex,claude}` with `scripts/provider-clients.mjs`, which refuses any artifact or executable that differs from its pin, and the `build_studio` native payload carries them as `studio/bin/{codex,claude}`. Both sit beside the `studio` executable, where Studio looks for them after `SYSTEM_CODEX_BINARY` and `SYSTEM_CLAUDE_BINARY` and before `PATH`. Bump a version, its URLs and every digest together; the next Studio build carries the new clients. These are Studio's sign-in clients, pinned apart from the thread image's runtime clients (`sandboxes/environments/Dockerfile`): Studio's sign-in flow is written against this exact client's output (`server/src/providers/oauth_native.rs`), and threads never run these binaries; they receive the provider tokens the sign-in produced, from which the agent writes its own client configuration. Bump either pin on its own; the two may name different versions. The hosted paste-code sign-in reads Claude 2.1.311's screen: the OSC 8 paste-code link, "Paste code here", and "OAuth error" with "Press Enter". It refuses any `claude` whose `--version` differs from the pin, wherever `SYSTEM_CLAUDE_BINARY` or `PATH` finds it. A Claude bump must re-check that output and update the `fake_claude` fixture to match; the fixture imitates the pinned client's screen and reports the pin as its version, so a bump fails no test on its own.

Error telemetry reports the source revision Studio was built from. The image build writes it to `/usr/local/bin/studio.revision` after compiling, so a commit that changes no backend input reuses the cached compile, and the `build_studio` native payload carries it as `studio/bin/studio.revision`. Studio reads that file beside its executable; builds that compile Studio directly (`scripts/native-local-darwin-build.py`, `scripts/native-host-amd64-build.py`) stamp `GIT_SHA` at compile time instead.

Claude's client returns a sign-in to a loopback listener on the Studio host, which only a browser on that host can reach. When Studio's public origin is not loopback, Studio sends the member to the client's paste-code sign-in instead, and the member pastes the code from Claude's page into Settings → Providers. Local installations keep the loopback sign-in.



Managed build setup and private service wiring: [Managed Releases](docs/managed-releases.md).
