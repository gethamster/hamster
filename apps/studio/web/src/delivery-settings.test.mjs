import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import React from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { transformWithOxc } from 'vite';

async function loadDeliverySettingsModule() {
  const source = readFileSync(new URL('./DeliverySettings.tsx', import.meta.url), 'utf8');
  const { code } = await transformWithOxc(source, 'DeliverySettings.tsx', {
    lang: 'tsx',
    jsx: { runtime: 'classic', pragma: 'React.createElement', pragmaFrag: 'React.Fragment' },
  });

  // Replace local TSX/TS imports with minimal test doubles so Node can execute
  // PreviewLinksSection directly without a bundler.
  const reactUrl = import.meta.resolve('react');
  const stubbed = `
import React from ${JSON.stringify(reactUrl)};
const lastSwitchProps = { current: null };
const Button = (p) => React.createElement('button', p, p.children);
const Switch = (p) => {
  lastSwitchProps.current = p;
  return React.createElement('button', {
    id: p.id,
    type: 'button',
    role: 'switch',
    'aria-checked': String(Boolean(p.checked)),
    disabled: Boolean(p.disabled),
  });
};
const Table = (p) => React.createElement('table', p, p.children);
const TableBody = (p) => React.createElement('tbody', p, p.children);
const TableCell = (p) => React.createElement('td', p, p.children);
const TableHead = (p) => React.createElement('th', p, p.children);
const TableHeader = (p) => React.createElement('thead', p, p.children);
const TableRow = (p) => React.createElement('tr', p, p.children);
const PanelContentHeader = (p) => React.createElement('header', null, p.title);
const PillPicker = () => React.createElement('div');
const ProjectSettings = (p) => React.createElement('div', null, typeof p.children === 'function' ? p.children('p-1') : p.children);
const SettingsNote = (p) => React.createElement('p', null, p.children);
const SettingsSection = (p) => React.createElement('section', { 'aria-label': p.label }, React.createElement('h2', null, p.label), p.children);
const SettingsRow = (p) => React.createElement('div', null, React.createElement('label', { htmlFor: p.htmlFor }, p.label), p.description ? React.createElement('p', null, p.description) : null, p.control);
const DividedList = (p) => React.createElement('div', { 'data-divided-list': 'true' }, p.children);
const StatusRegion = (p) => React.createElement('div', { role: 'status' }, p.children);
const LoadingPulse = () => React.createElement('div', null, 'Loading');
const loadDeliverySettings = async () => { throw new Error('unused'); };
const saveDeliverySettings = async () => { throw new Error('unused'); };
const userMessage = (e) => String(e);
const runAction = async (fn) => { await fn(); return 'ok'; };
export { lastSwitchProps };
` + code.replace(/^import\s+[\s\S]*?from\s+['"][^'"]+['"];?\s*$/gm, '');

  const url = `data:text/javascript;base64,${Buffer.from(stubbed).toString('base64')}`;
  return import(url);
}

test('PreviewLinksSection hides the entire Previews section when preview service is unavailable', async () => {
  const { PreviewLinksSection, lastSwitchProps } = await loadDeliverySettingsModule();

  for (const previews of [
    { enabled: false, offered: false },
    { enabled: true, offered: false },
    { enabled: false, offered: false, sizePage: 'https://account.example.test/tenants/t-1/settings' },
    null,
    undefined,
  ]) {
    lastSwitchProps.current = null;
    const html = renderToStaticMarkup(
      React.createElement(PreviewLinksSection, {
        projectId: 'project-1',
        previews,
        busy: false,
        onToggle: () => {},
      }),
    );
    assert.equal(html, '', `expected empty markup when previews=${JSON.stringify(previews)}`);
    assert.equal(lastSwitchProps.current, null, 'Switch must not render when preview service is unavailable');
  }
});

test('PreviewLinksSection renders an interactive toggle when preview service is available', async () => {
  const { PreviewLinksSection, lastSwitchProps } = await loadDeliverySettingsModule();
  const toggled = [];

  const offHtml = renderToStaticMarkup(
    React.createElement(PreviewLinksSection, {
      projectId: 'project-1',
      previews: { enabled: false, offered: true },
      busy: false,
      onToggle: enabled => toggled.push(enabled),
    }),
  );
  assert.match(offHtml, /<h2>Previews<\/h2>/);
  assert.match(offHtml, /Send a preview link/);
  assert.match(offHtml, /The delivery agent starts the app it changed and sends a link to try it\./);
  assert.doesNotMatch(offHtml, /This installation runs no preview service\./);
  assert.match(offHtml, /role="switch"/);
  assert.match(offHtml, /aria-checked="false"/);
  assert.doesNotMatch(offHtml, /disabled=""/);
  assert.equal(lastSwitchProps.current.disabled, false);
  lastSwitchProps.current.onCheckedChange(true);
  assert.deepEqual(toggled, [true], 'toggling invokes onToggle with the next boolean state');

  const onBusyHtml = renderToStaticMarkup(
    React.createElement(PreviewLinksSection, {
      projectId: 'project-1',
      previews: { enabled: true, offered: true },
      busy: true,
      onToggle: enabled => toggled.push(enabled),
    }),
  );
  assert.match(onBusyHtml, /aria-checked="true"/);
  assert.match(onBusyHtml, /disabled=""/);
  assert.equal(lastSwitchProps.current.disabled, true);
});
