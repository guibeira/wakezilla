const { test, expect } = require('./fixtures');

test.use({ scenario: 'services' });

test('handles navigation, errors, settings and confirmed actions', async ({ page, app }) => {
  const { base, fixture } = app;
  const width = page.viewportSize().width;
  const check = (value, message) => expect(value, message).toBeTruthy();
  page.setDefaultTimeout(15000);
  const scanInterfaces = [];
  const errors=[];page.on('pageerror',e=>errors.push(e.message));
  const machines=['NAS','Mac Studio','Gaming PC','Raspberry Pi','Homelab','ThinkPad'].map((name,i)=>({
    name,mac:'02:00:00:00:00:0'+(i+1),ip:'192.168.1.'+(10+i),
    machine_type:['nas','mini_pc','computer','raspberry_pi','server','notebook'][i],
    description:'Test machine',can_be_turned_off:true,turn_off_port:3001,inactivity_period:0,
    port_forwards:[{name:i===0?'Plex':'SSH',local_port:32000+i,target_port:i===0?32400:22,protocol:'http',name_source:'manual'}],
  }));
  const state={machines,statuses:new Map(),setup:new Map(),calls:[],reachable:false,failCreate:false,failUpdate:false,failList:width===1440,failStatus:false,rotation:0,progress:{disposition:'completed',pending_machine:null,pending_registered:false}};
  for(const [i,m]of machines.entries()){state.statuses.set(m.mac,![2,5].includes(i));state.setup.set(m.mac,'verified');}
  const setupFor=mac=>state.setup.get(mac)==='verified'?{status:'verified'}:{
    status:'pending',unix_command:'sudo wakezilla setup --mode client --port 3001 --key TEST_ONLY_KEY_'+state.rotation+' --yes',
    windows_command:'wakezilla setup --mode client --port 3001 --key TEST_ONLY_KEY_'+state.rotation+' --yes',
  };
  await page.route('**/api/**',async route=>{
    const request=route.request(),url=new URL(request.url()),path=decodeURIComponent(url.pathname),method=request.method();
    check(url.origin===new URL(base).origin,'API changed origin');state.calls.push({path,method});
    const send=(json,status=200)=>route.fulfill({status,json});
    if(path.startsWith('/api/service-icons/'))return route.fulfill({status:404,headers:{'cache-control':'no-store'},body:''});
    if(path==='/api/onboarding'){
      if(method==='PUT'){const action=request.postDataJSON();if(action.action==='complete'){state.progress.pending_machine=null;state.progress.pending_registered=false;}if(action.action==='resume'){state.progress.pending_machine=state.machines.find(m=>m.mac===action.mac);state.progress.pending_registered=true;}}
      return send(state.progress);
    }
    if(path==='/api/onboarding/machines'){
      if(state.failCreate)return send({errors:{mac:['MAC already registered']}},400);
      const machine=request.postDataJSON();state.machines.unshift(machine);state.setup.set(machine.mac,'pending');state.statuses.set(machine.mac,false);
      state.progress.pending_machine=machine;state.progress.pending_registered=true;
      return send({machine,onboarding:state.progress});
    }
    if(path==='/api/machines'&&method==='GET')return state.failList?send({error:'Test load failure'},500):send(state.machines);
    if(path==='/api/machines/delete'){const {mac}=request.postDataJSON();state.machines=state.machines.filter(m=>m.mac!==mac);return send({status:'Machine deleted'});}
    if(path==='/api/interfaces')return send([{name:'eth-test',ip:'192.168.1.17',mac:'02:00:00:00:01:01',is_up:true}]);
    if (path === '/api/scan') {
      const iface = url.searchParams.get('interface');
      scanInterfaces.push(iface);
      return send([
        { ip: '192.168.1.90', mac: '48:51:CF:00:00:90', hostname: null, vendor: 'Intelbras' },
        { ip: '192.168.1.200', mac: '48:51:cf:00:00:90', hostname: iface ? 'Test discovery' : null },
        { ip: '192.168.1.200', mac: '48:51:CF:00:00:90', hostname: null },
        { ip: '192.168.1.200', mac: '02:00:00:00:00:91', hostname: null },
      ]);
    }
    const match=path.match(/^\/api\/machines\/([^/]+)(.*)$/);
    if(match){
      const [,mac,action]=match;let machine=state.machines.find(m=>m.mac===mac);
      if(!action&&method==='GET')return send(machine);
      if(!action&&method==='PUT'){
        if(state.failUpdate)return send({error:'Test save failure'},500);
        const value=request.postDataJSON();machine={...value,port_forwards:value.port_forwards??machine.port_forwards};
        state.machines=state.machines.map(m=>m.mac===mac?machine:m);return send({status:'Machine updated'});
      }
      if(action.startsWith('/services')){
        const body=request.postDataJSON(),port=Number(action.split('/')[2]);
        if(method!=='POST')machine.port_forwards=machine.port_forwards.filter(s=>s.local_port!==port);
        if(method!=='DELETE')machine.port_forwards.push(method==='POST'?body:body.service);
        return send(machine);
      }
      if(action==='/is-on')return state.failStatus&&mac.endsWith('01')?send({error:'Test status failure'},500):send({is_on:state.statuses.get(mac)||false});
      if(action==='/shutdown-setup')return send(setupFor(mac));
      if(action==='/shutdown-setup/verify'){
        if(state.reachable){state.setup.set(mac,'verified');state.statuses.set(mac,true);return send({status:'verified'});}
        return send({...setupFor(mac),status:'unreachable'});
      }
      if(action==='/shutdown-setup/rotate'){state.rotation++;state.setup.set(mac,'pending');return send(setupFor(mac));}
      if(action==='/wake'||action==='/remote-turn-off')return send({message:'Command accepted by test fixture'});
      if(action==='/access-history')return send({services:[{name:'Plex',local_port:32000,target_port:32400,timestamps:[Date.now()-60000,Date.now()-120000]}]});
    }
    throw new Error('Unexpected API operation: '+method+' '+path);
  });
  const noOverflow=async()=>{
    const v=await page.evaluate(()=>({width:innerWidth,body:document.documentElement.scrollWidth,dialog:document.querySelector('dialog[open]')?.clientWidth,scroll:document.querySelector('dialog[open]')?.scrollWidth}));
    check(v.body<=v.width,'Page overflow: '+JSON.stringify(v));check(!v.dialog||v.scroll<=v.dialog+1,'Dialog overflow: '+JSON.stringify(v));
  };
  const nav=async name=>{
    if(!(await page.locator('.global-navigation').isVisible()))await page.getByRole('button',{name:'Open navigation',exact:true}).click();
    await page.locator('.global-navigation').getByRole('button',{name,exact:true}).click();
  };
  const open=async name=>{
    await page.locator('.main-content').waitFor();
    await nav('All machines');
    await page.locator('.machine-grid').getByRole('button',{name:'Open '+name,exact:true}).click();
    await page.getByRole('heading',{name,exact:true}).waitFor();
  };
  await page.setViewportSize({width,height:width===1440?1000:844});await page.goto(base);
  if(state.failList){await page.getByRole('heading',{name:'Could not load Wakezilla',exact:true}).waitFor();state.failList=false;await page.getByRole('button',{name:'Try again',exact:true}).click();}
  await page.getByRole('heading',{name:'All services',exact:true}).waitFor();await expect(page.locator('meta[name=description]')).toHaveAttribute('content', /Wake machines remotely/);check(await page.locator('html').getAttribute('lang')==='en','Wrong product language');
  for(const theme of ['dark','light']){
    if(await page.locator('html').getAttribute('data-theme')!==theme)await page.locator('#theme-toggle').click();
    await page.waitForFunction(theme=>{const c=document.querySelector('.service-card');const red=Number(getComputedStyle(c).backgroundColor.match(/[\d.]+/)[0]);return theme==='light'?red>240:red<100;},theme);
    await noOverflow();
    await open('NAS');await page.getByRole('link',{name:'Settings',exact:true}).click();await noOverflow();
    const idle=page.locator('#machine-idle');await idle.fill('');check(!(await idle.evaluate(n=>n.checkValidity())),'Empty inactivity accepted');await idle.fill('0');
    await page.locator('#machine-form').getByRole('button',{name:'Cancel',exact:true}).click();await nav('All services');
  }
  await page.getByRole('searchbox',{name:'Filter saved services',exact:true}).fill('Plex');check(await page.locator('.service-card').count()===1,'Service search failed');
  await nav('All machines');await page.locator('.all-machines .section-heading').getByRole('button',{name:'Add machine',exact:true}).click();await page.getByRole('button',{name:'Add manually',exact:true}).click();
  await page.locator('#register-name').fill('Backup server');await page.locator('#register-ip').fill('192.168.1.88');await page.locator('#register-mac').fill('02:00:00:00:00:88');await page.locator('#register-type').selectOption('nas');
  if(width===1440){state.failCreate=true;await page.getByRole('button',{name:'Save and install client',exact:true}).click();await page.getByRole('alert').filter({hasText:'MAC already registered'}).waitFor();check(state.machines.length===6,'Failed creation changed data');state.failCreate=false;}
  await page.getByRole('button',{name:'Save and install client',exact:true}).click();await page.getByRole('button',{name:'Check connection',exact:true}).waitFor();
  check(state.machines[0].inactivity_period===0,'Automatic shutdown enabled during setup');
  await page.getByRole('button',{name:'Windows',exact:true}).click();await page.locator('.setup-command').first().filter({hasText:'irm'}).waitFor();
  await page.getByRole('button',{name:'Linux / macOS',exact:true}).click();await page.getByRole('button',{name:'Copy command: 1. Install Wakezilla',exact:true}).click();await page.getByText('Command copied.',{exact:true}).waitFor();await noOverflow();
  await page.getByRole('button',{name:'Continue later',exact:true}).click();await open('Backup server');await page.getByRole('link',{name:'Settings',exact:true}).click();
  await page.locator('#machine-description').fill('Draft retained');await page.locator('.client-setup-summary').getByRole('button',{name:'Set up client',exact:true}).click();
  state.reachable=true;await page.getByRole('button',{name:'Check connection',exact:true}).click();await page.getByRole('heading',{name:'Client configured',exact:true}).waitFor();
  await page.getByRole('button',{name:'View machine',exact:true}).click();check(await page.locator('#machine-description').inputValue()==='Draft retained','Client setup lost the settings draft');
  await page.locator('#machine-name').fill('Updated backup');
  if(width===1440){state.failUpdate=true;await page.getByRole('button',{name:'Save changes',exact:true}).click();await page.getByRole('alert').filter({hasText:'Test save failure'}).waitFor();check(await page.locator('#machine-name').inputValue()==='Updated backup','Failed save lost the draft');state.failUpdate=false;}
  await page.getByRole('button',{name:'Save changes',exact:true}).click();await page.getByText('Changes saved.',{exact:true}).waitFor();
  await page.getByRole('link',{name:'Services',exact:true}).click();await page.getByRole('button',{name:'Add service',exact:true}).click();
  await page.locator('#service-name').fill('SSH');await page.locator('#service-local-port').fill('32222');await page.locator('#service-target-port').fill('22');await page.getByRole('button',{name:'Save service',exact:true}).click();await page.locator('dialog').waitFor({state:'hidden'});
  check(state.machines.find(m=>m.name==='Updated backup').port_forwards[0].local_port===32222,'Manual service was not saved');
  await page.getByRole('link',{name:'Activity',exact:true}).click();await page.locator('.recent-visits tbody tr').first().waitFor();await page.getByRole('button',{name:'Week',exact:true}).click();await noOverflow();
  if(width===1440){
    state.failStatus=true;await nav('All machines');await page.locator('.machine-grid [aria-label="Status unavailable"]').first().waitFor();state.failStatus=false;
    await open('NAS');await page.getByRole('button',{name:'Shut down',exact:true}).waitFor();await page.getByRole('button',{name:'Shut down',exact:true}).click();await page.locator('dialog').getByRole('button',{name:'Cancel',exact:true}).click();
    check(state.calls.filter(c=>c.path.endsWith('/remote-turn-off')).length===0,'Cancel sent a shutdown command');
    await page.getByRole('button',{name:'Shut down',exact:true}).click();await page.locator('dialog').getByRole('button',{name:'Shut down',exact:true}).click();state.statuses.set('02:00:00:00:00:01',false);await page.getByRole('button',{name:'Wake machine',exact:true}).waitFor();
    await open('Gaming PC');await page.getByRole('button',{name:'Wake machine',exact:true}).click();state.statuses.set('02:00:00:00:00:03',true);await page.getByRole('button',{name:'Shut down',exact:true}).waitFor();
    await open('Updated backup');await page.getByRole('link',{name:'Settings',exact:true}).click();await page.locator('.client-setup-summary').getByRole('button',{name:'Set up client',exact:true}).click();await page.getByRole('button',{name:'Set up client again',exact:true}).click();check(state.rotation===0,'Key rotated without confirmation');state.reachable=false;await page.getByRole('button',{name:'Generate new key',exact:true}).click();await page.locator('.setup-command').nth(1).filter({hasText:'TEST_ONLY_KEY_1'}).waitFor();check(state.rotation===1,'Key rotation missing');await page.getByRole('button',{name:'Continue later',exact:true}).click();
    await nav('All machines');
    await page.locator('.all-machines .section-heading').getByRole('button',{name:'Add machine',exact:true}).click();
    const search = page.getByRole('button', { name: 'Find machines', exact: true });
    await search.click();
    const identified = page.locator('.discover-card').filter({hasText:'192.168.1.90'});
    await expect(page.locator('.discover-card')).toHaveCount(2);
    await expect(identified.locator('code')).toHaveText(['192.168.1.90', '192.168.1.200']);
    await expect(identified.locator('strong')).toHaveText('Intelbras');
    await expect(identified).toContainText('MAC vendor');
    const other = page.locator('.discover-card').filter({hasText:'02:00:00:00:00:91'});
    await expect(other.locator('code')).toHaveText('192.168.1.200');
    await expect(other).toContainText('Name unavailable');
    await page.locator('#register-interface').selectOption('eth-test');
    await search.click();
    await expect(identified.locator('strong')).toHaveText('Test discovery');
    await expect(identified).toContainText('MAC vendor · Intelbras');
    expect(scanInterfaces).toEqual([null, 'eth-test']);
    await expect(identified.getByRole('radio', {name: /IP 1.*192\.168\.1\.90/})).toBeChecked();
    await identified.getByRole('radio', {name: /IP 2.*192\.168\.1\.200/}).check();
    await identified.getByRole('button',{name:'Choose machine',exact:true}).click();
    await expect(page.locator('#register-ip')).toHaveValue('192.168.1.200');
    await expect(page.locator('#register-mac')).toHaveValue('48:51:CF:00:00:90');
    await expect(page.locator('#register-name')).toHaveValue('Test discovery');
    await page.getByRole('button',{name:'Back',exact:true}).click();
    await page.getByRole('button',{name:'Continue later',exact:true}).click();
    await open('Updated backup');await page.getByRole('link',{name:'Settings',exact:true}).click();await page.getByRole('button',{name:'Delete machine',exact:true}).click();await page.getByRole('button',{name:'Cancel',exact:true}).click();check(state.machines.length===7,'Cancel removed the machine');await page.getByRole('button',{name:'Delete machine',exact:true}).click();await page.getByRole('button',{name:'Delete machine',exact:true}).click();await page.getByRole('heading',{name:'All machines',exact:true}).waitFor();check(state.machines.length===6,'Machine deletion failed');
    await page.goto(base+'/machines/02%3A00%3A00%3A00%3A00%3A01');await page.getByRole('heading',{name:'NAS',exact:true}).waitFor();await page.getByRole('button',{name:'Edit Plex',exact:true}).click();await page.keyboard.press('Escape');await page.locator('dialog').waitFor({state:'hidden'});
  }
  await page.reload();check(await page.locator('html').getAttribute('data-theme')==='light','Theme preference was lost');check(errors.length===0,'Browser exceptions: '+errors.join('; '));

});
