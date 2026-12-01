import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { createActivityFixture, evidenceThemes, threadId, threadSnapshot } from './thread-activity-fixture.mjs';

const fixture = await createActivityFixture();
let browser;
let version = 0;
const title = 'Checkout returned server errors';
const summary = 'The checkout queue stayed healthy, but requests to the gateway timed out.';
const incident = 'c9bd67f3-858a-4458-a7d1-2ed95c43d2b4';
const fullOpening = [
  title,
  summary,
  `Observations\n\n- The queue stayed empty. [${incident}]`,
  'Hypotheses\n\n- The gateway was unavailable.',
  `Signals incident ${incident}`,
].join('\n\n');
const question = 'Should Delivery retry the gateway check or wait?'
  + ' Retry runs the check now. Wait leaves it paused.';
const snapshot = (opening, operationId = `signals-thread:${incident}`) => {
  const thread = threadSnapshot({ version: ++version, kind: 'waiting', state: 'waiting' });
  return {
    ...thread, title,
    messages: [{ ...thread.messages[0], text: opening, operationId }],
    members: [...thread.members, { id: 'other', name: 'Teammate' }],
    teamWork: {
      ...thread.teamWork,
      questions: [{
        id: 'gateway-question', question, respondentId: 'other', waitForAnswer: true, answer: null,
      }],
    },
  };
};

try {
  browser = await chromium.launch({
    executablePath: process.env.CHROME_EXECUTABLE
      || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
    headless: true,
  });
  const page = await browser.newPage();
  const detail = page.locator('.detail-pane');
  const opening = detail.locator('.chat-message').first();
  const details = opening.getByRole('button', { name: 'Details', exact: true });
  const closeWork = page.getByRole('button', { name: 'Close page', exact: true });
  const fullQuestion = detail.getByText(question, { exact: true });
  async function open(snapshot) {
    fixture.set(snapshot);
    await page.goto('about:blank');
    await page.goto(`${fixture.base}#thread=${threadId}`, { waitUntil: 'commit' });
    await detail.getByRole('heading', { name: snapshot.title, exact: true }).waitFor({ timeout: 30000 });
    await fullQuestion.waitFor({ timeout: 30000 });
  }

  await open(snapshot(fullOpening));
  for (const [name, viewport] of [
    ['desktop', { width: 1440, height: 1000 }],
    ['phone', { width: 390, height: 844 }],
  ]) {
    await page.setViewportSize(viewport);
    if (await closeWork.isVisible()) await closeWork.click();
    await opening.scrollIntoViewIfNeeded();
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
    await evidenceThemes(page, `thread-analysis-${name}`, { fullPage: false });
  }
  assert.equal(await opening.getByText(fullOpening, { exact: true }).isVisible(), false,
    'The full analysis is hidden until Details is opened');
  await opening.getByText(summary, { exact: true }).waitFor();
  assert.equal(await details.getAttribute('aria-expanded'), 'false');
  await details.focus();
  await page.keyboard.press('Enter');
  const expanded = opening.getByText(fullOpening, { exact: true });
  await expanded.waitFor();
  assert.equal(await expanded.textContent(), fullOpening, 'Details preserves the full opening verbatim');
  await fullQuestion.waitFor();
  assert.equal(fixture.commands.length, 0, 'Opening Details sends no command');

  const unstructured = [
    title, 'Symptoms are still unclear.\nNo single finding yet.', `Signals incident ${incident}`,
  ].join('\n\n');
  await open(snapshot(unstructured));
  await opening.getByText(unstructured, { exact: true }).waitFor();
  assert.equal(await details.count(), 0);

  await open(snapshot(fullOpening, 'member-opening'));
  await opening.getByText(fullOpening, { exact: true }).waitFor();
  assert.equal(await details.count(), 0);

  const failedOpening = [
    title,
    'Discovery could not complete a supported analysis of this evidence.',
    `Signals incident ${incident}`,
  ].join('\n\n');
  await open({ ...snapshot(failedOpening), title: 'Analysis did not complete' });
  const failedAnalysisUnfolded = await details.count() === 0
    && await opening.getByText(failedOpening, { exact: true }).isVisible();

  const multiline = `${summary}\nThe gateway remained unreachable.\n\nRetry after checking its health.`;
  const multilineOpening = fullOpening.replace(summary, multiline);
  await open({ ...snapshot(multilineOpening), title: 'Analysis with a longer finding' });
  const fullFinding = opening.getByText(multiline, { exact: true });
  const multilineFindingFolded = await details.count() === 1 && await fullFinding.isVisible();
  assert.deepEqual({ failedAnalysisUnfolded, multilineFindingFolded }, {
    failedAnalysisUnfolded: true, multilineFindingFolded: true,
  });
  assert.equal(await fullFinding.textContent(), multiline);
  await details.click();
  const multilineDetails = opening.getByText(multilineOpening, { exact: true });
  assert.equal(await multilineDetails.textContent(), multilineOpening);
  console.log('PASS failed analysis stays unfolded; multiline findings fold without losing text.');
  console.log('PASS Chief analysis summary, full Details, and unchanged question and other openings.');
} finally {
  await browser?.close();
  await fixture.close();
}
