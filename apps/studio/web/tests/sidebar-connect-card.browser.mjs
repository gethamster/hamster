// The sidebar's connect card: it sits right above the account avatar at any window height, and the
// whole card is one click target for Connect your agent, with Browser only its own control.
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });

async function mount(viewport) {
  const context = await browser.newContext({ viewport, reducedMotion: 'reduce' });
  const page = await context.newPage();
  context.setDefaultTimeout(10000);
  const errors = [];
  page.on('pageerror', error => errors.push(error.message));
  const reply = (route, value) => route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(value) });
  await context.route('**/api/**', route => reply(route, []));
  await context.route('**/auth/session', route => reply(route, {
    user: { id: 'owner', name: 'Owner' }, csrfToken: 'fixture', organizations: [{ id: 'org', name: 'Fixture' }], projects: [],
  }));
  await page.goto(`${server.resolvedUrls.local[0]}tests/pinned-navigation.html#connect`);
  return { context, page, errors };
}

function parts(scope) {
  const connect = scope.getByRole('button', { name: 'Connect your agent' });
  const card = connect.locator('xpath=..');
  return {
    card,
    connect,
    browserOnly: card.getByRole('button', { name: 'Browser only' }),
    avatar: scope.getByRole('button', { name: 'Account menu for Owner' }),
    navigation: scope.locator('.nav-content'),
  };
}

async function assertPlacement(page, scope, label) {
  const { card, avatar, navigation } = parts(scope);
  await card.waitFor();
  const [cardBox, avatarBox, navigationBox] = await Promise.all([card.boundingBox(), avatar.boundingBox(), navigation.boundingBox()]);
  const gap = await card.evaluate(node => parseFloat(getComputedStyle(node.parentElement).rowGap));
  assert.ok(gap > 0 && Math.abs(avatarBox.y - (cardBox.y + cardBox.height) - gap) < 1, `${label}: the card sits right above the avatar`);
  assert.ok(navigationBox.y + navigationBox.height <= cardBox.y, `${label}: the card does not overlap the sections`);
  assert.ok(avatarBox.y + avatarBox.height <= page.viewportSize().height, `${label}: the avatar stays in the window`);
}

try {
  for (const height of [900, 420]) {
    const { context, page, errors } = await mount({ width: 1280, height });
    await assertPlacement(page, page.locator('.desktop-navigation'), `desktop ${height}px`);
    assert.deepEqual(errors, []);
    await context.close();
  }

  const { context, page, errors } = await mount({ width: 1280, height: 900 });
  const sidebar = page.locator('.desktop-navigation');
  const { card, connect, browserOnly } = parts(sidebar);
  const actions = () => page.evaluate(() => window.connectActions.slice());
  const background = () => card.evaluate(node => getComputedStyle(node).backgroundColor);
  async function settles(filled, rest, message) {
    const node = await card.elementHandle();
    await page.waitForFunction(([node, filled, rest]) => (getComputedStyle(node).backgroundColor !== rest) === filled, [node, filled, rest], { timeout: 1000 })
      .catch(() => assert.fail(message));
  }
  const box = await card.boundingBox();
  const corner = { x: box.x + box.width - 6, y: box.y + box.height - 6 };

  assert.equal(await connect.evaluate(node => node.querySelectorAll('a, button, input, [tabindex]').length), 0, 'Nothing focusable sits inside the connect button');
  assert.equal(await page.evaluate(({ x, y }) => {
    const hit = document.elementFromPoint(x, y)?.closest('button');
    return hit ? `${hit.textContent} ${getComputedStyle(hit).cursor}` : 'none';
  }, corner), 'Connect your agent pointer', 'The card\'s empty corner belongs to the connect button and shows a pointer');

  const rest = await background();
  await page.mouse.move(corner.x, corner.y);
  await settles(true, rest, 'Hovering anywhere on the card fills the whole card');
  await page.mouse.click(corner.x, corner.y);
  assert.deepEqual(await actions(), ['connect'], 'A click on the card\'s empty corner connects');
  await browserOnly.click();
  assert.deepEqual(await actions(), ['connect', 'browser-only'], 'Browser only keeps its own action');

  await page.mouse.move(box.x + box.width + 40, box.y);
  await settles(false, rest, 'The fill leaves with the pointer');
  await sidebar.getByRole('button', { name: 'Releases' }).focus();
  await page.keyboard.press('Tab');
  assert.equal(await connect.evaluate(node => node === document.activeElement), true, 'Tab after the sections reaches the card');
  await settles(true, rest, 'Keyboard focus fills the whole card');
  await page.keyboard.press('Enter');
  assert.deepEqual(await actions(), ['connect', 'browser-only', 'connect'], 'Enter on the card connects');
  await page.keyboard.press('Tab');
  assert.equal(await browserOnly.evaluate(node => node === document.activeElement), true, 'Browser only is the next stop');
  await page.keyboard.press('Tab');
  assert.equal(await parts(sidebar).avatar.evaluate(node => node === document.activeElement), true, 'Then the account avatar');
  assert.deepEqual(errors, []);
  await context.close();

  const phone = await mount({ width: 390, height: 844 });
  await phone.page.getByRole('button', { name: 'Open navigation' }).click();
  await assertPlacement(phone.page, phone.page.getByRole('dialog'), 'phone drawer');
  assert.deepEqual(phone.errors, []);
  await phone.context.close();

  console.log('PASS sidebar connect card placement and click target');
} finally {
  await browser.close();
  await server.close();
}
