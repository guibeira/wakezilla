const { test, expect } = require('./fixtures');

test.use({ scenario: 'empty' });

test('skips, resumes and completes authenticated onboarding', async ({ page, app }) => {
  const { base, fixture } = app;
  const width = page.viewportSize().width;
  if(Number(new URL(base).port)!==fixture.frontend_port)throw new Error('DASHBOARD_URL must point to the disposable fixture frontend');
  page.setDefaultTimeout(12000);page.setDefaultNavigationTimeout(15000);
  const check = (value, message) => expect(value, message).toBeTruthy();
  const errors=[];page.on('pageerror',e=>errors.push(e.message));
  const mac='02:00:00:00:66:01';
  const request=async(method,path,data)=>{
    const r=await page.evaluate(async({method,path,data})=>{
      const response=await fetch(path,{method,headers:{'content-type':'application/json'},body:method==='GET'?undefined:JSON.stringify(data),signal:AbortSignal.timeout(15000)});
      return {status:response.status,data:await response.json()};
    },{method,path,data});
    check(r.status>=200&&r.status<300,`${method} ${path}: ${r.status}`);return r.data;
  };
  const noOverflow=async()=>{
    const sizes=await page.evaluate(()=>({viewport:innerWidth,body:document.documentElement.scrollWidth,dialog:document.querySelector('dialog[open]')?.clientWidth,dialogScroll:document.querySelector('dialog[open]')?.scrollWidth}));
    check(sizes.body<=sizes.viewport,`Horizontal page overflow: ${JSON.stringify(sizes)}`);
    check(!sizes.dialog||sizes.dialogScroll<=sizes.dialog+1,`Dialog overflow: ${JSON.stringify(sizes)}`);
  };
  const nav=async(label)=>{
    if(!(await page.locator('.global-navigation').isVisible()))await page.getByRole('button',{name:'Open navigation',exact:true}).click();
    await page.locator('.global-navigation').getByRole('button',{name:label,exact:true}).click();
  };
  await page.setViewportSize({width:1440,height:1000});await page.goto(base);
  await page.getByRole('heading',{name:'Your space starts with one machine.',exact:true}).waitFor();
  for(const width of [390,320,1440]){await page.setViewportSize({width,height:width===1440?1000:844});await noOverflow();}
  await page.getByRole('button',{name:'Skip for now',exact:true}).click();
  await page.getByRole('heading',{name:'All services',exact:true}).waitFor();
  check(await page.locator('.service-card').count()===0,'Empty setup created fake services');
  await page.reload();await page.getByRole('heading',{name:'All services',exact:true}).waitFor();
  await nav('All machines');await page.locator('.all-machines .section-heading').getByRole('button',{name:'Add machine',exact:true}).click();
  await page.getByRole('button',{name:'Add manually',exact:true}).click();
  await page.locator('#register-name').fill('Browser test NAS');await page.locator('#register-ip').fill('127.0.0.1');await page.locator('#register-mac').fill(mac);
  await page.getByText('Client connection',{exact:true}).click();await page.locator('#register-client-port').fill(String(fixture.empty_port));
  await page.getByRole('button',{name:'Save and install client',exact:true}).click();
  await page.getByRole('heading',{name:'Install the client on Browser test NAS.',exact:true}).waitFor();
  await page.getByRole('button',{name:'Windows',exact:true}).click();
  check((await page.locator('.setup-command').first().innerText()).includes('install.ps1'),'Windows installation command missing');
  await page.getByRole('button',{name:'Linux / macOS',exact:true}).click();
  const before=await request('GET',`/api/machines/${mac}/shutdown-setup`);
  await page.reload();await page.getByRole('button',{name:'Continue setup',exact:true}).first().click();
  await page.getByRole('heading',{name:'Browser test NAS is saved.',exact:true}).waitFor();
  const after=await request('GET',`/api/machines/${mac}/shutdown-setup`);
  check(before.unix_command===after.unix_command,'Reload rotated the client key');
  await page.getByRole('button',{name:'Review machine details',exact:true}).click();
  await page.getByText('Client connection',{exact:true}).click();await page.locator('#register-client-port').fill(String(fixture.client_port));
  await page.getByRole('button',{name:'Save and install client',exact:true}).click();
  await page.getByRole('heading',{name:'Browser test NAS is connected.',exact:true}).waitFor({timeout:20000});
  const completed=await request('GET','/api/onboarding');check(completed.disposition==='completed'&&!completed.pending_machine,'Authenticated setup was not completed');
  const machines=await request('GET','/api/machines');check(machines.length===1&&machines[0].inactivity_period===0,'Setup duplicated the machine or enabled automatic shutdown');
  await page.getByRole('button',{name:'Open machine dashboard',exact:true}).click();
  await page.getByRole('heading',{name:'Your services',exact:true}).waitFor();
  const original=await request('GET',`/api/machines/${mac}`);
  const services=Array.from({length:24},(_,i)=>({name:i===0?'Grafana':`Test service ${String(i).padStart(2,'0')}`,local_port:fixture.local_ports[i],target_port:fixture.ports.grafana,protocol:'http',name_source:'manual'}));
  await request('PUT',`/api/machines/${mac}`,{...original,port_forwards:services});
  for(let start=0;start<16;start+=4)await Promise.all(Array.from({length:4},(_,offset)=>{const i=start+offset;return request('POST','/api/machines',{name:`Machine ${i+1}`,mac:`02:00:00:00:67:${i.toString(16).padStart(2,'0')}`,ip:'127.0.0.1',machine_type:'computer',description:null,turn_off_port:fixture.empty_port,can_be_turned_off:false,inactivity_period:0,port_forwards:[]});}));
  await page.reload();await page.locator('.service-card').nth(23).waitFor();
  check(await page.locator('.service-card').count()===24,'Machine catalog did not load all services');
  check(await page.locator('.sidebar-machines').count()===0,'Sidebar repeats all machines');
  await nav('All machines');await page.locator('.machine-summary').nth(16).waitFor();
  check(await page.locator('.machine-list-scroll').evaluate(n=>n.scrollHeight>n.clientHeight),'Long machine list does not scroll');
  await page.locator('.machine-grid').getByRole('button',{name:'Open Browser test NAS',exact:true}).click();
  await page.evaluate(()=>window.scrollTo(0,600));
  const originalScroll=await page.evaluate(()=>window.scrollY);check(originalScroll>0,'Long service page does not scroll');
  await page.getByRole('button',{name:'Edit Test service 05',exact:true}).click();
  await page.locator('#service-name').fill('Test service 05 renamed');await page.getByRole('button',{name:'Save service',exact:true}).click();
  await page.locator('dialog').waitFor({state:'hidden'});check(await page.evaluate(()=>window.scrollY)>0,'Editing reset the service page scroll');
  await page.getByRole('searchbox',{name:'Filter saved services',exact:true}).fill('graf');
  check(await page.locator('.service-card').count()===1,'Saved service filter failed');
  await page.getByRole('button',{name:'Edit Grafana',exact:true}).click();await page.locator('#service-name').fill('Grafana main');
  await page.getByRole('button',{name:'Save service',exact:true}).click();await page.locator('dialog').waitFor({state:'hidden'});
  check(await page.getByRole('searchbox',{name:'Filter saved services',exact:true}).inputValue()==='graf','Editing reset the machine filter');
  await page.getByRole('heading',{name:'Grafana main',exact:true}).waitFor();
  await nav('All services');await page.getByRole('searchbox',{name:'Filter saved services',exact:true}).fill('graf');
  await page.getByRole('button',{name:'Edit Grafana main',exact:true}).click();
  await page.locator('#service-target-port').fill(String(fixture.ports.unknown));await page.getByRole('button',{name:'Save service',exact:true}).click();await page.locator('dialog').waitFor({state:'hidden'});
  check(await page.getByRole('searchbox',{name:'Filter saved services',exact:true}).inputValue()==='graf','Editing reset the global filter');
  const card=page.locator('.service-card').first();
  check((await card.locator('.direct').getAttribute('href')).endsWith(`:${fixture.ports.unknown}`),'Direct link ignored target port');
  check((await card.locator('.via-wakezilla').getAttribute('href')).endsWith(`:${fixture.local_ports[0]}`),'Wakezilla link ignored local port');
  const popupEvent=page.waitForEvent('popup');await card.locator('.via-wakezilla').click();const popup=await popupEvent;
  await popup.getByRole('heading',{name:'Internal dashboard local fixture',exact:true}).waitFor();await popup.close();
  await page.getByRole('button',{name:'Open machine Browser test NAS',exact:true}).click();
  await page.getByRole('link',{name:'Services',exact:true}).focus();await page.keyboard.press('ArrowRight');await page.getByRole('heading',{name:'Machine activity',exact:true}).waitFor();
  await page.locator('.recent-visits tbody tr').first().waitFor();
  await page.getByRole('link',{name:'Settings',exact:true}).click();await page.locator('#machine-name').fill('Browser test NAS updated');await page.getByRole('button',{name:'Save changes',exact:true}).click();
  await page.getByText('Changes saved.',{exact:true}).waitFor();
  await page.getByRole('link',{name:'Services',exact:true}).click();await page.getByRole('heading',{name:'Your services',exact:true}).waitFor();
  await page.getByRole('searchbox',{name:'Filter saved services',exact:true}).fill('does-not-exist');await page.getByRole('heading',{name:'No matching services',exact:true}).waitFor();
  await page.getByRole('button',{name:'Clear filters',exact:true}).click();
  for(const width of [390,320,1440]){
    await page.setViewportSize({width,height:width===1440?1000:844});await noOverflow();
    await page.getByRole('button',{name:'Edit Grafana main',exact:true}).click();await noOverflow();await page.getByRole('button',{name:'Cancel',exact:true}).click();
  }
  await nav('All services');await page.getByRole('searchbox',{name:'Filter saved services',exact:true}).fill('graf');
  await page.getByRole('button',{name:'Edit Grafana main',exact:true}).click();await page.getByRole('button',{name:'Remove service',exact:true}).click();await page.getByRole('button',{name:'Remove service',exact:true}).click();
  await page.locator('dialog').waitFor({state:'hidden'});await page.getByRole('heading',{name:'No matching services',exact:true}).waitFor();
  const saved=await request('GET',`/api/machines/${mac}`);check(saved.port_forwards.length===23,'Service deletion was not persisted');
  check(errors.length===0,`Browser errors: ${errors.join('; ')}`);

});
