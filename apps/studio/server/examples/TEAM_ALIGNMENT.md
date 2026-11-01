# Local team workspace fixture

This opt-in fixture connects real Studio authorization and PostgreSQL state to
native Adam conversations. It can exercise two authenticated clients and the
team workspace; it does not qualify a deployed installation or every execution
backend. Use a private runtime directory and an isolated fixture database.

Build `local_team` from `server/Cargo.toml` and the `system-agent` application
from its pinned source. Use the normal toolchain for the target host. Do not copy
a past developer's checkout, compiler path, provider credentials, or database.

`run_local_team.py` takes explicit `--runtime`, `--foundation-runtime`, `--binary`,
`--web-dir`, and optional ports and `--revision`. Select `--minion-provider
openshell` to place new team work in the prepared OpenShell thread environment.
The foundation runtime and its private configuration must already exist.
Preserve the real package revision and source identity rather than inventing one.

Use `run_team_client.py` for the intended client, `run_team_chief.py` for Chief,
and `check_team_trial.py` to inspect the fixture's recorded outcome. Read each
helper's arguments before use. Verify current membership, project/thread scope,
message ordering, exact receipts, and disconnected-client recovery; a successful
process exit alone is insufficient.

Keep one writer for each runtime database. Restart through the same owning
fixture and retain its grants, conversations, and pending operation IDs. Do not
reinitialize a populated runtime to get a clean result. Keep raw transcripts,
credentials, and private receipts outside Git. The
[thread lifecycle fixture](THREAD_MINION.md) and
[ordered message checks](TEAM_DELIVERY.md) describe separate boundaries.
