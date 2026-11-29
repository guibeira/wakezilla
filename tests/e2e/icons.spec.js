const { test, expect } = require('./fixtures');

test.use({ scenario: 'services' });

const image = (color = '#19ac82') => ({
  name: `service-${color.slice(1)}.svg`,
  mimeType: 'image/svg+xml',
  buffer: Buffer.from(`<svg xmlns="http://www.w3.org/2000/svg" width="800" height="400"><rect width="800" height="400" fill="${color}"/><circle cx="400" cy="200" r="100" fill="white"/></svg>`),
});

async function navigate(page, name) {
  if (!(await page.locator('.global-navigation').isVisible())) {
    await page.getByRole('button', { name: 'Open navigation', exact: true }).click();
  }
  await page.locator('.global-navigation').getByRole('button', { name, exact: true }).click();
}

async function openMachine(page, app) {
  await page.goto(app.base);
  await expect(page.getByRole('heading', { name: 'All services', exact: true })).toBeVisible();
  await navigate(page, 'All machines');
  await page.getByRole('button', { name: `Open ${app.fixture.machines[0].name}`, exact: true }).click();
}

async function prepareIcon(page, file = image()) {
  const chooser = page.waitForEvent('filechooser');
  await page.getByRole('button', { name: 'Upload icon', exact: true }).click();
  await (await chooser).setFiles(file);
  await expect(page.locator('.service-icon-filename')).toHaveText(file.name);
  const preview = page.getByRole('img', { name: 'Service icon preview', exact: true }).locator('img');
  await expect(preview).toHaveAttribute('src', /^data:image\/png;base64,/);
  await expect(preview).toHaveJSProperty('naturalWidth', 256);
  await expect(preview).toHaveJSProperty('naturalHeight', 128);
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBeTruthy();
  expect(await page.locator('dialog[open]').evaluate(dialog => dialog.scrollWidth <= dialog.clientWidth + 1)).toBeTruthy();
}

test('creates, replaces and resets custom icons in both service catalogs', async ({ page, app }, testInfo) => {
  const errors = [];
  page.on('pageerror', error => errors.push(error.message));
  let uploads = 0;
  page.on('request', request => {
    if (new URL(request.url()).pathname === '/api/service-icons' && request.method() === 'POST') uploads++;
  });
  await openMachine(page, app);
  await page.getByRole('button', { name: 'Add service', exact: true }).click();
  await page.locator('#service-name').fill('Custom shell');
  await page.locator('#service-local-port').fill(String(app.fixture.local_ports[0]));
  await page.locator('#service-target-port').fill('22');
  await page.locator('#service-protocol').selectOption('tcp');
  await prepareIcon(page);
  await page.screenshot({ path: testInfo.outputPath('icon-preview.png'), animations: 'disabled' });
  expect(uploads).toBe(0);
  await page.getByRole('button', { name: 'Save service', exact: true }).click();
  const card = page.locator('.service-card').filter({ has: page.getByRole('heading', { name: 'Custom shell', exact: true }) });
  const savedIcon = card.locator('.service-favicon');
  await expect(savedIcon).toHaveAttribute('src', /^\/api\/service-icons\/custom-[0-9a-f]{64}$/);
  const firstUrl = await savedIcon.getAttribute('src');
  const response = await page.request.get(app.base + firstUrl);
  expect(response.ok()).toBeTruthy();
  expect(response.headers()['content-type']).toBe('image/png');
  expect((await response.body()).length).toBeLessThan(512 * 1024);
  expect(uploads).toBe(1);

  await navigate(page, 'All services');
  await expect(savedIcon).toHaveAttribute('src', firstUrl);
  await card.getByRole('button', { name: 'Edit Custom shell', exact: true }).click();
  await expect(page.locator('.service-icon-preview img')).toHaveAttribute('src', firstUrl);
  await prepareIcon(page, image('#3754cc'));
  await page.getByRole('button', { name: 'Save service', exact: true }).click();
  await expect(savedIcon).not.toHaveAttribute('src', firstUrl);
  const secondUrl = await savedIcon.getAttribute('src');
  expect(uploads).toBe(2);
  await page.reload();
  await expect(savedIcon).toHaveAttribute('src', secondUrl);

  await card.getByRole('button', { name: 'Edit Custom shell', exact: true }).click();
  await page.locator('#service-description').fill('An icon with my service details.');
  await page.locator('#service-target-port').fill('2222');
  await page.getByRole('button', { name: 'Save service', exact: true }).click();
  await expect(card.getByText('An icon with my service details.', { exact: true })).toBeVisible();
  await expect(savedIcon).toHaveAttribute('src', secondUrl);
  expect(uploads).toBe(2);

  await card.getByRole('button', { name: 'Edit Custom shell', exact: true }).click();
  await page.locator('#service-target-port').fill('22');
  await page.getByRole('button', { name: 'Use automatic icon', exact: true }).click();
  await expect(page.locator('.service-icon-preview img')).toHaveAttribute('src', '/images/services/ssh.svg');
  await page.getByRole('button', { name: 'Save service', exact: true }).click();
  await expect(savedIcon).toHaveAttribute('src', '/images/services/ssh.svg');
  await page.reload();
  await expect(savedIcon).toHaveAttribute('src', '/images/services/ssh.svg');
  expect(uploads).toBe(2);
  expect(errors).toEqual([]);
});

test('keeps icon drafts after upload failures and discards cancelled changes', async ({ page, app }) => {
  const errors = [];
  page.on('pageerror', error => errors.push(error.message));
  await openMachine(page, app);
  await page.locator('#theme-toggle').click();
  const card = page.locator('.service-card').filter({ has: page.getByRole('heading', { name: 'Plex', exact: true }) });
  await card.getByRole('button', { name: 'Edit Plex', exact: true }).click();
  await page.locator('#service-icon-upload').setInputFiles({ name: 'broken.png', mimeType: 'image/png', buffer: Buffer.from('not an image') });
  await expect(page.getByRole('alert')).toHaveText('Choose a valid image.');
  await page.locator('#service-icon-upload').setInputFiles({ name: 'large.png', mimeType: 'image/png', buffer: Buffer.alloc(2 * 1024 * 1024 + 1) });
  await expect(page.getByRole('alert')).toHaveText('Choose an image up to 2 MB.');
  await prepareIcon(page);
  await page.route('**/api/service-icons', route => route.fulfill({ status: 500, json: { error: 'Test upload failure' } }));
  await page.getByRole('button', { name: 'Save service', exact: true }).click();
  await expect(page.getByRole('alert')).toHaveText('Test upload failure');
  await expect(page.locator('#service-name')).toHaveValue('Plex');
  await expect(page.locator('.service-icon-filename')).toHaveText(image().name);
  await page.unroute('**/api/service-icons');
  await page.getByRole('button', { name: 'Save service', exact: true }).click();
  const icon = card.locator('.service-favicon');
  await expect(icon).toHaveAttribute('src', /^\/api\/service-icons\/custom-/);
  const savedUrl = await icon.getAttribute('src');
  await card.getByRole('button', { name: 'Edit Plex', exact: true }).click();
  await prepareIcon(page, image('#3754cc'));
  await page.getByRole('button', { name: 'Cancel', exact: true }).click();
  await expect(icon).toHaveAttribute('src', savedUrl);
  await card.getByRole('button', { name: 'Edit Plex', exact: true }).click();
  await expect(page.locator('.service-icon-preview img')).toHaveAttribute('src', savedUrl);
  await page.getByRole('button', { name: 'Use automatic icon', exact: true }).click();
  await page.getByRole('button', { name: 'Cancel', exact: true }).click();
  await page.reload();
  await expect(icon).toHaveAttribute('src', savedUrl);
  await card.getByRole('button', { name: 'Edit Plex', exact: true }).click();
  await prepareIcon(page, image('#de7621'));
  let releaseUpload, uploadStarted;
  const released = new Promise(resolve => { releaseUpload = resolve; });
  const started = new Promise(resolve => { uploadStarted = resolve; });
  await page.route('**/api/service-icons', async route => {
    uploadStarted();
    await released;
    await route.continue();
  });
  await page.getByRole('button', { name: 'Save service', exact: true }).click();
  await started;
  await page.keyboard.press('Escape');
  await expect(page.locator('dialog')).not.toBeVisible();
  await card.getByRole('button', { name: 'Edit Plex', exact: true }).click();
  await page.locator('#service-name').fill('Unsaved editor draft');
  releaseUpload();
  await expect(icon).not.toHaveAttribute('src', savedUrl);
  await expect(page.locator('dialog')).toBeVisible();
  await expect(page.locator('#service-name')).toHaveValue('Unsaved editor draft');
  await page.getByRole('button', { name: 'Cancel', exact: true }).click();
  expect(errors).toEqual([]);
});
