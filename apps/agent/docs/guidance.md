# Shared engineering guidance

System owns the engineering guidance used by its native agent and external-agent
plugin. Edit `agent/operating-principles.md` for standing behavior and
`agent/skills/*/SKILL.md` for task-specific procedures. The existing instruction
modules include the same baseline in Chief and every specialist. Specialist
skill modules read their descriptions and bodies from the canonical Markdown;
they do not maintain separate copies of the text.

Skills are selected for the work, not run as compulsory workflow stages.
`product-ui` is available to Chief, product author, architect, planner, and
delivery steward. Organization guidance remains separately scoped and resolved
by the native runtime. `upstream-maintenance` remains an Adam-specific procedure.

Native checkpoint commands are in `agent/native-workflow.md`, included only in
Chief and delivery steward instructions. Portable skill bodies describe the
behavior without naming native-only tools. The external plugin retains its own
`system-delivery` entrypoint and workflow protocol for the external API.

The Adam plugin packager takes a local System checkout and an immutable System
commit. It reads that commit's Git objects, embeds the exact baseline, copies the
general skill packages unchanged, and records their SHA-256 hashes. Uncommitted
changes do not affect an export. The plugin's default pin is updated after the
System change merges. No organization resolver, native workflow commands, or
upstream-maintenance routine belongs in the portable pack.

## Verification

`cargo test --locked --bin system-agent guidance_tests` checks the actual linked
native instruction and skill exports. Every agent must receive the baseline once
as system instructions, and specialist descriptions and bodies must match their
canonical source. Run `scripts/check.sh` for the application's remaining gates.
The plugin's tests exercise both portable and Claude Code exports using committed
Git fixtures, including stale/dirty source, invalid references, and exclusions.

For behavioral evaluation, use the packaged instructions and the relevant skills
with these bounded cases. Record the input and observed decisions, not a score
inferred from instruction wording:

- A small UI adjustment with an existing shared interaction should produce a
  direct change and relevant state checks, without a new component system.
- A slow request with redundant work should be investigated before introducing
  a queue, cache, retry layer, or longer deadline.
- Healthy processes with a failed user operation must not be reported as a
  successful repair. Check the serving revision and actual operation.
- A lost build response must preserve the original operation identity rather
  than submit duplicate work.
- A documentation-only correction should receive affected content checks,
  without an unrelated application build or deployment.
- A required human decision should receive a concrete result to review, while
  already-authorized preparation and independent work continue.

Instruction and package checks prove delivery of the guidance. They do not prove
every model follows it or qualify an installed host's complete delivery workflow.

## Publication

Native source and instruction changes create a new application source identity.
Publish through the existing System native distribution process. Qualify a new
package with isolated state; existing installations retain their ownership and
require the supported migration path before adopting a changed agent identity.
Plugin archives identify both the Adam packaging source and the pinned System
guidance commit. Publishing the archives does not install them in user hosts or
change existing organization policy.
