// Studio's design guard: the interface is built from shadcn/ui (Base UI) components and Tailwind tokens.
// It fails on a new hand-written CSS file, a one-off pixel value in a Tailwind class, or a raw CSS variable in
// one (bg-[var(--surface-panel)] instead of bg-surface-panel). The lists below are what existed when the rule
// was set; they only shrink. See apps/studio/web/AGENTS.md.
import assert from 'node:assert/strict';
import { readdirSync, readFileSync, statSync } from 'node:fs';
import { join, relative } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

const SRC = fileURLToPath(new URL('.', import.meta.url));
const walk = dir => readdirSync(dir).flatMap(name => {
  const path = join(dir, name);
  return statSync(path).isDirectory() ? walk(path) : [relative(SRC, path)];
});
const files = walk(SRC);

/** The hand-written stylesheets that existed when Studio adopted shadcn. Delete an entry when its file goes;
 * never add one. A new look is a shadcn component (`npx shadcn@4.21.1 add <name>`) plus Tailwind utilities. */
const CSS_FILES = new Set([
  'WorkPanels.css',
  'artifact-view.css',
  'brand-tokens.css',
  'component-theme.css',
  'components/account-menu.css',
  'components/action-menu.css',
  'components/artifact-message-links.css',
  'components/back-button.css',
  'components/compact-controls.css',
  'components/composer-attachments.css',
  'components/document-toolbar.css',
  'components/field-shell.css',
  'components/file-list.css',
  'components/filter-pill.css',
  'components/inline-document-field.css',
  'components/list-panel.css',
  'components/message-attachments.css',
  'components/nav-row.css',
  'components/overlay.css',
  'components/page-content.css',
  'components/page-shell.css',
  'components/panel-add-action.css',
  'components/panel-content-header.css',
  'components/people-panel.css',
  'components/pill-picker.css',
  'components/pinned-navigation-item.css',
  'components/project-picker.css',
  'components/reorderable-panels.css',
  'components/resize-handle.css',
  'components/settings-section.css',
  'components/thread-navigation.css',
  'components/workspace-navigation.css',
  'evidence.css',
  'index.css',
  'journey-brand.css',
  'journey-overview.css',
  'journey.css',
  'knowledge.css',
  'lifecycle-panel.css',
  'map-language.css',
  'markdown-view.css',
  'mcp-apps-index.css',
  'mcp-apps-preview.css',
  'mcp-apps/view.css',
  'mcp-tool-call-item.css',
  'mcp-tool-calls.css',
  'prototype-panel.css',
  'release-lifecycle.css',
  'releases.css',
  'settings-panel.css',
  'signals.css',
  'styles/shadcn-tailwind.css',
  'telemetry.css',
  'uncertain-line.css',
  'workflow.css',
]);

/** Markup that may still carry a one-off pixel value or a raw CSS variable in a class, with how many. Empty: keep
 * it so. `components/ui/` is shadcn's own code and keeps the registry's values. */
const ONE_OFF_VALUES = {};

test('no new hand-written CSS files', () => {
  const css = files.filter(file => file.endsWith('.css'));
  const added = css.filter(file => !CSS_FILES.has(file));
  assert.deepEqual(added, [], `New CSS files: ${added.join(', ')}. Use a shadcn component and Tailwind utilities instead.`);
  const gone = [...CSS_FILES].filter(file => !css.includes(file));
  assert.deepEqual(gone, [], `Remove these deleted files from CSS_FILES in design-guard.test.mjs: ${gone.join(', ')}.`);
});

/** `w-[37px]`, `max-w-[400px]`, `top-[calc(100%-3px)]`: a pixel value written into a class. */
const PIXELS = /(?<![\w-])(?:[\w-]+:)*!?-?[a-z][\w-]*-\[[^\]\s"'`]*?\d*\.?\d+px[^\]\s"'`]*\]/g;
/** `bg-[var(--surface-panel)]`: a token written by hand instead of its Tailwind name. */
const RAW_VARIABLES = /(?<![\w-])(?:[\w-]+:)*!?-?[a-z][\w-]*-\[var\(--[\w-]+\)\]/g;

test('no one-off pixel values or raw CSS variables in Tailwind classes', () => {
  const found = files
    .filter(file => /\.(tsx|ts|jsx|mjs)$/.test(file) && !file.endsWith('.test.mjs') && !file.startsWith(join('components', 'ui')))
    .flatMap(file => {
      const text = readFileSync(join(SRC, file), 'utf8');
      const values = [...(text.match(PIXELS) ?? []), ...(text.match(RAW_VARIABLES) ?? [])];
      return values.length > (ONE_OFF_VALUES[file] ?? 0) ? [`${file}: ${values.join(' ')}`] : [];
    });
  assert.deepEqual(found, [], 'Use the Tailwind scale and token names (p-4, h-(--height-control), bg-surface-panel), not one-off values.');
});

test('the guard catches what it names', () => {
  assert.deepEqual('w-[37px] sm:max-w-[400px] top-[calc(100%-3px)] p-4 max-w-[85%]'.match(PIXELS), ['w-[37px]', 'sm:max-w-[400px]', 'top-[calc(100%-3px)]']);
  assert.deepEqual('bg-[var(--surface-panel)] hover:text-[var(--text-muted)] bg-surface-panel'.match(RAW_VARIABLES), ['bg-[var(--surface-panel)]', 'hover:text-[var(--text-muted)]']);
});
