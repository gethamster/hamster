// The shared dated timeline fits its dates, aligns the rail, and preserves a modest panel inset.
import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { createActivityFixture, evidenceThemes, settle, threadId, threadSnapshot } from './thread-activity-fixture.mjs';

const fixture = await createActivityFixture();
let browser;
const base = threadSnapshot({ delegated: false });
fixture.set({ ...base, records: { ...base.records, events: [
  { title: 'Prototype ready', at: '2026-11-24T23:37:00.000Z', revision: 1 },
  { title: 'An earlier update with a longer title that wraps naturally within the activity panel', at: '2026-09-11T17:07:00.000Z', revision: 1 },
] } });
try {
  browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
  const page = await (await browser.newContext({ viewport: { width: 1440, height: 1000 }, locale: 'en-US', timezoneId: 'America/Los_Angeles' })).newPage();
  await page.clock.setFixedTime('2026-12-22T20:00:00Z');
  page.setDefaultTimeout(10000);
  const errors = [];
  page.on('pageerror', error => errors.push(error.message));
  await page.goto(`${fixture.base}#thread=${threadId}`);
  await page.getByRole('tab', { name: 'Activity', exact: true }).click();
  const timeline = page.locator('.journey');
  await timeline.getByText('Nov 24, 3:37 PM', { exact: true }).waitFor();
  for (const width of [1440, 390]) {
    await page.setViewportSize({ width, height: width === 390 ? 844 : 1000 });
    await settle(page);
    const layout = await timeline.evaluate(section => {
      const rows = [...section.querySelectorAll('.timeline-event')];
      return { inset: rows[0].firstElementChild.getBoundingClientRect().left - section.getBoundingClientRect().left,
        columns: rows.map(row => ({ date: row.firstElementChild.getBoundingClientRect().width, rail: row.children[1].getBoundingClientRect().left, gap: row.children[1].getBoundingClientRect().left - row.firstElementChild.getBoundingClientRect().right })) };
    });
    assert.equal(layout.inset, 8, `${width}px: a standard p-2 inset`);
    assert.ok(layout.columns.every(column => column.rail === layout.columns[0].rail), 'Every row shares one rail position');
    assert.ok(layout.columns.every(column => column.date < 128 && column.gap === 12), `Dates fit their content with the standard rail gap: ${JSON.stringify(layout)}`);
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true, 'No horizontal overflow');
    await evidenceThemes(page, `activity-timeline-${width}`, { fullPage: false });
  }
  assert.deepEqual(errors, []);
  console.log('Activity timeline passed at 1440px and 390px: local dates, p-2 inset, content-width date column and aligned rail.');
} finally {
  await browser?.close();
  await fixture.close();
}
