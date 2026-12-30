import assert from 'node:assert/strict';
import { readFileSync, mkdirSync } from 'node:fs';
import { test } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { launchFixtureBrowser } from './fixture-browser.mjs';

const source = readFileSync(new URL('../assets/onboarding/index.html', import.meta.url), 'utf8')
  .replace('{{ROBOTO}}','data:font/woff2;base64,' + readFileSync(new URL('../assets/onboarding/roboto-latin-wght-normal.woff2',import.meta.url)).toString('base64'))
  .replace('{{ROUTER_LOGO}}',readFileSync(new URL('../assets/branding/router-tray.svg',import.meta.url),'utf8'));
const review = process.env.ROUTER_TEST_DIR
  ? pathToFileURL(process.env.ROUTER_TEST_DIR + '/onboarding-review/')
  : new URL('../.build/onboarding-review/', import.meta.url);
const browsers = [
  {id:'b0',name:'Firefox',description:'Optional native app routing',experimental:false},
  {id:'b1',name:'Zen',description:'Optional app routing (WIP)',experimental:false},
  {id:'b2',name:'Google Chrome',description:'App window, no tab routing',experimental:false},
  {id:'b3',name:'Microsoft Edge',description:'App window, no tab routing',experimental:false},
];
const managedProfiles = [
  {id:'00000000000000000000000000000001',name:'Family YouTube',browser:'Firefox',profileName:'Fresh YouTube profile',isDefault:true,owned:true,available:true,appearance:'blackCompact'},
  {id:'00000000000000000000000000000002',name:'Chrome YouTube',browser:'Chrome',profileName:'Existing browser profile',isDefault:false,owned:false,available:true,appearance:'browserDefault'},
  {id:'00000000000000000000000000000003',name:'Zen YouTube',browser:'Zen',profileName:'Fresh Zen profile',isDefault:false,owned:true,available:false,appearance:'browserDefault'},
];
const base = {
  stage:'browser',browsers,profiles:[{id:'p0',name:'Personal'},{id:'p1',name:'YouTube'}],
  selectedBrowser:'b0',profileMode:'fresh',selectedProfile:null,browserName:'Firefox',
  tampermonkey:'notStarted',suite:'notStarted',sponsorblock:'notStarted',sponsorblockTemplateAvailable:false,sponsorblockTemplateCopied:false,sponsorblockRecommendedSettingsCopied:false,error:null,completed:false,canBack:true,
  managedProfiles,managerError:null,startupState:'absent',
};
const setupSteps = ['browser','profile','tampermonkey','suite','sponsorblock'];
async function open(browser,t,viewport={width:960,height:720},options={}) {
  const context = await browser.newContext({viewport,locale:'en-GB',serviceWorkers:'block',...options});
  t.after(() => context.close());
  const external = [], errors = [];
  await context.route('**/*',route => { if (route.request().url() === 'https://onboarding.invalid/') return route.fulfill({contentType:'text/html',body:source}); external.push(route.request().url()); return route.abort(); });
  await context.addInitScript(() => { window.fixture = {commands:[]}; window.ipc = {postMessage(message){ window.fixture.commands.push(JSON.parse(message)); }}; });
  const page = await context.newPage(); page.setDefaultTimeout(3500);
  page.on('pageerror',error => errors.push(error.message));
  await page.goto('https://onboarding.invalid/');
  assert.deepEqual(await page.evaluate(() => window.fixture.commands),[{type:'ready'}]);
  t.after(() => { assert.deepEqual(errors,[]); assert.deepEqual(external,[]); });
  return page;
}
async function update(page,patch={}) { await page.evaluate(snapshot => window.masterSuite.update(snapshot),{...base,...patch}); await page.waitForTimeout(250); }
async function command(page) { return page.evaluate(() => window.fixture.commands.at(-1)); }

test('onboarding UI: isolated interaction, accessibility and responsive review', {timeout:120000}, async t => {
  const browser = await launchFixtureBrowser(); t.after(() => browser.close());
  await t.test('first screen is keyboard usable, offline and cannot be submitted twice',async t => {
    const page = await open(browser,t); await update(page,{selectedBrowser:null});
    assert.equal(await page.locator('html').getAttribute('lang'),'en-GB');
    assert.equal(await page.locator('#browser-title').evaluate(element => document.activeElement === element),true);
    assert.equal(await page.locator('#back').isVisible(),false);
    assert.equal(await page.evaluate(async () => {
      await document.fonts.ready;
      return [...document.fonts].some(font => font.family.includes('Router Roboto') && font.status === 'loaded');
    }),true);
    await page.keyboard.press('Tab');
    assert.equal(await page.locator('#browser-list button').first().evaluate(element => document.activeElement === element),true);
    await page.keyboard.press('Enter'); assert.deepEqual(await command(page),{type:'selectBrowser',id:'b0'});
    assert.equal(await page.locator('#main').getAttribute('aria-busy'),'true');
    await page.keyboard.press('Enter');
    assert.equal(await page.evaluate(() => window.fixture.commands.length),2);
  });
  await t.test('three phases, one progress indicator and no skipped add-on rows',async t => {
    const page = await open(browser,t);
    for (const stage of [...setupSteps,'ready','recovery']) {
      await update(page,{stage});
      assert.equal(await page.locator('#'+stage+' h1').isVisible(),true);
      assert.equal(await page.locator('.brand').isVisible(),true);
      assert.equal(await page.locator('.step').count(),3);
      const index = setupSteps.indexOf(stage);
      assert.equal(await page.locator('#topline').isVisible(),index >= 0);
      if (index >= 0) assert.equal(await page.locator('.step').nth(Math.min(index,2)).getAttribute('aria-current'),'step');
    }
    await update(page,{stage:'ready',completed:false,tampermonkey:'skipped',suite:'skipped',sponsorblock:'skipped'});
    assert.equal(await page.locator('.summary-row:visible').count(),2);
    assert.equal(await page.locator('#back').isVisible(),true);
    await page.locator('#back').click();
    assert.deepEqual(await command(page),{type:'back'});
    await update(page,{stage:'tampermonkey'});
    await page.locator('#skip-all').click();
    assert.deepEqual(await command(page),{type:'skipAddons'});
  });
  await t.test('Chromium does not offer unsupported Tampermonkey detection',async t => {
    const page = await open(browser,t);
    for (const browserName of ['Chrome','Microsoft Edge','Brave','Vivaldi','Opera','Opera GX']) {
      await update(page,{stage:'tampermonkey',browserName,tampermonkey:'waiting'});
      assert.equal(await page.getByRole('button',{name:'Check installation'}).count(),0);
      await page.getByRole('button',{name:'I’ve installed it'}).click();
      assert.deepEqual(await command(page),{type:'confirmTampermonkey'});
    }
  });
  await t.test('WIP browsers stay distinct and Opera offers only Router profiles and the correct store',async t => {
    const page = await open(browser,t);
    const extras = ['Brave','Vivaldi','Opera','Opera GX'].map((name,index) => ({
      id:'b'+(4+index), name, experimental:true,
      description:index < 2 ? 'App window, no tab routing' : 'Regular window, Router profiles only'
    }));
    const all = [...browsers,...extras];
    await update(page,{browsers:all,selectedBrowser:null});
    assert.equal(await page.locator('#browser-list .wip').count(),4);
    assert.equal(await page.locator('#browser-list > button:visible').count(),6);
    mkdirSync(review,{recursive:true});
    await page.screenshot({path:fileURLToPath(new URL(`${process.env.YT_SUITE_TEST_BROWSER || 'firefox'}-960-wip.png`,review))});
    for (const {id,name} of extras) {
      const selection = {browsers:all,selectedBrowser:id,browserName:name};
      await update(page,{browsers:all,selectedBrowser:null});
      await page.locator('[data-browser-id="'+id+'"]').click();
      assert.deepEqual(await command(page),{type:'selectBrowser',id});
      await update(page,selection);
      assert.ok((await page.locator('#browser-note').innerText()).startsWith(name+' '));
      await update(page,{...selection,stage:'profile',profiles:[]});
      const opera = name.startsWith('Opera');
      assert.equal(await page.locator('#existing-profile').isVisible(),!opera);
      assert.equal(await page.locator('#fresh-profile').isEnabled(),true);
      await update(page,{...selection,stage:'tampermonkey'});
      assert.match(await page.locator('#tm-note').innerText(),opera ? /Opera Add-ons/ : /Chrome Web Store/);
      await update(page,{...selection,stage:'sponsorblock'});
      assert.match(await page.locator('#sb-note').innerText(),/Chrome Web Store/);
    }
    await update(page,{stage:'profiles',managedProfiles:extras.map(({name},i)=>({...managedProfiles[0],browser:name,id:String(i),name}))});
    for (const {name} of extras) {
      await page.locator('.managed-card').first().getByRole('button',{name:'Rename',exact:true}).click();
      await page.locator('#manager-filter').selectOption(name);
      assert.equal(await page.locator('#manager-rename').isVisible(),false);
      assert.equal(await page.locator('.managed-title').innerText(),name);
    }
  });
  await t.test('browser selection is required, opaque and never interpreted as HTML',async t => {
    const page = await open(browser,t); await update(page,{stage:'browser',selectedBrowser:null});
    assert.equal(await page.locator('#continue').isDisabled(),true);
    assert.equal(await page.locator('[data-browser-id=b1]').isVisible(),false);
    await page.getByText('Other Firefox-based browsers',{exact:true}).click();
    assert.deepEqual(await command(page),{type:'ready'},'expanding the section does not choose Firefox');
    await page.getByRole('button',{name:/Zen Optional app routing/}).click(); assert.deepEqual(await command(page),{type:'selectBrowser',id:'b1'});
    await update(page,{stage:'browser',selectedBrowser:'b1'}); assert.equal(await page.locator('#continue').isEnabled(),true);
    assert.equal(await page.getByRole('button',{name:/Zen Optional app routing/}).evaluate(element => document.activeElement === element),true,'selection preserves keyboard focus');
    await update(page,{stage:'browser',browsers:[{id:'b0',name:'<img src=x onerror=alert(1)>',description:'<script>bad</script>',experimental:false}]});
    assert.equal(await page.locator('#browser-list img, #browser-list script').count(),0);
    assert.match(await page.locator('#browser-list').innerText(),/<img src=x/);
    await update(page,{stage:'browser',browsers:[],selectedBrowser:null});
    await page.getByRole('button',{name:/Check again/}).click(); assert.deepEqual(await command(page),{type:'retry'});
  });
  await t.test('Zen remains independently selectable on resume, alone and without Firefox',async t => {
    const page = await open(browser,t);
    await update(page,{selectedBrowser:'b1',browserName:'Zen'});
    const zen = page.locator('[data-browser-id=b1]');
    const summary = page.locator('.firefox-variants summary');
    assert.equal(await zen.isVisible(),true);
    assert.equal(await zen.getAttribute('aria-pressed'),'true');
    assert.equal(await page.locator('[data-browser-id=b0]').getAttribute('aria-pressed'),'false');
    await summary.click();
    assert.equal(await zen.isVisible(),false);
    assert.match(await summary.innerText(),/Zen selected/);
    await page.locator('#continue').click();
    assert.deepEqual(await command(page),{type:'next'});
    await update(page,{stage:'profile',browserName:'Zen',selectedBrowser:'b1'});
    assert.match(await page.locator('#profile-lead').innerText(),/Zen/);
    await update(page,{stage:'browser',selectedBrowser:'b1',browserName:'Zen'});
    assert.equal(await zen.isVisible(),true);
    for (const installed of [[browsers[1]],browsers.slice(1),[browsers[0]]]) {
      await update(page,{browsers:installed,selectedBrowser:null});
      assert.equal(await summary.count(),0);
      assert.equal(await page.locator('#browser-list > button').count(),installed.length);
      await page.locator('#browser-list > button').first().click();
      assert.deepEqual(await command(page),{type:'selectBrowser',id:installed[0].id});
    }
  });
  await t.test('step changes use restrained directional transitions and back navigation',async t => {
    const page = await open(browser,t); await update(page,{stage:'profile'});
    assert.equal(await page.locator('#profile').evaluate(element => getComputedStyle(element).animationDuration),'0.22s');
    await page.getByRole('button',{name:'Back',exact:true}).click(); assert.deepEqual(await command(page),{type:'back'});
    await update(page,{stage:'browser'});
    assert.equal(await page.locator('#browser').evaluate(element => getComputedStyle(element).animationName),'stage-back');
  });
  await t.test('Zen routing requires a separate opt-in and explains the manual registration',async t => {
    const page = await open(browser,t);
    const zen = {stage:'profile',selectedBrowser:'b1',browserName:'Zen',profileMode:null};
    await update(page,zen);
    const card = page.locator('#zen-routing-profile');
    assert.equal(await card.getAttribute('aria-pressed'),'false');
    assert.match(await card.innerText(),/turns off window sync/);
    await card.click();
    assert.deepEqual(await command(page),{type:'selectProfileMode',mode:'zenRouting'});
    await update(page,{...zen,profileMode:'zenRouting'});
    assert.equal(await card.getAttribute('aria-pressed'),'true');
    await page.getByRole('button',{name:'Create profile'}).click();
    assert.deepEqual(await command(page),{type:'next'});
    await update(page,{...zen,profileMode:'zenRouting',stage:'ready'});
    assert.equal(await page.locator('#zen-routing-help').isVisible(),true);
    await update(page,{...zen,profileMode:'fresh',stage:'ready'});
    assert.equal(await page.locator('#zen-routing-help').isVisible(),false);
    await update(page,{stage:'profile',browserName:'Firefox',profileMode:'zenRouting'});
    assert.equal(await card.isVisible(),false);
    assert.equal(await page.locator('#continue').isDisabled(),true);
  });
  await t.test('profile creation needs an explicit choice and existing profile selection',async t => {
    const page = await open(browser,t); await update(page,{stage:'profile',profileMode:null}); assert.equal(await page.locator('#continue').isDisabled(),true);
    await page.locator('#fresh-profile').click(); assert.deepEqual(await command(page),{type:'selectProfileMode',mode:'fresh'});
    await update(page,{stage:'profile',profileMode:'existing'}); assert.equal(await page.locator('#continue').isDisabled(),true);
    await page.locator('#browser-profiles').selectOption('p1'); assert.deepEqual(await command(page),{type:'selectProfile',id:'p1'});
    await update(page,{stage:'profile',profileMode:'existing',selectedProfile:'p1'});
    await page.getByRole('button',{name:'Use this profile'}).click(); assert.deepEqual(await command(page),{type:'next'});
    await update(page,{stage:'profile',profileMode:'existing',profiles:[],selectedProfile:null}); assert.equal(await page.locator('#browser-profiles').isDisabled(),true); assert.equal(await page.locator('#continue').isDisabled(),true);
  });
  await t.test('store opening is not represented as extension installation',async t => {
    const page = await open(browser,t); await update(page,{stage:'tampermonkey'});
    await page.getByRole('button',{name:/Add Tampermonkey/}).click(); assert.deepEqual(await command(page),{type:'openTampermonkey'});
    await update(page,{stage:'tampermonkey',tampermonkey:'waiting'});
    assert.match(await page.locator('#tm-status').innerText(),/Finish in/); assert.doesNotMatch(await page.locator('#tm-status-title').innerText(),/detected|confirmed/);
    await page.getByRole('button',{name:'Check installation'}).click(); assert.deepEqual(await command(page),{type:'checkTampermonkey'});
    await update(page,{stage:'tampermonkey',tampermonkey:'unknown'});
    await page.getByRole('button',{name:'I’ve installed it'}).click(); assert.deepEqual(await command(page),{type:'confirmTampermonkey'});
    await update(page,{stage:'tampermonkey',tampermonkey:'confirmed'}); assert.match(await page.locator('#tm-status-title').innerText(),/Confirmed by you/);
    await update(page,{stage:'tampermonkey'});
    await page.getByRole('button',{name:'Not now'}).click(); assert.deepEqual(await command(page),{type:'skipTampermonkey'});
  });
  await t.test('Suite needs Tampermonkey and distinguishes installer from confirmation',async t => {
    const page = await open(browser,t); await update(page,{stage:'suite',tampermonkey:'skipped'});
    assert.equal(await page.locator('#continue').isDisabled(),true); assert.match(await page.locator('#suite-status').innerText(),/needed first/);
    await page.getByRole('button',{name:'Not now'}).click(); assert.deepEqual(await command(page),{type:'skipSuite'});
    await update(page,{stage:'suite',tampermonkey:'detected'});
    await page.getByRole('button',{name:/Add Master Suite/}).click(); assert.deepEqual(await command(page),{type:'openSuite'});
    await update(page,{stage:'suite',tampermonkey:'detected',suite:'waiting'});
    assert.match(await page.locator('#suite-status').innerText(),/Review the script/);
    await page.getByRole('button',{name:'I’ve installed it'}).click(); assert.deepEqual(await command(page),{type:'confirmSuite'});
  });
  await t.test('ready screen launches, explicitly reconfigures and exposes troubleshooting separately',async t => {
    const page = await open(browser,t); await update(page,{stage:'ready',tampermonkey:'confirmed',suite:'confirmed',sponsorblock:'detected',completed:true});
    assert.equal(await page.locator('#back').isVisible(),false);
    assert.match(await page.locator('#summary-tm').innerText(),/Confirmed by you/);
    assert.equal(await page.locator('#summary-sb').innerText(),'Detected in this profile');
    await page.getByRole('button',{name:/Open YouTube/}).click(); assert.deepEqual(await command(page),{type:'finish'});
    await update(page,{stage:'ready',completed:true}); await page.getByRole('button',{name:'Change setup'}).click(); assert.deepEqual(await command(page),{type:'restart'});
    await update(page,{stage:'ready',completed:true}); await page.getByRole('button',{name:'Troubleshooting',exact:true}).click(); assert.deepEqual(await command(page),{type:'advanced'});
  });
  await t.test('SponsorBlock is independent, optional and honestly distinguishes store opening from installation',async t => {
    const page = await open(browser,t); await update(page,{stage:'sponsorblock',tampermonkey:'skipped',suite:'skipped'});
    assert.equal(await page.locator('#sponsorblock').isVisible(),true);
    assert.equal(await page.locator('.step.current').innerText().then(text => text.includes('Add-ons')),true);
    assert.equal(await page.locator('.step').count(),3);
    assert.equal(await page.locator('.step:last-child').getAttribute('aria-current'),'step');
    assert.equal(await page.locator('#continue').isEnabled(),true,'SponsorBlock does not depend on Suite or Tampermonkey');
    assert.match(await page.locator('#sponsorblock').innerText(),/independently of Master Suite/);
    await page.getByRole('button',{name:'Add SponsorBlock'}).click(); assert.deepEqual(await command(page),{type:'openSponsorBlock'});
    await update(page,{stage:'sponsorblock',sponsorblock:'waiting'});
    assert.match(await page.locator('#sb-status-copy').innerText(),/Approve the extension/);
    assert.doesNotMatch(await page.locator('#sb-status-title').innerText(),/detected|confirmed/);
    await page.getByRole('button',{name:'Check installation'}).click(); assert.deepEqual(await command(page),{type:'checkSponsorBlock'});
    await update(page,{stage:'sponsorblock',sponsorblock:'unknown'});
    await page.getByRole('button',{name:'I’ve installed it',exact:true}).click(); assert.deepEqual(await command(page),{type:'confirmSponsorBlock'});
    await update(page,{stage:'sponsorblock',sponsorblock:'confirmed'});
    assert.match(await page.locator('#sb-status-title').innerText(),/Confirmed by you/);
    await page.getByRole('button',{name:'Continue',exact:true}).click(); assert.deepEqual(await command(page),{type:'next'});
    await update(page,{stage:'sponsorblock',sponsorblock:'detected'});
    assert.equal(await page.locator('#sb-status-title').innerText(),'SponsorBlock detected');
    await page.getByRole('button',{name:'Continue',exact:true}).click(); assert.deepEqual(await command(page),{type:'next'});
    await update(page,{stage:'sponsorblock'});
    await page.getByRole('button',{name:'Not now'}).click(); assert.deepEqual(await command(page),{type:'skipSponsorBlock'});
    await update(page,{stage:'ready',sponsorblock:'skipped'}); assert.equal(await page.locator('#summary-sb').isVisible(),false);
    await update(page,{stage:'ready',sponsorblock:'confirmed'}); assert.equal(await page.locator('#summary-sb').innerText(),'Confirmed by you');
  });
  await t.test('SponsorBlock instructions match the browser and Chromium relies on explicit confirmation',async t => {
    const page = await open(browser,t);
    for (const [browserName,store,gecko] of [['Firefox','Mozilla Add-ons',true],['Zen','Mozilla Add-ons',true],['Google Chrome','Chrome Web Store',false],['Microsoft Edge','Microsoft Edge Add-ons',false],['Brave','Chrome Web Store',false]]) {
      await update(page,{stage:'sponsorblock',browserName,sponsorblock:'waiting'});
      assert.ok((await page.locator('#sb-status-copy').innerText()).includes(store));
      assert.equal(await page.locator('#continue-label').innerText(),gecko ? 'Check installation' : 'I’ve installed it');
      assert.equal(await page.getByRole('button',{name:'I’ve installed it',exact:true}).count(),1,'only one manual confirmation action is visible');
      if (!gecko) {
        assert.match(await page.locator('#sb-status-copy').innerText(),/manual confirmation/);
        await page.getByRole('button',{name:'I’ve installed it',exact:true}).click(); assert.deepEqual(await command(page),{type:'confirmSponsorBlock'});
      }
    }
    await update(page,{stage:'sponsorblock',browserName:'<img src=x onerror=alert(1)>'});
    assert.equal(await page.locator('#sponsorblock img').count(),0);
    assert.match(await page.locator('#sb-note').innerText(),/<img src=x/);
  });
  await t.test('SponsorBlock recommended and current-style settings are distinct, optional and never imported by the frontend',async t => {
    const page = await open(browser,t); await update(page,{stage:'sponsorblock'});
    assert.equal(await page.locator('#sb-template').isVisible(),false);
    await update(page,{stage:'sponsorblock',sponsorblock:'detected',sponsorblockTemplateAvailable:true});
    assert.equal(await page.getByRole('heading',{name:'Recommended settings',exact:true}).isVisible(),true);
    assert.match(await page.getByLabel('Recommended SponsorBlock behaviour').innerText(),/Automatic skip: sponsors, self-promotion and subscription or interaction prompts/);
    assert.match(await page.getByLabel('Recommended SponsorBlock behaviour').innerText(),/Manual skip: intros, outros and previews/);
    assert.match(await page.getByLabel('Recommended SponsorBlock behaviour').innerText(),/Timeline only: filler and hooks/);
    assert.match(await page.locator('#sb-template').innerText(),/in colour on the progress bar/);
    assert.match(await page.locator('#sb-template').innerText(),/Existing colours and marker visibility stay unchanged/);
    assert.match(await page.locator('#sb-import').textContent(),/exclude account IDs, channel lists and personal statistics/);
    assert.match(await page.locator('#sb-template').innerText(),/Nothing is imported automatically/);
    assert.match(await page.locator('#sb-import').textContent(),/Import\/Export All Options/);
    assert.match(await page.locator('#sb-import').textContent(),/Do not use Import\/Export All Other Data/);
    assert.match(await page.locator('#sb-template').innerText(),/Copy replaces your clipboard/);
    assert.equal(await page.locator('.preset-alternative').getAttribute('open'),null,'aggressive option is secondary and collapsed');
    assert.equal(await page.getByRole('button',{name:'Copy extended settings'}).isVisible(),false);
    assert.equal(await page.locator('#sb-recommended-status').innerText(),'');
    await page.getByRole('button',{name:'Copy recommended settings'}).click(); assert.deepEqual(await command(page),{type:'copySponsorBlockRecommendedSettings'});
    await update(page,{stage:'sponsorblock',sponsorblock:'detected',sponsorblockTemplateAvailable:true,sponsorblockRecommendedSettingsCopied:true});
    assert.match(await page.locator('#sb-recommended-status').innerText(),/Recommended settings copied/);
    assert.equal(await page.getByRole('button',{name:'Copy recommended settings'}).evaluate(element => document.activeElement === element),true,'copy feedback preserves the initiating button focus');
    assert.equal(await page.locator('.preset-alternative').getAttribute('open'),null,'copy does not expand the aggressive option');
    await page.getByText('Skip more segments',{exact:true}).click();
    assert.match(await page.locator('.preset-alternative').innerText(),/Also skip intros, outros, previews, filler and hooks automatically/);
    assert.equal(await page.locator('#sb-template-status').innerText(),'');
    await page.getByRole('button',{name:'Copy extended settings'}).click(); assert.deepEqual(await command(page),{type:'copySponsorBlockSettings'});
    await update(page,{stage:'sponsorblock',sponsorblock:'confirmed',sponsorblockTemplateAvailable:true,sponsorblockTemplateCopied:true});
    assert.match(await page.locator('#sb-template-status').innerText(),/Extended settings copied/);
    assert.equal(await page.locator('#sb-recommended-status').innerText(),'','feedback identifies which preset is currently copied');
    assert.equal(await page.getByRole('button',{name:'Copy extended settings'}).evaluate(element => document.activeElement === element),true);
    assert.equal(await page.getByRole('heading',{name:'Recommended settings',exact:true}).isVisible(),true,'recommendations remain useful after manual installation confirmation');
    assert.deepEqual(await page.evaluate(() => window.fixture.commands.map(command => command.type)),['ready','copySponsorBlockRecommendedSettings','copySponsorBlockSettings'],'copying never opens or imports settings');
  });
  await t.test('recovery and hostile error text are safe and actionable',async t => {
    const page = await open(browser,t); await update(page,{stage:'recovery',error:'<img src=x onerror=alert(1)> Browser unavailable.'});
    assert.equal(await page.locator('#recovery-error img').count(),0);
    await page.getByRole('button',{name:/Try again/}).click(); assert.deepEqual(await command(page),{type:'retry'});
    await update(page,{stage:'recovery',error:'The saved browser selection has changed. Choose Change setup to confirm which profile to use.'});
    await page.getByRole('button',{name:'Change setup',exact:true}).click(); assert.deepEqual(await command(page),{type:'restart'});
    await update(page,{stage:'browser',selectedBrowser:null,profileMode:null,selectedProfile:null});
    assert.equal(await page.locator('#browser').isVisible(),true);
    assert.equal(await page.locator('#continue-label').innerText(),'Continue');
    await update(page,{stage:'recovery',error:'The saved settings are malformed and have not been replaced.'});
    await page.getByRole('button',{name:'Open troubleshooting'}).click(); assert.deepEqual(await command(page),{type:'advanced'});
    await update(page,{stage:'unrecognised'}); assert.equal(await page.locator('#recovery').isVisible(),true);
  });
  await t.test('blocked storage only offers safe recovery actions and a missing profile list has a retry', async t => {
    const page = await open(browser,t);
    await update(page,{stage:'recovery',storageBlocked:true,error:'Unable to read settings.'});
    assert.equal(await page.locator('#manage-profiles').isVisible(),false);
    assert.equal(await page.locator('#recovery-restart').isVisible(),false);
    assert.equal(await page.locator('#continue').isEnabled(),true);
    await update(page,{stage:'profile',profiles:[],profileMode:'existing'});
    assert.equal(await page.locator('#existing-profile').isDisabled(),true);
    assert.equal(await page.locator('#fresh-profile').isEnabled(),true);
    await page.locator('#retry-profile').click();
    assert.deepEqual(await command(page),{type:'retry'});
  });
  await t.test('profile manager is explicit, safely renders labels and filters without native actions',async t => {
    const page = await open(browser,t); await update(page);
    await page.getByRole('button',{name:'Manage profiles',exact:true}).click(); assert.deepEqual(await command(page),{type:'manageProfiles'});
    await update(page,{stage:'profiles'});
    assert.equal(await page.locator('#profiles-title').evaluate(element => document.activeElement === element),true);
    assert.equal(await page.locator('#topline').isVisible(),false);
    assert.equal(await page.locator('#continue').isVisible(),false);
    assert.equal(await page.locator('.managed-card').count(),3);
    assert.match(await page.locator('.managed-card').first().innerText(),/App-owned.*Available.*Default.*Black compact appearance/s);
    assert.match(await page.locator('.managed-card').nth(1).innerText(),/Linked profile/);
    assert.equal(await page.locator('.managed-card').nth(2).getByRole('button',{name:'Open',exact:true}).isDisabled(),true);
    const before = await page.evaluate(() => window.fixture.commands.length);
    await page.getByLabel('Browser',{exact:true}).selectOption('Firefox'); assert.equal(await page.locator('.managed-card').count(),1);
    assert.equal(await page.evaluate(() => window.fixture.commands.length),before,'filter is local only');
    await page.getByLabel('Browser',{exact:true}).selectOption('all');
    await update(page,{stage:'profiles',managedProfiles:[{...managedProfiles[0],name:'<img src=x onerror=alert(1)>',profileName:'<script>private</script>'}]});
    assert.equal(await page.locator('#managed-list img,#managed-list script').count(),0);
    assert.match(await page.locator('#managed-list').innerText(),/<img src=x/);
    await page.getByRole('button',{name:'Back',exact:true}).click(); assert.deepEqual(await command(page),{type:'back'});
  });
  await t.test('manager opening, naming, default and shortcuts send only opaque identifiers',async t => {
    const page = await open(browser,t); await update(page,{stage:'profiles'});
    await page.locator('.managed-card').first().getByRole('button',{name:'Open',exact:true}).click(); assert.deepEqual(await command(page),{type:'openManagedProfile',id:managedProfiles[0].id});
    await update(page,{stage:'profiles'}); await page.locator('.managed-card').first().getByRole('button',{name:'Rename',exact:true}).click();
    assert.equal(await page.getByLabel('Setup name',{exact:true}).inputValue(),'Family YouTube');
    await page.getByLabel('Setup name',{exact:true}).fill('Living room YouTube');
    await page.getByRole('button',{name:'Save name',exact:true}).click(); assert.deepEqual(await command(page),{type:'renameManagedProfile',id:managedProfiles[0].id,name:'Living room YouTube'});
    await update(page,{stage:'profiles',managedProfiles:[{...managedProfiles[0],name:'Living room YouTube'},...managedProfiles.slice(1)]});
    assert.equal(await page.locator('#manager-rename').isVisible(),false);
    assert.equal(await page.locator('.managed-card').first().getByRole('button',{name:'Rename',exact:true}).evaluate(element => document.activeElement === element),true);
    await page.locator('.managed-card').nth(1).getByRole('button',{name:'Set default',exact:true}).click(); assert.deepEqual(await command(page),{type:'defaultManagedProfile',id:managedProfiles[1].id});
    await update(page,{stage:'profiles'}); await page.locator('.managed-card').first().getByRole('button',{name:'Create desktop and Start shortcuts'}).click(); assert.deepEqual(await command(page),{type:'createManagedProfileShortcuts',id:managedProfiles[0].id});
    await update(page,{stage:'profiles'}); await page.getByRole('button',{name:'New setup',exact:true}).click(); assert.deepEqual(await command(page),{type:'newManagedProfile'});
    assert.equal(await page.locator('[data-command=restartSetup]').count(),0);
  });
  await t.test('bulk removal and owned-data deletion are separate and await native confirmation',async t => {
    const page = await open(browser,t); await update(page,{stage:'profiles'});
    assert.equal(await page.getByRole('button',{name:'Remove selected setups'}).isDisabled(),true);
    await page.getByRole('checkbox',{name:'Select Family YouTube',exact:true}).check();
    assert.equal(await page.getByRole('button',{name:'Delete selected owned data'}).isEnabled(),true);
    await page.getByRole('checkbox',{name:'Select Chrome YouTube',exact:true}).check();
    assert.equal(await page.getByRole('button',{name:'Delete selected owned data'}).isDisabled(),true,'linked data cannot be selected for deletion');
    await page.getByRole('button',{name:'Remove selected setups'}).click(); assert.deepEqual(await command(page),{type:'removeManagedProfiles',ids:[managedProfiles[0].id,managedProfiles[1].id]});
    await update(page,{stage:'profiles'}); assert.equal(await page.locator('.managed-card').count(),3,'cancelled confirmation does not claim removal');
    await page.getByRole('checkbox',{name:'Select Chrome YouTube',exact:true}).uncheck();
    await page.getByRole('button',{name:'Delete selected owned data'}).click(); assert.deepEqual(await command(page),{type:'deleteManagedProfiles',ids:[managedProfiles[0].id]});
    await update(page,{stage:'profiles',managedProfiles:managedProfiles.slice(1)}); assert.equal(await page.locator('#manager-selected').innerText(),'0 selected');
    assert.match(await page.locator('#profiles').innerText(),/sign-in, extensions and local settings/);
    assert.match(await page.locator('#profiles').innerText(),/RemovedProfiles recovery folder; it is not permanently erased/);
    assert.doesNotMatch(await page.locator('#profiles').innerText(),/when supported/);
  });
  await t.test('startup ownership is explicit and manager errors remain plain text',async t => {
    const page = await open(browser,t); await update(page,{stage:'profiles'});
    await page.getByRole('checkbox',{name:'Start YouTube Router with Windows'}).check(); assert.deepEqual(await command(page),{type:'setStartup',enabled:true});
    await update(page,{stage:'profiles',startupState:'owned'}); assert.equal(await page.locator('#manager-startup').isChecked(),true);
    await page.getByRole('checkbox',{name:'Start YouTube Router with Windows'}).uncheck(); assert.deepEqual(await command(page),{type:'setStartup',enabled:false});
    for (const startupState of ['foreign','unavailable']) { await update(page,{stage:'profiles',startupState}); assert.equal(await page.locator('#manager-startup').isDisabled(),true); }
    await update(page,{stage:'profiles',managerError:'<img src=x onerror=alert(1)> Could not load profiles.'});
    assert.equal(await page.locator('#error-banner img').count(),0); assert.match(await page.locator('#error-banner').innerText(),/Could not load profiles/);
  });
  await t.test('reduced motion removes transitions and all screens stay usable at target sizes',async t => {
    const page = await open(browser,t,{width:960,height:720},{reducedMotion:'reduce'});
    mkdirSync(review,{recursive:true});
    for (const viewport of [{width:960,height:720},{width:800,height:620},{width:640,height:496},{width:480,height:360},{width:400,height:310}]) {
      await page.setViewportSize(viewport);
      for (const stage of ['browser','profile','tampermonkey','suite','sponsorblock','ready','recovery','profiles']) {
        await update(page,{stage,tampermonkey:stage === 'suite' ? 'detected' : 'notStarted',sponsorblockTemplateAvailable:stage === 'sponsorblock',error:stage === 'recovery' ? 'The selected browser could not be opened. Check that it is still installed, then try again.' : null});
        const dimensions = await page.evaluate(() => ({width:innerWidth,scroll:document.documentElement.scrollWidth}));
        assert.ok(dimensions.scroll <= dimensions.width,`${stage} has horizontal overflow at ${viewport.width}`);
        assert.doesNotMatch(await page.locator('body').innerText(),/Step \d of \d|Make yourself at home|(?:^|\n)Your browser\.\s*Your YouTube\.(?:\n|$)/i);
        const stepIndex = setupSteps.indexOf(stage);
        assert.equal(await page.locator('.step[aria-current="step"]').count(),stepIndex >= 0 ? 1 : 0);
        assert.equal(await page.locator('#topline').isVisible(),stepIndex >= 0);
        assert.equal(await page.locator('#'+stage).evaluate(element => getComputedStyle(element).animationDuration),'0s');
        const action = page.locator(stage === 'profiles' ? '#back' : '#continue');
        await action.scrollIntoViewIfNeeded();
        assert.ok(await action.isVisible());
        if (viewport.width >= 800) {
          const footer = await page.locator('.footer').boundingBox();
          assert.ok(footer.y + footer.height <= viewport.height + 1,`footer clipped for ${stage}`);
          await page.locator('#content').evaluate(element => { element.scrollTop = 0; });
          await page.screenshot({path:fileURLToPath(new URL(`${process.env.YT_SUITE_TEST_BROWSER || 'firefox'}-${viewport.width}-${stage}.png`,review))});
        }
      }
    }
    await page.setViewportSize({width:960,height:720});
    await update(page,{stage:'browser',selectedBrowser:'b1',browserName:'Zen'});
    await page.screenshot({path:fileURLToPath(new URL(`${process.env.YT_SUITE_TEST_BROWSER || 'firefox'}-960-zen.png`,review))});
    for (const patch of [
      {stage:'profile',profileMode:'existing',selectedProfile:'p0'},
      {stage:'tampermonkey',tampermonkey:'waiting'},
      {stage:'tampermonkey',tampermonkey:'unknown'},
      {stage:'tampermonkey',tampermonkey:'detected'},
      {stage:'suite',tampermonkey:'detected',suite:'waiting'},
      {stage:'suite',tampermonkey:'skipped'},
      {stage:'sponsorblock',sponsorblock:'waiting',sponsorblockTemplateAvailable:true},
      {stage:'sponsorblock',sponsorblock:'detected',sponsorblockTemplateAvailable:true,sponsorblockTemplateCopied:true},
      {stage:'sponsorblock',browserName:'Microsoft Edge',sponsorblock:'unknown',sponsorblockTemplateAvailable:true},
    ]) {
      await update(page,patch);
      await page.screenshot({path:fileURLToPath(new URL(`${process.env.YT_SUITE_TEST_BROWSER || 'firefox'}-960-${patch.stage}-${patch.profileMode || patch.suite || patch.sponsorblock || patch.tampermonkey}.png`,review))});
    }
  });
});
