const assert = require('node:assert/strict');

module.exports = async function testRepair(page) {
  await page.goto(new URL('/', page.url()).href);
  await page.click('#module-develop');
  await page.waitForFunction(() => document.querySelector('#full-image').src.includes('develop-'));
  await page.keyboard.press('q');
  const panel = page.locator('#repair-tool-panel');
  await panel.waitFor();
  const overlay = page.locator('#develop-overlay');
  const rect = await overlay.boundingBox();
  const at = (x, y) => [rect.x + rect.width * x, rect.y + rect.height * y];
  const waitCount = (n) =>
    page.waitForFunction(
      (n) => calls.filter((c) => c.command === 'save_develop').at(-1)?.args.settings.repairs.length === n,
      n,
    );
  await page.mouse.click(...at(0.42, 0.48));
  await waitCount(1);
  const read = () =>
    page.evaluate(() => calls.filter((c) => c.command === 'save_develop').at(-1).args.settings.repairs);
  const [first] = await read();
  if (process.env.AE_UI_SCREENSHOT)
    await page.screenshot({ path: process.env.AE_UI_SCREENSHOT.replace('.png', '-repair.png') });
  await panel.getByRole('checkbox').uncheck();
  await overlay.locator('[data-spot]').first().waitFor({state:'detached'});
  await panel.getByRole('checkbox').check();
  assert.equal(first.mode, 'heal');
  assert.notDeepEqual(first.source, first.target);
  const source = overlay.locator('[data-handle="source"] ellipse').last();
  const bounds = await source.boundingBox();
  await page.mouse.move(bounds.x + bounds.width / 2, bounds.y + bounds.height / 2);
  await page.mouse.down();
  await page.mouse.move(...at(0.7, 0.3), { steps: 6 });
  await page.mouse.up();
  await page.waitForFunction(
    () => calls.filter((c) => c.command === 'save_develop').at(-1).args.settings.repairs[0].source[0] > 0.67,
  );
  assert.deepEqual((await read())[0].target, first.target);
  await panel.locator('[data-repair-mode="clone"]').click();
  await panel.locator('[data-repair-field="opacity"]').focus();
  await page.keyboard.press('ArrowLeft');
  await page.waitForFunction(() => {
    const spot = calls.filter((c) => c.command === 'save_develop').at(-1).args.settings.repairs[0];
    return spot.mode === 'clone' && spot.opacity === 0.99;
  });
  await page.mouse.move(...at(0.18, 0.68));
  await page.mouse.down();
  await page.mouse.move(...at(0.4, 0.68), { steps: 10 });
  await page.mouse.up();
  await waitCount(2);
  const scratch = (await read())[1];
  assert.ok(scratch.stroke.length > 1);
  function checkHorizontalSource(spot) {
    const dx = Math.abs(spot.source[0] - spot.target[0]) * rect.width;
    const dy = Math.abs(spot.source[1] - spot.target[1]) * rect.height;
    const length = spot.stroke.at(-1)[0] * rect.width;
    assert.ok(Math.hypot(Math.max(0, dx - length), dy) >= 2 * spot.radius * Math.min(rect.width, rect.height) - 1,
      'the source brush must not copy the horizontal scratch back onto itself');
    for (const offset of [[0, 0], ...spot.stroke]) {
      for (let axis = 0; axis < 2; axis++) {
        const margin = spot.radius * Math.min(rect.width, rect.height) / [rect.width, rect.height][axis];
        assert.ok(spot.source[axis] + offset[axis] >= margin - 1e-6 &&
          spot.source[axis] + offset[axis] <= 1 - margin + 1e-6, 'the translated source brush stays in the photo');
      }
    }
  }
  checkHorizontalSource(scratch);
  assert.equal(await overlay.locator('polyline[stroke-dasharray]').count(), 1);
  await panel.getByRole('button', { name: '参照元を選び直す' }).click();
  await page.waitForFunction(previous => {
    const spot = calls.filter(c => c.command === 'save_develop').at(-1).args.settings.repairs[1];
    return JSON.stringify(spot.source) !== JSON.stringify(previous);
  }, scratch.source);
  const replacement = (await read())[1];
  checkHorizontalSource(replacement);
  assert.deepEqual({ ...replacement, source: scratch.source }, scratch);
  await page.click('#develop-undo');
  await page.waitForFunction(previous => {
    const spot = calls.filter(c => c.command === 'save_develop').at(-1).args.settings.repairs[1];
    return JSON.stringify(spot.source) === JSON.stringify(previous);
  }, scratch.source);
  await overlay.focus();
  await page.keyboard.press('Backspace');
  await waitCount(1);
  await panel.getByRole('button', { name: '閉じる' }).click();
  assert.equal(await overlay.isVisible(), false);
  await page.click('#module-library');
  await page.click('#module-develop');
  await page.click('[data-tool="repair"]');
  await overlay.locator('[data-handle="target"] ellipse').last().click();
  await panel.getByRole('button', { name: '修復箇所を削除' }).click();
  await waitCount(0);
  await page.click('#develop-undo');
  await waitCount(1);
  assert.equal((await read())[0].mode, 'clone');
  await panel.getByRole('button', { name: '閉じる' }).click();
  const start = await page.evaluate(() => {
    const start = calls.length;
    const slider = document.getElementById('develop-exposure');
    slider.dispatchEvent(new PointerEvent('pointerdown', {bubbles:true, pointerId:1}));
    slider.value = '.5'; slider.dispatchEvent(new Event('input', {bubbles:true}));
    return start;
  });
  await page.waitForFunction(start => calls.slice(start).some(c =>
    c.command === 'develop_preview' && c.args.bound === 384 && c.args.settings.exposure === .5), start);
  await page.evaluate(() => window.dispatchEvent(new PointerEvent('pointerup', {pointerId:1})));
  await page.waitForFunction(start => calls.slice(start).some(c => c.command === 'save_develop' && c.args.settings.exposure === .5), start);
  await page.click('#develop-undo');
  await page.click('[data-tool="repair"]');
  await overlay.locator('[data-handle="target"] ellipse').last().click();
  await panel.getByRole('button', { name: '修復箇所を削除' }).click();
  await waitCount(0);
  const [draft, undo] = await page.evaluate(start => {
    const events = calls.slice(start);
    return [
      events.find(c => c.command === 'develop_preview' && c.args.bound === 384).args.settings.repairs,
      events.find(c => c.command === 'save_develop' && c.args.settings.exposure === .5).args.undo.at(-1).repairs,
    ];
  }, start);
  assert.deepEqual(draft, undo);
  assert.equal(draft[0].mode, 'clone', 'editing a restored recipe preserves earlier preview and save snapshots');

  // Hold the full-frame render so the old cropped pixels stay on screen during tool switches.
  await page.goto(new URL('/', page.url()).href);
  await page.evaluate(async () => {
    const invoke = window.__TAURI__.core.invoke;
    const { settings, revision } = await invoke('get_develop', {id:1});
    Object.assign(settings, {crop:[.1,.25,.5,.5], exposure:.5});
    await invoke('save_develop', {id:1,settings,expectedRevision:revision,steps:[{settings,label:'crop'}],undo:[]});
  });
  await page.click('#module-develop');
  await page.waitForFunction(() => document.querySelector('#full-image').src.includes('develop-1-0.5-') &&
    document.querySelector('#develop-status').textContent === '保存済み');
  await page.evaluate(() => { window.holdDevelopPreview = true; });
  await page.click('[data-tool="crop"]');
  await page.waitForFunction(() => Boolean(window.releaseDevelopPreview));
  const photo = await page.locator('#full-image').boundingBox();
  const from = [photo.x + photo.width * .7, photo.y + photo.height * .3];
  await page.mouse.move(...from); await page.mouse.down();
  await page.mouse.move(from[0] + 32, from[1] + 24); await page.mouse.up();
  assert.equal(Number(await page.inputValue('#develop-crop-0-value')), 10, 'a stale crop must not accept a new frame');
  await page.click('[data-tool="repair"]');
  await page.click('[data-tool="repair"]');
  await page.mouse.click(...from);
  await page.evaluate(() => { window.holdDevelopPreview = false; window.releaseDevelopPreview(); });
  await page.waitForFunction(() => document.querySelector('#develop-status').textContent === '保存済み');
  assert.equal(await overlay.locator('[data-handle="target"]').count(), 0, 'reselecting repair must not accept a point from the cropped frame');
  await page.mouse.click(...from);
  await waitCount(1);
  await page.click('#develop-before');
  await page.waitForFunction(() => document.querySelector('#develop-status').textContent === '変更前を表示中');
  assert.equal(await overlay.isVisible(), false);
  await page.click('[data-tool="brush"]');
  await page.waitForFunction(() => document.querySelector('#develop-overlay').getAttribute('viewBox') === '0.1 0.25 0.5 0.5');
  assert.equal(await page.getAttribute('#develop-before', 'aria-pressed'), 'false');
  await page.mouse.click(...from);
  await page.waitForFunction(() => calls.some(c => c.command === 'save_develop' && c.args.settings.masks.length === 1));

};
