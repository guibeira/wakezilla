const { test, expect } = require('./fixtures');

test.use({ scenario: 'services' });

test('scans, imports and forwards real HTTP, HTTPS and TCP services', async ({ page, app }) => {
  // The slow fixture stays blocked until cancellation. Its HTTP timeout exceeds
  // this test deadline, so navigation cannot race a fixed response delay.
  test.setTimeout(55_000);
  const { base, fixture } = app;
  const width = page.viewportSize().width;
  page.setDefaultTimeout(15000);page.setDefaultNavigationTimeout(15000);
  const check = (value, message) => expect(value, message).toBeTruthy();
  const errors = [];
  const pageError = error => errors.push(error.message);
  page.on('pageerror', pageError);
  const index = width === 1440 ? 0 : width === 390 ? 1 : 2;
  const suffix = Math.floor(Date.now() % 0x100000000).toString(16).padStart(8, '0');
  const mac = `02:be:${suffix.match(/../g).join(':')}`;
  const name = `Test NAS ${width}`;
  const metadata = {
    name, mac, ip: '127.0.0.1', machine_type: 'nas', description: 'Disposable browser integration fixture',
    turn_off_port: fixture.empty_port, can_be_turned_off: false, inactivity_period: 0,
    port_forwards: [{name:'Plex', local_port:fixture.local_ports[35+index], target_port:fixture.ports.plex, protocol:'http'}],
  };
  const localPorts = fixture.local_ports.slice(5 + index*5, 10 + index*5);
  const machineURL = `${base}/api/machines/${encodeURIComponent(mac)}`;
  const noOverflow = async () => {
    const sizes = await page.evaluate(() => ({
      viewport:innerWidth, body:document.documentElement.scrollWidth,
      dialog:document.querySelector('dialog[open]')?.clientWidth,
      dialogScroll:document.querySelector('dialog[open]')?.scrollWidth,
    }));
    check(sizes.body <= sizes.viewport, `Page overflow: ${JSON.stringify(sizes)}`);
    if (sizes.dialog) check(sizes.dialogScroll <= sizes.dialog+1, `Dialog overflow: ${JSON.stringify(sizes)}`);
    const clippedPorts = await page.locator('.result-port input').evaluateAll(inputs => {
      const context = document.createElement('canvas').getContext('2d');
      return inputs.filter(input => {
        const style = getComputedStyle(input);
        context.font = style.font;
        const available = input.getBoundingClientRect().width-parseFloat(style.borderLeftWidth)-parseFloat(style.borderRightWidth)-parseFloat(style.paddingLeft)-parseFloat(style.paddingRight)-16;
        return context.measureText('65535').width > available;
      }).map(input => ({value:input.value,width:input.clientWidth}));
    });
    check(clippedPorts.length===0, `Five-digit local ports are clipped: ${JSON.stringify(clippedPorts)}`);
  };
  const openServices = async () => {
    await page.locator('.main-content').waitFor();
    if(!(await page.locator('.global-navigation').isVisible()))await page.getByRole('button',{name:'Open navigation',exact:true}).click();
    await page.locator('.global-navigation').getByRole('button',{name:'All machines',exact:true}).click();
    await page.locator('.machine-grid').getByRole('button',{name:`Open ${name}`,exact:true}).click();
    await page.getByRole('link',{name:'Services',exact:true}).click();
  };
  const begin = async (ports, insecure = false) => {
    await page.getByRole('radio',{name:/Custom ports/}).check();
    await page.locator('#discovery-ports').fill(ports.join(','));
    await page.getByRole('checkbox',{name:/Allow unverified local certificates/}).setChecked(insecure);
    const response = page.waitForResponse(r => r.url().endsWith('/service-scans') && r.request().method()==='POST');
    await page.getByRole('button',{name:'Start scan',exact:true}).click();
    const started = await response;
    check(started.status()===202, `Cannot start scan: ${await started.text()}`);
    return started.json();
  };
  try {
    const created = await page.request.post(`${base}/api/machines`, {data:metadata});
    check(created.status()===201, `Cannot create fixture client: ${await created.text()}`);
    await page.setViewportSize({width,height:width===1440?1000:844});
    await page.goto(base);
    await openServices();
    await page.getByRole('button',{name:'Find services',exact:true}).waitFor();
    check(await page.getByRole('button',{name:'Find services',exact:true}).count()===1,'Duplicate search action');
    check(!(await page.locator('.service-catalog').innerText()).includes('More services here'),'Redundant introduction returned');
    const theme = width===1440?'dark':'light';
    if(await page.locator('html').getAttribute('data-theme')!==theme) await page.locator('#theme-toggle').click();
    await noOverflow();
    await page.getByRole('button',{name:'Find services',exact:true}).click();
    check(await page.getByRole('radio').count()===2,'Only all/custom ports should be offered');
    check(await page.getByRole('radio',{name:/All ports/}).isChecked(),'All ports must be the default');
    await page.getByRole('radio',{name:/Custom ports/}).check();
    await page.locator('#discovery-ports').fill('80,65536');
    await page.getByRole('button',{name:'Start scan',exact:true}).click();
    await page.getByRole('alert').filter({hasText:'Enter ports from 1 to 65535'}).waitFor();
    if(width===1440) {
      const job = await begin([fixture.ports.grafana,fixture.ports.slow]);
      await page.locator('.discovery-live').getByText('Grafana',{exact:true}).waitFor();
      await noOverflow();
      await page.locator('.global-navigation').getByRole('button',{name:'All machines',exact:true}).click();
      await openServices();
      await page.getByRole('button',{name:'Find services',exact:true}).click();
      await page.getByRole('button',{name:'Stop scan',exact:true}).click();
      await page.locator('.discovery-result-summary').getByText('Scan stopped',{exact:true}).waitFor();
      const partial = await (await page.request.get(`${base}/api/service-scans/${job.id}`)).json();
      check(partial.state==='cancelled' && partial.results.length===1 && partial.checked_ports<partial.total_ports,'Cancellation lost partial results');
      await page.getByRole('button',{name:'New scan',exact:true}).click();
    }
    const allPorts = ['grafana','jellyfin','home_assistant','portainer','unknown','plex'].map(key=>fixture.ports[key]);
    const job = await begin(allPorts,true);
    await page.locator('.discovery-results tbody tr').nth(5).waitFor();
    check(await page.locator('.discovery-results tbody tr').count()===6,'Expected six HTTP responses');
    await page.waitForFunction(()=>Array.from(document.querySelectorAll('.result-name .service-favicon')).length===6&&Array.from(document.querySelectorAll('.result-name .service-favicon')).every(img=>img.complete&&img.naturalWidth>0));
    check(await page.locator('.result-select input:checked').count()===4,'Only identified, unconfigured services should be preselected');
    const existing = page.locator('.discovery-results tr.configured');
    check(await existing.count()===1,'Existing service is not identified');
    check(await existing.locator('input[type=checkbox]').isDisabled(),'Existing service must not be imported twice');
    await noOverflow();
    const detailButton = page.getByRole('button', {
      name: `Details for port ${fixture.ports.unknown}`,
      exact: true,
    });
    const description = page.getByLabel('Description (optional)');
    const detectedDescription = 'Internal dashboard service description.';
    const manualDescription = 'My notes about this dashboard.';
    const serviceName = `Internal dashboard ${width}`;

    await detailButton.click();
    await expect(description).toHaveValue(detectedDescription);
    await description.fill('Discard this description');
    await page.locator('#discovery-service-name').fill('Discard this name');
    await page.locator('#discovery-detail-local-port').fill('12345');
    await page.keyboard.press('Escape');
    await expect(detailButton).toBeFocused();
    await detailButton.click();
    await expect(page.locator('#discovery-service-name')).toHaveValue('Internal dashboard');
    await expect(page.locator('#discovery-detail-local-port')).not.toHaveValue('12345');
    await expect(description).toHaveValue(detectedDescription);
    await description.fill('Discard with Back');
    await page.locator('#discovery-service-name').fill('Discard with Back');
    await page.getByRole('button',{name:'Back',exact:true}).click();
    await expect(detailButton).toBeFocused();
    await detailButton.click();
    await expect(page.locator('#discovery-service-name')).toHaveValue('Internal dashboard');
    await expect(description).toHaveValue(detectedDescription);
    await description.fill(manualDescription);
    await page.locator('#discovery-service-name').fill(serviceName);
    await noOverflow();
    await page.getByRole('button', { name: 'Apply changes', exact: true }).click();
    await page.locator('.discovery-details-dialog').waitFor({ state: 'detached' });

    const resultRow = page.locator('.discovery-results tr').filter({ has: detailButton });
    const resultDescription = resultRow.locator('.service-description');
    await expect(resultDescription).toHaveText(manualDescription);
    await expect(resultDescription).toHaveAttribute('title', manualDescription);
    check(await page.locator('.result-select input:checked').count()===5,'Manual naming did not select the service');
    const fields = page.locator('.discovery-results tr:not(.configured) .result-port input');
    for(let i=0;i<5;i++)await fields.nth(i).fill(String(localPorts[i]));
    if(width===1440) {
      await fields.first().fill(String(fixture.ports.grafana));
      const failed = page.waitForResponse(r=>r.url().endsWith('/import'));
      await page.getByRole('button',{name:'Add 5 services',exact:true}).click();
      check((await failed).status()===409,'Occupied local port was accepted');
      const unchanged = await (await page.request.get(machineURL)).json();
      check(unchanged.port_forwards.length===1,'A failed batch changed the client');
      await fields.first().fill(String(localPorts[0]));
    }
    const imported = page.waitForResponse(r=>r.url().endsWith('/import'));
    await page.getByRole('button',{name:'Add 5 services',exact:true}).click();
    const importResponse = await imported;
    check(importResponse.ok(), `Import failed: ${await importResponse.text()}`);
    const saved = await importResponse.json();
    await page.locator('.discovery-success').waitFor();
    await page.waitForFunction(()=>Array.from(document.querySelectorAll('.service-card .service-favicon')).length===6&&Array.from(document.querySelectorAll('.service-card .service-favicon')).every(img=>img.complete&&img.naturalWidth>0));
    check(saved.added===5 && saved.machine.port_forwards.length===6,'The selected services were not appended');
    const dashboard = saved.machine.port_forwards.find(
      service => service.target_port === fixture.ports.unknown
    );
    expect(dashboard).toMatchObject({
      name: serviceName,
      name_source: 'manual',
      description: manualDescription,
      description_source: 'manual',
    });
    const dashboardCard = page.locator('.service-card').filter({
      has: page.getByRole('heading', { name: serviceName, exact: true }),
    });
    const cardDescription = dashboardCard.locator('.service-description');
    await expect(cardDescription).toHaveText(manualDescription);
    const portainer = saved.machine.port_forwards.find(p=>p.service_kind==='portainer');
    check(portainer?.protocol==='https','HTTPS protocol was lost');
    await noOverflow();
    const grafana = page.locator('.service-card').filter({has:page.getByRole('heading',{name:'Grafana',exact:true})});
    const popupEvent = page.waitForEvent('popup');
    await grafana.locator('.via-wakezilla').click();
    const popup = await popupEvent;
    await popup.getByRole('heading',{name:'Grafana local fixture',exact:true}).waitFor();
    const forwarded = popup.url();
    await popup.close();
    const hostname = await page.evaluate(()=>location.hostname);
    const tls = await page.request.get(`https://${hostname}:${portainer.local_port}/`,{ignoreHTTPSErrors:true});
    check((await tls.text()).includes('Portainer local fixture'),'HTTPS TCP forwarding failed');
    const history = await (await page.request.get(`${machineURL}/access-history`)).json();
    check(history.services.some(s=>s.timestamps.length>0),'Forwarded access was not recorded');
    const refreshed = await (await page.request.get(`${base}/api/service-scans/${job.id}`)).json();
    check(refreshed.results.every(r=>r.already_configured),'Imported results are not marked as configured');
    await page.reload();
    await openServices();
    await page.getByRole('button',{name:'Find services',exact:true}).waitFor();
    check(await page.locator('.service-card').count()===6,'Saved services were lost on reload');
    await expect(cardDescription).toHaveText(manualDescription);
    if(width===1440) {
      await page.getByRole('button',{name:'Find services',exact:true}).click();
      await begin([fixture.empty_port]);
      await page.getByRole('heading',{name:'No open TCP ports found.',exact:true}).waitFor();
      await noOverflow();
    }
    check(errors.length===0, `Browser exceptions: ${errors.join('; ')}`);
  } finally {
    page.off('pageerror',pageError);
    await page.request.delete(`${base}/api/machines/delete`,{data:{mac}});
  }
});
