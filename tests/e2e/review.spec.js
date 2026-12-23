const { test, expect } = require('./fixtures');

test.use({ scenario: 'services' });

const MAC = '02:AA:BB:CC:DD:01';
const machine = (name = 'Review NAS', mac = MAC) => ({
  name, mac, ip: '127.0.0.1', machine_type: 'nas', description: null,
  can_be_turned_off: true, turn_off_port: 3001, inactivity_period: 0,
  port_forwards: [{ name: 'Review service', local_port: 32100, target_port: 80, protocol: 'http' }],
});
const deferred = () => { let resolve; const promise = new Promise(done => { resolve = done; }); return { promise, resolve }; };

async function mockDashboard(page, overrides = {}) {
  const state = { machines: [machine()], progress: { disposition: 'completed', pending_machine: null, pending_registered: false }, setup: 'verified', calls: [], ...overrides };
  await page.route('**/api/**', async route => {
    const request = route.request();
    const path = decodeURIComponent(new URL(request.url()).pathname);
    const method = request.method();
    const body = method === 'GET' ? null : request.postDataJSON();
    state.calls.push({ path, method, body });
    const send = (json, status = 200) => route.fulfill({ status, json });
    if (state.handle && await state.handle({ route, request, path, method, body, send })) return;
    if (path === '/api/onboarding') {
      if (method === 'PUT') {
        if (body.action === 'complete' || body.action === 'skip') state.progress = { disposition: body.action === 'complete' ? 'completed' : 'skipped', pending_machine: null, pending_registered: false };
        if (body.action === 'resume') state.progress = { disposition: 'welcome', pending_machine: state.machines.find(m => m.mac === body.mac), pending_registered: true };
      }
      return send(state.progress);
    }
    if (path === '/api/machines' && method === 'GET') return send(state.machines);
    if (path === '/api/onboarding/machines' && method === 'POST') {
      state.machines.push(body);
      state.progress = { disposition: 'skipped', pending_machine: body, pending_registered: true };
      return send({ machine: body, onboarding: state.progress });
    }
    if (path === '/api/interfaces') return send([]);
    if (path === '/api/machines/delete') { state.machines = state.machines.filter(m => m.mac !== body.mac); return send({}); }
    if (path.startsWith('/api/service-icons/')) return send({}, 404);
    const match = path.match(/^\/api\/machines\/([^/]+)(.*)$/);
    if (match) {
      const [, mac, action] = match;
      const current = state.machines.find(m => m.mac === mac);
      if (!current) return send({ error: 'Machine not found.' }, 404);
      if (action === '/is-on') return send({ is_on: true });
      if (action === '/shutdown-setup' || action === '/shutdown-setup/verify') return send({ status: state.setup });
      if (action === '/service-scans' && method === 'GET') return send(null);
      if (action === '/keep-awake') return send({ message: 'Set up the client first.', code: 'key_missing' }, 403);
      if (action === '/access-history') return send({ services: [] });
      if (action === '/services' && method === 'POST') { current.port_forwards.push(body); return send(current, 201); }
      if (!action && method === 'GET') return send(current);
      if (!action && method === 'PUT') {
        const updated = { ...current, ...body, port_forwards: body.port_forwards ?? current.port_forwards };
        state.machines = state.machines.map(m => m.mac === mac ? updated : m);
        return send({});
      }
    }
    throw new Error(`Unexpected review fixture request: ${method} ${path}`);
  });
  return state;
}

async function trackReplyHandling(page) {
  await page.addInitScript(() => {
    const readBody = Response.prototype.text;
    Response.prototype.text = async function (...args) {
      const body = await readBody.apply(this, args);
      const marker = this.headers.get('x-test-reply');
      if (marker) {
        // Let the application process the response before marking it handled.
        setTimeout(() => { document.documentElement.dataset.testReply = marker; }, 0);
      }
      return body;
    };
  });
}

async function nav(page, name) {
  if (!await page.locator('.global-navigation').isVisible()) await page.getByRole('button', { name: 'Open navigation', exact: true }).click();
  await page.locator('.global-navigation').getByRole('button', { name, exact: true }).click();
}
async function addService(page, name, port) {
  await page.getByRole('button', { name: 'Add service', exact: true }).click();
  await page.locator('#service-name').fill(name);
  await page.locator('#service-local-port').fill(String(port));
  await page.locator('#service-target-port').fill('80');
  await page.getByRole('button', { name: 'Save service', exact: true }).click();
  await expect(page.locator('dialog[open]')).toHaveCount(0);
}

test('keeps services available after setup errors and canonicalizes bookmarked MACs', async ({ page, app }) => {
  const errors = []; page.on('pageerror', error => errors.push(error.message));
  let fail = true;
  const state = await mockDashboard(page, { handle: async ({ path, method, send }) => {
    if (path === '/api/onboarding' && method === 'GET' && fail) { await send({ error: 'Setup unavailable' }, 500); return true; }
  }});
  await page.goto(`${app.base}/machines/${MAC.toLowerCase()}/services`);
  await expect(page.getByRole('heading', { name: 'Review service', exact: true })).toBeVisible();
  await expect(page.getByRole('button', { name: 'Shut down', exact: true })).toBeVisible();
  await expect(page.getByRole('link', { name: 'Activity', exact: true })).toHaveAttribute('href', `/machines/${MAC}/activity`);
  await addService(page, 'Canonical service', 32101);
  expect(state.machines[0].port_forwards).toHaveLength(2);
  fail = false;
  await page.getByRole('button', { name: 'Retry setup status', exact: true }).click();
  await expect(page.getByRole('button', { name: 'Retry setup status', exact: true })).toHaveCount(0);
  await page.getByRole('link', { name: 'Settings', exact: true }).click();
  // A settings save must update power actions without recreating the page header.
  await page.locator('#machine-shutdown-enabled').uncheck();
  await page.getByRole('button', { name: 'Save changes', exact: true }).click();
  await expect(page.getByText('Changes saved.', { exact: true })).toBeVisible();
  await expect(page.locator('.machine-power')).toHaveText('Set up client');
  await page.getByRole('link', { name: 'Services', exact: true }).click();
  // Browser history changes must dismiss a power confirmation from the old view.
  state.machines[0].can_be_turned_off = true;
  await page.reload();
  await page.getByRole('button', { name: 'Shut down', exact: true }).click();
  await page.goBack();
  await expect(page.locator('dialog[open]')).toHaveCount(0);
  expect(errors).toEqual([]);
});

test('does not overwrite newly saved services or redirect after a late settings response', async ({ page, app }) => {
  const waiting = deferred(), release = deferred();
  const errors = []; page.on('pageerror', error => errors.push(error.message));
  let state;
  state = await mockDashboard(page, { handle: async ({ path, method, body, send }) => {
    if (path === `/api/machines/${MAC}` && method === 'PUT') {
      expect(body.port_forwards).toBeNull();
      state.machines[0] = { ...state.machines[0], ...body, port_forwards: state.machines[0].port_forwards };
      waiting.resolve(); await release.promise; await send({}); return true;
    }
  }});
  await page.goto(`${app.base}/machines/${MAC}/settings`);
  await page.locator('#machine-name').fill('Renamed NAS');
  await page.getByRole('button', { name: 'Save changes', exact: true }).click();
  await waiting.promise;
  await page.getByRole('link', { name: 'Services', exact: true }).click();
  await addService(page, 'Saved during settings', 32101);
  release.resolve();
  await expect(page.getByRole('heading', { name: 'Renamed NAS', exact: true })).toBeVisible();
  await expect(page.getByRole('heading', { name: 'Saved during settings', exact: true })).toBeVisible();
  await expect(page).toHaveURL(new RegExp(`/machines/${MAC}/services$`));
  await nav(page, 'All services');
  await expect(page.getByRole('heading', { name: 'Saved during settings', exact: true })).toBeVisible();
  expect(errors).toEqual([]);
});

test('retries setup completion without Skip and keeps a renamed identity after Resume fails', async ({ page, app }) => {
  let resumeFails = true, completeFails = true;
  const submitted = [], completeWaiting = deferred(), completeRelease = deferred();
  let state;
  state = await mockDashboard(page, { progress: { disposition: 'welcome', pending_machine: machine(), pending_registered: true }, setup: 'pending', handle: async ({ path, method, body, send }) => {
    if (path === '/api/onboarding' && method === 'PUT' && body.action === 'resume' && resumeFails) {
      resumeFails = false; await send({ error: 'Resume retry required' }, 500); return true;
    }
    if (path.startsWith('/api/machines/') && method === 'PUT') submitted.push(path);
    if (path === '/api/onboarding' && method === 'PUT' && body.action === 'complete') {
      if (completeFails) { completeFails = false; await send({ error: 'Completion retry required' }, 500); return true; }
      completeWaiting.resolve(); await completeRelease.promise;
    }
  }});
  await page.goto(app.base);
  await page.getByRole('button', { name: 'Review machine details', exact: true }).click();
  await page.locator('#register-mac').fill('02:AA:BB:CC:DD:02');
  await page.getByRole('button', { name: 'Save and install client', exact: true }).click();
  await expect(page.getByText('Resume retry required', { exact: true })).toBeVisible();
  state.setup = 'verified';
  await page.getByRole('button', { name: 'Save and install client', exact: true }).click();
  await expect(page.getByRole('button', { name: 'Retry setup completion', exact: true })).toBeVisible();
  expect(submitted).toEqual([`/api/machines/${MAC}`, '/api/machines/02:AA:BB:CC:DD:02']);
  await page.getByRole('button', { name: 'Done', exact: true }).click();
  await completeWaiting.promise;
  await expect(page.getByRole('button', { name: 'View machine', exact: true })).toBeDisabled();
  await expect(page.getByRole('button', { name: 'Done', exact: true })).toBeDisabled();
  completeRelease.resolve();
  await expect(page.getByRole('heading', { name: 'Review NAS is connected.', exact: true })).toBeVisible();
  expect(state.calls.filter(c => c.body?.action === 'skip')).toHaveLength(0);
  expect(state.calls.filter(c => c.body?.action === 'complete')).toHaveLength(2);
  expect(state.machines).toHaveLength(1);
});

test('disables both welcome choices while Skip is pending', async ({ page, app }) => {
  const pending = deferred(), release = deferred();
  await mockDashboard(page, { machines: [], progress: { disposition: 'welcome', pending_machine: null, pending_registered: false }, handle: async ({ path, body }) => {
    if (path === '/api/onboarding' && body?.action === 'skip') { pending.resolve(); await release.promise; }
  }});
  await page.goto(app.base);
  await page.getByRole('button', { name: 'Skip for now', exact: true }).click();
  await pending.promise;
  await expect(page.getByRole('button', { name: 'Set up my first machine', exact: true })).toBeDisabled();
  await expect(page.getByRole('button', { name: 'Skip for now', exact: true })).toBeDisabled();
  release.resolve();
  await expect(page.getByRole('heading', { name: 'All services', exact: true })).toBeVisible();
});

test('keeps a terminal scan and imported services after delayed cancel and refresh replies', async ({ page, app }) => {
  const cancelWaiting = deferred(), cancelRelease = deferred(), refreshWaiting = deferred(), refreshRelease = deferred();
  let cancelled = false, refresh = false, state;
  const scan = status => ({
    id: 'controlled-scan', machine_mac: MAC, machine_ip: '127.0.0.1', state: status,
    total_ports: 2, checked_ports: 1, created_at_ms: Date.now(), finished_at_ms: status === 'cancelled' ? Date.now() : null, message: null,
    errors: { connection: 0, timeout: 0, tls: 0, invalid_response: 0 }, issues: [],
    results: [{ id: 'http:81', target_port: 81, protocol: 'http', http_status: 200, suggested_name: 'Grafana', service_kind: 'grafana', page_title: 'Grafana', page_description: null, favicon_url: null, server: null, evidence: [], body_truncated: false, certificate_unverified: false, already_configured: false, local_port: null }],
  });
  state = await mockDashboard(page, { handle: async ({ path, method, send }) => {
    if (path === `/api/machines/${MAC}/service-scans` && method === 'POST') { await send(scan('running'), 202); return true; }
    if (path === '/api/service-scans/controlled-scan') { await send(scan(cancelled ? 'cancelled' : 'running')); return true; }
    if (path === '/api/service-scans/controlled-scan/cancel') {
      cancelled = true; cancelWaiting.resolve(); await cancelRelease.promise; await send(scan('cancelling')); return true;
    }
    if (path === `/api/machines/${MAC}` && method === 'GET' && cancelled) {
      const original = structuredClone(state.machines[0]); refresh = true; refreshWaiting.resolve();
      await refreshRelease.promise; await send(original); return true;
    }
    if (path === '/api/service-scans/controlled-scan/import') {
      state.machines[0].port_forwards.push({ name: 'Grafana', local_port: 32101, target_port: 81, protocol: 'http' });
      await send({ machine: state.machines[0], added: 1, already_configured: 0 }); return true;
    }
  }});
  await page.goto(`${app.base}/machines/${MAC}/services`);
  await page.getByRole('button', { name: 'Find services', exact: true }).click();
  await page.getByRole('button', { name: 'Start scan', exact: true }).click();
  await page.getByRole('button', { name: 'Stop scan', exact: true }).click();
  await cancelWaiting.promise;
  await expect(page.getByText('Scan stopped', { exact: true })).toBeVisible();
  await refreshWaiting.promise;
  expect(refresh).toBe(true);
  const cancelResponse = page.waitForResponse(response => response.url().endsWith('/cancel'));
  cancelRelease.resolve(); await cancelResponse;
  await expect(page.getByRole('button', { name: 'Add 1 service', exact: true })).toBeEnabled();
  await page.locator('.result-port input').fill('32101');
  await page.getByRole('button', { name: 'Add 1 service', exact: true }).click();
  await expect(page.getByRole('heading', { name: 'Grafana', exact: true })).toBeVisible();
  const refreshResponse = page.waitForResponse(response => decodeURIComponent(new URL(response.url()).pathname) === `/api/machines/${MAC}`);
  refreshRelease.resolve(); await refreshResponse;
  await expect(page.getByRole('heading', { name: 'Grafana', exact: true })).toBeVisible();
  await expect(page.locator('.service-card')).toHaveCount(2);
});

test('late machine rename and deletion preserve the current route and editor', async ({ page, app }) => {
  const renamed = deferred(), releaseRename = deferred(), deleted = deferred(), releaseDelete = deferred();
  const other = machine('Other NAS', '02:AA:BB:CC:DD:03');
  let state;
  state = await mockDashboard(page, { machines: [machine(), other], handle: async ({ path, method, body, send }) => {
    if (path === `/api/machines/${MAC}` && method === 'PUT') {
      state.machines[0] = { ...state.machines[0], ...body, port_forwards: state.machines[0].port_forwards };
      renamed.resolve(); await releaseRename.promise; await send({}); return true;
    }
    if (path === '/api/machines/delete') {
      state.machines = state.machines.filter(m => m.mac !== body.mac);
      deleted.resolve(); await releaseDelete.promise; await send({}); return true;
    }
  }});
  await page.goto(`${app.base}/machines/${MAC}/settings`);
  await page.locator('#machine-mac').fill('02:AA:BB:CC:DD:02');
  await page.getByRole('button', { name: 'Save changes', exact: true }).click();
  await renamed.promise;
  await nav(page, 'All machines');
  await page.getByRole('button', { name: 'Open Other NAS', exact: true }).click();
  releaseRename.resolve();
  await expect(page.locator('.toast')).toHaveText('Machine saved.');
  await expect(page).toHaveURL(/\/machines\/02:AA:BB:CC:DD:03\/services$/);
  await nav(page, 'All machines');
  await page.getByRole('button', { name: 'Open Review NAS', exact: true }).click();
  await page.getByRole('link', { name: 'Settings', exact: true }).click();
  await page.getByRole('button', { name: 'Delete machine', exact: true }).click();
  await page.getByRole('button', { name: 'Delete machine', exact: true }).click();
  await deleted.promise;
  await nav(page, 'All machines');
  await page.getByRole('button', { name: 'Open Other NAS', exact: true }).click();
  await page.getByRole('button', { name: 'Add service', exact: true }).click();
  await page.locator('#service-name').fill('Keep my draft');
  releaseDelete.resolve();
  await expect(page.locator('.toast')).toHaveText('Machine deleted.');
  await expect(page).toHaveURL(/\/machines\/02:AA:BB:CC:DD:03\/services$/);
  await expect(page.locator('#service-name')).toHaveValue('Keep my draft');
});


test('ignores startup onboarding data after the user skips setup', async ({ page, app }) => {
  const waiting = deferred(), release = deferred();
  let startup = true;
  await mockDashboard(page, { machines: [], progress: { disposition: 'welcome', pending_machine: null, pending_registered: false }, handle: async ({ path, method, send }) => {
    if (path === '/api/onboarding' && method === 'GET' && startup) {
      startup = false; waiting.resolve(); await release.promise;
      await send({ disposition: 'welcome', pending_machine: null, pending_registered: false }); return true;
    }
  }});
  await page.goto(app.base);
  await waiting.promise;
  await expect(page.locator('.dashboard-v2')).toHaveAttribute('data-onboarding-loading', 'true');
  await nav(page, 'All machines');
  await page.locator('.all-machines .section-heading').getByRole('button', { name: 'Add machine', exact: true }).click();
  await page.getByRole('button', { name: 'Continue later', exact: true }).click();
  await expect(page.getByRole('heading', { name: 'All machines', exact: true })).toBeVisible();
  const response = page.waitForResponse(response => new URL(response.url()).pathname === '/api/onboarding' && response.request().method() === 'GET');
  release.resolve(); await (await response).finished();
  await expect(page.locator('.dashboard-v2')).toHaveAttribute('data-onboarding-loading', 'false');
  await expect(page.getByRole('heading', { name: 'All machines', exact: true })).toBeVisible();
  await expect(page.locator('.onboarding')).toHaveCount(0);
});


test('retries completion from machine settings without duplicate requests', async ({ page, app }) => {
  const pending = deferred(), release = deferred();
  let attempts = 0;
  const state = await mockDashboard(page, { progress: { disposition: 'skipped', pending_machine: machine(), pending_registered: true }, handle: async ({ path, method, body, send }) => {
    if (path === '/api/onboarding' && method === 'PUT' && body.action === 'complete') {
      expect(body.mac).toBe('02:AA:BB:CC:DD:02');
      attempts++;
      if (attempts === 1) { await send({ error: 'Retry settings completion' }, 500); return true; }
      pending.resolve(); await release.promise;
    }
  }});
  await page.goto(`${app.base}/machines/${MAC}/settings`);
  await page.locator('#machine-mac').fill('02:AA:BB:CC:DD:02');
  await page.getByRole('button', { name: 'Save changes', exact: true }).click();
  await expect(page).toHaveURL(/02:AA:BB:CC:DD:02\/settings$/);
  await expect(page.locator('.dashboard-v2')).toHaveAttribute('data-pending-machine', '02:AA:BB:CC:DD:02');
  await page.locator('.client-setup-summary').getByRole('button', { name: 'Set up client', exact: true }).click();
  await expect(page.getByRole('button', { name: 'Retry setup completion', exact: true })).toBeVisible();
  await page.getByRole('button', { name: 'Done', exact: true }).click();
  await pending.promise;
  await expect(page.getByRole('button', { name: 'Done', exact: true })).toBeDisabled();
  await expect(page.getByRole('button', { name: 'View machine', exact: true })).toBeDisabled();
  release.resolve();
  await expect(page.getByRole('button', { name: 'Done', exact: true })).toBeEnabled();
  await expect(page.getByRole('button', { name: 'Retry setup completion', exact: true })).toHaveCount(0);
  await page.getByRole('button', { name: 'Done', exact: true }).click();
  await expect(page.locator('#machine-name')).toBeVisible();
  await page.locator('.client-setup-summary').getByRole('button', { name: 'Set up client', exact: true }).click();
  await expect(page.getByRole('heading', { name: 'Client configured', exact: true })).toBeVisible();
  expect(attempts).toBe(2);
  expect(state.calls.filter(call => call.body?.action === 'complete')).toHaveLength(2);
});


test('keeps a newer machine setup when an older completion returns', async ({ page, app }) => {
  const pending = deferred(), release = deferred();
  const newerMac = '02:AA:BB:CC:DD:02';
  const state = await mockDashboard(page, { progress: { disposition: 'skipped', pending_machine: machine(), pending_registered: true }, handle: async ({ path, method, body, send }) => {
    if (path === '/api/onboarding' && method === 'PUT' && body.action === 'complete' && body.mac === MAC) {
      pending.resolve(); await release.promise;
      await send({ disposition: 'completed', pending_machine: null, pending_registered: false }); return true;
    }
    if (path.startsWith(`/api/machines/${newerMac}/shutdown-setup`)) {
      await send({ status: 'pending', unix_command: 'TEST_CLIENT_SETUP', windows_command: 'TEST_CLIENT_SETUP' }); return true;
    }
  }});
  await page.goto(`${app.base}/machines/${MAC}/settings`);
  await page.locator('.client-setup-summary').getByRole('button', { name: 'Set up client', exact: true }).click();
  await pending.promise;
  await nav(page, 'All machines');
  await page.locator('.all-machines .section-heading').getByRole('button', { name: 'Add machine', exact: true }).click();
  await page.getByRole('button', { name: 'Add manually', exact: true }).click();
  await page.locator('#register-name').fill('Newer NAS');
  await page.locator('#register-ip').fill('127.0.0.1');
  await page.locator('#register-mac').fill(newerMac);
  await page.getByRole('button', { name: 'Save and install client', exact: true }).click();
  await expect(page.getByRole('heading', { name: 'Install the client on Newer NAS.', exact: true })).toBeVisible();
  await expect(page.locator('.dashboard-v2')).toHaveAttribute('data-pending-machine', newerMac);
  release.resolve();
  await expect(page.locator('.toast')).toHaveText('Client setup completed for Review NAS.');
  await expect(page.locator('.dashboard-v2')).toHaveAttribute('data-pending-machine', newerMac);
  expect(state.progress.pending_machine.mac).toBe(newerMac);
});


test('uses the focused section and requires a configured client before shutdown', async ({ page, app }) => {
  const releaseStartup = deferred();
  let failSetup = true;
  const state = await mockDashboard(page, {
    setup: 'pending',
    async handle({ path, method, send }) {
      if (path === '/api/onboarding' && method === 'GET') {
        await releaseStartup.promise;
        await send({ disposition: 'welcome', pending_machine: null, pending_registered: false });
        return true;
      }
      if (path.endsWith('/shutdown-setup') && failSetup) {
        failSetup = false;
        await send({ error: 'Setup unavailable' }, 503);
        return true;
      }
    },
  });

  await page.goto(app.base);
  await nav(page, 'All machines');
  await page.locator('.all-machines').getByRole('button', { name: 'Add machine', exact: true }).click();
  await expect(page.locator('.onboarding')).toBeVisible();
  await page.goBack();
  await expect(page.getByRole('heading', { name: 'All services', exact: true })).toBeVisible();
  releaseStartup.resolve();
  await expect(page.locator('.dashboard-v2')).toHaveAttribute('data-onboarding-loading', 'false');
  await expect(page.locator('.onboarding')).toHaveCount(0);

  await nav(page, 'All machines');
  await page.getByRole('button', { name: 'Open Review NAS', exact: true }).click();
  await page.getByRole('button', { name: 'Retry client status', exact: true }).click();
  await expect(page.locator('.machine-power')).toHaveText('Set up client');
  const activity = page.getByRole('link', { name: 'Activity', exact: true });
  const settings = page.getByRole('link', { name: 'Settings', exact: true });
  const services = page.getByRole('link', { name: 'Services', exact: true });
  await activity.focus();
  await page.keyboard.press('ArrowRight');
  await expect(page.getByRole('link', { name: 'Keep awake', exact: true })).toBeFocused();
  await page.keyboard.press('ArrowRight');
  await expect(settings).toHaveAttribute('aria-current', 'page');
  await expect(settings).toBeFocused();

  await page.keyboard.press('Home');
  await expect(services).toBeFocused();
  await page.getByRole('button', { name: 'Set up client', exact: true }).click();
  await expect(settings).toHaveAttribute('aria-current', 'page');
  await expect(page.locator('dialog[open]')).toHaveCount(0);
  expect(state.calls.some(call => call.path.endsWith('/remote-turn-off'))).toBe(false);
});

test('preserves concurrent service edits and applies completion for the same pending machine', async ({ page, app }) => {
  const completionPending = deferred();
  const releaseCompletion = deferred();
  const firstSavePending = deferred();
  const releaseFirstSave = deferred();
  const errors = [];
  page.on('pageerror', error => errors.push(error.message));

  const state = await mockDashboard(page, {
    progress: { disposition: 'skipped', pending_machine: machine(), pending_registered: true },
    async handle({ path, method, body, send }) {
      if (path === '/api/onboarding' && body?.action === 'complete') {
        const completed = { disposition: 'completed', pending_machine: null, pending_registered: false };
        state.progress = completed;
        completionPending.resolve();
        await releaseCompletion.promise;
        await send(completed);
        return true;
      }
      if (path === `/api/machines/${MAC}/services` && method === 'POST' && body.local_port === 32101) {
        state.machines[0].port_forwards.push(body);
        const saved = structuredClone(state.machines[0]);
        firstSavePending.resolve();
        await releaseFirstSave.promise;
        await send(saved, 201);
        return true;
      }
    },
  });

  await page.goto(`${app.base}/machines/${MAC}/settings`);
  await page.locator('.client-setup-summary').getByRole('button', { name: 'Set up client', exact: true }).click();
  await completionPending.promise;

  await page.getByRole('link', { name: 'Services', exact: true }).click();
  await page.getByRole('button', { name: 'Add service', exact: true }).click();
  await page.locator('#service-name').fill('First saved service');
  await page.locator('#service-local-port').fill('32101');
  await page.locator('#service-target-port').fill('80');
  await page.getByRole('button', { name: 'Save service', exact: true }).click();
  await firstSavePending.promise;
  await page.keyboard.press('Escape');

  await addService(page, 'Second saved service', 32102);
  const secondService = page.getByRole('heading', { name: 'Second saved service', exact: true });
  await expect(secondService).toBeVisible();
  releaseFirstSave.resolve();
  await expect(page.getByRole('heading', { name: 'First saved service', exact: true })).toBeVisible();
  await expect(secondService).toBeVisible();

  releaseCompletion.resolve();
  await expect(page.locator('.dashboard-v2')).toHaveAttribute('data-pending-machine', '');
  await expect(page.locator('.onboarding')).toHaveCount(0);
  await expect(secondService).toBeVisible();
  expect(errors).toEqual([]);
});

test('keeps setup completed when an earlier Resume response arrives late', async ({ page, app }) => {
  const resumePending = deferred();
  const releaseResume = deferred();
  await trackReplyHandling(page);
  const state = await mockDashboard(page, {
    progress: { disposition: 'skipped', pending_machine: machine(), pending_registered: true },
    async handle({ route, path, body }) {
      if (path === '/api/onboarding' && body?.action === 'resume') {
        const progress = structuredClone(state.progress);
        resumePending.resolve();
        await releaseResume.promise;
        await route.fulfill({ headers: { 'x-test-reply': 'resume' }, json: progress });
        return true;
      }
    },
  });

  await page.goto(`${app.base}/machines/${MAC}/settings`);
  await page.getByRole('link', { name: 'Services', exact: true }).click();
  await page.getByRole('button', { name: 'Continue setup', exact: true }).click();
  await page.getByRole('button', { name: 'Review machine details', exact: true }).click();
  await page.getByRole('button', { name: 'Save and install client', exact: true }).click();
  await resumePending.promise;

  await page.goBack();
  await page.locator('.client-setup-summary').getByRole('button', { name: 'Set up client', exact: true }).click();
  const dashboard = page.locator('.dashboard-v2');
  await expect(dashboard).toHaveAttribute('data-pending-machine', '');

  releaseResume.resolve();
  await expect(page.locator('html')).toHaveAttribute('data-test-reply', 'resume');
  await expect(page.getByRole('button', { name: 'Done', exact: true })).toBeEnabled();
  await expect(dashboard).toHaveAttribute('data-pending-machine', '');
  await expect(page.locator('.onboarding')).toHaveCount(0);
});


test('waits for a pending deletion before saving a replacement on the same port', async ({ page, app }) => {
  const deletePending = deferred();
  const releaseDelete = deferred();
  let deleteReleased = false;
  let replacementStartedEarly = false;
  const state = await mockDashboard(page, {
    async handle({ path, method, send }) {
      if (path === `/api/machines/${MAC}/services/32100` && method === 'DELETE') {
        state.machines[0].port_forwards = [];
        const saved = structuredClone(state.machines[0]);
        deletePending.resolve();
        await releaseDelete.promise;
        await send(saved);
        return true;
      }
      if (path === `/api/machines/${MAC}/services` && method === 'POST') {
        replacementStartedEarly = !deleteReleased;
      }
      if (path === '/api/test/barrier') {
        await send({});
        return true;
      }
    },
  });

  await page.goto(`${app.base}/machines/${MAC}/services`);
  await page.getByRole('button', { name: 'Edit Review service', exact: true }).click();
  await page.getByRole('button', { name: 'Remove service', exact: true }).click();
  await page.getByRole('button', { name: 'Remove service', exact: true }).click();
  await deletePending.promise;
  await page.keyboard.press('Escape');

  await page.getByRole('button', { name: 'Add service', exact: true }).click();
  await page.locator('#service-name').fill('Replacement service');
  await page.locator('#service-local-port').fill('32100');
  await page.locator('#service-target-port').fill('8080');
  await page.getByRole('button', { name: 'Save service', exact: true }).click();
  await page.evaluate(async () => { await fetch('/api/test/barrier'); });
  expect(replacementStartedEarly).toBe(false);
  deleteReleased = true;
  releaseDelete.resolve();

  await expect(page.getByRole('heading', { name: 'Replacement service', exact: true })).toBeVisible();
  await expect(page.getByRole('heading', { name: 'Review service', exact: true })).toHaveCount(0);
  await expect(page.locator('dialog[open]')).toHaveCount(0);
  expect(replacementStartedEarly).toBe(false);
});


for (const delayed of ['identity save', 'Resume']) {
  test(`keeps newer Settings after a delayed ${delayed} response`, async ({ page, app }) => {
    const waiting = deferred();
    const release = deferred();
    let settingsStarted = false;
    await trackReplyHandling(page);

    const state = await mockDashboard(page, {
      progress: { disposition: 'skipped', pending_machine: machine(), pending_registered: true },
      async handle({ route, path, method, body, send }) {
        if (path === `/api/machines/${MAC}` && method === 'PUT') {
          if (body.name === 'Newer settings name') {
            settingsStarted = true;
            return false;
          }
          state.machines[0] = { ...state.machines[0], name: body.name };
          if (delayed === 'identity save') {
            waiting.resolve();
            await release.promise;
          }
          await send({});
          return true;
        }
        if (path === '/api/onboarding' && body?.action === 'resume') {
          const olderProgress = {
            disposition: 'skipped',
            pending_machine: structuredClone(state.machines[0]),
            pending_registered: true,
          };
          waiting.resolve();
          await release.promise;
          await route.fulfill({ headers: { 'x-test-reply': 'resume' }, json: olderProgress });
          return true;
        }
        if (path === '/api/test/barrier') {
          await send({});
          return true;
        }
      },
    });

    await page.goto(`${app.base}/machines/${MAC}/settings`);
    await page.getByRole('link', { name: 'Services', exact: true }).click();
    await page.getByRole('button', { name: 'Continue setup', exact: true }).click();
    await page.getByRole('button', { name: 'Review machine details', exact: true }).click();
    await page.locator('#register-name').fill('Older identity name');
    await page.getByRole('button', { name: 'Save and install client', exact: true }).click();
    await waiting.promise;

    await page.goBack();
    await page.locator('#machine-name').fill('Newer settings name');
    await page.getByRole('button', { name: 'Save changes', exact: true }).click();
    if (delayed === 'identity save') {
      await page.evaluate(async () => { await fetch('/api/test/barrier'); });
      expect(settingsStarted).toBe(false);
      release.resolve();
    }

    await expect(page.getByText('Changes saved.', { exact: true })).toBeVisible();
    await expect(page.getByRole('heading', { name: 'Newer settings name', exact: true })).toBeVisible();
    if (delayed === 'Resume') {
      release.resolve();
      await expect(page.locator('html')).toHaveAttribute('data-test-reply', 'resume');
    }
    await page.getByRole('button', { name: 'Continue setup', exact: true }).click();
    await expect(page.getByRole('heading', { name: 'Newer settings name is saved.', exact: true })).toBeVisible();
  });
}
