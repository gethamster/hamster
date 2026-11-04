# Studio
Studio owns the human workspace, authentication, PostgreSQL state, and resource permissions. Its React frontend talks to a Rust/Axum backend; headless Adam owns agent sessions, model execution, tools, streaming, and conversation history. The native System application runs Discovery and Delivery in OpenShell through Adam; Releases owns promotion and Signals owns findings. The retained Run bridge supports historical reads and recorded-request reconciliation; fresh legacy Build requests are rejected.

The frontend was extracted from `gethamster/system` dashboard at `2ca35d2` and retains its shared components. Workspace mutations use scoped commands and durable receipts. Documents use Yjs/yrs synchronization, and reviews bind to immutable document checkpoints.

Standalone local accounts do not require the Dashboard or Google. See [independent local sign-in](docs/local.md#independent-local-sign-in) for first setup and existing-account enrollment. External account connections remain optional.

[Source connections](docs/source.md) describes project repository enrollment and its credential boundary.

Build and check the source with `./scripts/check.sh`. Follow [the local runtime runbook](docs/local-runtime.md) to start the two isolated candidates and qualify browser, policy, document, and delivery behavior. The [implementation contract](docs/implementation.md) records API boundaries. [External-agent integration](docs/agent-integrations.md) documents connection grants, OAuth configuration, the private Adam adapter, and client qualification gates.

Runtime configuration, service credentials, model tokens, databases, image locks, and smoke transcripts live outside this repository. Local smoke identities do not prove Google sign-in; a working preview does not prove a verified release. The runbook keeps those qualification gates separate.

The server is a standalone Cargo project in `server/`, with its original lockfile and `studio` executable identity. Run `cargo build --manifest-path server/Cargo.toml --locked` from this directory. The Docker build context is `apps/studio`. Existing `STUDIO_*` configuration, cookies, storage keys, deployment names, and installation scopes remain compatible. System is now the development source for this application.

Run `./scripts/check.sh --qualify` only with an isolated migrated scratch PostgreSQL database (`TEST_DATABASE_URL`) and an isolated loopback Studio process (`STUDIO_PUBLIC_ORIGIN`, `STUDIO_SMOKE_TOKEN`, and matching `STUDIO_SMOKE_BASE`). This mode runs serialized PostgreSQL regression tests, the real browser smoke, and concurrent document/checkpoint/revocation checks. It does not replace Google-login or native-agent-to-release qualification.

The supported migration qualification excludes the exact manually staged Slack outreach fixture `postgres_teammate_question_preserves_author_executor_and_revocation`: Slack/email integrations are explicitly deferred. Its original source remains available for later provider qualification. All other PostgreSQL regression fixtures remain included.

Managed build setup and private service wiring: [Managed Releases](docs/managed-releases.md).
