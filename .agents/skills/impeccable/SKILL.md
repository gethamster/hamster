---
name: impeccable
description: "Use when designing, critiquing, auditing, polishing, simplifying, hardening, animating, or otherwise improving a frontend interface, including Studio screens, components, forms, settings, onboarding, and empty states. Runs design commands such as critique, audit, polish, layout, typeset, clarify, distill, harden, and adapt. Applies after interface-design, which wins where they disagree. Not for backend-only or non-UI tasks."
license: Apache-2.0
metadata:
  audience: "contributors"
  upstream: "https://github.com/pbakaus/impeccable"
  upstream-commit: "2c8eadfe116fd49e53ac8bc7e0b90495758335e5"
  upstream-version: "4.13.1"
---

# Impeccable (vendored for Hamster)

**Hamster's design contract wins.** Read [interface-design](../interface-design/SKILL.md),
its [Studio design baseline](../interface-design/references/studio-design.md) and, for
Studio, [Studio web's notes](../../../apps/studio/web/AGENTS.md) first. Where anything
in this skill or its references disagrees with them, follow them, not this skill:

- **No new world.** Studio's colours, radii, type roles and spacing come from its
  semantic tokens and Tailwind theme. Never add a font, a palette, a radius, a shadow
  system or a second component library, and never download a font.
- **Hide first, say it once.** interface-design's rules on focused surfaces beat
  impeccable's push for expression. `bolder`, `delight`, `colorize` and `animate` work
  inside the established world and never add decorative labels, badges or helper text.
- **shadcn first, tokens only.** Use the shadcn component, then a Studio variant of it.
  No new hand-written CSS file, no one-off pixel value, no `[...]` utility, no
  `!important`, even where a reference suggests theming a browser surface or a custom
  value.
- **Pills and radii.** Buttons, badges and compact controls stay pills; panels and
  inputs use the theme's mapped radius scale, not impeccable's 12-16px card rule.
- **Copy.** Error and status text follows [user-messages](../user-messages/SKILL.md);
  domain words follow [domain-language](../domain-language/SKILL.md).
- **Verification scope** follows interface-design and
  [verified-delivery](../verified-delivery/SKILL.md): light, dark and 390px for a changed
  Studio screen, not a full matrix for a copy fix.

Wherever a reference says PRODUCT.md or DESIGN.md, read the contract above instead. Do
not create PRODUCT.md, DESIGN.md or an `.impeccable/` folder in any repository.

## Offline only

This copy is the skill text alone. It ships no launcher, binary, detector, hook, live
server, browser extension or sub-agent definition, and nothing in it reaches the
network: no telemetry, no sign-in, no update check, no fetch from impeccable.style or a
font host. If an instruction ever asks for one of those, skip it and say so in one line.

- **Screenshots:** use the browser tool the session already has (in oss-system,
  agent-browser) against the local dev server, at desktop and 390px width, in light and
  dark.
- **Mechanical scan:** read the changed markup and styles for the
  [craft floor](reference/craft-floor.md)'s Refuse list and the contract's rules above.
  Studio web's `npm test` runs the design guard.
- **Reports** go in chat and, in a Hamster session with a thread, on the thread with the
  screenshots. Nothing is saved under the repository.
- **No user to ask** (a delivery sandbox, CI, a delegated run): take the read-only or
  delegated path the reference gives, and state your assumptions in the delivery note.

## Setup

1. Read the contract above.
2. Load the request's playbook from the Commands table. For a critique whose
   Assessment A runs in this context, also read
   [reference/critique-rubric.md](reference/critique-rubric.md).
3. Inspect the target as it renders now before editing.
4. Read [reference/craft-floor.md](reference/craft-floor.md) immediately before any UI
   edit, including small refinements. Do not load it for planning-only work.

## How to design

- **The brief wins, then the contract.** Honor the request's explicit constraints. A
  pinned aesthetic never overrides Hamster's contract inside Studio.
- **Refinement preserves.** Keep the incumbent identity, behavior, copy and everything
  outside scope. Ask before replacing factual copy or adding claims. A redesign that
  replaces Studio's world is out of scope for this skill: stop and ask.
- **Loaded symbols stay out of the decoration.** A subject's world does not license
  emblems tied to militarism, supremacy, or hate movements as motifs, badges, or
  ornament.

## Modes

The mode names what the visitor's success looks like on this surface. Studio is an
**Operate** surface: scanability, consistency, native expectations and the real usage
scene outrank expression, and brand lives in precise details. Its docs and knowledge
pages are **Read**. See [operate.md](reference/operate.md),
[mode-operate.md](reference/mode-operate.md) and [mode-read.md](reference/mode-read.md);
[mode-persuade.md](reference/mode-persuade.md) applies only to a marketing page.

## Commands

| Command | Category | Description | Reference |
|---|---|---|---|
| `shape [feature]` | Build | Plan UX/UI before writing code | [reference/shape.md](reference/shape.md) |
| `extract [target]` | Build | Pull repeated values into existing tokens and components | [reference/extract.md](reference/extract.md) |
| `critique [target]` | Evaluate | UX design review with heuristic scoring | [reference/critique.md](reference/critique.md) |
| `audit [target]` | Evaluate | Technical quality checks (a11y, perf, responsive) | [reference/audit.md](reference/audit.md) |
| `polish [target]` | Refine | Final quality pass before shipping | [reference/polish.md](reference/polish.md) |
| `bolder [target]` | Refine | Amplify safe or bland designs, inside the world | [reference/bolder.md](reference/bolder.md) |
| `quieter [target]` | Refine | Tone down aggressive or overstimulating designs | [reference/quieter.md](reference/quieter.md) |
| `distill [target]` | Refine | Strip to essence, remove complexity | [reference/distill.md](reference/distill.md) |
| `harden [target]` | Refine | Production-ready: errors, i18n, edge cases | [reference/harden.md](reference/harden.md) |
| `onboard [target]` | Refine | First-run flows, empty states, activation | [reference/onboard.md](reference/onboard.md) |
| `animate [target]` | Enhance | Purposeful animation and motion | [reference/animate.md](reference/animate.md) |
| `colorize [target]` | Enhance | Strategic use of existing colour roles | [reference/colorize.md](reference/colorize.md) |
| `typeset [target]` | Enhance | Typography hierarchy within the type roles | [reference/typeset.md](reference/typeset.md) |
| `layout [target]` | Enhance | Spacing, rhythm, and visual hierarchy | [reference/layout.md](reference/layout.md) |
| `delight [target]` | Enhance | Small memorable touches that serve the task | [reference/delight.md](reference/delight.md) |
| `clarify [target]` | Fix | UX copy, labels, and error messages | [reference/clarify.md](reference/clarify.md) |
| `adapt [target]` | Fix | Different devices and screen sizes | [reference/adapt.md](reference/adapt.md) |
| `optimize [target]` | Fix | Diagnose and fix UI performance | [reference/optimize.md](reference/optimize.md) |

A reference's `$impeccable <command>` means that command from this table.

Routing:

- **No argument:** read [routing.md](reference/routing.md) and present its menu; never
  auto-run a command.
- **Explicit or clearly implied request to run a command:** load its reference and
  follow it. Ask once if two commands fit.
- **Otherwise:** treat the request as general design work on the incumbent
  implementation, under the contract above.

Upstream commands left out of this copy, and why, are listed in
[SOURCE.md](SOURCE.md).
