# Source of this copy

- **Upstream:** [pbakaus/impeccable](https://github.com/pbakaus/impeccable), Apache License 2.0
  (the full text is in [LICENSE](LICENSE)).
- **Commit:** `2c8eadfe116fd49e53ac8bc7e0b90495758335e5` (5 December 2026), skill version 4.13.1.
- **Taken from:** the built agents skill at `.agents/skills/impeccable/` in that commit:
  `SKILL.md`, `agents/openai.yaml` and the `reference/` files listed below.

This is a modified copy (Apache-2.0 section 4(b)). `SKILL.md` is rewritten for Hamster: it puts
interface-design and the Studio design baseline first and removes every launcher step. The
references are upstream text with the edits below; everything else is unchanged.

## Kept

`reference/`: adapt, animate, audit, bolder, clarify, colorize, craft-floor, critique,
critique-rubric, delight, distill, extract, harden, layout, mode-operate, mode-persuade, mode-read,
onboard, operate, optimize, polish, quieter, routing, shape, typeset.

## Edited in the kept references

- Every `scripts/impeccable <verb>` step (`context`, `shot`, `detect`, `motion-capture`,
  `critique-storage`, `audit-storage`, `signals`, `font-fetch`, `live-server`, `concept-seed`):
  replaced by the session's own browser screenshots and a manual read of the changed files.
- The critique's Assessment B: the bundled detector and injected overlay became a manual
  mechanical scan plus screenshots. Critique and audit reports are no longer written to
  `.impeccable/`, nor sent anywhere; they go in chat and on the Hamster thread.
- The motion reviewer sub-agent in `animate`: replaced by a self-review of the captures.
- Live-mode parameter sections in `colorize`, `layout` and `typeset`, and native (iOS,
  Android) routes in `animate`, `layout` and `typeset`: removed.
- Links to the new-work playbook: replaced with "stays inside Studio's world; ask".
- `craft-floor`: Studio's font cascade, mapped radius scale and no-new-CSS rule replace the
  rules that contradicted them.
- `routing`: the link to the impeccable.style docs removed; the signals JSON replaced by what
  the session already knows.
- `audit`, `critique`: the command lists no longer offer `document` or `overdrive`.

## Left out

| Upstream part | Why |
|---|---|
| `scripts/` (the `impeccable` launcher, the binary it downloads on first run, `live-browser*.js`, `modern-screenshot.umd.js`) | Executables, a network download and a detector; not skill text. |
| npm CLI (`cli/`), Rust engine (`crates/`), browser and VS Code extensions, Cursor plugin | Not skill text. |
| Hooks (`reference/hooks.md`, the design detector hook) | Run commands after edits without approval. |
| `agents/*.toml` and `skill/agents/` (finish, motion, asset, documenter, manual-edit sub-agents) | Depend on the launcher's comp-diff, concept-seed and capture outputs. |
| `live`, `live-setup`, `generate` | Need the live server and browser injection. |
| `doctor`, `foundations` | Manage the launcher's files; foundations reaches the network. |
| `init`, `document` | Write PRODUCT.md and DESIGN.md, a second design contract beside interface-design; `init` also asks for an impeccable.style sign-in. |
| `new-work`, `new-work-world`, `new-work-comp`, `visualize`, `region-map`, `component-review`, `craft`, `overdrive` | Create or replace a visual world through image generation and the launcher; Studio's world is fixed by interface-design. |
| `ios`, `android`, `adapt.native`, `audit.native` | Hamster has no native app. |

## Updating

Pick a new upstream commit, copy the same files from its `.agents/skills/impeccable/`, apply
the edits above again, and check the result with
`grep -rnE "scripts/impeccable|impeccable\.style|https?://|npx " .agents/skills/impeccable/reference`
(expect no match). Then change the commit here and in `SKILL.md`.
