// A Prototype panel without a live preview says why and offers the step that exists in that state.
import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { createActivityFixture, evidenceThemes, settle, threadId, threadSnapshot } from './thread-activity-fixture.mjs';

const fixture = await createActivityFixture();
let browser;
const withPreview = (status, { versions = 1 } = {}) => {
  const base = threadSnapshot({ delegated: false });
  const list = Array.from({ length: versions }, (_, index) => ({
    id: `v${index + 1}`, number: index + 1, description: 'Pricing simulator', at: '2026-12-17T10:00:00.000Z', commit: '',
    preview: { status: index + 1 === versions ? status : 'ready', checks: [] },
  }));
  return { ...base, revision: versions, phase: 'prototype', lifecycle: {
    currentVersionId: `v${versions}`, versions: list, questions: [], reviews: [], findings: [], events: [],
    release: { versionId: `v${versions}`, policy: 'auto', status: 'awaiting-approval', requiredReviewerIds: ['owner'] },
  } };
};

async function open(page) {
  await page.goto(`${fixture.base}#thread=${threadId}`);
  await page.reload();
  const tab = page.getByRole('tab', { name: 'Prototype', exact: true });
  await Promise.race([tab.waitFor(), page.getByRole('button', { name: 'Open work panel' }).waitFor()]);
  if (!(await tab.count())) await page.getByRole('button', { name: 'Open work panel' }).click();
  await tab.click();
  await page.getByRole('group', { name: 'Prototype view' }).getByRole('button', { name: 'Preview', exact: true }).click();
  const status = page.locator('.prototype-running [role=status]');
  await status.waitFor();
  return status;
}

try {
  browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
  for (const width of [1280, 390]) {
    const page = await (await browser.newContext({ viewport: { width, height: 800 } })).newPage();
    page.setDefaultTimeout(10000);

    // A failed preview names what happened and offers a way to see what was built.
    fixture.set(withPreview('failed'));
    let status = await open(page);
    assert.match(await status.innerText(), /The preview didn’t start\./);
    await settle(page);
    await evidenceThemes(page, `prototype-panel-failed-${width}`, { fullPage: false });
    await status.getByRole('button', { name: 'See the changes' }).click();
    assert.equal(await page.locator('.prototype-changes').isVisible(), true, 'See the changes opens the Changes view');

    // A preview that is still starting says it shows here when ready.
    fixture.set(withPreview('preparing'));
    status = await open(page);
    assert.match(await status.innerText(), /The preview isn’t ready yet\. It shows here when it starts\./);
    await settle(page);
    await evidenceThemes(page, `prototype-panel-preparing-${width}`, { fullPage: false });

    // An earlier version has no live preview: the panel offers the current one.
    fixture.set(withPreview('ready', { versions: 2 }));
    await page.evaluate(id => sessionStorage.setItem(`studio:version:${id}:prototype`, 'v1'), threadId);
    status = await open(page);
    assert.match(await status.innerText(), /Only the current version has a live preview\./);
    await status.getByRole('button', { name: 'Show the current version' }).click();
    await page.locator('.prototype-running iframe, .prototype-running [role=status]').first().waitFor();
    assert.equal(await page.evaluate(id => sessionStorage.getItem(`studio:version:${id}:prototype`), threadId), '', 'The current version is selected again');
    await page.close();
  }
  console.log('Prototype panel passed: failed and preparing previews each name a next step at 1280px and 390px.');
} finally {
  await browser?.close();
  await fixture.close();
}
