// Opening a thread's Evidence tab follows the member's own authorized change detail.
import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { createActivityFixture, evidenceThemes, threadId, threadSnapshot } from './thread-activity-fixture.mjs';

const fixture = await createActivityFixture();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE, headless: true });
try {
    const page = await browser.newPage({viewport:{width:1440,height:1000}});
    page.setDefaultTimeout(6000);
    const errors = [];
    page.on('pageerror', error => errors.push(error.message));
    const snapshot = threadSnapshot({ delegated: false, stage:'Idea', state:null });
    snapshot.teamWork = {...snapshot.teamWork, sourceChanges:[{ id:'submission:2', repository:'shop', state:'held' }]};
    fixture.set(snapshot);
    await page.goto(`${fixture.base}#thread=${threadId}`);
    await page.route('**/releases/changes/*', route => route.fulfill({ json: {
      id: 'submission:2', state: 'held', threadId, headSha: 'd'.repeat(40), repository: 'shop',
      checks: [{reportOnly: true, name: 'Retry stops after one attempt', state:'failed', verdictId:5,
        explanation: 'The same payment is retried only once.', evidence:[{id:1,observation:{note:'3 retries, limit 1'}}]}],
    } }));
    await page.route('**/media?target=*', route => route.fulfill({json:{canAdd:false, media:[]}}));
    await page.getByRole('tab', {name:'Evidence',exact:true}).click();
    const evidence = page.getByRole('region', {name:'Thread evidence'});
    await evidence.getByRole('button', {name:/Failed.*Retry stops/}).click();
    await evidence.getByText('3 retries, limit 1').waitFor();
    await evidence.getByRole('button', {name:'Open evidence'}).click();
    await evidence.getByText(/same payment is retried/).waitFor();
    await evidenceThemes(page, 'thread-evidence', { fullPage: false });
    await page.setViewportSize({width:390,height:844});
    await page.locator('.work-drawer').getByRole('heading',{name:'Thread evidence'}).waitFor();
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
    await evidenceThemes(page, 'thread-evidence-phone', { fullPage: false });
    assert.deepEqual(errors, []);

} finally {
  await browser.close();
  await fixture.close();
}
