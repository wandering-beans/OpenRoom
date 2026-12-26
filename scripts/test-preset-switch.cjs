const assert = require('node:assert/strict');

module.exports = async function testPresetSwitch(page, url) {
  await page.goto(url);
  const redCurve = [0, 0.18, 0.48, 0.72, 1];
  await page.evaluate(async redCurve => {
    const save = (name, settings) => __TAURI__.core.invoke('develop_workflow', {request:{
      action:'store', item_id:null, name, settings, fields:Object.keys(settings),
    }});
    await save('露光量のみ', {exposure:1.25});
    const {defaults} = await __TAURI__.core.invoke('get_develop', {id:1});
    await save('旧形式のネガ', {curves:[[1,0.75,0.5,0.25,0], redCurve, ...defaults.curves.slice(2)],
      point_curves:defaults.point_curves, film_look:'tri-x-400-v1'});
  }, redCurve);
  await page.click('#module-develop');
  const preset = name => page.locator('#user-presets').getByRole('button', {name, exact:true});
  const settings = async () => {
    await page.waitForFunction(() => document.querySelector('#develop-save').disabled);
    return page.evaluate(async () => (await __TAURI__.core.invoke('get_develop', {id:1})).settings);
  };
  const isMono = () => page.isChecked('#develop-mono');
  await page.fill('#develop-exposure-value', '0.75');
  await page.locator('#develop-exposure-value').blur();
  const original = await settings();
  const mono = {...original, monochrome:true, contrast:20};
  const vivid = {...original, vibrance:25, contrast:12, sharpen:30};

  await preset('モノクロ・コントラスト').click();
  assert.deepEqual(await settings(), mono);
  await preset('鮮やか').click();
  assert.equal(await isMono(), false, 'Vivid must turn off B&W treatment');
  assert.deepEqual(await settings(), vivid);
  await page.click('#develop-undo');
  assert.deepEqual(await settings(), mono);
  await page.click('#develop-redo');
  assert.deepEqual(await settings(), vivid);
  await preset('モノクロ・コントラスト').click();
  assert.deepEqual(await settings(), mono, 'Vivid sharpening and vibrance must not accumulate');

  await preset('ネガ反転').click();
  const negative = {...original, point_curves:[[[0,1],[1,0]], ...original.point_curves.slice(1)]};
  assert.deepEqual(await settings(), negative);
  await page.fill('#develop-contrast-value', '7');
  await page.locator('#develop-contrast-value').blur();
  await page.getByRole('button', {name:'下地を指定…'}).click();
  await page.getByRole('button', {name:'フィルムの余白を選択'}).click({position:{x:25,y:50}});
  const calibrated = await settings();
  assert.ok(calibrated.film_base);
  assert.equal(calibrated.contrast, 7, 'Sampling a film base must keep subsequent tone edits');
  await page.click('#module-library');
  await page.click('#module-develop');
  await preset('鮮やか').click();
  assert.deepEqual(await settings(), vivid, 'Leaving a calibrated negative must restore positive colors after reopen');

  await page.click('#film-looks > summary');
  await page.click('[data-film-look="tri-x-400-v3"]');
  assert.equal((await settings()).film_look, 'tri-x-400-v3');
  await preset('鮮やか').click();
  assert.deepEqual(await settings(), vivid, 'A monochrome film stock must not hide Vivid colors');
  await preset('モノクロ・コントラスト').click();
  await page.click('[data-film-look="portra-400-v3"]');
  assert.equal(await isMono(), false, 'A color film stock must render in color');
  await preset('モノクロ・コントラスト').click();
  await page.click('[data-film-look="portra-400-v3"]');
  assert.equal(await isMono(), false, 'Reselecting the same color film must also restore color');
  await preset('モノクロ・コントラスト').click();
  await preset('露光量のみ').click();
  assert.deepEqual(await settings(), {...mono, film_look:'portra-400-v3', exposure:1.25},
    'A saved partial preset must apply only its selected fields');
  await preset('旧形式のネガ').click();
  await preset('鮮やか').click();
  assert.deepEqual(await settings(), {...vivid, exposure:1.25, curves:[vivid.curves[0], redCurve, ...vivid.curves.slice(2)]},
    'Legacy monochrome and inverted master must clear while the red curve survives');

  const commands = page.locator('#presets-panel .recipe-commands button');
  const name = page.locator('#recipe-name');
  await commands.first().click();
  await name.fill('Draft');
  await preset('モノクロ・コントラスト').click();
  assert.equal(await isMono(), true, 'Choosing a preset while creating one must still apply it');
  assert.equal(await name.inputValue(), 'Draft', 'Applying a preset must preserve the new name');

  const hold = operation => page.evaluate(operation => {
    const core = __TAURI__.core, invoke = core.invoke;
    core.invoke = async (command, args) => {
      if ((command === 'develop_workflow' ? args.request.action : command) !== operation) return invoke(command, args);
      core.invoke = invoke;
      const file = await new Promise(resolve => { window.releasePreset = resolve; });
      return command === 'preset_file' ? file : invoke(command, args);
    };
  }, operation);
  await hold('store');
  await page.click('#preset-save');
  assert.ok(await page.isDisabled('#preset-save'), 'A double click must not store a duplicate');
  await commands.last().click();
  await preset('鮮やか').click();
  assert.equal(await isMono(), true, 'Managing a preset must not apply it');
  await preset('露光量のみ').click();
  assert.equal(await name.inputValue(), '露光量のみ');
  await name.fill('Rename draft');
  await page.evaluate(() => window.releasePreset());
  await preset('Draft').waitFor();
  assert.ok(await page.isVisible('#preset-rename'), 'The pending save must leave Manage open');
  assert.equal(await preset('露光量のみ').getAttribute('aria-pressed'), 'true');
  assert.equal(await name.inputValue(), 'Rename draft');

  await hold('preset_file');
  await page.click('#preset-import');
  await commands.first().click();
  await name.fill('Next draft');
  await page.evaluate(() => window.releasePreset({exposure:2}));
  await preset('Rename draft').waitFor();
  assert.equal(await name.inputValue(), 'Next draft');
  console.log('Preset switching passed: mono, vivid, negative, film looks, saved settings, undo/redo and editing during save.');
};
