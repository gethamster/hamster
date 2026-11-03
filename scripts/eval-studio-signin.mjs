// Signs in to a local `cargo dev` Studio as the seeded founder through the real login
// form (the stack's identity service disables smoke sign-in) and writes a curl cookie jar.
// usage: node scripts/eval-studio-signin.mjs <origin> <fixture/logins.json> <cookie-jar>
import { createRequire } from 'node:module';
import { readFile, writeFile } from 'node:fs/promises';

const require = createRequire(new URL('../apps/studio/web/package.json', import.meta.url));
const { chromium } = require('playwright');
const [origin, loginsFile, jar] = process.argv.slice(2);
if (!origin || !loginsFile || !jar) throw new Error('usage: eval-studio-signin.mjs <origin> <logins.json> <cookie-jar>');
const account = JSON.parse(await readFile(loginsFile, 'utf8')).accounts?.['smoke:team-founder'];
if (!account?.email || !account?.password) throw new Error(`no founder account in ${loginsFile}`);

const browser = await chromium.launch({
  executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
  headless: true,
});
try {
  const context = await browser.newContext({ baseURL: origin });
  const page = await context.newPage();
  await page.goto('/');
  await page.getByLabel('Email', { exact: true }).fill(account.email);
  await page.getByLabel('Password', { exact: true }).fill(account.password);
  const login = page.waitForResponse(response => new URL(response.url()).pathname === '/auth/password');
  await page.getByRole('button', { name: 'Sign in', exact: true }).click();
  const status = (await login).status();
  if (status !== 200) throw new Error(`password sign-in returned ${status}`);
  await page.getByRole('button', { name: /^Account menu for / }).waitFor();
  const rows = (await context.cookies()).map(c => [
    c.httpOnly ? `#HttpOnly_${c.domain}` : c.domain, c.domain.startsWith('.') ? 'TRUE' : 'FALSE',
    c.path, c.secure ? 'TRUE' : 'FALSE', Math.max(0, Math.round(c.expires)), c.name, c.value,
  ].join('\t'));
  await writeFile(jar, `# Netscape HTTP Cookie File\n${rows.join('\n')}\n`, { mode: 0o600 });
} finally {
  await browser.close();
}
