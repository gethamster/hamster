import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const server = await createServer({ root: fileURLToPath(new URL('..', import.meta.url)), server: { host: '127.0.0.1', port: 0 } });
await server.listen();
const browser = await chromium.launch({ executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const page = await browser.newPage();
page.setDefaultTimeout(10000);
const errors = [];
page.on('pageerror', error => errors.push(error.message));

try {
  for (const width of [1280, 390]) for (const dark of [false, true]) {
    await page.setViewportSize({ width, height: 800 });
    await page.goto(`${server.resolvedUrls.local[0]}tests/settings-switch.html`);
    await page.evaluate(dark => document.documentElement.classList.toggle('dark', dark), dark);
    const toggle = page.getByRole('switch', { name: 'Allow a preview link when this project changes a web application' });
    await toggle.waitFor();
    const geometry = await toggle.evaluate(control => {
      const row = control.closest('[data-settings-row]'), label = row.querySelector('label'), r = row.getBoundingClientRect(), c = control.getBoundingClientRect(), l = label.getBoundingClientRect();
      return { gap: r.right - c.right, inset: parseFloat(getComputedStyle(row).paddingRight), labelRight: l.right, controlLeft: c.left, center: Math.abs(l.y + l.height / 2 - c.y - c.height / 2) };
    });
    assert.ok(Math.abs(geometry.gap - geometry.inset) <= 1, 'The switch stays at the right inset');
    assert.ok(geometry.labelRight < geometry.controlLeft && geometry.center < 1, 'A wrapping label stays beside its centered switch');
    assert.equal(await toggle.getAttribute('aria-checked'), 'false');
    const contrasts = await toggle.evaluate(control => {
      const pen = document.createElement('canvas').getContext('2d', { willReadFrequently: true });
      const luminance = (...colors) => {
        for (const color of colors) { pen.fillStyle = color; pen.fillRect(0, 0, 1, 1); }
        const [r, g, b] = [...pen.getImageData(0, 0, 1, 1).data].map(value => (value /= 255) <= 0.04045 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4);
        return 0.2126 * r + 0.7152 * g + 0.0722 * b;
      };
      const probe = document.body.appendChild(document.createElement('i'));
      const color = name => { probe.style.color = `var(${name})`; return getComputedStyle(probe).color; };
      const track = luminance(getComputedStyle(control).backgroundColor);
      const ratios = ['--surface-page', '--surface-panel', '--surface-control', '--surface-subtle', '--surface-selected'].flatMap(name =>
        [[color(name)], [color(name), color('--hover')]].map(layers => {
          const surface = luminance(...layers);
          return [name, (Math.max(track, surface) + 0.05) / (Math.min(track, surface) + 0.05)];
        }));
      probe.remove();
      return ratios;
    });
    for (const [surface, ratio] of contrasts) assert.ok(ratio >= 3, `An off switch stands out on ${surface} in ${dark ? 'dark' : 'light'}: ${ratio.toFixed(2)}`);
    if (width === 1280) console.log(dark ? 'dark' : 'light', contrasts.map(([surface, ratio]) => `${surface} ${ratio.toFixed(2)}`).join(', '));
    await page.getByText('Allow a preview link when this project changes a web application', { exact: true }).click();
    assert.equal(await toggle.getAttribute('aria-checked'), 'true', 'The row label toggles the switch');
    await toggle.focus();
    await page.keyboard.press('Space');
    assert.equal(await toggle.getAttribute('aria-checked'), 'false', 'Space toggles a focused switch');
    assert.notEqual(await toggle.evaluate(control => getComputedStyle(control).boxShadow), 'none', 'Keyboard focus has a visible ring');
    await page.evaluate(() => window.setPending(true));
    await page.waitForFunction(() => document.querySelector('[role="switch"]')?.hasAttribute('data-disabled'));
    assert.ok(await toggle.isDisabled());
    await page.keyboard.press('Space');
    assert.equal(await toggle.getAttribute('aria-checked'), 'false', 'Pending switches do not toggle');
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), 'The settings row does not overflow');
    if (width === 390) {
      const label = await page.getByText('Responsive sibling', { exact: true }).boundingBox(), control = await page.getByRole('button', { name: 'Existing control' }).boundingBox();
      assert.ok(control.y >= label.y + label.height, 'The default row retains its responsive stacked control');
    }
  }
  assert.deepEqual(errors, []);
  console.log('Inline settings switches: right alignment, wrapping labels, keyboard/label activation, focus, pending state, and responsive sibling passed at desktop and 390px in both themes.');
} finally { await browser.close(); await server.close(); }
