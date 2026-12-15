# Studio web: shadcn components first

Follow the [Studio notes](../AGENTS.md) first. This is Studio web's design contract, which
[interface-design](../../../.agents/skills/interface-design/SKILL.md) defers to as the target's own contract.

Studio's component layer is [shadcn/ui](https://ui.shadcn.com) in its Base UI variant (`components.json`, style
`base-nova`). The shadcn components live in `src/components/ui/` as code we own; they read Studio's palette
through the shadcn token names in `src/index.css` (`:root` and `.dark`), so light and dark come for free.

1. **Use the shadcn component first.** Button, Badge, Avatar, Card, Item, Tabs, Popover, Dialog, Sheet, Tooltip,
   DropdownMenu, Collapsible, ScrollArea, Input, InputGroup, Textarea, Field, Separator, Empty, Kbd, Spinner and
   the rest of the registry. Check `src/components/ui/` and then the registry before writing markup. Add a missing
   one with the shadcn MCP server (in `.mcp.json` and `.codex/config.toml`) or
   `npx shadcn@4.21.1 add <name>` from this directory. Answer "no" when it offers to overwrite an existing file:
   Button, Badge and Input carry Studio's pill shapes and control heights.
2. **Compose, then extend.** A Studio component (`MessageBubble`, `ListRow`, `DetailRow`, `WorkGroup`, `StatusPill`,
   `PersonAvatar`, `EvidenceDisclosure`, `TimelineFold`, `TimelineRow` on its rail) is a shadcn component with Studio's props. Add a variant to
   the shadcn component (`cva`) rather than restyling it at a call site.
3. **Tailwind tokens only.** Colours, radii, type and spacing come from the theme: `bg-surface-panel`,
   `text-muted-foreground`, `rounded-panel`, `text-label`, `h-(--height-control)`, the 4px spacing scale. No
   `bg-[var(--…)]`; when a Studio role has no utility, add it to `@theme inline` in `src/index.css`.
4. **No new hand-written CSS files, no one-off pixel values.** No `w-[37px]` or `top-[calc(100%-3px)]`; use the
   scale (`w-9`, `max-w-100`) or a token. `src/design-guard.test.mjs` (`npm test`) fails on either, with the
   stylesheets that existed when this rule was set as its allowlist. That list only shrinks: when a screen moves to
   shadcn, delete its CSS and its entry.
5. **Legacy CSS stays below the utilities.** An unlayered element rule (`textarea { … }`) outranks every Tailwind
   utility, so a shadcn component looks wrong under it. Element defaults go in `@layer base`. The remaining legacy stylesheets are unlayered too, so a class they set
   (`.panel-add-action`) still beats a utility on the same element: change the markup's classes or move the screen
   off that file, never fight it with `!important`.
6. **Class names a test needs stay as hooks.** Browser tests and the MCP index's per-bot skins select on classes
   such as `chat-message`, `chat-composer-bar`, `timeline-event` and `list-row-title`. Keep the class on the
   rebuilt element; it carries no style.

7. **Page headers and table headers stay put; only content scrolls.** Build a list page on `ListPanel` and a table on
   the shared `Table`, and it is automatic: no page-by-page sticky CSS (decision `6470e3f4`).

Check a changed screen in light, dark and at 390px, as the thread page's evidence does.

For a design pass on a screen (critique, audit, polish, layout and the rest), use the vendored
[impeccable](../../../.agents/skills/impeccable/SKILL.md) skill. This contract and interface-design win
where it disagrees.
