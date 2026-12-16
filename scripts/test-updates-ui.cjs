// Focused update checks use the same built UI and catalog fixture as the desktop suite.
const assert = require('node:assert/strict');
module.exports = async function testUpdates(page, url) {
  const ready = () => page.waitForFunction(() => window.listeners['open-preferences'] && !document.querySelector('#app-shell').inert);
  const preferences = async () => {
    await page.evaluate(() => window.listeners['open-preferences']({payload:null}));
    await page.click('#preferences-updates');
  };
  const status = text => page.waitForFunction(text => document.querySelector('#update-status').textContent.includes(text), text);
  const count = command => page.evaluate(command => calls.filter(call => call.command === command).length, command);
  await page.goto(url); await ready(); await preferences();
  assert.equal(await page.locator('#app-version').textContent(), 'OpenRoom 0.7.9');
  await status('最新');
  assert.equal(await page.locator('#auto-update').isChecked(), true, 'enabled by default');
  assert.equal(await count('check_app_update'), 1, 'one background check at startup');
  await page.click('#mcp-close'); await preferences();
  assert.equal(await count('check_app_update'), 1, 'opening settings must not repeat the startup check');
  await page.click('#check-update'); await status('最新');
  assert.equal(await page.locator('#install-update').count(), 0);
  await page.evaluate(() => window.failUpdateCheck = true);
  await page.click('#check-update'); await status('Injected network failure');
  assert.equal(await page.locator('#install-update').count(), 0);
  await page.evaluate(() => {
    window.failUpdateCheck = false;
    window.availableUpdate = {version:'0.8.0',notes:'<script>throw Error("untrusted")</script>\nRelease notes'};
  });
  await page.click('#check-update'); await status('0.8.0');
  assert.equal(await page.locator('#update-notes script').count(), 0, 'release notes are plain text');
  await page.click('#mcp-close');
  await page.click('#module-develop');
  await page.waitForFunction(() => document.querySelector('#full-image').src.includes('develop-'));
  await page.evaluate(() => {
    window.failDevelopSave = true;
    const input = document.querySelector('#develop-exposure-value');
    input.value='1.25'; input.dispatchEvent(new Event('input',{bubbles:true})); input.dispatchEvent(new Event('change',{bubbles:true}));
  });
  await preferences(); await page.click('#install-update'); await status('保存できません');
  assert.equal(await count('install_app_update'), 0, 'failed edit saves must prevent replacement');
  assert.equal(await count('restart_catalog'), 0);
  await page.evaluate(() => { window.failDevelopSave = false; window.holdUpdate = true; window.failUpdateInstall = true; });
  await page.click('#install-update');
  await page.waitForFunction(() => window.releaseUpdate);
  await page.keyboard.press('Escape');
  assert.equal(await page.locator('#preferences-dialog').isVisible(), true, 'update dialog cannot close during replacement');
  assert.equal(await page.locator('#mcp-close').isDisabled(), true);
  assert.equal(await page.locator('#check-update').isDisabled(), true);
  assert.equal(await page.locator('#app-shell').evaluate(element => element.inert), true);
  await page.evaluate(() => window.listeners['update-progress']({payload:{downloaded:50,total:100}}));
  await status('50%');
  await page.evaluate(() => window.releaseUpdate()); await status('Injected signature failure');
  assert.equal(await count('restart_catalog'), 0, 'verification failure must not restart');
  assert.equal(await page.locator('#app-shell').evaluate(element => element.inert), false);
  await page.evaluate(() => { window.holdUpdate = false; window.failUpdateInstall = false; window.failRestart = true; });
  await page.click('#install-update'); await status('Injected restart failure');
  assert.equal(await page.locator('#install-update').textContent(), '再起動');
  const installs = await count('install_app_update');
  await page.evaluate(() => window.failRestart = false);
  await page.click('#install-update'); await page.waitForFunction(() => calls.filter(c => c.command === 'restart_catalog').length === 2);
  assert.equal(await count('install_app_update'), installs, 'restart retry must not download or replace again');
  const operations = await page.evaluate(() => calls.filter(c => ['save_develop','install_app_update','restart_catalog'].includes(c.command)));
  const firstInstall = operations.findIndex(c => c.command === 'install_app_update');
  assert.equal(operations[firstInstall-1].command, 'save_develop', 'save edits before installation');
  assert.equal(operations[firstInstall-1].args.settings.exposure, 1.25);
  await page.setViewportSize({width:900,height:600});
  assert.equal(await page.locator('#preferences-dialog').evaluate(element => element.scrollWidth <= element.clientWidth), true);
  if (process.env.AE_UPDATE_SCREENSHOT) await page.screenshot({path:process.env.AE_UPDATE_SCREENSHOT});
  await page.evaluate(() => localStorage.setItem('test-language', 'en'));
  await page.reload(); await ready(); await preferences();
  assert.equal(await page.locator('#update-title').textContent(), 'Version and Updates');
  await page.click('#check-update'); await status('up to date');
  assert.match(await page.locator('label:has(#auto-update)').textContent(), /Install updates automatically at startup/);
  await page.uncheck('#auto-update');
  await page.waitForFunction(() => localStorage.getItem('test-auto-update') === 'false');
  await page.evaluate(() => { sessionStorage.removeItem('test-startup-checked'); localStorage.removeItem('test-language'); });
  await page.reload(); await ready(); await preferences();
  await page.waitForFunction(() => !document.querySelector('#auto-update').disabled);
  assert.equal(await page.locator('#auto-update').isChecked(), false);
  assert.equal(await count('check_app_update'), 0, 'off persists across startup and prevents network access');
  await page.evaluate(() => window.failAutoUpdateSave = true);
  await page.click('#auto-update');
  await page.waitForFunction(() => document.querySelector('#auto-update-status').textContent.includes('Injected preference save failure'));
  assert.equal(await page.locator('#auto-update').isChecked(), false, 'failed save restores the stored setting');
  await page.evaluate(() => window.failAutoUpdateSave = false);
  await page.check('#auto-update');
  await page.waitForFunction(() => localStorage.getItem('test-auto-update') === 'true');
  assert.equal(await count('check_app_update'), 0, 'enabling applies on the next startup');

  await page.addInitScript(() => {
    const mode = new URL(location.href).searchParams.get('auto');
    if (mode === 'network') window.failUpdateCheck = true;
    if (mode === 'held') { window.holdUpdateCheck = true; window.holdUpdate = true; }
    if (mode === 'interrupted') {
      Object.defineProperty(navigator, 'platform', {value:'Win32'});
      window.holdUpdateCheck = true;
      window.availableUpdate = {version:'0.7.35', notes:'Windows update', retry_required:true};
    }
    if (mode === 'signature') window.failUpdateInstall = true;
  });
  const newStartup = async mode => {
    await page.evaluate(() => sessionStorage.removeItem('test-startup-checked'));
    await page.goto(url + mode);
  };
  await newStartup('?auto=network'); await ready(); await status('Injected network failure');
  assert.equal(await page.locator('#preferences-dialog').isVisible(), false, 'offline startup does not interrupt the library');
  assert.equal(await count('install_app_update'), 0);

  await newStartup('?auto=interrupted'); await ready();
  await page.waitForFunction(() => window.releaseUpdateCheck);
  await page.evaluate(() => window.releaseUpdateCheck());
  await status('再試行できます');
  assert.match(await page.locator('#error').innerText(), /0\.7\.35/);
  assert.equal(await page.locator('#preferences-dialog').isVisible(), false);
  assert.equal(await page.locator('#app-shell').evaluate(el => el.inert), false);
  assert.equal(await page.locator('#auto-update-waiting').count(), 0);
  assert.equal(await count('install_app_update'), 0, 'an interrupted upgrade must not close the app again');
  await preferences();
  assert.equal(await page.locator('#auto-update').isChecked(), true);
  assert.match(await page.locator('#settings-updates').innerText(), /更新が終わると自動で起動します/);
  await page.click('#install-update');
  await page.waitForFunction(() => calls.some(c => c.command === 'restart_catalog'));
  assert.deepEqual(await page.evaluate(() => calls.filter(c => c.command === 'install_app_update').map(c => c.args)),
    [{expectedVersion:'0.7.35', automatic:false}], 'manual retry still uses the checked version');

  await page.evaluate(() => localStorage.setItem('test-startup-update',JSON.stringify({version:'0.8.0',notes:'Startup update'})));
  await newStartup('?auto=held'); await ready();
  await page.waitForFunction(() => window.releaseUpdateCheck);
  assert.equal(await page.locator('#app-shell').evaluate(el => el.inert), false, 'network check must not block startup');
  await preferences(); await page.uncheck('#auto-update');
  await page.waitForFunction(() => localStorage.getItem('test-auto-update') === 'false');
  await page.evaluate(() => window.releaseUpdateCheck()); await status('0.8.0');
  assert.equal(await count('install_app_update'), 0, 'turning off during a check cancels automatic installation');
  assert.equal(await page.locator('#auto-update-waiting').count(), 0);
  await page.check('#auto-update');
  await page.waitForFunction(() => localStorage.getItem('test-auto-update') === 'true');

  await newStartup('?auto=held'); await ready();
  await page.waitForFunction(() => window.releaseUpdateCheck);
  await preferences(); await page.uncheck('#auto-update');
  await page.waitForFunction(() => localStorage.getItem('test-auto-update') === 'false');
  await page.check('#auto-update');
  await page.waitForFunction(() => localStorage.getItem('test-auto-update') === 'true');
  await page.evaluate(() => window.releaseUpdateCheck()); await status('0.8.0');
  assert.equal(await count('install_app_update'), 0, 're-enabling must not resume a cancelled startup check');
  assert.equal(await page.locator('#auto-update-waiting').count(), 0);

  await newStartup('?auto=held'); await ready();
  await page.waitForFunction(() => window.releaseUpdateCheck);
  // The previous update saved the Develop session. Edit the memo in Library.
  await page.click('#module-library');
  await page.locator('#module-library[aria-current="page"]').waitFor();
  await page.evaluate(() => { document.body.dataset.catalogBusy='test'; window.releaseUpdateCheck(); });
  await page.locator('#auto-update-waiting').waitFor({state:'attached'});
  assert.equal(await count('install_app_update'), 0, 'busy catalog defers automatic installation');
  assert.equal(await page.locator('#preferences-dialog').isVisible(), false);
  await page.setViewportSize({width:1320,height:880});
  if (!await page.locator('#annotation-memo').isVisible()) await page.click('#toggle-inspector');
  await page.waitForFunction(() => !document.querySelector('#annotation-save').disabled);
  await page.fill('#annotation-memo','Keep this unsaved draft');
  await page.evaluate(() => { delete document.body.dataset.catalogBusy; window.failSave = true; });
  await page.click('#annotation-save');
  await page.waitForFunction(() => document.querySelector('#annotation-status').textContent.includes('保存できませんでした'));
  await page.waitForTimeout(1200); // Allow an automatic-update timer tick while the draft remains unsaved.
  assert.equal(await count('install_app_update'),0,'failed saves and unsaved edits must defer automatic installation');
  assert.equal(await page.inputValue('#annotation-memo'),'Keep this unsaved draft');
  await page.evaluate(() => window.failSave = false);
  await page.click('#annotation-save');
  await page.waitForFunction(() => window.releaseUpdate);
  assert.equal(await page.locator('#preferences-dialog').isVisible(), true);
  assert.equal(await page.locator('#auto-update').isDisabled(), true);
  await page.evaluate(() => window.releaseUpdate());
  await page.waitForFunction(() => calls.some(c => c.command === 'restart_catalog'));
  assert.equal(await count('install_app_update'), 1);
  assert.deepEqual(await page.evaluate(() => calls.find(c => c.command === 'install_app_update').args),
    {expectedVersion:'0.8.0', automatic:true}, 'startup installs must use the automatic retry guard');
  await page.reload(); await ready();
  await page.waitForFunction(() => calls.some(c => c.command === 'take_startup_update_check'));
  assert.equal(await count('check_app_update'), 0, 'UI reload in the same process must not repeat startup updating');

  await newStartup('?startup=new&auto=signature');
  await page.locator('#catalog-setup').waitFor({state:'visible'});
  await status('Injected signature failure');
  assert.equal(await page.locator('#preferences-dialog').isVisible(), true, 'automatic failure is visible even before the first catalog');
  assert.equal(await count('restart_catalog'), 0);
  assert.equal(await count('install_app_update'), 1);
  assert.equal(await page.locator('#app-shell').evaluate(el => el.inert), true, 'first-catalog protection is preserved after failure');
  await page.evaluate(() => localStorage.removeItem('test-startup-update'));
  console.log('Update UI checks passed: default-on startup, persistent opt-out, save/network/signature failures, once-per-process check, nonblocking checks, busy deferral, automatic installation/restart, first catalog and manual updates.');
};
