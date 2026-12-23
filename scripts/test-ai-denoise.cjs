const assert = require('node:assert/strict');

module.exports = async function testAiDenoise(page, url) {
  await page.goto(url);
  await page.waitForSelector('#module-develop');
  await page.evaluate(() => {
    const core = window.__TAURI__.core;
    const invoke = core.invoke;
    window.denoiseCalls = [];
    core.invoke = async (name, args) => {
      if (name === 'get_develop') return {...await invoke(name, args), ai_denoise: true};
      if (name.endsWith('_ai_denoise')) {
        window.denoiseCalls.push({name, ...args});
        if (name === 'preview_ai_denoise') {
          if (window.holdTrial) await new Promise(resolve => { window.finishTrial = resolve; });
          return {before:'before', after:'after', metrics:{provider:'cpu', tiles:1, denoise_ms:45, peak_rss_bytes:1024, swap_delta_bytes:0}};
        }
        return name === 'accept_ai_denoise' ? 2 : null;
      }
      return invoke(name, args);
    };
  });
  await page.click('#module-develop');
  if (!await page.locator('#sidebar').isVisible()) await page.click('#toggle-sidebar');
  await page.click('#film-looks > summary');
  await page.locator('[data-film-look="tri-x-400-v3"]').click();
  const grain = page.locator('#develop-film_grain-value');
  await grain.fill('65');
  await grain.blur();
  const open = page.locator('#develop-ai-denoise');
  await open.locator('..').locator('summary').click();
  await open.click();
  const dialog = page.locator('#ai-denoise-dialog[open]');
  const run = dialog.getByRole('button', {name:'実行',exact:true});
  const save = dialog.getByRole('button', {name:'採用して保存'});
  const strength = dialog.getByRole('slider', {name:/ノイズ除去の強さ/});
  const analytic = dialog.getByRole('button', {name:'数理モデル（試験版）'});
  assert.equal(await dialog.getByRole('button', {name:'AI',exact:true}).getAttribute('aria-pressed'), 'true');
  assert.equal(await analytic.getAttribute('aria-pressed'), 'false');
  assert.equal(await strength.inputValue(), '100');
  assert.equal(await save.isDisabled(), true);
  const originalSaves = () => page.evaluate(() => window.calls.filter(call => call.command === 'save_develop').length);
  const savesBeforeTrial = await originalSaves();
  assert.ok(savesBeforeTrial > 0);
  await page.evaluate(() => { window.holdTrial = true; });
  await run.click();
  await page.waitForFunction(() => window.finishTrial);
  assert.equal(await analytic.isDisabled(), true);
  await page.keyboard.press('Escape');
  await page.waitForFunction(() => denoiseCalls.some(call => call.name === 'discard_ai_denoise'));
  await page.evaluate(() => { window.holdTrial = false; window.finishTrial(); });
  await open.click();
  assert.equal(await dialog.getByRole('combobox').count(), 0);
  await run.click();
  await dialog.locator('.denoise-viewport img:visible').waitFor();
  assert.equal(await dialog.getByText(/等倍表示まで|ピークメモリ|スワップ増減|採用すると、元のRAW/).count(), 0);
  const before = dialog.getByRole('button', {name:'ノイズ除去前'});
  const view = dialog.locator('.denoise-viewport');
  await view.evaluate(el => el.scrollTo(20, 40));
  const position = () => view.evaluate(el => [el.scrollLeft,el.scrollTop]);
  const geometry = () => view.locator('img:visible').evaluate(image => {
    const rect = image.getBoundingClientRect();
    if (Math.abs(rect.width * devicePixelRatio - image.naturalWidth) > 1 ||
        Math.abs(rect.height * devicePixelRatio - image.naturalHeight) > 1) {
      throw new Error('Comparison image is not displayed at 1:1');
    }
    return [rect.x, rect.y, rect.width, rect.height];
  });
  const initial = await position();
  const afterGeometry = await geometry();
  await before.click();
  assert.equal(await before.getAttribute('aria-pressed'),'true');
  assert.deepEqual(await position(), initial);
  assert.deepEqual(await geometry(), afterGeometry);
  await strength.fill('50');
  assert.equal(await save.isDisabled(), true);
  assert.equal(await dialog.locator('.denoise-viewport').count(), 0);
  await run.click();
  await dialog.locator('.denoise-viewport img:visible').waitFor();
  assert.deepEqual(await position(), initial);
  await analytic.click();
  assert.equal(await analytic.getAttribute('aria-pressed'), 'true');
  assert.equal(await save.isDisabled(), true);
  assert.equal(await view.count(), 0);
  await run.click();
  await view.locator('img:visible').waitFor();
  assert.deepEqual(await position(), initial);
  await save.click();
  await dialog.waitFor({state:'hidden'});
  const calls = await page.evaluate(() => denoiseCalls);
  assert.deepEqual(calls.map(call => call.name), ['preview_ai_denoise','discard_ai_denoise','preview_ai_denoise','preview_ai_denoise','preview_ai_denoise','accept_ai_denoise']);
  assert.equal(calls[0].token, calls[1].token);
  assert.notEqual(calls[0].token, calls[2].token);
  for (const trial of calls.filter(call => call.name === 'preview_ai_denoise')) {
    assert.ok(!('provider' in trial));
    assert.equal(trial.settings.film_look, 'tri-x-400-v3');
    assert.equal(trial.settings.film_grain, 65);
  }
  assert.equal(calls[2].token, calls[3].previousToken);
  assert.equal(calls[2].strength, 100);
  assert.equal(calls[3].strength, 50);
  assert.notEqual(calls[3].token, calls[2].token);
  assert.equal(calls[2].method, 'ai');
  assert.equal(calls[3].method, 'ai');
  assert.equal(calls[3].token, calls[4].previousToken);
  assert.equal(calls[4].method, 'analytic');
  assert.equal(calls[4].strength, 50);
  assert.equal(calls[4].token, calls[5].token);
  assert.equal(calls[4].id, calls[5].id);
  assert.equal(await originalSaves(), savesBeforeTrial);
};
