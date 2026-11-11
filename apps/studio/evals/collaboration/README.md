# Collaboration evaluations

The [agreed contracts](../../docs/collaboration-eval-contracts.md) define the
behavior. These scenarios use the existing
[live MCP runner](../../../../.agents/skills/live-eval/SKILL.md); they are not a new
runner or a mandatory full-suite gate.

## First executable slice

`decisions.py` exercises direct discovery/read of the interface, proposed knowledge
publication, idempotency, explicit acceptance, original-receipt recovery, unchanged
acceptance, retirement and rejection of stale reviewed revisions. It covers these assertions of COL-01/03/05/06, not every
client, actor, notification or delivery assertion in those contracts.

Use a task-owned `cargo dev` stack on the candidate revision and a disposable
project. Select the same `SUPABUILD_DEV_SLOT` and optional `SUPABUILD_DEV_HOME` for
startup and every runner call. From the repository root:

```sh
python3 -I .agents/skills/live-eval/scripts/live_eval.py connect
python3 -I .agents/skills/live-eval/scripts/live_eval.py run apps/studio/evals/collaboration/decisions.py
```

The scenario uses real OAuth and `/mcp`; it does not call models or start delivery.
Each run creates a uniquely named synthetic scope and normally retires it at the
end. If a prerequisite fails, it exits immediately without cascading mutations;
inspect the printed fixture operations in the disposable project before rerunning.
Retired documents and receipts remain as evidence until that test environment is
retired. Keep logs/credentials outside Git.

Record the actual serving revision, environment, exit status, failed assertion and
sanitized operation references. The runner's `checkoutRevision` is the checkout's
HEAD, **not proof of the running server revision**: establish that from the owned
stack's startup/build. Compilation of this Python file only checks syntax; no
behavioral PASS is inferred from it. This scenario neither qualifies hosted client
UI nor proves Discovery/Delivery/model behavior.

## Handoff and code reads

`handoff.py` covers COL-35. It publishes and accepts a decision, asks the real
Chief to start delivery of it, and then reads that ask's stored transcript from the
slot's PostgreSQL (`docker exec`): the tools Chief ran in order, its model calls,
its input tokens and its largest tool result. It fails when Chief searches or reads
the repository before the thread exists, when the ask needs a token-budget approval,
or when a tool result is oversized. `--research` adds a code question, which needs
a connected repository the eval member can read (`git_read` on the project);
`--question "<text>"` asks about the repository under test, and `--no-handoff` runs
that part alone. `--prose` hands over a request written in prose with its own
acceptance criteria and no accepted document, the case that ran 38 repository
lookups on Foundry; repeating it in one project finds the earlier run's scope and thread. It calls real models and starts one delivery thread per run.

The results ledger records complete and partial evidence for all 36 contracts.
Direct aggregate reads and several collaboration loops now pass; late-answer
steering, nonblocking outreach, and shelving/resumption variants still need work.
Keep missing behavior visibly failing or not run; do not weaken the contracts to
match the implementation.

See [recorded results and limits](results.md) for the first baseline/candidate run.
