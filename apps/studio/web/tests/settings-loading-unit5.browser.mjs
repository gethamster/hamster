import assert from 'node:assert/strict';
import http from 'node:http';
import { readFile, stat } from 'node:fs/promises';
import { extname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';

const webRoot = fileURLToPath(new URL('..', import.meta.url));
const distDir = join(webRoot, 'dist');
const mime = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'application/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.svg': 'image/svg+xml',
  '.png': 'image/png',
  '.json': 'application/json; charset=utf-8',
};

const server = http.createServer(async (req, res) => {
  const urlPath = (req.url || '/').split('?')[0];
  let filePath = join(distDir, urlPath === '/' ? 'index.html' : urlPath);
  try {
    const st = await stat(filePath);
    if (st.isDirectory()) filePath = join(filePath, 'index.html');
  } catch {
    filePath = join(distDir, 'index.html');
  }
  try {
    const body = await readFile(filePath);
    res.writeHead(200, { 'content-type': mime[extname(filePath)] || 'application/octet-stream' });
    res.end(body);
  } catch {
    res.writeHead(404);
    res.end('not found');
  }
});
await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
const { port } = server.address();
const baseUrl = `http://127.0.0.1:${port}/`;

const browser = await chromium.launch({
  executablePath: process.env.CHROME_EXECUTABLE || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
  headless: true,
});

function gate() {
  let release;
  const promise = new Promise(resolve => { release = resolve; });
  return { promise, release };
}

const reply = (route, body, status = 200) =>
  route.fulfill({ status, contentType: 'application/json', body: JSON.stringify(body) });

const orgId = 'org-1';
const projA = { id: 'project-a', orgId, name: 'Project Alpha', canManageAccess: true };
const projB = { id: 'project-b', orgId, name: 'Project Beta', canManageAccess: true };
const projects = [projA, projB];

const session = {
  user: { id: 'user-1', name: 'Owner', email: 'owner@example.com' },
  csrfToken: 'fixture-csrf',
  organizations: [{ id: orgId, name: 'Fixture Org', canManageOrganization: true }],
  projects,
  canManageInstance: true,
};

const noReasoning = { supported: [], default: null, adjustable: false };
const installationDefault = { provider: 'vertex', modelId: 'gemini-4-argon', source: 'installation' };
const platform = { id: 'platform', libraryId: 'hamster-platform', name: 'Hamster (platform)', scope: 'platform', state: 'active', selected: true, usable: true, billed: true };
const jev = { id: 'jev-1.14.0', name: 'Jev 1.14', libraryId: 'openrouter' };
const baseModelSettings = {
  defaults: [],
  connections: [],
  unusable: [],
  canManageInstance: true,
  installationDefault,
  reasoning: [],
  reasoningOptions: { personal: noReasoning, instance: noReasoning },
  decisions: { platformConnectionId: 'platform', models: [jev], connections: [platform] },
  codingAgent: null,
};

async function installPulseObserver(page, labelText) {
  await page.evaluate(target => {
    window.__pulseSaw = false;
    const check = () => {
      if (document.body.innerText.includes(target)) window.__pulseSaw = true;
    };
    check();
    window.__pulseObserver?.disconnect();
    window.__pulseObserver = new MutationObserver(check);
    window.__pulseObserver.observe(document.body, { childList: true, subtree: true, characterData: true });
  }, labelText);
}

async function readAndStopPulseObserver(page) {
  return page.evaluate(() => {
    window.__pulseObserver?.disconnect();
    return Boolean(window.__pulseSaw);
  });
}

try {
  // =========================================================================
  // 1. Models: catalog deduplication, Personal <-> Instance switch,
  //    unavailable connection manual Input, unsaved draft survives refetch
  // =========================================================================
  {
    const page = await browser.newPage({ viewport: { width: 1280, height: 1000 } });
    page.setDefaultTimeout(10000);
    const errors = [];
    page.on('pageerror', error => errors.push(error.message));

    const sharedConn = { id: 'conn-shared', libraryId: 'openrouter', name: 'OpenRouter', scope: 'instance', state: 'active', selected: true, usable: true };
    let modelSettings = {
      ...baseModelSettings,
      connections: [sharedConn],
      defaults: [
        { scope: 'personal', role: 'system', connectionId: 'conn-shared', modelId: 'particle-ai/particle-1' },
        { scope: 'personal', role: 'discovery', connectionId: 'conn-shared', modelId: 'particle-ai/particle-1' },
        { scope: 'personal', role: 'delivery', connectionId: 'conn-shared', modelId: 'particle-ai/particle-1' },
        { scope: 'instance', role: 'system', connectionId: 'conn-shared', modelId: 'particle-ai/particle-1' },
      ],
    };
    let catalogModels = [{ id: 'particle-ai/particle-1', name: 'Particle' }];

    const settingsReads = [];
    const providerReads = [];
    const catalogReads = [];

    await page.route('**/api/**', route => reply(route, []));
    await page.route('**/auth/session', route => reply(route, session));
    await page.route('**/api/v1/provider-library', route => reply(route, { providers: [], canManageInstance: true }));
    await page.route('**/api/v1/providers', route => {
      providerReads.push(route.request().url());
      return reply(route, { connections: [], canManageInstance: true });
    });
    await page.route('**/api/v1/models/settings', route => {
      if (route.request().method() === 'GET') settingsReads.push(route.request().url());
      return reply(route, modelSettings);
    });
    await page.route('**/api/v1/models/catalog?*', route => {
      catalogReads.push(new URL(route.request().url()).searchParams.get('connectionId'));
      return reply(route, { models: catalogModels });
    });

    await page.clock.install();
    await page.goto(`${baseUrl}#settings/models`);
    const dialog = page.getByRole('dialog', { name: 'Settings', exact: true });

    const defaultRole = dialog.getByRole('region', { name: 'Default model', exact: true });
    const discoveryRole = dialog.getByRole('region', { name: 'Discovery model', exact: true });
    const deliveryRole = dialog.getByRole('region', { name: 'Delivery agent model', exact: true });
    await defaultRole.getByRole('combobox', { name: 'Default model', exact: true }).filter({ hasText: 'Particle' }).waitFor();
    await discoveryRole.getByRole('combobox', { name: 'Discovery model', exact: true }).filter({ hasText: 'Particle' }).waitFor();
    await deliveryRole.getByRole('combobox', { name: 'Delivery agent model', exact: true }).filter({ hasText: 'Particle' }).waitFor();

    assert.equal(
      catalogReads.filter(id => id === 'conn-shared').length,
      1,
      `3 roles sharing 1 connection must emit 1 catalog request, got ${catalogReads.length}`,
    );

    // Switch Personal -> Instance -> Personal within staleTime -> 0 duplicate models/settings & catalog requests.
    const countsBeforeSwitch = {
      settings: settingsReads.length,
      catalog: catalogReads.length,
    };
    const instanceGroup = dialog.getByRole('region', { name: 'Instance settings', exact: true });
    await instanceGroup.getByRole('button', { name: 'Inference', exact: true }).click();
    await dialog.getByRole('tab', { name: 'Models', exact: true }).click();
    await defaultRole.getByRole('combobox', { name: 'Default model', exact: true }).filter({ hasText: 'Particle' }).waitFor();

    const personalGroup = dialog.getByRole('region', { name: 'Personal', exact: true });
    await personalGroup.getByRole('button', { name: 'Inference', exact: true }).click();
    await dialog.getByRole('tab', { name: 'Models', exact: true }).click();
    await defaultRole.getByRole('combobox', { name: 'Default model', exact: true }).filter({ hasText: 'Particle' }).waitFor();

    assert.equal(settingsReads.length, countsBeforeSwitch.settings, 'Personal <-> Instance switch must emit 0 duplicate settings requests');
    assert.equal(catalogReads.length, countsBeforeSwitch.catalog, 'Personal <-> Instance switch must emit 0 duplicate catalog requests');

    // Unavailable connection still renders manual disabled <Input> (not stuck on Loading models…).
    const unavailConn = {
      id: 'conn-unavail',
      libraryId: 'openrouter',
      name: 'Unavailable OpenRouter',
      scope: 'personal',
      state: 'active',
      selected: true,
      usable: false,
      unusableReason: 'hosted_provider_transport_not_configured',
      unusableMessage: 'Transport not configured for this provider.',
    };
    modelSettings = {
      ...baseModelSettings,
      connections: [unavailConn],
      defaults: [{ scope: 'personal', role: 'system', connectionId: 'conn-unavail', modelId: 'particle-ai/particle-1' }],
    };
    const catalogBeforeUnavail = catalogReads.length;
    await page.reload();
    await dialog.getByRole('tab', { name: 'Models', exact: true }).click();
    const unavailInput = defaultRole.getByRole('textbox', { name: 'Default model ID', exact: true });
    await unavailInput.waitFor();
    assert.ok(await unavailInput.isDisabled(), 'unavailable connection must render disabled manual Input');
    assert.equal(await defaultRole.getByText('Loading models…').count(), 0, 'unavailable connection must not be stuck on Loading models…');
    assert.equal(catalogReads.length, catalogBeforeUnavail, 'unavailable connection must not fetch catalog');

    // Unsaved draft survives background refetch.
    const manualConn = { id: 'conn-manual', libraryId: 'openrouter', name: 'Manual Provider', scope: 'personal', state: 'active', selected: true, usable: true };
    catalogModels = [];
    modelSettings = {
      ...baseModelSettings,
      connections: [manualConn],
      defaults: [],
    };
    await page.reload();
    await dialog.getByRole('tab', { name: 'Models', exact: true }).click();
    await defaultRole.getByRole('combobox', { name: 'Default provider', exact: true }).click();
    await page.getByRole('option', { name: 'Manual Provider', exact: true }).click();
    const manualInput = defaultRole.getByRole('textbox', { name: 'Default model ID', exact: true });
    await manualInput.waitFor();
    await manualInput.fill('draft/unsaved-model-id');

    // Advance past staleTime (30s) and trigger window focus refetch with updated server data.
    modelSettings = {
      ...modelSettings,
      defaults: [{ scope: 'personal', role: 'delivery', connectionId: 'conn-manual', modelId: 'server/updated-delivery' }],
    };
    const refetchPromise = page.waitForResponse(
      res => res.url().endsWith('/api/v1/models/settings') && res.request().method() === 'GET',
    );
    await page.clock.fastForward(35_000);
    await page.evaluate(() => window.dispatchEvent(new Event('visibilitychange')));
    await refetchPromise;
    await deliveryRole.getByRole('textbox', { name: 'Delivery agent model ID', exact: true }).waitFor();
    assert.equal(
      await manualInput.inputValue(),
      'draft/unsaved-model-id',
      'unsaved manual model draft must survive background refetch',
    );

    assert.deepEqual(errors, [], `Models test had page errors: ${errors.join('; ')}`);
    await page.close();
  }

  // =========================================================================
  // 2. SourceSettings: 0 Loading source… flash on cached revisit,
  //    Project A -> B no leak, open Create form draft & tab survive refetch
  // =========================================================================
  {
    const page = await browser.newPage({ viewport: { width: 1280, height: 1000 } });
    page.setDefaultTimeout(10000);
    const errors = [];
    page.on('pageerror', error => errors.push(error.message));

    let projBSourceGate = null;
    let githubConfigured = false;

    const sourceByProject = {
      'project-a': {
        provider: 'our_git',
        ourGitAvailable: true,
        ourGitCreationAvailable: true,
        ourGitEnrollmentAvailable: true,
        ourGitRepositories: [{ repositoryId: 'repo-a', fullName: 'alpha/repo-a', baseBranch: 'main' }],
        repositories: [{ repositoryId: 'repo-a', fullName: 'alpha/repo-a', defaultBranch: 'main' }],
      },
      'project-b': {
        provider: 'our_git',
        ourGitAvailable: true,
        ourGitCreationAvailable: true,
        ourGitEnrollmentAvailable: true,
        ourGitRepositories: [{ repositoryId: 'repo-b', fullName: 'beta/repo-b', baseBranch: 'main' }],
        repositories: [{ repositoryId: 'repo-b', fullName: 'beta/repo-b', defaultBranch: 'main' }],
      },
    };

    await page.route('**/api/**', route => reply(route, []));
    await page.route('**/auth/session', route => reply(route, session));
    await page.route(`**/api/v1/admin/organizations/${orgId}/projects/*/github`, route =>
      reply(route, {
        configured: githubConfigured,
        appSlug: githubConfigured ? 'fixture-app' : null,
        installUrl: null,
        installations: [],
        repositories: [],
        projects,
        projectRepositories: [],
      }),
    );
    await page.route(`**/api/v1/admin/organizations/${orgId}/projects/*/source/our-git/available`, route =>
      reply(route, { repositories: [{ fullName: 'shared/available-repo' }] }),
    );
    await page.route(`**/api/v1/admin/organizations/${orgId}/projects/*/source`, async route => {
      const pathname = new URL(route.request().url()).pathname;
      const pid = pathname.includes('/project-b/') ? 'project-b' : 'project-a';
      if (pid === 'project-b' && projBSourceGate) await projBSourceGate.promise;
      return reply(route, sourceByProject[pid]);
    });

    await page.clock.install();
    await page.goto(`${baseUrl}#settings/source`);
    const dialog = page.getByRole('dialog', { name: 'Settings', exact: true });
    await dialog.getByText('alpha/repo-a: main', { exact: true }).waitFor();

    // Navigate away to Appearance and back to Source -> 0 "Loading source…" flash.
    await dialog.getByRole('button', { name: 'Appearance', exact: true }).click();
    await dialog.getByRole('heading', { name: 'Appearance', exact: true }).waitFor();

    await installPulseObserver(page, 'Loading source…');
    await dialog.getByRole('region', { name: 'Project', exact: true }).getByRole('button', { name: 'Source', exact: true }).click();
    await dialog.getByText('alpha/repo-a: main', { exact: true }).waitFor();
    const sawSourcePulse = await readAndStopPulseObserver(page);
    assert.equal(sawSourcePulse, false, 'cached revisit to SourceSettings must have 0 Loading source… flash');

    // Switch Project A -> B while Project B is gated -> Project A's repo must NOT leak.
    projBSourceGate = gate();
    await dialog.getByRole('combobox', { name: 'Project', exact: true }).click();
    await page.getByRole('option', { name: 'Project Beta', exact: true }).click();
    await dialog.getByText('Loading source…').waitFor();
    assert.equal(await dialog.getByText('alpha/repo-a: main', { exact: true }).count(), 0, 'Project A repo must not leak into Project B');
    projBSourceGate.release();
    projBSourceGate = null;
    await dialog.getByText('beta/repo-b: main', { exact: true }).waitFor();

    // Open Create repository form on Built-in Git tab, type a draft, trigger background refetch
    // that flips githubConfigured = true and clears repositories -> tab stays Built-in Git & draft survives.
    await dialog.getByRole('button', { name: 'Create repository', exact: true }).click();
    const repoNameInput = dialog.getByLabel('Repository name', { exact: true });
    await repoNameInput.fill('my-unsaved-repo');

    githubConfigured = true;
    sourceByProject['project-b'] = {
      ...sourceByProject['project-b'],
      provider: 'github',
      repositories: [],
      ourGitRepositories: [],
    };
    const sourceRefetch = page.waitForResponse(
      res => res.url().endsWith(`/projects/project-b/source`) && res.request().method() === 'GET',
    );
    await page.clock.fastForward(35_000);
    await page.evaluate(() => window.dispatchEvent(new Event('visibilitychange')));
    await sourceRefetch;

    assert.equal(
      await dialog.getByRole('tab', { name: /Built-in Git/ }).getAttribute('aria-selected'),
      'true',
      'SourceSettings tab must not flip mid-session on background refetch',
    );
    assert.equal(
      await repoNameInput.inputValue(),
      'my-unsaved-repo',
      'open Create repository form draft must survive background refetch',
    );

    assert.deepEqual(errors, [], `SourceSettings test had page errors: ${errors.join('; ')}`);
    await page.close();
  }

  // =========================================================================
  // 3. AccessPage: 0 Loading access… flash on cached revisit,
  //    Project A -> B no leak, mutation + reload updates cache
  // =========================================================================
  {
    const page = await browser.newPage({ viewport: { width: 1280, height: 1000 } });
    page.setDefaultTimeout(10000);
    const errors = [];
    page.on('pageerror', error => errors.push(error.message));

    const members = [
      { id: 'member-a', name: 'Alice Member', active: true, kind: 'human' },
      { id: 'member-b', name: 'Bob Member', active: true, kind: 'human' },
    ];
    const roles = [{ id: 'reader', name: 'Reader', actions: ['read'], builtin: true, canGrant: true }];
    let grantsByProject = {
      'project-a': [
        { id: 'grant-a1', resource_id: 'project-a', subject_type: 'user', subject_id: 'member-a', subjectName: 'Alice Member', roleName: 'Reader', effect: 'allow', actions: ['read'], depth: 0, delegable: false, canRevoke: true },
      ],
      'project-b': [
        { id: 'grant-b1', resource_id: 'project-b', subject_type: 'user', subject_id: 'member-b', subjectName: 'Bob Member', roleName: 'Reader', effect: 'allow', actions: ['read'], depth: 0, delegable: false, canRevoke: true },
      ],
    };
    let projBAccessGate = null;

    await page.route('**/api/**', route => reply(route, []));
    await page.route('**/auth/session', route => reply(route, session));
    await page.route(`**/api/v1/admin/organizations/${orgId}`, route =>
      reply(route, {
        units: [],
        projects,
        groups: [],
        members,
        audit: [],
        actions: ['read', 'manage_access', 'manage_org'],
        roles,
        resources: projects.map(p => ({ id: p.id, name: p.name, kind: 'project', projectId: p.id })),
      }),
    );
    await page.route(`**/api/v1/admin/organizations/${orgId}/projects/*/access-options`, route => {
      const pid = new URL(route.request().url()).pathname.includes('/project-b/') ? 'project-b' : 'project-a';
      const project = pid === 'project-b' ? projB : projA;
      return reply(route, { project: { id: project.id, name: project.name }, members, groups: [], roles });
    });
    await page.route(`**/api/v1/admin/organizations/${orgId}/resources/*/access`, async route => {
      const pid = new URL(route.request().url()).pathname.includes('/project-b/') ? 'project-b' : 'project-a';
      if (pid === 'project-b' && projBAccessGate) await projBAccessGate.promise;
      const project = pid === 'project-b' ? projB : projA;
      return reply(route, {
        resource: { id: project.id, name: project.name, kind: 'project', private: false },
        canChangeInheritance: true,
        grants: grantsByProject[pid],
        effectiveActions: ['read', 'manage_access'],
      });
    });
    await page.route(`**/api/v1/admin/organizations/${orgId}/grants/*`, route => {
      assert.equal(route.request().method(), 'DELETE');
      const id = new URL(route.request().url()).pathname.split('/').at(-1);
      for (const pid of Object.keys(grantsByProject)) {
        grantsByProject[pid] = grantsByProject[pid].filter(g => g.id !== id);
      }
      return reply(route, {});
    });

    await page.goto(`${baseUrl}#settings/access`);
    const dialog = page.getByRole('dialog', { name: 'Settings', exact: true });
    await dialog.getByText('Alice Member · Reader', { exact: true }).waitFor();

    // Navigate away and back to Access -> 0 "Loading access…" flash.
    await dialog.getByRole('button', { name: 'Appearance', exact: true }).click();
    await dialog.getByRole('heading', { name: 'Appearance', exact: true }).waitFor();

    await installPulseObserver(page, 'Loading access…');
    await dialog.getByRole('region', { name: 'Project', exact: true }).getByRole('button', { name: 'Access', exact: true }).click();
    await dialog.getByText('Alice Member · Reader', { exact: true }).waitFor();
    const sawAccessPulse = await readAndStopPulseObserver(page);
    assert.equal(sawAccessPulse, false, 'cached revisit to AccessPage must have 0 Loading access… flash');

    // Switch Project A -> B while Project B access is gated -> Project A's grant must NOT leak.
    projBAccessGate = gate();
    await dialog.getByRole('combobox', { name: 'Project', exact: true }).click();
    await page.getByRole('option', { name: 'Project Beta', exact: true }).click();
    await dialog.getByText('Loading access…').waitFor();
    assert.equal(await dialog.getByText('Alice Member · Reader', { exact: true }).count(), 0, 'Project A grant must not leak into Project B');
    projBAccessGate.release();
    projBAccessGate = null;
    await dialog.getByText('Bob Member · Reader', { exact: true }).waitFor();

    // Switch back to Project A, revoke Alice's grant, verify reload updates cache & revisit shows empty grants.
    await dialog.getByRole('combobox', { name: 'Project', exact: true }).click();
    await page.getByRole('option', { name: 'Project Alpha', exact: true }).click();
    await dialog.getByText('Alice Member · Reader', { exact: true }).waitFor();

    await dialog.getByRole('button', { name: 'Revoke Reader for Alice Member', exact: true }).click();
    await dialog.getByRole('region', { name: 'Revoke Reader for Alice Member', exact: true }).getByRole('button', { name: 'Revoke', exact: true }).click();
    await dialog.getByText('No direct or inherited assignments.', { exact: true }).waitFor();

    // Revisit Project A from another tab -> cache must reflect the revoked grant immediately.
    await dialog.getByRole('button', { name: 'Appearance', exact: true }).click();
    await dialog.getByRole('heading', { name: 'Appearance', exact: true }).waitFor();
    await installPulseObserver(page, 'Loading access…');
    await dialog.getByRole('region', { name: 'Project', exact: true }).getByRole('button', { name: 'Access', exact: true }).click();
    await dialog.getByText('No direct or inherited assignments.', { exact: true }).waitFor();
    assert.equal(await dialog.getByText('Alice Member · Reader', { exact: true }).count(), 0, 'revoked grant must stay removed in cache');
    assert.equal(await readAndStopPulseObserver(page), false, 'revisit after mutation must not flash Loading access…');

    assert.deepEqual(errors, [], `AccessPage test had page errors: ${errors.join('; ')}`);
    await page.close();
  }

  console.log('Unit #5 settings loading UX (Models, SourceSettings, AccessPage) checks passed');
} finally {
  await browser.close();
  server.close();
}
