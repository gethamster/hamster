// The thread panels' composers and buttons, through the real panels and `command`. A typed form shows
// the server's rejection at the form: inline, role="alert", linked to its field by aria-describedby,
// never as a toast, with the typed text kept; the next submit clears it. A button or picker toasts a
// 4xx under its own id, which its next success dismisses, and shows an uncertain outcome inline with
// no toast. Every check prints its own line, and the run fails if any did.
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';
import { linkedAlertText, noToast as noLiveToast, toastWith } from './toasts.mjs';
import { settle } from './thread-activity-fixture.mjs';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const context = await browser.newContext({ colorScheme: 'light' });
const page = await context.newPage();
page.setDefaultTimeout(5000);
const errors = [];
page.on('pageerror', error => errors.push(error.message));

// The answer to each command, keyed `<thread id>:<action>`, and to the inbox reply, keyed `inputs`.
// `gate` holds the answer until the test releases it, so a check can run while the submit is pending.
const answers = new Map();
const json = (route, status, body) => route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });
async function answer(route, key) {
  const planned = answers.get(key) ?? { status: 200, body: {} };
  answers.delete(key);
  if (planned.gate) await planned.gate;
  return json(route, planned.status ?? 200, planned.body ?? {});
}
await page.route('**/api/v1/threads/*/commands', route => {
  const id = decodeURIComponent(new URL(route.request().url()).pathname.split('/')[4]);
  return answer(route, `${id}:${route.request().postDataJSON().action}`);
});
await page.route('**/api/v1/conversations/*/inputs', route => answer(route, 'inputs'));
await page.route('http://127.0.0.1:9/preview/**', route => route.fulfill({ status: 200, contentType: 'text/html', body: '<p>Preview</p>' }));
const responded = key => page.waitForResponse(response => key === 'inputs'
  ? response.url().includes('/inputs')
  : response.url().includes(`/threads/${key.split(':')[0]}/commands`) && response.request().postDataJSON()?.action === key.split(':')[1]);
function hold(key) {
  let release;
  answers.set(key, { gate: new Promise(resolve => { release = resolve; }) });
  return release;
}
const unavailable = 'Hamster is temporarily unavailable. Try again in a few minutes.';

const failures = [];
async function check(label, run) {
  try { await run(); console.log(`ok - ${label}`); }
  catch (error) { failures.push(label); console.log(`not ok - ${label}\n    ${String(error.message).split('\n')[0]}`); }
}
const liveToasts = page.locator('li[data-sonner-toast]:not([data-removed="true"])');
const activeToastIds = () => page.evaluate(() => window.activeToastIds());
const panel = name => page.locator(`[data-case="${name}"]`);
async function waitForLinkedAlert(field, sentence) {
  const handle = await field.elementHandle();
  await page.waitForFunction(([element, text]) => (element.getAttribute('aria-describedby') || '').split(/\s+/).filter(Boolean)
    .some(id => { const node = document.getElementById(id); return node?.getAttribute('role') === 'alert' && node.textContent === text; }),
  [handle, sentence], { timeout: 2000 }).catch(async () => { throw new Error(`linked alert is ${JSON.stringify(await linkedAlertText(field))}`); });
}
/** A toast left by an earlier section (older code toasts typed failures) expires before the next one starts. */
const toastsGone = () => liveToasts.first().waitFor({ state: 'detached', timeout: 8000 });
const noToast = () => noLiveToast(page);

/** Answers `key` with `status` and the sentence, runs `submit` (after typing `text` into `field`), and waits for the answer. */
async function fail({ field, text, key, submit, status = 422, sentence }) {
  answers.set(key, { status, body: sentence === undefined ? {} : { error: sentence } });
  if (text !== undefined) await field.fill(text);
  const response = responded(key);
  await submit();
  await response;
}
async function succeed(key, submit) {
  const response = responded(key);
  await submit();
  await response;
}

/** A 4xx answer to a typed form: the sentence in the form's linked alert, no toast, the text kept. */
async function checkRefusal({ label, field, text, key, submit, status, sentence, shown = sentence }) {
  await toastsGone().catch(() => {});
  await fail({ field, text, key, submit, status, sentence });
  await check(`${label}: the server sentence shows in the form's alert, linked by aria-describedby`, () => waitForLinkedAlert(field, shown));
  await check(`${label}: no toast`, noToast);
  await check(`${label}: the typed text is kept`, async () => assert.equal(await field.inputValue(), text));
}
/** The next submit clears the alert while it is still pending. */
async function checkClearedAtNextSubmit(label, field, key, submit) {
  const release = hold(key);
  const response = responded(key);
  await submit();
  await check(`${label}: the next submit clears the alert`, async () => {
    const handle = await field.elementHandle();
    await page.waitForFunction(element => !(element.getAttribute('aria-describedby') || '').split(/\s+/).filter(Boolean)
      .some(id => document.getElementById(id)?.getAttribute('role') === 'alert'), handle, { timeout: 2000 })
      .catch(async () => { throw new Error(`linked alert is still ${JSON.stringify(await linkedAlertText(field))}`); });
  });
  release();
  await response;
}
/** A button's 4xx toasts under `toastId`; its next success dismisses that toast. */
async function checkToastThenDismissed({ label, toastId, key, submit, sentence, inline }) {
  await toastsGone().catch(() => {});
  await fail({ key, submit, sentence });
  await check(`${label}: a 4xx toasts under ${toastId}`, async () => {
    await toastWith(page, sentence).waitFor({ timeout: 2000 });
    assert.ok((await activeToastIds()).includes(toastId), `active toast ids: ${JSON.stringify(await activeToastIds())}`);
  });
  await check(`${label}: the 4xx is not also inline`, async () => assert.equal(await inline.filter({ hasText: sentence }).count(), 0));
  const shown = await toastWith(page, sentence).count();
  await succeed(key, submit);
  await check(`${label}: the next success dismisses ${toastId}`, async () => {
    assert.ok(shown > 0, 'no toast was shown to dismiss');
    await page.waitForFunction(text => ![...document.querySelectorAll('li[data-sonner-toast]')]
      .some(item => item.textContent.includes(text) && item.dataset.removed !== 'true'), sentence, { timeout: 1000 });
    assert.ok(!(await activeToastIds()).includes(toastId));
  });
}
/** A button's uncertain outcome (503) shows inline and never as a toast. */
async function checkUncertainInline({ label, key, submit, inline, status = 503, sentence }) {
  await toastsGone().catch(() => {});
  await fail({ key, submit, status, sentence });
  const shown = sentence ?? unavailable;
  await check(`${label}: an uncertain outcome (${status}) shows inline`, () => inline.filter({ hasText: shown }).first().waitFor({ timeout: 2000 }));
  await check(`${label}: an uncertain outcome (${status}) does not toast`, noToast);
}

try {
  await page.goto(`${server.resolvedUrls.local[0]}tests/lifecycle-composers.html`);
  await panel('questions').getByText('Which region ships first?').waitFor();

  // The questions panel: the Answer composer and the reassign picker.
  {
    const scope = panel('questions');
    const field = scope.getByRole('textbox', { name: 'Answer', exact: true });
    const submit = () => scope.getByRole('button', { name: 'Answer', exact: true }).click();
    const key = 'thread-questions:answer_question';
    await checkRefusal({ label: 'Question answer', field, text: 'Frankfurt first.', key, submit, sentence: 'This question was reassigned. Refresh the page.' });
    await check('Question answer: the panel foot does not repeat the sentence', async () =>
      assert.equal(await scope.locator('section.lifecycle-panel > p[role="alert"]').count(), 0));
    await checkClearedAtNextSubmit('Question answer', field, key, submit);

    const foot = scope.locator('section.lifecycle-panel > p[role="alert"]');
    const reassign = async () => {
      await scope.getByRole('combobox', { name: 'Assign question' }).click();
      await page.getByRole('option', { name: 'Grace Hopper', exact: true }).click();
    };
    await checkToastThenDismissed({ label: 'Question reassign', toastId: 'lifecycle:question', key: 'thread-questions:assign_question', submit: reassign,
      sentence: 'Grace Hopper cannot answer this question.', inline: foot });
    await checkUncertainInline({ label: 'Question reassign', key: 'thread-questions:assign_question', submit: reassign, inline: foot });
  }

  // The prototype panel: Revise (already in its slot), Accept preview, Save resolution and Fix in scope.
  {
    const scope = panel('prototype');
    await scope.getByRole('button', { name: 'Revise', exact: true }).click();
    const field = scope.getByRole('textbox', { name: 'Describe the revision', exact: true });
    const reviseSentence = 'This preview changed. Pick the current version.';
    await checkRefusal({ label: 'Prototype revise', field, text: 'Make the button larger.', key: 'thread-prototype:feedback', sentence: reviseSentence,
      submit: () => scope.getByRole('button', { name: 'Revise prototype', exact: true }).click() });

    const accept = () => scope.getByRole('button', { name: 'Accept preview', exact: true }).click();
    const acceptInline = scope.locator('p[role="alert"]');
    // The page says Accepted while the answer is on its way. Then the thread decides: this one does not say that
    // the preview is accepted (as when an acceptance lapsed), so the button offers it again.
    {
      const release = hold('thread-prototype:accept');
      const response = responded('thread-prototype:accept');
      await accept();
      await check('Accept preview: the button says Accepted while the answer is on its way', async () =>
        assert.ok(await scope.getByRole('button', { name: 'Accepted', exact: true }).isDisabled({ timeout: 2000 })));
      release();
      await response;
      await check('Accept preview: after the answer, the button says what the thread says', () => scope.getByRole('button', { name: 'Accept preview', exact: true, disabled: false }).waitFor({ timeout: 2000 }));
    }
    await checkToastThenDismissed({ label: 'Accept preview', toastId: 'prototype:accept', key: 'thread-prototype:accept', submit: accept,
      sentence: 'Studio already accepted another preview.', inline: acceptInline });
    await check('Accept preview: the revise slot keeps its own sentence', async () => assert.equal(await linkedAlertText(field), reviseSentence));
    await checkUncertainInline({ label: 'Accept preview', key: 'thread-prototype:accept', submit: accept, inline: scope.locator('p[role="alert"]:not(.chat-composer-error)') });
    await check('Accept preview: the uncertain line shows while Revise is open, apart from the revise slot', async () =>
      assert.equal(await linkedAlertText(field), reviseSentence));
    await checkClearedAtNextSubmit('Prototype revise', field, 'thread-prototype:feedback', () => scope.getByRole('button', { name: 'Revise prototype', exact: true }).click());

    await scope.getByRole('button', { name: 'Record resolution' }).click();
    const resolution = scope.getByRole('textbox', { name: 'Resolution evidence', exact: true });
    const save = () => scope.getByRole('button', { name: 'Save resolution', exact: true }).click();
    const sentence = 'Describe how the fix was checked.';
    await checkRefusal({ label: 'Save resolution', field: resolution, text: 'Cached the totals; p95 is 900 ms.', key: 'thread-prototype:resolve_finding', submit: save, sentence });
    await check('Save resolution: the panel foot does not repeat the sentence', async () =>
      assert.equal(await scope.locator('.lifecycle-panel > p[role="alert"]').filter({ hasText: sentence }).count(), 0));
    await checkClearedAtNextSubmit('Save resolution', resolution, 'thread-prototype:resolve_finding', save);

    const foot = scope.locator('.lifecycle-panel > p[role="alert"]');
    const fix = () => scope.getByRole('button', { name: 'Fix in scope', exact: true }).click();
    await checkToastThenDismissed({ label: 'Fix in scope', toastId: 'lifecycle:command', key: 'thread-prototype:feedback', submit: fix,
      sentence: 'This finding is outside the agreed scope.', inline: foot });
    await checkUncertainInline({ label: 'Fix in scope', key: 'thread-prototype:feedback', submit: fix, inline: foot });
  }

  // The Chief inbox: the Answer Chief composer (a refusal and a kept operation) and the option buttons.
  {
    const scope = panel('inbox');
    const field = scope.getByRole('textbox', { name: 'Answer Chief', exact: true });
    const answerChief = () => scope.getByRole('button', { name: 'Answer', exact: true }).click();
    await checkRefusal({ label: 'Answer Chief (4xx)', field, text: 'Use Postgres 16.', key: 'inputs', submit: answerChief, sentence: 'Chief stopped waiting for this answer.' });
    await checkRefusal({ label: 'Answer Chief (503)', field, text: 'Use Postgres 16.', key: 'inputs', status: 503, submit: answerChief, shown: unavailable });
    await check('Answer Chief (503): Retry answer is offered', () => scope.getByRole('button', { name: 'Retry answer', exact: true }).waitFor({ timeout: 2000 }));
    await check('Answer Chief (503): the row end does not repeat the sentence', async () =>
      assert.equal(await scope.locator('p[role="alert"]:not(.chat-composer-error)').count(), 0));
    await checkClearedAtNextSubmit('Answer Chief', field, 'inputs', () => scope.getByRole('button', { name: 'Retry answer', exact: true }).click());

    const row = scope.locator('p[role="alert"]:not(.chat-composer-error)');
    const option = () => scope.getByRole('button', { name: 'Postgres', exact: true }).click();
    const kept = 'Another answer is being saved. Retry in a moment.';
    await checkUncertainInline({ label: 'Chief option', key: 'inputs', submit: option, inline: row, status: 409, sentence: kept });
    await check('Chief option (409): the kept failure is not in the composer slot', async () => assert.equal(await linkedAlertText(field), ''));
    await succeed('inputs', option);
    await checkToastThenDismissed({ label: 'Chief option', toastId: 'intelligence:answer', key: 'inputs', submit: option,
      sentence: 'This option is no longer available.', inline: row });
  }

  // The observation panel: Save observation.
  {
    const scope = panel('observation');
    const field = scope.getByRole('textbox', { name: 'Observation', exact: true });
    const submit = () => scope.getByRole('button', { name: 'Save observation', exact: true }).click();
    await checkRefusal({ label: 'Save observation', field, text: 'Checkout errors doubled.', key: 'thread-observation:finding', submit,
      sentence: 'Release this version before recording an observation.' });
    await checkClearedAtNextSubmit('Save observation', field, 'thread-observation:finding', submit);
  }

  // The links panel: Add link.
  {
    const scope = panel('links');
    await scope.getByRole('button', { name: 'Add link' }).first().click();
    const field = scope.getByRole('textbox', { name: 'Link URL', exact: true });
    const submit = () => field.press('Enter');
    await checkRefusal({ label: 'Add link', field, text: 'https://example.com/spec', key: 'thread-links:add_link', submit, sentence: 'This link is already on the thread.' });
    await checkClearedAtNextSubmit('Add link', field, 'thread-links:add_link', submit);
  }

  // The release approval pill.
  {
    const [label, key] = ['Release approval', 'thread-release:review'];
    await panel('release').getByRole('button', { name: 'Ada Lovelace: Awaiting review', exact: true }).click();
    const field = page.getByRole('textbox', { name: 'Review comment', exact: true });
    await checkRefusal({ label, field, text: 'Needs a rollback plan.', key, sentence: 'Only an approver can review this version.',
      submit: () => page.getByRole('button', { name: 'Request changes', exact: true }).click() });
    await check(`${label}: the alert sits above the decision buttons`, async () => {
      const [alert, actions] = await Promise.all([page.locator('.artifact-review-details [role="alert"]').boundingBox({ timeout: 1000 }), page.locator('.artifact-review-actions').boundingBox()]);
      assert.ok(alert && actions && alert.y < actions.y);
    });
    await checkClearedAtNextSubmit(label, field, key, () => page.getByRole('button', { name: 'Approve', exact: true }).click());
    await field.waitFor({ state: 'detached' });
  }

  // Send to thread and Start follow-up: no-form actions of the thread's
  // panels. A 4xx toasts under the action's own id, dismissed by its next success; one action's
  // success leaves another's toast; an uncertain outcome (503) shows in the thread's line, with no
  // toast; another action leaves that line, the same action tried again clears it when it starts,
  // and Dismiss removes it.
  {
    const line = page.locator('p.thread-uncertain[role="alert"]');
    // The menu stays open after a refusal, to try another thread. After any other outcome it closes, and while it
    // fades out it is still on the page but takes no click: wait until it is gone, then open it again.
    const forward = async () => {
      await page.locator('.thread-send-menu[data-closed]').waitFor({ state: 'detached' });
      const target = page.getByRole('option', { name: 'Launch notes', exact: true });
      if (!await target.isVisible()) await panel('forward').getByRole('button', { name: 'Send to thread', exact: true }).click();
      await target.click();
    };
    const followUp = () => panel('followup').getByRole('button', { name: 'Start follow-up', exact: true }).click();
    const actions = [
      { label: 'Send to thread', toastId: 'thread:forward', key: 'thread-forward:forward_message', submit: forward, sentence: 'You cannot write in that thread.' },
      { label: 'Start follow-up', toastId: 'lifecycle:follow-up', key: 'thread-followup:create_discussion', submit: followUp, sentence: 'This thread cannot start a discussion now.' },
    ];
    for (const action of actions) await checkToastThenDismissed({ ...action, inline: line });

    await toastsGone().catch(() => {});
    await fail(actions[0]);
    await toastWith(page, actions[0].sentence).waitFor({ timeout: 2000 });
    await succeed(actions[1].key, actions[1].submit);
    await settle(page);
    await check('Start follow-up success leaves the Send to thread toast', async () => assert.ok((await activeToastIds()).includes('thread:forward'), `active toast ids: ${JSON.stringify(await activeToastIds())}`));

    for (const [index, action] of actions.entries()) {
      await checkUncertainInline({ ...action, inline: line });
      const other = actions[(index + 1) % actions.length];
      await succeed(other.key, other.submit);
      await settle(page);
      await check(`${action.label}: another action leaves the line`, async () => assert.equal(await line.filter({ hasText: action.sentence }).count(), 1, `lines: ${JSON.stringify(await line.allInnerTexts())}`));
      const release = hold(action.key);
      const response = responded(action.key);
      await action.submit();
      await check(`${action.label}: the same action tried again clears its line when it starts`, () => line.waitFor({ state: 'detached', timeout: 2000 }));
      release();
      await response;
      await settle(page); // A sent message says so in a toast, which the next step waits out.
    }
    await checkUncertainInline({ ...actions[0], inline: line });
    await line.getByRole('button', { name: 'Dismiss', exact: true }).focus();
    await page.keyboard.press('Enter');
    await check('Dismiss, from the keyboard, removes the line', () => line.waitFor({ state: 'detached', timeout: 2000 }));
  }

  await check('no page errors', () => assert.deepEqual(errors, []));
} finally {
  await browser.close();
  await server.close();
}
if (failures.length) {
  console.log(`\n${failures.length} check(s) failed:\n${failures.map(label => `- ${label}`).join('\n')}`);
  process.exit(1);
}
console.log('Typed forms keep their rejection at the form; buttons and pickers toast under their own ids.');
