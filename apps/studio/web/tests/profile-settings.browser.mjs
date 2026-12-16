import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite';

const root = fileURLToPath(new URL('..', import.meta.url));
const server = await createServer({root, server:{host:'127.0.0.1',port:0}});
await server.listen();
const browser = await chromium.launch({headless:true, executablePath:process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome'});
try {
  for (const [viewportName, viewport] of Object.entries({desktop:{width:1280,height:900},phone:{width:390,height:844}})) {
    const page = await browser.newPage({viewport});
    page.setDefaultTimeout(15000);
    const errors = [];
    page.on('pageerror', error => errors.push(error.message));
    const session = { user:{id:'profile-fixture',name:'Profile Fixture',email:'fixture@example.test'},
      csrfToken:'fixture', organizations:[{id:'org-1',name:'Fixture'}],
      projects:[{id:'project-1',orgId:'org-1',name:'Fixture project'}] };
    const reply = (route, body, status=200) => route.fulfill({ status, json:body });
    let profile = {key:'profile/display-name',value:session.user.name,state:'changeable',validValues:{type:'text',maxChars:200}};
    let writes = 0;
    await page.route('**/api/**', route => reply(route, []));
    await page.route('**/auth/session', route => reply(route, session));
    await page.route('**/api/v1/settings/personal/me/profile', route => reply(route, {entries:[profile,
      {key:'profile/email',state:'readable',validValues:{type:'text'},value:session.user.email}]}));
    await page.route('**/api/v1/identity/me/profile', route => {
      assert.equal(route.request().method(), 'PATCH');
      writes += 1;
      profile = {...profile, value:route.request().postDataJSON().name};
      session.user.name = profile.value;
      return reply(route, {name:profile.value});
    });
    const open = () => page.goto(`${server.resolvedUrls.local[0]}tests/source-branches.html#settings/profile`);
    await open();
    const field = page.getByRole('textbox', {name:'Display name'});
    await field.waitFor();
    await page.waitForFunction(() => document.querySelector('[name=displayName]')?.maxLength === 201);
    const panel = page.locator('section').filter({has:page.getByRole('heading', {name:'Profile', exact:true})}).last();
    const controls = await panel.locator('input, select, textarea, button, a[href]').evaluateAll(elements =>
      elements.map(element => element.getAttribute('name') || element.textContent.trim()));
    assert.deepEqual(controls, ['displayName', 'Save'], 'each Profile control needs a setting or a named browser exception');
    assert.equal(await page.locator('a[href]').filter({hasText:'Manage account'}).count(), 0);
    session.hostedAccount = true;
    session.accountSiteProfileUrl = 'https://account.example.test/settings/profile';
    await page.reload();
    const account = page.locator('a[href]').filter({hasText:'Manage account'});
    await account.waitFor();
    assert.equal(await account.getAttribute('href'), session.accountSiteProfileUrl);
    assert.equal(await account.getAttribute('target'), '_blank');
    assert.deepEqual(await panel.locator('input, select, textarea, button, a[href]').evaluateAll(elements =>
      elements.map(element => element.getAttribute('name') || element.textContent.trim())),
      ['displayName', 'Save', 'Manage account']);
    assert.equal(writes, 0);
    assert.deepEqual(errors, []);
    await page.close();
  }
  console.log('Profile control inventory and hosted account browser exception passed.');
} finally {
  await browser.close();
  await server.close();
}
