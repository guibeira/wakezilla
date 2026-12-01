const { test, expect } = require('./fixtures');

test.use({ scenario: 'activity' });

test('filters visits and maintains responsive tab layouts', async ({
  page,
  app,
}) => {
  const { base, fixture } = app;
  const width = page.viewportSize().width;
  page.setDefaultTimeout(12000);
  page.setDefaultNavigationTimeout(15000);
  const check = (value, message) => expect(value, message).toBeTruthy();
  const errors = [];
  const onError = (error) => errors.push(error.message);
  page.on('pageerror', onError);
  const nav = async (label) => {
    if (!(await page.locator('.global-navigation').isVisible()))
      await page
        .getByRole('button', { name: 'Open navigation', exact: true })
        .click();
    await page
      .locator('.global-navigation')
      .getByRole('button', { name: label, exact: true })
      .click();
  };
  const count = async (expected) => {
    await page.waitForFunction(
      (expected) =>
        document.querySelector('.activity-summary strong')?.textContent ===
        String(expected),
      expected,
    );
  };
  const picker = page.locator('.activity-service-picker');
  const chooseServices = async (services) => {
    if ((await picker.getAttribute('open')) === null)
      await page.locator('#activity-service').click();
    await picker
      .getByRole('button', { name: 'All services', exact: true })
      .click();
    for (const service of services)
      await picker
        .getByRole('checkbox', {
          name: `${service.name} · ${service.local_port}`,
          exact: true,
        })
        .check();
    await picker.getByRole('button', { name: 'Done', exact: true }).click();
  };
  const layout = async () => {
    const sizes = await page.evaluate(() => {
      const tabs = document
        .querySelector('.machine-page-tabs')
        ?.getBoundingClientRect()
        .toJSON();
      const panel = document
        .querySelector(
          '.machine-activity,.machine-settings,.machine-dashboard > .service-catalog',
        )
        ?.getBoundingClientRect()
        .toJSON();
      const list = document.querySelector('.machine-dashboard .service-scroll');
      return {
        width: innerWidth,
        body: document.documentElement.scrollWidth,
        panes: Array.from(
          document.querySelectorAll(
            '.machine-activity,.machine-settings,.recent-visits .table-scroll',
          ),
        ).map((e) => ({ h: e.clientHeight, scroll: e.scrollHeight })),
        footer: document.querySelector('.footer')?.getBoundingClientRect().top,
        content: document
          .querySelector('.machine-dashboard')
          ?.getBoundingClientRect().bottom,
        tabs,
        panel,
        list: list
          ? {
              height: list.clientHeight,
              scrollHeight: list.scrollHeight,
              overflow: getComputedStyle(list).overflowY,
            }
          : null,
      };
    });
    check(sizes.body <= sizes.width, `Page overflow: ${JSON.stringify(sizes)}`);
    check(
      sizes.panes.every((p) => p.scroll <= p.h + 1),
      `Nested vertical scrolling: ${JSON.stringify(sizes)}`,
    );
    check(
      !sizes.panel ||
        (Math.abs(sizes.panel.width - sizes.tabs.width) < 1 &&
          Math.abs(sizes.panel.x - sizes.tabs.x) < 1),
      `Tab content width differs: ${JSON.stringify(sizes)}`,
    );
    check(
      !sizes.list ||
        (sizes.list.overflow === 'visible' &&
          sizes.list.scrollHeight <= sizes.list.height + 1),
      `Service list clips the page: ${JSON.stringify(sizes)}`,
    );
    check(
      !sizes.content || sizes.footer >= sizes.content - 1,
      'Footer overlaps machine content',
    );
  };
  try {
    await page.setViewportSize({ width, height: width >= 1440 ? 1000 : 844 });
    await page.goto(base);
    await page.locator('.service-card').nth(2).waitFor();
    check(
      (await page.getByText('My space', { exact: true }).count()) === 0,
      'Removed header label returned',
    );
    check(
      (await page.locator('.sidebar-machines').count()) === 0,
      'Removed sidebar machine list returned',
    );
    check(
      (await page.locator('.service-source').count()) === 3,
      'Global cards lost their machine links',
    );

    await nav('All machines');
    await page
      .locator('.machine-grid')
      .getByRole('button', { name: 'Open Activity test machine', exact: true })
      .click();
    check(
      (await page.locator('.service-source').count()) === 0,
      'Machine cards repeat their source machine',
    );

    await page.getByRole('link', { name: 'Activity', exact: true }).click();
    await page.locator('.recent-visits tbody tr').nth(5).waitFor();
    await count(6);
    await layout();
    check(
      (await page.locator('#activity-period').inputValue()) === '7',
      'Default period is not 7 days',
    );
    const ips = await page.locator('.visit-source-ip').allTextContents();
    check(
      ips.includes('192.0.2.10') &&
        ips.includes('2001:db8::1') &&
        ips.includes('Not recorded'),
      'Source IPs or legacy records are missing',
    );
    check(
      (await page
        .getByRole('button', { name: 'Back to machine', exact: true })
        .count()) === 0,
      'Redundant back button returned',
    );

    await page.locator('#activity-period').selectOption('today');
    const todayCount = await page.evaluate((anchor) => {
      const start = new Date();
      start.setHours(0, 0, 0, 0);
      return [
        anchor - 7200000,
        anchor - 3600000,
        anchor - 3600000 + 59999,
        anchor - 3600000,
        anchor - 1800000,
        anchor,
      ].filter((t) => t >= start.getTime()).length;
    }, fixture.activity_anchor);
    await count(todayCount);
    await page.locator('#activity-period').selectOption('7');
    await count(6);

    const bar = page.locator('.history-bar[tabindex="0"]').first();
    await bar.hover();
    check(
      (await bar.getAttribute('data-tooltip')).includes('accesses'),
      'Chart tooltip does not show access counts',
    );
    check(
      await bar.evaluate((e) => getComputedStyle(e, '::after').opacity === '1'),
      'Chart hover tooltip is not visible',
    );
    check(
      await bar.evaluate(
        (e) =>
          getComputedStyle(e, '::after').content ===
          JSON.stringify(e.getAttribute('data-tooltip')),
      ),
      'Tooltip text does not match the service and count',
    );
    await page.mouse.move(0, 0);
    await page.locator('.history-chart-scroll').focus();
    await page.keyboard.press('Tab');
    check(
      await bar.evaluate((e) => e === document.activeElement),
      'Keyboard navigation did not reach the first access bar',
    );
    check(
      await bar.evaluate((e) => getComputedStyle(e, '::after').opacity === '1'),
      'Chart keyboard tooltip is not visible',
    );
    await page
      .getByRole('checkbox', { name: 'Stack services', exact: true })
      .uncheck();
    const groupedBar = page.locator('.history-bar[tabindex="0"]').first();
    await groupedBar.hover();
    check(
      await groupedBar.evaluate(
        (e) => getComputedStyle(e, '::after').opacity === '1',
      ),
      'Grouped chart hover tooltip is not visible',
    );

    const services = fixture.machines[0].port_forwards;
    await page.locator('#activity-service').focus();
    await page.keyboard.press('Enter');
    const search = picker.getByRole('searchbox', {
      name: 'Search services',
      exact: true,
    });
    await page.waitForFunction(
      () =>
        document.activeElement?.getAttribute('aria-label') ===
        'Search services',
    );
    await search.fill('GRAF');
    check(
      (await picker.getByRole('checkbox').count()) === 1,
      'Name search did not filter options',
    );
    await page.keyboard.press('Tab');
    await page.keyboard.press('Space');
    await count(3);
    check(
      await picker
        .getByRole('checkbox', {
          name: `Grafana · ${services[1].local_port}`,
          exact: true,
        })
        .isChecked(),
      'Keyboard selection failed',
    );
    await search.fill(String(services[0].local_port));
    check(
      (await picker.getByRole('checkbox').count()) === 1,
      'Port search did not filter options',
    );
    await picker
      .getByRole('checkbox', {
        name: `Plex · ${services[0].local_port}`,
        exact: true,
      })
      .check();
    await count(6);
    check(
      (await page.locator('#activity-service').innerText()) ===
        '2 services selected',
      'Multiple selections are not visible',
    );
    check(
      (
        await page.locator('.history-service-legend > span').allTextContents()
      ).join(',') === 'Plex,Grafana',
      'Selected services do not match the chart',
    );
    await search.fill('does-not-exist');
    await picker.getByText('No matching services.', { exact: true }).waitFor();
    await count(6);
    await page.keyboard.press('Escape');
    check(
      (await picker.getAttribute('open')) === null,
      'Escape did not close the picker',
    );
    check(
      await page
        .locator('#activity-service')
        .evaluate((e) => e === document.activeElement),
      'Escape did not restore trigger focus',
    );
    const menuToggle = page.getByRole('button', { name: 'Open navigation', exact: true });
    if (await menuToggle.isVisible()) {
      await menuToggle.click();
      await expect(menuToggle).toHaveAttribute('aria-expanded', 'true');
      await page.locator('#activity-service').press('Escape');
      await expect(menuToggle).toHaveAttribute('aria-expanded', 'false');
    }
    await page.locator('#activity-service').click();
    await page.waitForFunction(
      () =>
        document.querySelector('[aria-label="Search services"]')?.value === '',
    );
    check(
      (await picker.getByRole('checkbox', { checked: true }).count()) === 2,
      'Searching lost hidden selections',
    );
    await page
      .getByRole('heading', { name: 'Machine activity', exact: true })
      .click();
    check(
      (await picker.getAttribute('open')) === null,
      'Outside click did not close the picker',
    );

    await chooseServices([services[1]]);
    await count(3);
    check(
      (await page.locator('.recent-visits tbody tr').count()) === 3,
      'Service selection did not filter recent visits',
    );
    check(
      (await page.locator('.visit-source-ip').allTextContents()).every(
        (ip) => ip === '2001:db8::1',
      ),
      'IP metadata does not match the selected service',
    );
    check(
      (await page.locator('.history-service-legend').innerText()) === 'Grafana',
      'Graph legend does not match the selected service',
    );

    await page.locator('#activity-period').selectOption('custom');
    const minute = await page.evaluate((ms) => {
      const d = new Date(ms),
        pad = (n) => String(n).padStart(2, '0');
      return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(d.getHours())}:${pad(d.getMinutes())}`;
    }, fixture.activity_anchor - 3_600_000);
    await page.locator('#activity-from').fill(minute);
    await page.locator('#activity-to').fill(minute);
    await count(1);
    await chooseServices([services[0], services[1]]);
    await count(3);
    check(
      (await page.locator('.recent-visits tbody tr').count()) === 3,
      'Custom minute did not include its final second',
    );
    await chooseServices([services[0]]);
    await count(2);
    await page
      .getByRole('button', { name: 'Refresh history', exact: true })
      .click();
    await count(2);
    check(
      (await page.locator('#activity-service').innerText()) ===
        `Plex · ${services[0].local_port}`,
      'Refresh reset the service filter',
    );
    await page.locator('#activity-to').fill('2000-01-01T00:00');
    await page
      .getByRole('alert')
      .filter({ hasText: 'The start date and time must not be after the end.' })
      .waitFor();
    await count(0);
    await page
      .getByRole('button', { name: 'Reset filters', exact: true })
      .click();
    await count(6);
    check(
      (await page.locator('#activity-service').innerText()) === 'All services',
      'Reset did not clear service selections',
    );
    await page.locator('#activity-period').selectOption('30');
    await count(7);
    await page.locator('#activity-period').selectOption('0');
    await count(8);
    await page.getByRole('button', { name: 'Hour', exact: true }).click();
    await count(8);
    await layout();
    await page.getByRole('button', { name: 'Week', exact: true }).click();
    await count(8);
    await layout();

    for (const tab of [
      'Settings',
      'Services',
      'Activity',
      'Settings',
      'Activity',
    ]) {
      await page.getByRole('link', { name: tab, exact: true }).click();
      if (tab === 'Settings') await page.locator('#machine-form').waitFor();
      if (tab === 'Activity')
        await page.locator('.recent-visits tbody tr').nth(5).waitFor();
      await layout();
    }

    if (width === 320) {
      const host = new URL(base).hostname;
      const response = await page.request.get(
        `http://${host}:${services[0].local_port}/`,
      );
      check(response.ok(), 'Real forwarding failed');
      await page
        .getByRole('button', { name: 'Refresh history', exact: true })
        .click();
      await page.waitForFunction(() =>
        Array.from(document.querySelectorAll('.visit-source-ip')).some(
          (e) => e.textContent === '127.0.0.1',
        ),
      );
    }
    check(errors.length === 0, `Browser exceptions: ${errors.join('; ')}`);
  } finally {
    page.off('pageerror', onError);
  }
});
