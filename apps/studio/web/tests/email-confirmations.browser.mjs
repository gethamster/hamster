// Synthetic transport only: no mailbox, account, model, or production service is contacted.
import assert from 'node:assert/strict';
import { chromium } from 'playwright';
const base = process.env.CONFIRMATION_PREVIEW || 'http://127.0.0.1:18764';
assert.equal(new URL(base).hostname, '127.0.0.1');
const browser = await chromium.launch({ executablePath: '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
const context = await browser.newContext({ viewport: { width: 1280, height: 900 } });
let actor = 'actor-a';
let pending = true;
let fail = false;
let failLoad = false;
let posts = [];
const mail = { id: '79e0b774-bb43-4b24-8e06-c16194198c3e', digest: 'a'.repeat(64), subject: 'Review the test request', targetTitle: 'Example work', sender: 'owner@example.test', text: 'Please review this exact request.\n<script>window.injected = true</script>', expiresAt: new Date(Date.now()+600000).toISOString() };
await context.route('**/auth/config', route => route.fulfill({ json: { mode: 'off', providers: [], local: { enabled: false, setupRequired: false } } }));
await context.route('**/auth/session', route => route.fulfill({ json: { user: { id: actor, name: actor, email: null }, organizations: [], projects: [], csrfToken: 'fixture-csrf', federationMode: 'off' } }));
await context.route('**/api/v1/email-confirmations**', async route => {
  if (route.request().method() === 'POST') {
    posts.push({ body: route.request().postDataJSON(), csrf: route.request().headers()['x-studio-csrf'] });
    if (fail) return route.fulfill({ status: 503, json: { error: 'Temporary fixture failure' } });
    pending = false;
    return route.fulfill({ json: { state: 'confirmed' } });
  }
  if (failLoad) return route.fulfill({ status: 500, json: { error: 'Fixture list failure' } });
  return route.fulfill({ json: { emails: actor === 'actor-a' && pending ? [mail] : [] } });
});
try {
  const page = await context.newPage();
  const errors=[]; page.on('pageerror', e=>errors.push(e.message));
  await page.goto(base+'/#email');
  await page.getByText(mail.subject,{exact:true}).waitFor();
  assert.equal(posts.length,0,'loading must not confirm');
  assert.equal(await page.evaluate(()=>window.injected),undefined,'mail is plain text');
  await page.getByText(mail.text,{exact:true}).waitFor();
  await page.screenshot({path: process.env.CONFIRMATION_SCREENSHOT || '/tmp/email-confirmation-desktop.png',fullPage:true});
  fail=true;
  await page.getByRole('button',{name:'Send to my agent'}).click();
  await page.locator('[data-sonner-toaster] [data-sonner-toast]').filter({hasText:'Temporary fixture failure'}).waitFor();
  assert.equal(await page.getByRole('alert').filter({hasText:'Temporary fixture failure'}).count(),0,'a failed send toasts and leaves no inline alert');
  await page.getByText(mail.subject,{exact:true}).waitFor();
  assert.equal(posts[0].csrf,'fixture-csrf');
  assert.deepEqual(posts[0].body,{digest:mail.digest,decision:'confirm'});
  fail=false;
  await page.getByRole('button',{name:'Send to my agent'}).click();
  await page.getByText('No email requests need confirmation.').waitFor();
  pending=true;
  await page.reload(); await page.getByText(mail.subject,{exact:true}).waitFor();
  await page.setViewportSize({width:390,height:844});
  assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth<=window.innerWidth),true,'mobile layout must not overflow');
  actor='actor-b';
  await page.evaluate(()=>window.dispatchEvent(new Event('studio-session-expired')));
  await page.getByText('No email requests need confirmation.').waitFor();
  assert.equal(await page.getByText(mail.subject,{exact:true}).count(),0,'account transition clears prior messages');
  failLoad=true;
  await page.getByRole('button',{name:'Refresh',exact:true}).first().click();
  const loadFailure=page.getByRole('alert').filter({hasText:'Fixture list failure'});
  await loadFailure.waitFor();
  assert.equal(await page.locator('[data-sonner-toaster] [data-sonner-toast]').filter({hasText:'Fixture list failure'}).count(),0,'a failed load stays in place, not in a toast');
  failLoad=false;
  await loadFailure.getByRole('button',{name:'Refresh',exact:true}).click();
  await page.getByText('No email requests need confirmation.').waitFor();
  assert.deepEqual(errors,[]);
  console.log('PASS: no auto-confirm, exact payload+CSRF, retry, escaped text, empty state, mobile layout, account isolation');
} finally { await context.close(); await browser.close(); }
