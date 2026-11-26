import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';
import { toastWith } from './toasts.mjs';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const page = await browser.newPage({ viewport: { width: 900, height: 1000 } });
const errors = [];
page.on('pageerror', error => errors.push(error.message));
let detailsEnabled = false;
let featureFailure = false;
let detailReads = 0;
let detailsFailure;
let submitted;
let requestNumber = 0;
let supportedActions;
let actionFailure = '';
let actionStatus = 500;
let statusFailure;
let acceptedFailure = '';
const status = {
  request_id: null, phase: 'ready', error: null, updated_at: 1,
  installed: { release_id: 'r1', artifacts: { studio: '1.0.0' } }, available: null,
  services: [], schedule: { enabled: false, minute_utc: 180 }, automatic_updates: true,
  track: 'general-release', installed_track: 'general-release', manifest_digest: 'a'.repeat(64),
};
const reply = (route, body, code = 200) => route.fulfill({ status: code, contentType: 'application/json', body: JSON.stringify(body) });
await page.route('**/api/**', route => reply(route, []));
await page.route('**/auth/session', route => reply(route, { user: { id: 'owner', name: 'Owner' }, csrfToken: 'fixture', canManageInstance: true, organizations: [{ id: 'org-1', name: 'Example', canManageOrganization: true }], projects: [{ id: 'project-1', orgId: 'org-1', name: 'Example project', canManageAccess: true }] }));
await page.route('**/api/v1/system/updates', async route => {
  if (route.request().method() === 'POST') {
    if (actionFailure) return reply(route, { error: actionFailure }, actionStatus);
    submitted = route.request().postDataJSON();
    status.request_id = `request-${++requestNumber}`; status.phase = acceptedFailure ? 'failed' : submitted.action === 'install' ? 'downloading' : 'saved'; status.error = acceptedFailure || null;
    if (submitted.action === 'track') status.track = submitted.track;
    if (submitted.action === 'automatic') status.automatic_updates = true;
    if (submitted.action === 'schedule') { status.schedule = submitted.schedule; status.automatic_updates = false; }
    return reply(route, { requestId: status.request_id });
  }
  if (statusFailure) return reply(route, { error: statusFailure.error }, statusFailure.code);
  return reply(route, { status, pending: null, supported_actions: supportedActions });
});
await page.route('**/api/v1/system/features', route => featureFailure ? reply(route, { error: 'Release features are unavailable.' }, 503) : reply(route, {
  track: status.installed_track, manifest_digest: status.manifest_digest,
  flags: { 'studio.release-details': detailsEnabled },
}));
await page.route('**/api/v1/system/release-details', route => {
  detailReads += 1;
  if (detailsFailure) return reply(route, { error: detailsFailure.error }, detailsFailure.code);
  return detailsEnabled ? reply(route, {
    track: status.installed_track, manifest_digest: status.manifest_digest,
    artifact_digests: { studio: 'b'.repeat(64) }, feature_flags: { 'studio.release-details': true },
  }) : reply(route, { error: 'Not found' }, 404);
});

async function capture(name) {
  const destination = process.env.SETTINGS_INFRA_SCREENSHOTS;
  if (!destination) return;
  await mkdir(destination, { recursive: true });
  for (const [width, theme] of [[1280, 'light'], [1280, 'dark'], [390, 'dark']]) {
    await page.setViewportSize({ width, height: 1000 });
    await page.evaluate(async theme => {
      const { setAppearance } = await import('/src/appearance.mjs');
      setAppearance(theme, window, document);
      await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
    }, theme);
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true, `${name} fits ${width}px`);
    await page.screenshot({ animations: 'disabled', path: `${destination}/${name}-${width}-${theme}.png` });
  }
  await page.setViewportSize({ width: 900, height: 1000 });
}
try {
  await page.goto(`${server.resolvedUrls.local[0]}#settings/updates`);
  const track = page.getByRole('combobox', { name: 'Release track' });
  const policy = page.getByRole('combobox', { name: 'Update policy' });
  const choose = async (picker, label) => {
    await picker.click();
    await page.getByRole('option', { name: label, exact: true }).click();
  };
  // Sonner marks a toast removed on dismiss and also when its 4000ms lifetime ends; a deadline under that lifetime tells the two apart.
  const dismissed = text => page.locator('[data-sonner-toast][data-removed="false"]').filter({ hasText: text }).waitFor({ state: 'detached', timeout: 2000 });
  const painted = () => page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  const save = async name => Promise.all([
    page.waitForResponse(response => response.url().endsWith('/api/v1/system/updates') && response.request().method() === 'POST'),
    page.getByRole('button', { name }).click(),
  ]);
  const chooseAndSave = (picker, label) => Promise.all([
    page.waitForResponse(response => response.url().endsWith('/api/v1/system/updates') && response.request().method() === 'POST'),
    choose(picker, label),
  ]);
  const settled = () => page.waitForFunction(() => [...document.querySelectorAll('[role=combobox]')].every(control => !control.disabled));
  await track.waitFor();
  assert.equal(await track.innerText(), 'General release');
  assert.equal(await policy.innerText(), 'Automatic');
  assert.equal(await page.getByRole('button', { name: /Save track|Save update policy/ }).count(), 0);
  assert.equal(await page.getByText('Update completed.', { exact: true }).count(), 0, 'Opening a historically completed update never reports success');
  assert.equal(await page.locator('.panel-content-header .panel-content-actions').getByRole('button', { name: 'Check for updates', exact: true }).count(), 1, 'Check is the shared header action');
  const disclosure = page.getByRole('button', { name: 'Release details', exact: true });
  assert.equal(await disclosure.getAttribute('aria-expanded'), 'false');
  await capture('updates-default');
  assert.equal(await page.getByText('a'.repeat(64), { exact: true }).count(), 0, 'Diagnostics start collapsed');
  const disclosureStyle = await disclosure.evaluate(node => ({ background: getComputedStyle(node).backgroundColor, width: node.getBoundingClientRect().width, parent: node.parentElement.getBoundingClientRect().width }));
  assert.equal(disclosureStyle.background, 'rgba(0, 0, 0, 0)', 'Ordinary detail disclosure is unfilled');
  assert.ok(Math.abs(disclosureStyle.width - disclosureStyle.parent) < 1, 'The ordinary disclosure spans the content column');
  const disclosureUrl = page.url();
  assert.equal(await disclosure.locator('svg.lucide-chevron-down').count(), 1, 'A closed disclosure points down rather than toward another page');
  await disclosure.focus(); await page.keyboard.press('Enter');
  assert.equal(await disclosure.getAttribute('aria-expanded'), 'true', 'Enter expands the disclosure');
  assert.equal(page.url(), disclosureUrl, 'Release details expands inline without navigation');
  await page.waitForFunction(button => getComputedStyle(button.querySelector('svg')).rotate === '180deg', await disclosure.elementHandle());
  assert.equal(detailReads, 0, 'Disabled remote details are not fetched');
  const configuration = page.locator('[aria-label="Installed configuration"]');
  await configuration.getByText('a'.repeat(64), { exact: true }).waitFor();
  const [triggerBox, detailsBox] = await Promise.all([disclosure.boundingBox(), configuration.boundingBox()]);
  assert.ok(detailsBox.y >= triggerBox.y + triggerBox.height, 'Release details opens below its row');
  await configuration.getByText('studio.release-details', { exact: true }).waitFor();
  assert.equal(await configuration.getByText('Disabled', { exact: true }).count(), 1);
  await chooseAndSave(track, 'Early release');
  await settled();
  assert.deepEqual(submitted, { action: 'track', track: 'early-release' });
  await page.getByText(/Waiting for a compatible update on the selected track/).waitFor();
  actionFailure = 'The updater refused the request.';
  await chooseAndSave(policy, 'Manual');
  const policyError = page.locator('#update-policy-error');
  await policyError.filter({ hasText: actionFailure }).waitFor();
  assert.equal(await policyError.getAttribute('role'), 'alert', 'A refused policy submission is shown at its form');
  assert.equal(await page.locator('form[aria-describedby="update-policy-error"]').count(), 1, 'The policy form is described by its failure');
  assert.equal(await toastWith(page, actionFailure).count(), 0, 'A refused form submission does not toast');
  actionFailure = '';
  await Promise.all([page.waitForResponse(response => response.url().endsWith('/api/v1/system/updates') && response.request().method() === 'POST'), policyError.getByRole('button', { name: 'Try again', exact: true }).click()]);
  await settled();
  await policyError.waitFor({ state: 'detached' });
  assert.deepEqual(submitted, { action: 'schedule', schedule: { enabled: false, minute_utc: 180 } });
  await chooseAndSave(policy, 'Automatic');
  await settled();
  assert.deepEqual(submitted, { action: 'automatic' });
  await chooseAndSave(policy, 'Nightly'); await settled();
  const nightlyTime = page.getByLabel('Nightly time (UTC)', { exact: true });
  const beforeTimeEdit = requestNumber;
  await nightlyTime.fill('04:30');
  assert.equal(requestNumber, beforeTimeEdit, 'Typing a nightly time does not save partial edits');
  await Promise.all([page.waitForResponse(response => response.url().endsWith('/api/v1/system/updates') && response.request().method() === 'POST'), nightlyTime.blur()]);
  await settled();
  assert.deepEqual(submitted, { action: 'schedule', schedule: { enabled: true, minute_utc: 270 } });
  await chooseAndSave(policy, 'Automatic'); await settled();
  detailsEnabled = true;
  await configuration.getByText('Enabled', { exact: true }).waitFor();
  detailsFailure = { code: 500, error: 'Release details are unavailable.' };
  await disclosure.click();
  await disclosure.click();
  await toastWith(page, detailsFailure.error).waitFor();
  assert.equal(await disclosure.isVisible(), true, 'A failed details read keeps the report and its button');
  assert.equal(await page.getByRole('alert').count(), 0, 'A failed details read toasts and leaves no inline alert');
  detailsFailure = undefined;
  await disclosure.click();
  await Promise.all([
    page.waitForResponse(response => response.url().endsWith('/api/v1/system/release-details') && response.status() === 200),
    disclosure.click(),
  ]);
  await page.getByText('b'.repeat(64), { exact: true }).waitFor();
  await painted();
  await dismissed('Release details are unavailable.');
  assert.equal(detailReads, 2);
  await capture('updates-details');
  if (process.env.SYSTEM_UPDATES_SCREENSHOT) {
    await page.screenshot({ path: process.env.SYSTEM_UPDATES_SCREENSHOT, fullPage: true });
    await page.setViewportSize({ width: 390, height: 844 });
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true, 'Update controls fit a narrow viewport');
  }
  detailsEnabled = false;
  status.manifest_digest = 'c'.repeat(64);
  await page.getByText('b'.repeat(64), { exact: true }).waitFor({ state: 'detached' });
  await configuration.getByText('c'.repeat(64), { exact: true }).waitFor();
  await configuration.getByText('Disabled', { exact: true }).waitFor();
  assert.equal(await disclosure.getAttribute('aria-expanded'), 'true', 'Local diagnostics stay available when remote details are disabled');
  supportedActions = ['check', 'track', 'automatic'];
  status.automatic_updates = false; status.schedule.enabled = false;
  status.available = { release_id: 'r2', catalog_sha256: 'd'.repeat(64), versions: { studio: '1.0.1' }, no_change: false };
  await page.reload();
  await page.getByText('Update policy: Manual', { exact: true }).waitFor();
  assert.equal(await page.getByRole('combobox', { name: 'Update policy' }).count(), 0);
  assert.equal(await page.getByRole('button', { name: 'Download and install' }).count(), 0);
  await save('Use automatic updates');
  assert.deepEqual(submitted, { action: 'automatic' });
  featureFailure = true;
  await page.reload();
  await page.getByText('Release features are unavailable.', { exact: true }).waitFor();
  await disclosure.click();
  await configuration.getByText('c'.repeat(64), { exact: true }).waitFor();
  assert.equal(await configuration.getByText('Disabled', { exact: true }).count(), 0, 'Unavailable flags are not reported as disabled');
  assert.equal(await track.isVisible(), true, 'Feature metadata failure does not remove update controls');
  assert.equal(detailReads, 2, 'Unavailable feature metadata never loads remote details');
  featureFailure = false;
  await page.getByText('Release features are unavailable.', { exact: true }).waitFor({ state: 'detached' });
  featureFailure = true;
  await page.waitForResponse(response => response.url().endsWith('/api/v1/system/features') && response.status() === 503);
  await painted();
  assert.equal(await configuration.getByText('Disabled', { exact: true }).count(), 1, 'A failed features poll keeps the flags on screen');
  assert.equal(await page.getByRole('alert').count(), 0, 'A failed features poll with flags on screen shows nothing');
  featureFailure = false;
  const failedStatusRead = code => page.waitForResponse(response => response.url().endsWith('/api/v1/system/updates') && response.request().method() === 'GET' && response.status() === code);
  actionFailure = 'The updater refused the request.';
  await page.getByRole('button', { name: 'Check for updates' }).click();
  await toastWith(page, actionFailure).waitFor();
  assert.equal(await page.getByRole('alert').count(), 0, 'A failed update action toasts and leaves no inline alert');
  actionFailure = '';
  await save('Check for updates');
  await painted();
  await dismissed('The updater refused the request.');
  assert.deepEqual(submitted, { action: 'check' });
  actionFailure = 'The update request outcome is not known. Check again to see its state.'; actionStatus = 503;
  await page.getByRole('button', { name: 'Check for updates' }).click();
  await page.getByRole('alert').filter({ hasText: actionFailure }).waitFor();
  assert.equal(await toastWith(page, actionFailure).count(), 0, 'An uncertain update request stays inline');
  actionFailure = ''; actionStatus = 500;
  await save('Check for updates');
  await page.getByRole('alert').waitFor({ state: 'detached' });
  actionFailure = 'The updater refused the request.';
  await chooseAndSave(track, 'Developer preview');
  const trackError = page.locator('#update-track-error');
  await trackError.filter({ hasText: actionFailure }).waitFor();
  assert.equal(await trackError.getAttribute('role'), 'alert', 'A refused track submission is shown at its form');
  assert.equal(await page.locator('form[aria-describedby="update-track-error"]').count(), 1, 'The track form is described by its failure');
  actionFailure = '';
  await Promise.all([page.waitForResponse(response => response.url().endsWith('/api/v1/system/updates') && response.request().method() === 'POST'), trackError.getByRole('button', { name: 'Try again', exact: true }).click()]);
  await settled();
  await trackError.waitFor({ state: 'detached' });
  assert.deepEqual(submitted, { action: 'track', track: 'developer-preview' });
  acceptedFailure = 'The release track could not be changed.';
  await chooseAndSave(track, 'General release');
  await trackError.filter({ hasText: acceptedFailure }).waitFor();
  assert.equal(await page.getByRole('alert').count(), 1, 'An accepted preference failure is reported once at its field');
  assert.equal(await track.innerText(), 'General release', 'The attempted value remains available for retry');
  acceptedFailure = '';
  await Promise.all([page.waitForResponse(response => response.url().endsWith('/api/v1/system/updates') && response.request().method() === 'POST'), trackError.getByRole('button', { name: 'Try again', exact: true }).click()]);
  await settled(); await trackError.waitFor({ state: 'detached' });
  statusFailure = { code: 500, error: 'Update status is unavailable.' };
  await failedStatusRead(500);
  await failedStatusRead(500);
  await painted();
  assert.equal(await track.isVisible(), true, 'A failed poll keeps the last good report');
  assert.equal(await page.getByRole('alert').count(), 0, 'A failed poll with a report on screen shows nothing');
  assert.equal(await toastWith(page, statusFailure.error).count(), 0, 'A failed poll never toasts');
  statusFailure = { code: 403, error: 'You no longer have access to updates.' };
  await page.getByRole('alert').filter({ hasText: statusFailure.error }).waitFor();
  assert.equal(await track.count(), 0, 'A refused poll replaces the report');
  statusFailure = { code: 500, error: 'Update status is unavailable.' };
  await page.reload();
  await page.getByRole('alert').filter({ hasText: statusFailure.error }).waitFor();
  assert.equal(await track.count(), 0, 'A failed first load shows its reason in place of the report');
  statusFailure = undefined;
  await track.waitFor();
  await page.getByRole('alert').waitFor({ state: 'detached' });
  // A provider sign-in wait keeps a phase that is not failed: its reason is information, not an alert.
  // The updater's sentence (`packages/system/src/native_install/updates.rs` `sign_in_hold`).
  const signInWait = 'A provider sign-in is in progress in Studio, so the update did not start. It can run when the sign-in finishes, or within 10 minutes at the latest.';
  status.phase = 'checked'; status.error = signInWait;
  await page.getByRole('status').getByText(signInWait, { exact: true }).waitFor();
  assert.equal(await page.getByRole('alert').filter({ hasText: signInWait }).count(), 0, 'A sign-in wait is not shown as a failure');
  status.phase = 'ready'; status.error = null;
  await page.getByText(signInWait, { exact: true }).waitFor({ state: 'detached' });
  supportedActions = ['check', 'install', 'track', 'schedule', 'automatic'];
  status.available = { release_id: 'r2', catalog_sha256: 'd'.repeat(64), versions: { studio: '1.0.1' }, no_change: false };
  await page.reload();
  await page.getByRole('button', { name: 'Download and install', exact: true }).waitFor();
  assert.equal(await toastWith(page, 'Update completed.').count(), 0, 'A fresh view does not toast an earlier completion');
  await save('Download and install');
  await page.getByText('Downloading and verifying updates…', { exact: true }).waitFor();
  assert.equal(await page.getByRole('button', { name: 'Check for updates', exact: true }).isDisabled(), true);
  await capture('updates-installing');
  status.phase = 'ready'; status.installed.release_id = 'r2'; status.available = null;
  await toastWith(page, 'Update completed.').waitFor();
  assert.equal(await page.locator('.settings-content').getByText('Update completed.', { exact: true }).count(), 0, 'Completion is a transient notification, never page content');
  await page.reload(); await track.waitFor();
  assert.equal(await page.getByText('Update completed.', { exact: true }).count(), 0, 'Reloading a completed update remains quiet');
  assert.deepEqual(errors, []);
  console.log('PASS direct track/policy saves, deferred nightly time save, accepted preference failure, header action, ordinary disclosure, user-triggered transient install completion, track selection, automatic/manual policy, hosted action limits, installed-track hold, flag-gated release details, action toasts, uncertain action feedback, silent polls, refusals, first-load failures and a sign-in wait shown as information');
} finally {
  await browser.close();
  await server.close();
}
