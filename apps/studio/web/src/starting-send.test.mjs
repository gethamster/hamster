import test from 'node:test';
import assert from 'node:assert/strict';
import { STARTING_LIMIT_MS, sendWhileStarting } from './starting-send.mjs';

const starting = { status: 503, code: 'workspace_starting', stored: true };
/** Sends against `answers` (the last one repeats; an error is thrown) on a clock of its own. */
async function sending(answers, { wanted = () => true, took = 0 } = {}) {
  let time = 0;
  let sent = 0;
  const send = async () => {
    const answer = answers[Math.min(sent++, answers.length - 1)];
    time += took;
    if (answer?.status !== 200) throw answer;
    return answer;
  };
  const clock = { now: () => time, pause: async ms => { time += ms; } };
  const settled = await sendWhileStarting(send, { wanted, clock }).then(value => ({ value }), error => ({ error }));
  return { ...settled, sent, time };
}

test('a message to an awake workspace is sent once', async () => {
  const delivered = { status: 200 };
  assert.deepEqual(await sending([delivered]), { value: delivered, sent: 1, time: 0 });
});

test('a message to a sleeping workspace is sent again until the workspace takes it', async () => {
  const delivered = { status: 200 };
  const { value, sent, time } = await sending([starting, starting, starting, delivered]);
  assert.equal(value, delivered);
  assert.equal(sent, 4);
  assert.ok(time <= 4_000, `a workspace that wakes in seconds is not kept waiting: ${time} ms`);
});

test('only a stored message that waits for the start is sent again', async () => {
  for (const answer of [
    { status: 400 },
    { status: 500 },
    { status: 503 },
    { status: 503, stored: true },
    { status: 503, code: 'workspace_starting', stored: false },
    { status: 424, stored: true },
    new TypeError('no answer'),
  ]) {
    const { error, sent } = await sending([answer]);
    assert.equal(error, answer);
    assert.equal(sent, 1, JSON.stringify(answer));
  }
});

test('while the workspace starts, a lost or failed answer is no reason to stop', async () => {
  const delivered = { status: 200 };
  const { value, sent } = await sending([starting, new TypeError('no answer'), { status: 502 }, { status: 503, stored: true }, delivered]);
  assert.equal(value, delivered);
  assert.equal(sent, 5);
});

test('a refusal, or a workspace that cannot start, ends the repeats at once', async () => {
  for (const status of [401, 403, 404, 424]) {
    const { error, sent } = await sending([starting, { status }]);
    assert.equal(error.status, status);
    assert.equal(sent, 2, String(status));
  }
});

test('the repeats end when the workspace does not come back, with the answer that the message is stored', async () => {
  const { error, sent, time } = await sending([starting]);
  assert.equal(error, starting);
  assert.ok(time <= STARTING_LIMIT_MS, `${time} ms`);
  assert.ok(time > STARTING_LIMIT_MS - 10_000, `${time} ms`);
  assert.ok(sent < 40, `${sent} sends`);
  const lost = await sending([starting, new TypeError('no answer')]);
  assert.equal(lost.error, starting, 'the page still knows that the message is stored');
  const slow = await sending([starting], { took: 45_000 });
  assert.equal(slow.sent, 2, 'slow answers count towards the limit');
});

test('a message that is no longer this person’s to send is not sent again', async () => {
  let left = 2;
  const { error, sent } = await sending([starting], { wanted: () => --left > 0 });
  assert.equal(error, starting);
  assert.equal(sent, 2);
});
