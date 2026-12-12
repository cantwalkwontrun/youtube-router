import assert from 'node:assert/strict';
import { readFileSync, mkdirSync } from 'node:fs';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { launchFixtureBrowser } from './fixture-browser.mjs';

const source = readFileSync(new URL('../assets/onboarding/index.html', import.meta.url), 'utf8');
const review = new URL('../.build/onboarding-review/', import.meta.url);
const browsers = [
  {id:'b0',name:'Firefox',description:'Firefox browser',experimental:false},
  {id:'b1',name:'Zen',description:'A quieter browser',experimental:false},
  {id:'b2',name:'Google Chrome',description:'Chromium browser',experimental:false},
  {id:'b3',name:'Microsoft Edge',description:'Chromium browser',experimental:false},
];
const managedProfiles = [
  {id:'00000000000000000000000000000001',name:'Family YouTube',browser:'Firefox',profileName:'Fresh YouTube profile',isDefault:true,owned:true,available:true,appearance:'blackCompact'},
  {id:'00000000000000000000000000000002',name:'Chrome YouTube',browser:'Chrome',profileName:'Existing browser profile',isDefault:false,owned:false,available:true,appearance:'browserDefault'},
  {id:'00000000000000000000000000000003',name:'Zen YouTube',browser:'Zen',profileName:'Fresh Zen profile',isDefault:false,owned:true,available:false,appearance:'browserDefault'},
];
const base = {
  stage:'welcome',browsers,profiles:[{id:'p0',name:'Personal'},{id:'p1',name:'YouTube'}],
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
  await t.test('welcome is ready, keyboard usable and sends no external requests',async t => {
    const page = await open(browser,t); await update(page);
    assert.equal(await page.locator('html').getAttribute('lang'),'en-GB');
    assert.equal(await page.locator('#topline').isVisible(),false,'welcome header is removed without reserving its height');
    assert.doesNotMatch(source,/Welcome to Master Suite|A space of your own|A few simple choices|You can skip the extras\./i);
    assert.equal(await page.locator('#welcome .eyebrow, #footer-note').count(),0);
    assert.equal(await page.locator('#welcome-title').evaluate(element => document.activeElement === element),true);
    await page.keyboard.press('Tab'); assert.equal(await page.locator('#manage-profiles').evaluate(element => document.activeElement === element),true);
    await page.keyboard.press('Tab'); assert.equal(await page.locator('#continue').evaluate(element => document.activeElement === element),true);
    await page.keyboard.press('Enter'); assert.deepEqual(await command(page),{type:'next'});
    assert.equal(await page.locator('#main').getAttribute('aria-busy'),'true');
    await page.locator('#continue').evaluate(element => element.click());
    assert.equal(await page.evaluate(() => window.fixture.commands.length),2,'pending commands cannot be double-submitted');
  });
  await t.test('browser selection is required, opaque and never interpreted as HTML',async t => {
    const page = await open(browser,t); await update(page,{stage:'browser',selectedBrowser:null});
    assert.equal(await page.locator('#continue').isDisabled(),true);
    await page.getByRole('button',{name:/Zen A quieter browser/}).click(); assert.deepEqual(await command(page),{type:'selectBrowser',id:'b1'});
    await update(page,{stage:'browser',selectedBrowser:'b1'}); assert.equal(await page.locator('#continue').isEnabled(),true);
    assert.equal(await page.getByRole('button',{name:/Zen A quieter browser/}).evaluate(element => document.activeElement === element),true,'selection preserves keyboard focus');
    await update(page,{stage:'browser',browsers:[{id:'b0',name:'<img src=x onerror=alert(1)>',description:'<script>bad</script>',experimental:false}]});
    assert.equal(await page.locator('#browser-list img, #browser-list script').count(),0);
    assert.match(await page.locator('#browser-list').innerText(),/<img src=x/);
    await update(page,{stage:'browser',browsers:[],selectedBrowser:null});
    await page.getByRole('button',{name:/Check again/}).click(); assert.deepEqual(await command(page),{type:'retry'});
  });
  await t.test('wizard keeps only useful headings while progress remains accessible and right-aligned',async t => {
    const page = await open(browser,t);
    assert.doesNotMatch(source,/Make yourself at home|A place for your videos|A little help getting started|Your browser\.<br>Your YouTube\.|A dedicated space for watching|Optional · Step/i);
    assert.equal(await page.locator('.eyebrow,.rail-heading,.rail-copy,.step-label,#step-label').count(),0);
    for (const stage of ['welcome',...setupSteps,'ready','recovery']) {
      await update(page,{stage});
      assert.doesNotMatch(await page.locator('body').innerText(),/Step \d of \d|Make yourself at home|(?:^|\n)Your browser\.\s*Your YouTube\.(?:\n|$)/i);
      assert.equal(await page.locator('#'+stage+' h1').isVisible(),true);
      assert.equal(await page.locator('.brand').isVisible(),true);
      assert.equal(await page.locator('.rail-bottom').isVisible(),true);
      assert.equal(await page.locator('[data-rail-step]').count(),5);
      const index = setupSteps.indexOf(stage), progress = page.locator('#setup-progress');
      assert.equal(await progress.getAttribute('role'),'progressbar');
      assert.equal(await progress.getAttribute('aria-label'),index >= 0 ? `Setup progress: step ${index + 1} of 5` : stage === 'ready' ? 'Setup complete' : stage === 'recovery' ? 'Setup needs attention' : 'Setup not started');
      assert.equal(await progress.getAttribute('aria-valuenow'),stage === 'recovery' ? null : String(stage === 'ready' ? 5 : Math.max(0,index + 1)));
      assert.equal(await page.locator('[data-rail-step][aria-current="step"]').count(),index >= 0 ? 1 : 0);
      if (index >= 0) assert.equal(await page.locator(`[data-rail-step="${stage}"]`).getAttribute('aria-current'),'step');
      assert.equal(await progress.locator('span.active').count(),stage === 'ready' ? 5 : Math.max(0,index + 1));
      if (stage !== 'welcome') {
        const alignment = await page.locator('#topline').evaluate(element => {const bar = element.querySelector('.progress').getBoundingClientRect(); return {right:bar.right, expected:element.getBoundingClientRect().right-parseFloat(getComputedStyle(element).paddingRight)};});
        assert.ok(Math.abs(alignment.right - alignment.expected) <= 1,'progress stays at the right edge');
      }
    }
    assert.deepEqual(await page.locator('.addon-label').allTextContents(),['Optional','Optional','Optional']);
    const brand = await page.locator('.brand').boundingBox(), firstStep = await page.locator('[data-rail-step]').first().boundingBox();
    assert.ok(firstStep.y - brand.y - brand.height <= 40,'no reserved rail-intro gap remains');
  });
  await t.test('step changes use restrained directional transitions and back navigation',async t => {
    const page = await open(browser,t); await update(page,{stage:'profile'});
    assert.equal(await page.locator('#profile').evaluate(element => getComputedStyle(element).animationDuration),'0.22s');
    await page.getByRole('button',{name:'Back',exact:true}).click(); assert.deepEqual(await command(page),{type:'back'});
    await update(page,{stage:'browser'});
    assert.equal(await page.locator('#browser').evaluate(element => getComputedStyle(element).animationName),'stage-back');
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
    await page.getByRole('button',{name:/Yes, add Tampermonkey/}).click(); assert.deepEqual(await command(page),{type:'openTampermonkey'});
    await update(page,{stage:'tampermonkey',tampermonkey:'waiting'});
    assert.match(await page.locator('#tm-status').innerText(),/Finish the installation/); assert.doesNotMatch(await page.locator('#tm-status-title').innerText(),/detected|confirmed/);
    await page.getByRole('button',{name:'Check installation'}).click(); assert.deepEqual(await command(page),{type:'checkTampermonkey'});
    await update(page,{stage:'tampermonkey',tampermonkey:'unknown'});
    await page.getByRole('button',{name:'I’ve installed it'}).click(); assert.deepEqual(await command(page),{type:'confirmTampermonkey'});
    await update(page,{stage:'tampermonkey',tampermonkey:'confirmed'}); assert.match(await page.locator('#tm-status-copy').innerText(),/not an automatic installation check/);
    await page.getByRole('button',{name:'Not now'}).click(); assert.deepEqual(await command(page),{type:'skipTampermonkey'});
  });
  await t.test('Suite needs Tampermonkey and distinguishes installer from confirmation',async t => {
    const page = await open(browser,t); await update(page,{stage:'suite',tampermonkey:'skipped'});
    assert.equal(await page.locator('#continue').isDisabled(),true); assert.match(await page.locator('#suite-status').innerText(),/needed first/);
    await page.getByRole('button',{name:'Not now'}).click(); assert.deepEqual(await command(page),{type:'skipSuite'});
    await update(page,{stage:'suite',tampermonkey:'detected'});
    await page.getByRole('button',{name:/Yes, add Master Suite/}).click(); assert.deepEqual(await command(page),{type:'openSuite'});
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
    assert.equal(await page.locator('#setup-progress').getAttribute('aria-label'),'Setup progress: step 5 of 5');
    assert.equal(await page.locator('.progress span').count(),5);
    assert.equal(await page.locator('[data-rail-step="sponsorblock"]').getAttribute('aria-current'),'step');
    assert.equal(await page.locator('#continue').isEnabled(),true,'SponsorBlock does not depend on Suite or Tampermonkey');
    assert.match(await page.locator('#sponsorblock').innerText(),/does not need Tampermonkey or Master Suite/);
    await page.getByRole('button',{name:'Yes, add SponsorBlock'}).click(); assert.deepEqual(await command(page),{type:'openSponsorBlock'});
    await update(page,{stage:'sponsorblock',sponsorblock:'waiting'});
    assert.match(await page.locator('#sb-status-copy').innerText(),/Opening the store does not install/);
    assert.doesNotMatch(await page.locator('#sb-status-title').innerText(),/detected|confirmed/);
    await page.getByRole('button',{name:'Check installation'}).click(); assert.deepEqual(await command(page),{type:'checkSponsorBlock'});
    await update(page,{stage:'sponsorblock',sponsorblock:'unknown'});
    await page.getByRole('button',{name:'I’ve installed it',exact:true}).click(); assert.deepEqual(await command(page),{type:'confirmSponsorBlock'});
    await update(page,{stage:'sponsorblock',sponsorblock:'confirmed'});
    assert.match(await page.locator('#sb-status-copy').innerText(),/not an automatic installation check/);
    await page.getByRole('button',{name:'Continue',exact:true}).click(); assert.deepEqual(await command(page),{type:'next'});
    await update(page,{stage:'sponsorblock',sponsorblock:'detected'});
    assert.equal(await page.locator('#sb-status-title').innerText(),'SponsorBlock detected');
    await page.getByRole('button',{name:'Continue',exact:true}).click(); assert.deepEqual(await command(page),{type:'next'});
    await update(page,{stage:'sponsorblock'});
    await page.getByRole('button',{name:'Not now'}).click(); assert.deepEqual(await command(page),{type:'skipSponsorBlock'});
    await update(page,{stage:'ready',sponsorblock:'skipped'}); assert.equal(await page.locator('#summary-sb').innerText(),'Not checked during this setup');
    await update(page,{stage:'ready',sponsorblock:'confirmed'}); assert.equal(await page.locator('#summary-sb').innerText(),'Confirmed by you');
  });
  await t.test('SponsorBlock instructions match the browser and Chromium relies on explicit confirmation',async t => {
    const page = await open(browser,t);
    for (const [browserName,store,gecko] of [['Firefox','Mozilla Add-ons',true],['Zen','Mozilla Add-ons',true],['Google Chrome','Chrome Web Store',false],['Microsoft Edge','Microsoft Edge Add-ons',false],['Brave','Chrome Web Store',false]]) {
      await update(page,{stage:'sponsorblock',browserName,sponsorblock:'waiting'});
      assert.equal(await page.locator('#sb-store-instruction').innerText(),`Open SponsorBlock in ${store} for ${browserName}.`);
      assert.equal(await page.locator('#continue-label').innerText(),gecko ? 'Check installation' : 'I’ve installed it');
      assert.equal(await page.getByRole('button',{name:'I’ve installed it',exact:true}).count(),1,'only one manual confirmation action is visible');
      if (!gecko) {
        assert.match(await page.locator('#sb-return-instruction').innerText(),/Automatic installation checking is not available/);
        await page.getByRole('button',{name:'I’ve installed it',exact:true}).click(); assert.deepEqual(await command(page),{type:'confirmSponsorBlock'});
      }
    }
    await update(page,{stage:'sponsorblock',browserName:'<img src=x onerror=alert(1)>'});
    assert.equal(await page.locator('#sponsorblock img').count(),0);
    assert.match(await page.locator('#sb-store-instruction').innerText(),/<img src=x/);
  });
  await t.test('SponsorBlock recommended and current-style settings are distinct, optional and never imported by the frontend',async t => {
    const page = await open(browser,t); await update(page,{stage:'sponsorblock'});
    assert.equal(await page.locator('#sb-template').isVisible(),false);
    await update(page,{stage:'sponsorblock',sponsorblock:'detected',sponsorblockTemplateAvailable:true});
    assert.equal(await page.getByRole('heading',{name:'Recommended settings',exact:true}).isVisible(),true);
    assert.match(await page.getByLabel('Recommended SponsorBlock behaviour').innerText(),/Automatic skip: sponsors, self-promotion and subscription or interaction prompts/);
    assert.match(await page.getByLabel('Recommended SponsorBlock behaviour').innerText(),/Manual skip: intros, outros and previews/);
    assert.match(await page.getByLabel('Recommended SponsorBlock behaviour').innerText(),/Timeline only: filler and hooks remain marked, but are not skipped automatically/);
    assert.match(await page.locator('#sb-template').innerText(),/Compact automatic-skip notices stay visible so you can undo a skip; whole-video skipping is manual/);
    assert.match(await page.locator('#sb-template').innerText(),/enabled segments are marked in colour on the video’s progress bar wherever segment data is available/);
    assert.match(await page.locator('#sb-template').innerText(),/Existing custom colours and marker visibility are left unchanged/);
    assert.match(await page.locator('#sb-template').innerText(),/exclude account IDs, channel lists and personal statistics/);
    assert.match(await page.locator('#sb-template').innerText(),/No settings are imported automatically/);
    assert.match(await page.locator('#sb-template').innerText(),/Import\/Export All Options/);
    assert.match(await page.locator('#sb-template').innerText(),/Do not use Import\/Export All Other Data/);
    assert.match(await page.locator('#sb-template').innerText(),/Copying replaces your current clipboard/);
    assert.equal(await page.locator('.preset-alternative').getAttribute('open'),null,'aggressive option is secondary and collapsed');
    assert.equal(await page.getByRole('button',{name:'Copy current-style settings'}).isVisible(),false);
    assert.equal(await page.locator('#sb-recommended-status').innerText(),'');
    await page.getByRole('button',{name:'Copy recommended settings'}).click(); assert.deepEqual(await command(page),{type:'copySponsorBlockRecommendedSettings'});
    await update(page,{stage:'sponsorblock',sponsorblock:'detected',sponsorblockTemplateAvailable:true,sponsorblockRecommendedSettingsCopied:true});
    assert.match(await page.locator('#sb-recommended-status').innerText(),/Recommended settings copied/);
    assert.equal(await page.getByRole('button',{name:'Copy recommended settings'}).evaluate(element => document.activeElement === element),true,'copy feedback preserves the initiating button focus');
    assert.equal(await page.locator('.preset-alternative').getAttribute('open'),null,'copy does not expand the aggressive option');
    await page.getByText('Current-style preset (more aggressive)',{exact:true}).click();
    assert.match(await page.locator('.preset-alternative').innerText(),/automatically skips sponsors, self-promotion, interaction prompts, intros, outros, previews, filler and hooks/);
    assert.equal(await page.locator('#sb-template-status').innerText(),'');
    await page.getByRole('button',{name:'Copy current-style settings'}).click(); assert.deepEqual(await command(page),{type:'copySponsorBlockSettings'});
    await update(page,{stage:'sponsorblock',sponsorblock:'confirmed',sponsorblockTemplateAvailable:true,sponsorblockTemplateCopied:true});
    assert.match(await page.locator('#sb-template-status').innerText(),/Current-style settings copied.*not the recommended settings/);
    assert.equal(await page.locator('#sb-recommended-status').innerText(),'','feedback identifies which preset is currently copied');
    assert.equal(await page.getByRole('button',{name:'Copy current-style settings'}).evaluate(element => document.activeElement === element),true);
    assert.equal(await page.getByRole('heading',{name:'Recommended settings',exact:true}).isVisible(),true,'recommendations remain useful after manual installation confirmation');
    assert.deepEqual(await page.evaluate(() => window.fixture.commands.map(command => command.type)),['ready','copySponsorBlockRecommendedSettings','copySponsorBlockSettings'],'copying never opens or imports settings');
  });
  await t.test('recovery and hostile error text are safe and actionable',async t => {
    const page = await open(browser,t); await update(page,{stage:'recovery',error:'<img src=x onerror=alert(1)> Browser unavailable.'});
    assert.equal(await page.locator('#recovery-error img').count(),0);
    await page.getByRole('button',{name:/Try again/}).click(); assert.deepEqual(await command(page),{type:'retry'});
    await update(page,{stage:'recovery',error:'The saved browser selection has changed. Choose Change setup to confirm which profile to use.'});
    await page.getByRole('button',{name:'Change setup',exact:true}).click(); assert.deepEqual(await command(page),{type:'restart'});
    await update(page,{stage:'welcome',selectedBrowser:null,profileMode:null,selectedProfile:null});
    assert.equal(await page.locator('#welcome').isVisible(),true);
    assert.equal(await page.locator('#continue-label').innerText(),'Get started');
    await update(page,{stage:'recovery',error:'The saved settings are malformed and have not been replaced.'});
    await page.getByRole('button',{name:'Open troubleshooting'}).click(); assert.deepEqual(await command(page),{type:'advanced'});
    await update(page,{stage:'unrecognised'}); assert.equal(await page.locator('#recovery').isVisible(),true);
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
    await update(page,{stage:'profiles'}); await page.getByRole('button',{name:'Run setup again',exact:true}).click(); assert.deepEqual(await command(page),{type:'restartSetup'});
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
      for (const stage of ['welcome','browser','profile','tampermonkey','suite','sponsorblock','ready','recovery','profiles']) {
        await update(page,{stage,tampermonkey:stage === 'suite' ? 'detected' : 'notStarted',sponsorblockTemplateAvailable:stage === 'sponsorblock',error:stage === 'recovery' ? 'The selected browser could not be opened. Check that it is still installed, then try again.' : null});
        const dimensions = await page.evaluate(() => ({width:innerWidth,scroll:document.documentElement.scrollWidth}));
        assert.ok(dimensions.scroll <= dimensions.width,`${stage} has horizontal overflow at ${viewport.width}`);
        assert.doesNotMatch(await page.locator('body').innerText(),/Step \d of \d|Make yourself at home|(?:^|\n)Your browser\.\s*Your YouTube\.(?:\n|$)/i);
        const stepIndex = setupSteps.indexOf(stage);
        assert.equal(await page.locator('[data-rail-step][aria-current="step"]').count(),stepIndex >= 0 ? 1 : 0);
        assert.equal(await page.locator('#setup-progress').getAttribute('aria-label'),stepIndex >= 0 ? `Setup progress: step ${stepIndex + 1} of 5` : stage === 'profiles' ? 'Profile manager' : stage === 'ready' ? 'Setup complete' : stage === 'recovery' ? 'Setup needs attention' : 'Setup not started');
        assert.equal(await page.locator('#'+stage).evaluate(element => getComputedStyle(element).animationDuration),'0s');
        const action = page.locator(stage === 'profiles' ? '#back' : '#continue');
        await action.scrollIntoViewIfNeeded();
        assert.ok(await action.isVisible());
        if (viewport.width >= 800) {
          const footer = await page.locator('.footer').boundingBox();
          assert.ok(footer.y + footer.height <= viewport.height + 1,`footer clipped for ${stage}`);
          const rail = await page.locator('.rail').boundingBox(), railBottom = await page.locator('.rail-bottom').boundingBox();
          assert.ok(railBottom.y + railBottom.height <= rail.y + rail.height,`five-step rail footer clipped for ${stage}`);
          await page.locator('#content').evaluate(element => { element.scrollTop = 0; });
          await page.screenshot({path:fileURLToPath(new URL(`${viewport.width}-${stage}.png`,review))});
        }
      }
    }
    await page.setViewportSize({width:960,height:720});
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
      await page.screenshot({path:fileURLToPath(new URL(`960-${patch.stage}-${patch.profileMode || patch.suite || patch.sponsorblock || patch.tampermonkey}.png`,review))});
    }
  });
});
