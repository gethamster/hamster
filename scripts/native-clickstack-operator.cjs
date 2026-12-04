'use strict';

// Create the ClickStack operator account that Signals provisions telemetry sources
// with. The native installer runs this once, after the ClickStack API starts, with
// the password it generated for this installation. A ClickStack that already has
// the operator is left as it is.
const origin = process.env.CLICKSTACK_ORIGIN;
const email = process.env.CLICKSTACK_OPERATOR_EMAIL;
const password = process.env.CLICKSTACK_OPERATOR_PASSWORD;
const patienceMs = Number(process.env.CLICKSTACK_OPERATOR_PATIENCE_MS || 90000);

function fail(message) {
  console.error(`ClickStack operator: ${message}`);
  process.exit(1);
}

async function call(path, body) {
  const response = await fetch(new URL(path, origin), {
    method: body ? 'POST' : 'GET',
    headers: body ? { 'content-type': 'application/json' } : {},
    body: body ? JSON.stringify(body) : undefined,
    redirect: 'manual',
    signal: AbortSignal.timeout(15000),
  });
  return { status: response.status, text: await response.text() };
}

async function installation() {
  const deadline = Date.now() + patienceMs;
  for (;;) {
    try {
      const { status, text } = await call('/installation');
      if (status === 200) return JSON.parse(text);
    } catch (error) {
      if (Date.now() >= deadline) fail(`the ClickStack API at ${origin} did not answer (${error.message})`);
    }
    if (Date.now() >= deadline) fail(`the ClickStack API at ${origin} did not answer`);
    await new Promise((resolve) => setTimeout(resolve, 2000));
  }
}

async function main() {
  if (!origin || !email || !password) fail('CLICKSTACK_ORIGIN, CLICKSTACK_OPERATOR_EMAIL and CLICKSTACK_OPERATOR_PASSWORD are required');
  const state = await installation();
  if (state.isTeamExisting === false) {
    const { status, text } = await call('/register/password', { email, password, confirmPassword: password });
    if (status < 200 || status >= 400) fail(`registration was refused (${status}): ${text.slice(0, 300)}`);
    console.log('ClickStack operator: created');
    return;
  }
  const { status } = await call('/login/password', { email, password });
  if (status === 303 || (status >= 200 && status < 300)) {
    console.log('ClickStack operator: already present');
    return;
  }
  // Someone else set up this ClickStack first. Signals still starts; Studio reports
  // that telemetry sources cannot be provisioned until the operator is configured.
  console.error('ClickStack operator: ClickStack already has a different first account; telemetry sources need its operator settings');
}

main().catch((error) => fail(error.message));
