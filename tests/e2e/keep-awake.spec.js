const { test, expect } = require('./fixtures');

test.use({ scenario: 'keep-awake' });

const control = async (page, app, values) => {
  const url = app.fixture.client_control_url;
  const response = await (values ? page.request.post(url, { data: values }) : page.request.get(url));
  expect(response.ok()).toBeTruthy();
  return response.json();
};
const rules = (process = [], grace_minutes = 10) => ({ grace_minutes, respect_system_locks: true, process });
const savedRules = async (page, app) => (await control(page, app)).view.rules;
const open = async (page, app, machine = 0) => {
  await page.goto(`${app.base}/machines/${app.fixture.machines[machine].mac}/keep-awake`);
  await expect(page.getByRole('heading', { name: 'Keep awake', exact: true })).toBeVisible();
};
const openPanel = async (page, app) => {
  await open(page, app);
  await expect(page.getByRole('heading', { name: 'Processes', exact: true })).toBeVisible();
};
const button = (scope, name) => scope.getByRole('button', { name, exact: true });
const row = (page, text) => page.locator('.keep-awake-row').filter({ hasText: text });
const expectNoOverflow = async page => {
  const size = await page.evaluate(() => {
    const dialog = document.querySelector('dialog[open]');
    return [document.documentElement.scrollWidth - innerWidth, dialog ? dialog.scrollWidth - dialog.clientWidth : 0];
  });
  expect(Math.max(...size)).toBeLessThanOrEqual(1);
};
const refreshes = async (page, app, path) => (await control(page, app)).calls.filter(call => call.method === 'GET' && call.path === path).length;
const waitForRefresh = async (page, app, count = 1, path = '/keep-awake') => {
  const before = await refreshes(page, app, path);
  await expect.poll(() => refreshes(page, app, path)).toBeGreaterThanOrEqual(before + count);
};
const replaceText = async (field, text) => {
  await field.fill('');
  await field.pressSequentially(text);
};

test('adds a process with a disk limit, edits it and removes it', async ({ page, app }) => {
  const errors = []; page.on('pageerror', error => errors.push(error.message));
  await openPanel(page, app);
  for (const name of ['Services', 'Activity', 'Keep awake', 'Settings']) await expect(page.getByRole('link', { name, exact: true })).toBeInViewport({ ratio: 1 });
  await expect(page.getByText('Nothing keeps Ubuntu on', { exact: true })).toBeVisible();
  await expectNoOverflow(page);

  await button(page, 'Add process').click();
  const dialog = page.getByRole('dialog', { name: 'Add process', exact: true });
  await expect(dialog.getByText('Running on Ubuntu now', { exact: true })).toBeVisible();
  await expect(dialog.getByText('Most disk use first', { exact: true })).toBeVisible();
  await expect(dialog.getByText('Showing 5 of 84 programs. Search to find the others.', { exact: true })).toBeVisible();
  await expect(dialog.locator('.program-option').first()).toHaveText(/qbittorrent\s*Disk 504 KB\/s/);
  await dialog.getByRole('button', { name: /^qbittorrent/ }).click();
  await expect(dialog.getByLabel('Program', { exact: true })).toHaveValue('qbittorrent');
  // The search field around the input already has a border.
  await expect(dialog.getByLabel('Program', { exact: true })).toHaveCSS('border-top-width', '0px');
  await expect(dialog.getByText('KB/s. It is at 504 KB/s now.', { exact: true })).toBeVisible();
  await dialog.getByLabel('Disk limit in KB/s', { exact: true }).fill('60');
  await expectNoOverflow(page);
  await button(dialog, 'Add process').click();
  await expect(dialog).toBeHidden();
  await expect(row(page, 'qbittorrent')).toContainText('Disk above 60 KB/s');
  await expect(row(page, 'qbittorrent')).toContainText('504 KB/s');
  await expect(page.getByText('Staying awake for qbittorrent', { exact: true })).toBeVisible();
  await expect(page.getByText('The 10-minute wait starts when the work ends.', { exact: true })).toBeVisible();
  expect((await savedRules(page, app)).process).toEqual([{ name: 'qbittorrent', min_io_kbps: 60 }]);

  await button(page, 'Edit qbittorrent').click();
  const editor = page.getByRole('dialog', { name: 'Edit process', exact: true });
  await expect(editor.getByLabel('Disk limit in KB/s', { exact: true })).toHaveValue('60');
  await editor.getByRole('radio', { name: /^It is running/ }).check();
  await editor.getByLabel('Only when the command contains (optional)', { exact: true }).fill('backup.py');
  await button(editor, 'Save process').click();
  await expect(editor).toBeHidden();
  await expect(row(page, 'qbittorrent')).toContainText('While it is running, with backup.py');
  await expect(row(page, 'qbittorrent')).toContainText('Not running');
  expect((await savedRules(page, app)).process).toEqual([{ name: 'qbittorrent', args_contains: 'backup.py' }]);

  await button(page, 'Remove qbittorrent with backup.py').click();
  await expect(row(page, 'qbittorrent')).toHaveCount(0);
  await expect(page.getByText('No processes yet.')).toBeVisible();
  expect((await savedRules(page, app)).process).toEqual([]);
  expect(errors).toEqual([]);
});

test('searches the programs and accepts one that is not running', async ({ page, app }) => {
  await openPanel(page, app);
  await button(page, 'Add process').click();
  const dialog = page.getByRole('dialog', { name: 'Add process', exact: true });
  const program = dialog.getByLabel('Program', { exact: true });
  await program.fill('worker-7');
  await expect(dialog.locator('.program-option')).toHaveCount(5);
  await program.fill('PYTHON');
  await expect(dialog.locator('.program-option')).toHaveText([/python3\s*Disk idle/]);
  await program.fill(' rsync ');
  await expect(dialog.getByText('No running program has this name. You can add it.', { exact: true })).toBeVisible();
  await dialog.getByLabel('Disk limit in KB/s', { exact: true }).fill('0');
  await button(dialog, 'Add process').click();
  await expect(dialog).toBeVisible();
  await dialog.getByRole('radio', { name: /^It is running/ }).check();
  await button(dialog, 'Add process').click();
  await expect(row(page, 'rsync')).toContainText('Not running');
  expect((await savedRules(page, app)).process).toEqual([{ name: 'rsync' }]);
});

test('asks again before it saves a name that is not in the list', async ({ page, app }) => {
  await openPanel(page, app);
  await button(page, 'Add process').click();
  const dialog = page.getByRole('dialog', { name: 'Add process', exact: true });
  const program = dialog.getByLabel('Program', { exact: true });
  const option = dialog.getByRole('button', { name: /^qbittorrent/ });
  const alert = dialog.getByRole('alert');
  await expect(option).toBeVisible();
  const border = () => dialog.locator('.search-field').evaluate(field => getComputedStyle(field).borderTopColor);
  const plain = await border();
  await program.fill('QBITTORRENT');
  await button(dialog, 'Add process').click();
  await expect(alert).toHaveText('This name is not in the list. Choose a program from the list, or press "Add process" again to use this name.');
  await expect(program).toBeFocused();
  expect(await border()).not.toBe(plain);
  await expect(alert).toBeInViewport({ ratio: 1 });
  await expectNoOverflow(page);
  await option.click();
  await expect(alert).toHaveCount(0);

  await program.fill('qbit');
  await program.press('Enter');
  await expect(alert).toBeVisible();
  // The first message was for a different name.
  await program.fill('qbitt');
  await expect(alert).toHaveCount(0);
  await program.press('Enter');
  await expect(alert).toBeVisible();
  // A held key repeats the submit, and that must not confirm the name.
  for (let press = 0; press < 5; press++) await program.press('Enter');
  await expect(alert).toBeVisible();
  expect((await savedRules(page, app)).process).toEqual([]);
  await page.waitForTimeout(1100);
  await program.press('Enter');
  await expect(dialog).toBeHidden();
  expect((await savedRules(page, app)).process).toEqual([{ name: 'qbitt', min_io_kbps: 50 }]);

  await button(page, 'Edit qbitt').click();
  const editor = page.getByRole('dialog', { name: 'Edit process', exact: true });
  await expect(editor.locator('.program-option').first()).toBeVisible();
  await editor.getByLabel('Disk limit in KB/s', { exact: true }).fill('70');
  await button(editor, 'Save process').click();
  await expect(editor).toBeHidden();
  expect((await savedRules(page, app)).process).toEqual([{ name: 'qbitt', min_io_kbps: 70 }]);
});

test('asks before it saves a name when the program list is not there yet', async ({ page, app }) => {
  await openPanel(page, app);
  let answer;
  const held = new Promise(resolve => { answer = resolve; });
  await page.route('**/processes', async route => { await held; await route.continue(); });
  await button(page, 'Add process').click();
  const dialog = page.getByRole('dialog', { name: 'Add process', exact: true });
  const program = dialog.getByLabel('Program', { exact: true });
  await program.fill('qbit');
  await program.press('Enter');
  await expect(dialog.getByRole('alert')).toContainText('The program list is not here');
  expect((await savedRules(page, app)).process).toEqual([]);
  answer();
  await dialog.getByRole('button', { name: /^qbittorrent/ }).click();
  await button(dialog, 'Add process').click();
  await expect(dialog).toBeHidden();
  expect((await savedRules(page, app)).process).toEqual([{ name: 'qbittorrent', min_io_kbps: 50 }]);
});

test('does not change a number while the user types it', async ({ page, app }) => {
  await openPanel(page, app);
  const wait = page.getByLabel('Wait after work ends (minutes)', { exact: true });
  await replaceText(wait, '1e2');
  await expect(wait).toHaveValue('1e2');
  await waitForRefresh(page, app, 2);
  await expect(wait).toHaveValue('1e2');
  await button(page, 'Save changes').click();
  await expect(page.getByRole('alert')).toHaveText('Enter the wait in minutes, from 0 to 1440.');
  expect((await savedRules(page, app)).grace_minutes).toBe(10);

  await button(page, 'Add process').click();
  const dialog = page.getByRole('dialog', { name: 'Add process', exact: true });
  await dialog.getByRole('button', { name: /^qbittorrent/ }).click();
  const limit = dialog.getByLabel('Disk limit in KB/s', { exact: true });
  for (const text of ['1.500', '1.5', '1e3', '1.000', '9223372036854775808']) {
    await replaceText(limit, text);
    await expect(limit).toHaveValue(text);
    await button(dialog, 'Add process').click();
    await waitForRefresh(page, app);
    await expect(dialog).toBeVisible();
    await expect(limit).toHaveValue(text);
    expect((await savedRules(page, app)).process).toEqual([]);
  }
  await replaceText(limit, '1500');
  await button(dialog, 'Add process').click();
  await expect(dialog).toBeHidden();
  expect((await savedRules(page, app)).process).toEqual([{ name: 'qbittorrent', min_io_kbps: 1500 }]);
});

test('shows a program that starts to use the disk and keeps the rows still under the pointer', async ({ page, app }) => {
  const idle = Array.from({ length: 9 }, (_, index) => ({ name: `idle-${index}`, io_kbps: 0 }));
  await control(page, app, { programs: idle });
  await openPanel(page, app);
  await button(page, 'Add process').click();
  const dialog = page.getByRole('dialog', { name: 'Add process', exact: true });
  const options = dialog.locator('.program-option');
  await expect(options).toHaveCount(5);
  await page.mouse.move(1, 1);
  await control(page, app, { programs: [...idle, { name: 'download', io_kbps: 90000 }] });
  await expect(options.first()).toHaveText(/download\s*Disk 90000 KB\/s/);

  await options.nth(1).hover();
  await control(page, app, { programs: [...idle, { name: 'download', io_kbps: 7 }, { name: 'backup', io_kbps: 500 }] });
  await expect(options.first()).toHaveText(/download\s*Disk 7 KB\/s/);
  await page.mouse.move(1, 1);
  await expect(options.first()).toHaveText(/backup\s*Disk 500 KB\/s/);

  await options.nth(1).focus();
  await control(page, app, { programs: [...idle, { name: 'download', io_kbps: 900 }, { name: 'backup', io_kbps: 6 }] });
  await expect(options.first()).toHaveText(/backup\s*Disk 6 KB\/s/);
  await expect(options.nth(1)).toBeFocused();
});

test('adds a process one time when the answer to the first save is lost', async ({ page, app }) => {
  await openPanel(page, app);
  let lost = false;
  await page.route('**/keep-awake', async route => {
    if (lost || route.request().method() !== 'PUT') return route.fallback();
    lost = true;
    expect((await route.fetch()).ok()).toBeTruthy();
    await route.fulfill({ status: 502, json: { message: 'The machine did not answer. Check that it is on.', code: 'unreachable' } });
  });
  await button(page, 'Add process').click();
  const dialog = page.getByRole('dialog', { name: 'Add process', exact: true });
  await dialog.getByRole('button', { name: /^qbittorrent/ }).click();
  await button(dialog, 'Add process').click();
  await expect(dialog.getByRole('alert')).toContainText('did not answer');
  await button(dialog, 'Add process').click();
  await expect(dialog).toBeHidden();
  await expect(row(page, 'qbittorrent')).toHaveCount(1);
  expect((await savedRules(page, app)).process).toEqual([{ name: 'qbittorrent', min_io_kbps: 50 }]);

  // The same process again, after a change on another screen.
  await button(page, 'Add process').click();
  await dialog.getByRole('button', { name: /^dockerd/ }).click();
  const both = [{ name: 'qbittorrent', min_io_kbps: 50 }, { name: 'dockerd', min_io_kbps: 50 }];
  await control(page, app, { rules: rules(both, 5) });
  await button(dialog, 'Add process').click();
  await expect(dialog.getByRole('alert')).toContainText('The rules changed on another screen');
  await button(dialog, 'Add process').click();
  await expect(dialog).toBeHidden();
  expect(await savedRules(page, app)).toEqual(rules(both, 5));
});

test('closes a window only on a click that starts outside', async ({ page, app }) => {
  test.skip(page.viewportSize().width < 1000, 'The window covers the page');
  await openPanel(page, app);
  await button(page, 'Add process').click();
  const dialog = page.getByRole('dialog', { name: 'Add process', exact: true });
  const program = dialog.getByLabel('Program', { exact: true });
  await program.fill('rsync');
  const box = await program.boundingBox();
  await page.mouse.move(box.x + 30, box.y + box.height / 2);
  await page.mouse.down();
  await page.mouse.move(60, box.y, { steps: 5 });
  await page.mouse.up();
  await expect(program).toHaveValue('rsync');
  await expect(dialog).toBeVisible();
  await page.mouse.click(60, box.y);
  await expect(dialog).toBeHidden();
});

test('keeps the machine on for a time and ends the hold', async ({ page, app }) => {
  await control(page, app, { holds: [{ id: 41, reason: 'ffmpeg', source: 'cli', pid: 1234 }] });
  await openPanel(page, app);
  await expect(row(page, 'ffmpeg')).toContainText('PID 1234, until it ends');
  await page.getByText('Keep on for...', { exact: true }).click();
  for (const name of ['1 hour', '2 hours', '4 hours']) await expect(button(page, name)).toBeVisible();
  await expectNoOverflow(page);
  await button(page, '2 hours').click();
  await expect(row(page, 'Keep on')).toContainText(/2 h left|1 h 59 min left/);
  await expect(page.getByText('Staying awake for ffmpeg and 1 more', { exact: true })).toBeVisible();
  const { calls } = await control(page, app);
  expect(JSON.parse(calls.find(call => call.path === '/holds').body)).toEqual({ reason: 'Keep on', source: 'keep_on', ttl_secs: 7200 });

  // The second click asks for a hold that already ended.
  await button(page, 'Release Keep on').dblclick();
  await expect(row(page, 'Keep on')).toHaveCount(0);
  await waitForRefresh(page, app, 2);
  expect((await control(page, app)).calls.filter(call => call.method === 'DELETE')).toHaveLength(2);
  await expect(page.getByRole('alert')).toHaveCount(0);
  await button(page, 'Release ffmpeg').click();
  await expect(row(page, 'ffmpeg')).toHaveCount(0);
  expect((await control(page, app)).view.holds).toEqual([]);
});

test('keeps what the user types during a refresh and saves the wait', async ({ page, app }) => {
  await control(page, app, { system_locks: ['apt: upgrade in progress'] });
  await openPanel(page, app);
  await expect(page.getByText('Staying awake for apt: upgrade in progress', { exact: true })).toBeVisible();
  const wait = page.getByLabel('Wait after work ends (minutes)', { exact: true });
  await expect(wait).toHaveValue('10');
  await wait.fill('25');
  await page.getByLabel('Respect system locks').uncheck();
  await waitForRefresh(page, app, 2);
  await expect(wait).toHaveValue('25');
  await expect(page.getByLabel('Respect system locks')).not.toBeChecked();
  await button(page, 'Save changes').click();
  await expect(page.getByText('Changes saved.', { exact: true })).toBeVisible();
  expect(await savedRules(page, app)).toEqual({ grace_minutes: 25, respect_system_locks: false, process: [] });
  await wait.fill('1441');
  await button(page, 'Save changes').click();
  expect((await savedRules(page, app)).grace_minutes).toBe(25);

  await control(page, app, { system_locks_supported: false });
  await expect(page.getByLabel('Respect system locks')).toHaveCount(0);
});

test('shows a change from another screen without a reload', async ({ page, app }) => {
  await openPanel(page, app);
  await control(page, app, { rules: rules([{ name: 'dockerd' }], 5), grace_remaining_secs: 240 });
  await expect(row(page, 'dockerd')).toContainText('Running');
  await expect(page.getByLabel('Wait after work ends (minutes)', { exact: true })).toHaveValue('5');
  await control(page, app, { rules: rules([{ name: 'dockerd', min_io_kbps: 50 }]) });
  await expect(page.getByText('The work ended', { exact: true })).toBeVisible();
  await expect(page.getByText('Shutdown is possible in 4 min.', { exact: true })).toBeVisible();
});

test('says that the rules changed on another screen and reloads them', async ({ page, app }) => {
  await openPanel(page, app);
  const wait = page.getByLabel('Wait after work ends (minutes)', { exact: true });
  await wait.fill('25');
  await control(page, app, { rules: rules([{ name: 'rsync' }]) });
  await button(page, 'Save changes').click();
  await expect(page.getByRole('alert')).toContainText('The rules changed on another screen');
  await expect(row(page, 'rsync')).toBeVisible();
  await expect(wait).toHaveValue('25');
  expect((await savedRules(page, app)).grace_minutes).toBe(10);
  await button(page, 'Save changes').click();
  await expect(page.getByText('Changes saved.', { exact: true })).toBeVisible();
  expect(await savedRules(page, app)).toEqual(rules([{ name: 'rsync' }], 25));

  await button(page, 'Edit rsync').click();
  const editor = page.getByRole('dialog', { name: 'Edit process', exact: true });
  await editor.getByLabel('Disk limit in KB/s', { exact: true }).waitFor({ state: 'hidden' });
  await control(page, app, { rules: rules([{ name: 'dockerd' }]) });
  await button(editor, 'Save process').click();
  await expect(editor.getByRole('alert')).toContainText('The rules changed on another screen');
  await button(editor, 'Save process').click();
  await expect(editor.getByRole('alert')).toContainText('no longer on the list');
  await button(editor, 'Cancel').click();
  await expect(row(page, 'dockerd')).toBeVisible();
  expect((await savedRules(page, app)).process).toEqual([{ name: 'dockerd' }]);
});

test('asks before a shutdown stops work', async ({ page, app }) => {
  await control(page, app, { rules: rules([{ name: 'qbittorrent', min_io_kbps: 50 }]) });
  await openPanel(page, app);
  const shutdowns = async () => (await control(page, app)).calls.map(call => call.path).filter(path => path.startsWith('/machines/turn-off'));
  await button(page, 'Shut down').click();
  // The second click of a double click must not reach the button that replaces the first one.
  await button(page.getByRole('dialog'), 'Shut down').dblclick();
  const dialog = page.getByRole('dialog', { name: 'Ubuntu is still working', exact: true });
  await expect(dialog).toContainText('Shutting down now stops this work.');
  await expect(dialog.getByRole('listitem')).toHaveText(['process qbittorrent I/O 504 KB/s']);
  await expect(button(dialog, 'Shut down anyway')).toBeEnabled();
  await expectNoOverflow(page);
  await expect(button(dialog.locator('.modal-actions'), 'Close')).toHaveCount(0);
  expect(await shutdowns()).toEqual(['/machines/turn-off']);
  await button(dialog, 'Keep it on').click();
  await expect(dialog).toBeHidden();
  await expect(button(page, 'Shut down')).toBeEnabled();

  await button(page, 'Shut down').click();
  await button(page.getByRole('dialog'), 'Shut down').click();
  await expect(button(dialog, 'Shut down anyway')).toBeEnabled();
  await control(page, app, { delay: 1 });
  await button(dialog, 'Shut down anyway').click();
  await expect(button(dialog.locator('.modal-actions'), 'Close')).toBeVisible();
  await expect(button(dialog, 'Keep it on')).toHaveCount(0);
  await expect(dialog).toBeHidden();
  expect(await shutdowns()).toEqual(['/machines/turn-off', '/machines/turn-off', '/machines/turn-off/force']);
  await expect(page.getByRole('heading', { name: 'Ubuntu is off', exact: true })).toBeVisible();
});

test('keeps the shutdown dialog open until the machine answers', async ({ page, app }) => {
  await openPanel(page, app);
  await control(page, app, { delay: 1 });
  await button(page, 'Shut down').click();
  const dialog = page.getByRole('dialog', { name: 'Shut down Ubuntu?', exact: true });
  await button(dialog, 'Shut down').click();
  await expect(button(dialog, 'Please wait...')).toBeDisabled();
  // The command is on its way, so this button cannot cancel it.
  const actions = dialog.locator('.modal-actions');
  await expect(button(actions, 'Close')).toBeVisible();
  await expect(button(actions, 'Cancel')).toHaveCount(0);
  await expect(dialog).toBeHidden();
  await expect(page.locator('.toast')).toContainText('Command sent.');
});

test('shows a refused shutdown inside the dialog', async ({ page, app }) => {
  await openPanel(page, app);
  await control(page, app, { clock_offset: 600 });
  await button(page, 'Shut down').click();
  const dialog = page.getByRole('dialog', { name: 'Shut down Ubuntu?', exact: true });
  await button(dialog, 'Shut down').click();
  await expect(dialog.getByRole('alert')).toBeVisible();
  await expect(button(dialog, 'Shut down')).toBeEnabled();
});

test('offers to wake a machine that is off', async ({ page, app }) => {
  await control(page, app, { mode: 'off' });
  await page.route('**/wake', async route => {
    await control(page, app, { mode: 'online' });
    await route.fulfill({ json: { message: 'Sent' } });
  });
  await open(page, app);
  await expect(page.getByRole('heading', { name: 'Ubuntu is off', exact: true })).toBeVisible();
  await expect(page.getByText('Its keep-awake settings are stored on Ubuntu. Wake it to see or change them.', { exact: true })).toBeVisible();
  await expectNoOverflow(page);
  await button(page.locator('.keep-awake'), 'Wake machine').click();
  await expect(page.getByRole('heading', { name: 'Processes', exact: true })).toBeVisible();
});

test('keeps unsaved text when the machine misses some refreshes', async ({ page, app }) => {
  await openPanel(page, app);
  const wait = page.getByLabel('Wait after work ends (minutes)', { exact: true });
  await wait.fill('25');
  await control(page, app, { mode: 'off' });
  await expect(page.getByRole('heading', { name: 'Ubuntu is off', exact: true })).toBeVisible();
  await control(page, app, { mode: 'online' });
  await expect(wait).toHaveValue('25');
});

test('explains an outdated client, a rejected key and a missing key', async ({ page, app }) => {
  await control(page, app, { mode: 'outdated' });
  await open(page, app);
  await expect(page.getByRole('heading', { name: 'Update Wakezilla on Ubuntu', exact: true })).toBeVisible();
  await expect(button(page, 'Add process')).toHaveCount(0);
  await expectNoOverflow(page);

  await control(page, app, { mode: 'online', key: 'A'.repeat(43) });
  await expect(page.getByRole('heading', { name: 'Ubuntu refused the key', exact: true })).toBeVisible();
  await expect(page.locator('.keep-awake')).toContainText('clock');
  await control(page, app, { key: null, clock_offset: 600 });
  // The proxy checks the key of a local machine first, so the client does not see this refresh.
  await (await page.waitForRequest(request => /\/api\/.*\/keep-awake$/.test(request.url()))).response();
  await expect(page.getByRole('heading', { name: 'Ubuntu refused the key', exact: true })).toBeVisible();
  await control(page, app, { clock_offset: 0 });
  await expect(page.getByRole('heading', { name: 'Processes', exact: true })).toBeVisible();

  await open(page, app, 1);
  await expect(page.getByRole('heading', { name: 'Set up the client first', exact: true })).toBeVisible();
  await button(page.locator('.keep-awake'), 'Set up client').click();
  await expect(page.getByRole('heading', { name: 'Machine settings', exact: true })).toBeVisible();
});

test('shows a file error and does not save over it', async ({ page, app }) => {
  const file_error = 'keep-awake.toml line 3: unknown field `min_io_kpbs`';
  await control(page, app, { file_error });
  await openPanel(page, app);
  await expect(page.getByRole('alert')).toContainText(file_error);
  await expect(button(page, 'Add process')).toBeDisabled();
  await expect(button(page, 'Save changes')).toBeDisabled();
  await expect(page.getByText('No processes yet.')).toHaveCount(0);
  await page.getByText('Keep on for...', { exact: true }).click();
  await button(page, '1 hour').click();
  await expect(row(page, 'Keep on')).toBeVisible();

  await control(page, app, { file_error: null, holds: [], rules: rules([{ name: 'rsync' }]) });
  await expect(button(page, 'Edit rsync')).toBeEnabled();
  await button(page, 'Add process').click();
  const dialog = page.getByRole('dialog', { name: 'Add process', exact: true });
  await dialog.getByLabel('Program', { exact: true }).fill('dockerd');
  await control(page, app, { file_error: 'Restart the Wakezilla client. The file changed.' });
  await button(dialog, 'Add process').click();
  await expect(dialog.getByRole('alert')).toContainText('Restart the Wakezilla client.');
  expect((await savedRules(page, app)).process).toEqual([{ name: 'rsync' }]);
});

test('fits long and odd program names', async ({ page, app }) => {
  const long = 'a-program-with-a-very-long-name-'.repeat(5);
  const odd = '<img src=x onerror=alert(1)> "q" & \\ ünï 文字';
  await control(page, app, {
    programs: [{ name: long, io_kbps: 123456789 }, { name: odd, io_kbps: 3 }],
    rules: rules([{ name: long, args_contains: long, min_io_kbps: 123456 }]),
    holds: [{ id: 7, reason: long, source: 'cli', pid: 4294967295 }],
    system_locks: [long],
  });
  await openPanel(page, app);
  await expect(row(page, long).first()).toBeVisible();
  await expectNoOverflow(page);
  await button(page, 'Add process').click();
  const dialog = page.getByRole('dialog', { name: 'Add process', exact: true });
  await expect(dialog.getByText('Showing all 2 programs.', { exact: true })).toBeVisible();
  await expectNoOverflow(page);
  await dialog.locator('.program-option').filter({ hasText: odd }).click();
  await expect(dialog.getByLabel('Program', { exact: true })).toHaveValue(odd);
  await button(dialog, 'Add process').click();
  await expect(button(page, `Edit ${odd}`)).toBeVisible();
  expect((await savedRules(page, app)).process[1]).toEqual({ name: odd, min_io_kbps: 50 });
  await button(page, 'Shut down').click();
  await button(page.getByRole('dialog'), 'Shut down').click();
  await expect(page.getByRole('dialog', { name: 'Ubuntu is still working', exact: true })).toBeVisible();
  await expectNoOverflow(page);
});

test('works with the keyboard only', async ({ page, app }) => {
  await openPanel(page, app);
  const add = button(page, 'Add process');
  await add.focus();
  await page.keyboard.press('Enter');
  const dialog = page.getByRole('dialog', { name: 'Add process', exact: true });
  await expect(dialog.getByRole('heading', { name: 'Add process', exact: true })).toBeFocused();
  await page.keyboard.press('Escape');
  await expect(dialog).toBeHidden();
  await expect(add).toBeFocused();

  await page.keyboard.press('Enter');
  await expect(dialog.locator('.program-option').first()).toBeVisible();
  for (let presses = 0; presses < 3; presses++) await page.keyboard.press('Tab');
  await expect(dialog.locator('.program-option').first()).toBeFocused();
  await page.keyboard.press('Space');
  await expect(dialog.getByLabel('Program', { exact: true })).toHaveValue('qbittorrent');
  await waitForRefresh(page, app, 2);
  await expect(dialog.locator('.program-option').first()).toBeFocused();
  await dialog.getByRole('radio', { name: /^It uses the disk/ }).focus();
  await page.keyboard.press('ArrowDown');
  await expect(dialog.getByRole('radio', { name: /^It is running/ })).toBeChecked();
  await dialog.getByLabel('Only when the command contains (optional)', { exact: true }).focus();
  await page.keyboard.press('Enter');
  await expect(dialog).toBeHidden();
  // The row is new, so the focus goes to the list and not to the top of the page.
  await expect(page.getByRole('heading', { name: 'Processes', exact: true })).toBeFocused();

  const edit = button(page, 'Edit qbittorrent');
  await edit.focus();
  await waitForRefresh(page, app, 2);
  await expect(edit).toBeFocused();
  await page.keyboard.press('Tab');
  await page.keyboard.press('Enter');
  await expect(row(page, 'qbittorrent')).toHaveCount(0);
  await expect(page.getByRole('heading', { name: 'Processes', exact: true })).toBeFocused();

  const menu = page.locator('.keep-on-menu summary');
  await menu.focus();
  await page.keyboard.press('Enter');
  await expect(button(page, '1 hour')).toBeVisible();
  await page.keyboard.press('Escape');
  await expect(button(page, '1 hour')).toBeHidden();
  await expect(menu).toBeFocused();
  await page.keyboard.press('Enter');
  await page.keyboard.press('Tab');
  await page.keyboard.press('Enter');
  await expect(row(page, 'Keep on')).toBeVisible();
  await expect(menu).toBeFocused();
});

test('opens the local page without any dashboard request', async ({ page, app }) => {
  const paths = []; page.on('request', request => paths.push(new URL(request.url()).pathname));
  await control(page, app, { rules: rules([{ name: 'rsync' }]) });
  await page.goto(app.fixture.local_url);
  await expect(page).toHaveURL(`${app.fixture.local_url}/local`);
  await expect(page.getByRole('heading', { name: 'test-host', exact: true })).toBeVisible();
  await expect(page.getByText(`Keep awake settings for this computer · ${new URL(app.fixture.local_url).host}`)).toBeVisible();
  await expect(page.locator('.global-navigation')).toHaveCount(0);
  await expect(row(page, 'rsync')).toBeVisible();
  await expectNoOverflow(page);
  await button(page, 'Add process').click();
  const dialog = page.getByRole('dialog', { name: 'Add process', exact: true });
  await expect(dialog.getByText('Running on test-host now', { exact: true })).toBeVisible();
  await dialog.getByRole('button', { name: /^dockerd/ }).click();
  await button(dialog, 'Add process').click();
  await expect(row(page, 'dockerd')).toBeVisible();
  await page.getByText('Keep on for...', { exact: true }).click();
  await button(page, '4 hours').click();
  await button(page, 'Release Keep on').click();
  await expect(row(page, 'Keep on')).toHaveCount(0);
  await page.getByRole('link', { name: 'Wakezilla home', exact: true }).click();
  await waitForRefresh(page, app, 2);
  await expect(page).toHaveURL(`${app.fixture.local_url}/local`);
  await expect(row(page, 'dockerd')).toBeVisible();
  expect(paths.filter(path => path.startsWith('/api'))).toEqual([]);
  expect((await control(page, app)).calls.every(call => call.local && !call.path.startsWith('/api'))).toBe(true);

  await openPanel(page, app);
  await expect(row(page, 'dockerd')).toBeVisible();
});
