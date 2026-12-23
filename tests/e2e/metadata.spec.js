const { test, expect } = require('./fixtures');

test.use({ scenario: 'services' });

test('edits descriptions and uses downloaded favicons and SSH icons', async ({ page, app }) => {
  const { base, fixture } = app;
  const width = page.viewportSize().width;
  page.setDefaultTimeout(15000);
  page.setDefaultNavigationTimeout(15000);
  const check = (value, message) => expect(value, message).toBeTruthy();
  const index = width === 1440 ? 0 : width === 390 ? 1 : 2;
  const suffix = Math.floor(Date.now()%0x100000000).toString(16).padStart(8,'0');
  const mac = `02:dd:${suffix.match(/../g).join(':')}`;
  const name = `Metadata ${width}`;
  const machineURL = `${base}/api/machines/${mac}`;
  const errors = [];
  const onError = error => errors.push(error.message);
  const description = fixture.long_description || 'Metrics & logs for your home.';
  const notes = `My service notes ${width}. ${description}`;
  page.on('pageerror', onError);
  const openMachine = async () => {
    if (!(await page.locator('.global-navigation').isVisible())) await page.getByRole('button',{name:'Open navigation',exact:true}).click();
    await page.locator('.global-navigation').getByRole('button',{name:'All machines',exact:true}).click();
    await page.locator('.machine-grid').getByRole('button',{name:`Open ${name}`,exact:true}).click();
  };
  const scan = async () => {
    await page.getByRole('radio',{name:/Custom ports/}).check();
    await page.locator('#discovery-ports').fill(['metadata','ollama','tcp'].map(k=>fixture.ports[k]).join(','));
    await page.getByRole('button',{name:'Start scan',exact:true}).click();
    await page.locator('.discovery-results tbody tr').nth(2).waitFor();
  };
  const noOverflow = async () => {
    check(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth),'Page overflows');
    check(await page.locator('dialog[open]').evaluateAll(items=>items.every(d=>d.scrollWidth<=d.clientWidth+1)),'Editor overflows');
  };
  try {
    const created = await page.request.post(`${base}/api/machines`,{data:{name,mac,ip:'127.0.0.1',machine_type:'server',description:null,turn_off_port:fixture.empty_port,can_be_turned_off:false,inactivity_period:0,port_forwards:[]}});
    check(created.status()===201,'Could not create metadata fixture');
    await page.setViewportSize({width,height:width===1440?1000:844});
    await page.goto(base);
    await page.locator('.main-content').waitFor();
    await openMachine();
    await page.getByRole('button',{name:'Find services',exact:true}).click();
    check(await page.getByRole('radio').count()===2,'Only all/custom ports should be offered');
    check(await page.getByRole('radio',{name:/All ports/}).isChecked(),'All ports must be the default');
    await scan();
    const metadataRow = page.locator('.discovery-results tbody tr').filter({has:page.getByRole('button',{name:`Details for port ${fixture.ports.metadata}`,exact:true})});
    const preview=metadataRow.locator('.service-description');
    await preview.hover();
    check(await preview.textContent()===description && await preview.getAttribute('title')===description,'Scan description or complete tooltip was lost');
    if(fixture.long_description)check(await preview.evaluate(e=>e.scrollWidth>e.clientWidth && getComputedStyle(e).textOverflow==='ellipsis'),'Scan description was not truncated');
    check(!(await metadataRow.innerText()).includes('Page title'),'Description was replaced with name provenance');
    const webLink=metadataRow.locator('.result-address a');
    check((await webLink.getAttribute('href')).endsWith(`:${fixture.ports.metadata}/`),'HTTP address is not a link to the scanned service');
    check(await webLink.getAttribute('target')==='_blank','HTTP scan link must open another tab');
    const popupEvent=page.waitForEvent('popup');await webLink.click();const popup=await popupEvent;
    await popup.getByRole('heading',{name:'Grafana local fixture',exact:true}).waitFor();await popup.close();
    const tcpRow = page.locator('.discovery-results tbody tr').filter({has:page.getByRole('button',{name:`Details for port ${fixture.ports.tcp}`,exact:true})});
    check((await tcpRow.innerText()).includes('TCP open'),'Non-HTTP port was lost or reported as HTTP');
    check(await tcpRow.locator('.result-address a').count()===0,'TCP address must not open a browser tab');
    await tcpRow.getByRole('button',{name:`Details for port ${fixture.ports.tcp}`,exact:true}).click();
    const descriptionField = page.getByLabel('Description (optional)');
    const tcpDescription = 'Local terminal service.';
    await expect(descriptionField).toHaveValue('');
    await descriptionField.fill(tcpDescription);
    await page.locator('#discovery-service-name').fill(`Terminal TCP ${width}`);
    await page.getByRole('button', { name: 'Apply changes', exact: true }).click();
    const apiRow = page.locator('.discovery-results tbody tr').filter({has:page.getByRole('button',{name:`Details for port ${fixture.ports.ollama}`,exact:true})});
    check((await apiRow.innerText()).includes('200 OK'),'HTTP API without a page was not found');
    await apiRow.locator('input[type=checkbox]').check();
    const mappings = ['metadata','ollama','tcp'];
    for(let n=0;n<mappings.length;n++) {
      const row = page.locator('.discovery-results tbody tr').filter({has:page.getByRole('button',{name:`Details for port ${fixture.ports[mappings[n]]}`,exact:true})});
      await row.locator('.result-port input').fill(String(fixture.local_ports[39+index*3+n]));
    }
    await noOverflow();
    await page.getByRole('button',{name:'Add 3 services',exact:true}).click();
    await page.locator('.discovery-success').waitFor();
    check(await page.locator('.service-source').count()===0,'Machine catalog repeats its own machine link');
    check(await page.locator('.sidebar-machines').count()===0,'Sidebar repeats the machine list');
    check(await page.getByText('My space',{exact:true}).count()===0,'Removed header label returned');
    const web = page.locator('.service-card').filter({has:page.getByRole('heading',{name:'Operations & Monitoring',exact:true})});
    await web.getByText(description,{exact:true}).waitFor();
    const savedPreview=web.locator('.service-description');
    check(await savedPreview.getAttribute('title')===description,'Saved card lost the complete description');
    if(fixture.long_description)check(await savedPreview.evaluate(e=>e.scrollHeight>e.clientHeight && getComputedStyle(e).webkitLineClamp==='2'),'Saved description was not clamped');
    await web.locator('img').waitFor();
    await page.waitForFunction(()=>Array.from(document.querySelectorAll('.service-card img')).some(img=>img.complete&&img.naturalWidth>0));
    await web.getByRole('button',{name:'Edit Operations & Monitoring',exact:true}).click();
    check(await page.locator('#service-description').inputValue()===description,'Description was not prefilled');
    await page.locator('#service-description').fill(notes);
    await noOverflow();
    await page.getByRole('button',{name:'Save service',exact:true}).click();
    await web.getByText(notes,{exact:true}).waitFor();
    const tcp = page.locator('.service-card').filter({has:page.getByRole('heading',{name:`Terminal TCP ${width}`,exact:true})});
    await expect(tcp.locator('.service-description')).toHaveText(tcpDescription);
    check(await tcp.locator('a.service-access').count()===0,'TCP service offers browser links');
    check(await tcp.locator('button.service-access').count()===2,'TCP addresses cannot be copied');
    await tcp.locator('button.via-wakezilla').click();
    await page.getByText('TCP address copied.',{exact:true}).waitFor();
    await page.getByRole('button',{name:'Find services',exact:true}).click();
    if(await page.getByRole('button',{name:'New scan',exact:true}).isVisible())await page.getByRole('button',{name:'New scan',exact:true}).click();
    await scan();
    check(await page.locator('.discovery-results tr.configured').count()===3,'Rescan duplicates saved services');
    const all = page.locator('.global-navigation').getByRole('button',{name:'All services',exact:true});
    if (!(await all.isVisible())) await page.getByRole('button',{name:'Open navigation',exact:true}).click();
    await all.click();
    check(await page.locator('.service-source').count()>0,'Global services lost their source machine links');
    await web.getByText(notes,{exact:true}).waitFor();
    await web.getByRole('button',{name:'Edit Operations & Monitoring',exact:true}).click();
    check(await page.locator('#service-description').inputValue()===notes,'Global and machine editors differ');
    await page.getByRole('button',{name:'Cancel',exact:true}).click();
    await page.reload();
    await web.getByText(notes,{exact:true}).waitFor();
    // SSH keeps its local icon; Ollama uses the standard fallback without a bundled logo.
    for(const [n,known] of [{name:'My SSH',target_port:22,protocol:'tcp'},{name:'Local LLM',target_port:11434,protocol:'http'}].entries()) {
      const response=await page.request.post(`${machineURL}/services`,{data:{...known,local_port:fixture.local_ports[n]}});
      check(response.ok(),'Could not add local icon fixture');
    }
    await page.reload();
    const sshImage = page.locator('.service-card').filter({has:page.getByRole('heading',{name:'My SSH',exact:true})}).locator('img[src="/images/services/ssh.svg"]');
    await expect(sshImage).toBeVisible();
    await expect(sshImage).toHaveJSProperty('complete', true);
    const llm = page.locator('.service-card').filter({has:page.getByRole('heading',{name:'Local LLM',exact:true})});
    await expect(llm).toBeVisible();
    await expect(llm.locator('img.built-in')).toHaveCount(0);
    await expect(page.locator('img[src="/images/services/ollama.svg"]')).toHaveCount(0);
    const ssh=page.locator('.service-card').filter({has:page.getByRole('heading',{name:'My SSH',exact:true})});
    await ssh.getByRole('button',{name:'Edit My SSH',exact:true}).click();
    await page.locator('#service-name').fill('Renamed shell');
    await page.getByRole('button',{name:'Save service',exact:true}).click();
    await page.locator('.service-card').filter({has:page.getByRole('heading',{name:'Renamed shell',exact:true})}).locator('img[src="/images/services/ssh.svg"]').waitFor();
    await noOverflow();
    const saved=await (await page.request.get(machineURL)).json();
    const entry=saved.port_forwards.find(s=>s.target_port===fixture.ports.metadata);
    check(entry.name==='Operations & Monitoring' && entry.description_source==='manual','Metadata provenance was lost');
    check(saved.port_forwards.find(s=>s.target_port===fixture.ports.ollama)?.protocol==='http','Plain HTTP API was mislabeled as TCP');
    check(saved.port_forwards.find(s=>s.target_port===fixture.ports.tcp)?.protocol==='tcp','TCP protocol was lost');
    check(errors.length===0,`Browser errors: ${errors.join('; ')}`);
  } finally {
    page.off('pageerror',onError);
    await page.request.delete(`${base}/api/machines/delete`,{data:{mac}});
  }
});
