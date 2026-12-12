const assert = require('node:assert/strict');
module.exports = async function testCropPanel(page, url) {
  await page.setViewportSize({width:1320, height:880});
  await page.goto(url);
  await page.click('#module-develop');
  await page.waitForFunction(() => document.querySelector('#full-image').src.includes('develop-'));
  await page.fill('#develop-exposure-value', '0.5');
  await page.locator('#develop-exposure-value').blur();
  await page.locator('.develop-toolstrip [data-tool="crop"]').click();
  assert.equal(await page.locator('.develop-toolstrip [data-tool="straighten"]').count(), 0);
  assert.equal(await page.locator('#photo-tool-picker').isVisible(), false);
  assert.equal(await page.locator('#crop-advanced').evaluate(node => node.open), false);
  assert.equal(await page.inputValue('#crop-ratio'), 'original');
  assert.equal(await page.getAttribute('#crop-lock', 'aria-pressed'), 'true');
  await page.click('#crop-lock');
  assert.equal(await page.getAttribute('#crop-lock', 'aria-pressed'), 'false');
  await page.selectOption('#crop-ratio', '1');
  assert.equal(await page.getAttribute('#crop-lock', 'aria-pressed'), 'true');
  await page.selectOption('#crop-overlay', 'never');
  assert.equal(await page.locator('[data-crop-grid]').first().isVisible(), false);
  assert.equal(await page.locator('[data-crop-corner]').first().isVisible(), true);
  const angleBar = page.locator('#develop-angle');
  const angleBox = await angleBar.boundingBox();
  await page.mouse.move(angleBox.x + angleBox.width / 2, angleBox.y + angleBox.height / 2);
  await page.mouse.down();
  assert.equal(await page.locator('[data-level-grid]').count(), 2, 'show fine guides even when the normal overlay is off');
  await page.mouse.move(angleBox.x + angleBox.width * .6, angleBox.y + angleBox.height / 2);
  await page.waitForFunction(() => calls.some(c => c.command === 'develop_preview' && c.args.settings.angle !== 0));
  const surround = page.locator('[data-crop-surround]');
  await surround.waitFor({state:'attached'});
  const shade = page.locator('[data-crop-shade]');
  const shadedPoints = () => shade.evaluate(path => [[.02,.02],[.5,.5]].map(([x,y]) => path.isPointInFill(new DOMPoint(x,y))));
  assert.deepEqual(await shadedPoints(), [true,false], 'only the discarded area of a square crop is shaded during rotation');
  assert.equal(await page.locator('[data-level-grid]').count(), 2, 'render updates must retain the guides while dragging');
  const grid = await page.locator('[data-level-grid]').first().getAttribute('d');
  assert.ok((grid.match(/M/g) || []).length > 10, 'fine grid must have more than thirds');
  assert.match(grid, /v/); assert.match(grid, /h/);
  await page.mouse.up();
  assert.deepEqual(await shadedPoints(), [true,false]);
  assert.equal(await page.locator('[data-level-grid]').count(), 0);
  assert.equal(await page.locator('[data-crop-grid]').first().isVisible(), false, 'restore the previous overlay preference');
  async function confirmSliderAngle() {
    const adjusted = await angleBar.inputValue();
    await page.keyboard.press('Enter');
    assert.equal(await page.locator('#develop-overlay').isVisible(), false, 'Enter after adjusting the slider must finish cropping');
    await page.locator('.develop-toolstrip [data-tool="crop"]').click();
    assert.equal(await angleBar.inputValue(), adjusted, 'the confirmed angle must survive reopening');
  }
  await confirmSliderAngle();
  await angleBar.focus(); await page.keyboard.down('ArrowRight');
  assert.equal(await page.locator('[data-level-grid]').count(), 2, 'native change must not end a held keyboard gesture');
  const firstKeyAngle = Number(await angleBar.inputValue());
  await page.keyboard.down('ArrowRight');
  assert.ok(Number(await angleBar.inputValue()) > firstKeyAngle, 'held keys continue adjusting the angle');
  await page.keyboard.down('Shift'); await page.keyboard.up('Shift');
  assert.equal(await page.locator('[data-level-grid]').count(), 2, 'releasing a modifier must not end the angle gesture');
  await page.keyboard.up('ArrowRight');
  assert.equal(await page.locator('[data-level-grid]').count(), 0);
  await confirmSliderAngle();
  await angleBar.dispatchEvent('pointerdown'); await angleBar.dispatchEvent('pointercancel');
  assert.equal(await page.locator('[data-level-grid]').count(), 0);
  await page.selectOption('#crop-overlay', 'auto');
  await page.mouse.move(5, 5);
  assert.equal(await page.locator('[data-crop-grid]').first().isVisible(), false);
  const overlay = await page.locator('#develop-overlay').boundingBox();
  await page.mouse.move(overlay.x + overlay.width / 2, overlay.y + overlay.height / 2);
  await page.locator('[data-crop-grid]').first().waitFor({state:'visible'});
  await page.selectOption('#crop-overlay', 'always');
  await page.fill('#develop-angle-value', '3.25'); await page.locator('#develop-angle-value').blur();
  await page.check('#constrain-crop');
  await page.click('#crop-reset');
  assert.equal(await page.inputValue('#develop-angle-value'), '0.00');
  assert.equal(await page.inputValue('#develop-exposure-value'), '0.5', 'tool reset must keep tone adjustments');
  assert.equal(await page.isChecked('#constrain-crop'), false);
  assert.equal(await page.inputValue('#develop-crop-2-value'), '100');
  await page.waitForFunction(() => document.querySelector('#develop-status').textContent.includes('保存済み'));
  await page.click('#crop-straighten');
  assert.equal(await shade.count(), 1, 'keep the crop boundary in the ruler tool');
  const level = await page.locator('#develop-overlay').boundingBox();
  // WebKit delivers integral pointer coordinates. Draw and measure the same line in both engines.
  const x0 = Math.round(level.x + level.width * .2), y0 = Math.round(level.y + level.height * .4);
  const x1 = Math.round(level.x + level.width * .8), y1 = Math.round(level.y + level.height * .45);
  await page.mouse.move(x0, y0);
  await page.mouse.down();
  await page.mouse.move(x1, y1, {steps:5});
  assert.equal(await shade.count(), 1, 'keep the shading while drawing the horizon');
  await page.mouse.up();
  const expectedAngle = -Math.atan2(y1 - y0, x1 - x0) * 180 / Math.PI;
  assert.ok(Math.abs(Number(await page.inputValue('#develop-angle-value')) - expectedAngle) < .01, 'manual level must correct the drawn line');
  assert.equal(await page.getAttribute('#crop-straighten', 'aria-pressed'), 'false', 'manual level must return to crop handles');
  await surround.waitFor({state:'attached'});
  assert.deepEqual(await shadedPoints(), [false,false], 'a full-frame crop only shades pixels beyond the original canvas');
  await page.click('#crop-straighten');
  assert.equal(await surround.count(), 1, 'rotated edges stay visible when switching tools');
  const edge = {x:Math.floor(level.x) - 5, y:Math.floor(level.y + level.height / 2), width:3, height:3};
  // WebKit's clipped screenshot can omit composited layers. Sample the actual viewport.
  const sampleEdge = async () => {
    const screenshot = await page.screenshot({scale:'css'});
    return page.evaluate(async ({png, edge}) => {
      const image = new Image();
      image.src = 'data:image/png;base64,' + png;
      await image.decode();
      const canvas = document.createElement('canvas');
      canvas.width = edge.width; canvas.height = edge.height;
      const context = canvas.getContext('2d');
      context.drawImage(image, -edge.x, -edge.y);
      return Array.from(context.getImageData(0, 0, edge.width, edge.height).data);
    }, {png:screenshot.toString('base64'), edge});
  };
  const paintedEdge = await sampleEdge();
  const hiddenEdge = await page.addStyleTag({content:'[data-crop-surround] { visibility:hidden }'});
  const bareBackground = await sampleEdge();
  await hiddenEdge.evaluate(style => style.remove());
  assert.notDeepEqual(paintedEdge, bareBackground, 'the actual photo must be painted outside a full-frame crop');
  if (!process.env.AE_UI_PHOTO) assert.ok(paintedEdge.slice(0,3).every(channel => channel <= 120), 'the discarded area must be dimmed');
  await page.click('#crop-straighten');
  await page.click('#crop-reset');
  await surround.waitFor({state:'detached'});
  await page.waitForFunction(() => document.querySelector('#develop-status').textContent.includes('保存済み'));
  // Use the same visible-image path as the native tool, including canvas readback.
  async function showEdge(tilt) {
    await page.evaluate(async tilt => {
      const canvas = document.createElement('canvas'); canvas.width = 320; canvas.height = 240;
      const context = canvas.getContext('2d');
      context.fillStyle = '#fff'; context.fillRect(0, 0, 320, 240);
      if (tilt !== null) {
        context.translate(160, 120); context.rotate(tilt * Math.PI / 180);
        context.fillStyle = '#000'; context.fillRect(-300, -300, 600, 300);
      }
      const image = document.querySelector('#full-image'); image.src = canvas.toDataURL(); await image.decode();
    }, tilt);
  }
  await showEdge(6);
  await page.click('#crop-auto');
  assert.ok(Math.abs(Number(await page.inputValue('#develop-angle-value')) + 6) <= .75, 'auto must correct the detected tilt');
  await page.waitForFunction(() => document.querySelector('#develop-status').textContent.includes('保存済み'));
  const angle = await page.inputValue('#develop-angle-value');
  await showEdge(null); await page.click('#crop-auto');
  assert.equal(await page.inputValue('#develop-angle-value'), angle, 'ambiguous images must retain the previous angle');
  assert.match(await page.textContent('#crop-feedback'), /判定できません/);
  await page.click('#crop-straighten');
  assert.equal(await page.getAttribute('#crop-straighten', 'aria-pressed'), 'true');
  await page.click('#crop-straighten');
  await page.click('#crop-reset');
  for (const width of [900, 1320]) {
    await page.setViewportSize({width, height:880});
    const bounds = await page.locator('.crop-panel').boundingBox();
    for (const id of ['crop-lock', 'crop-auto', 'develop-angle-value', 'crop-overlay', 'tool-done']) {
      const rect = await page.locator(`#${id}`).boundingBox();
      assert.ok(rect.x >= bounds.x && rect.x + rect.width <= bounds.x + bounds.width + 1, `${id} must fit at ${width}px`);
    }
    if (process.env.AE_UI_SCREENSHOT) await page.screenshot({path:process.env.AE_UI_SCREENSHOT.replace('.png', `-crop-panel-${width}.png`)});
  }
  await page.selectOption('#crop-ratio', '1');
  await page.waitForFunction(() => document.querySelector('#develop-status').textContent.includes('保存済み'));
  const crop = await page.evaluate(() => calls.filter(c => c.command === 'save_develop').at(-1).args.settings.crop);
  assert.ok(crop[2] < 1 || crop[3] < 1, 'test must select a smaller crop');
  // Enter on the focused crop toolbar button must finish, not reactivate, the tool.
  await page.locator('.develop-toolstrip [data-tool="crop"]').focus();
  await page.keyboard.press('Enter');
  assert.equal(await page.locator('#develop-overlay').isVisible(), false, 'Enter must close the crop overlay');
  await page.waitForFunction(crop => JSON.stringify(calls.filter(c => c.command === 'develop_preview').at(-1).args.settings.crop) === JSON.stringify(crop), crop);
  await page.locator('.develop-toolstrip [data-tool="crop"]').click();
  const reopened = await page.evaluate(async () => (await __TAURI__.core.invoke('get_develop', {id:1})).settings.crop);
  assert.deepEqual(reopened, crop, 'reopening must preserve the selected crop');
  await page.locator('#crop-lock').focus();
  await page.keyboard.press('Enter');
  assert.equal(await page.getAttribute('#crop-lock', 'aria-pressed'), 'false', 'focused buttons must keep their normal Enter action');
  assert.equal(await page.locator('#develop-overlay').isVisible(), true);
  await page.locator('#develop-angle-value').focus();
  await page.keyboard.press('Enter');
  assert.equal(await page.locator('#develop-overlay').isVisible(), true, 'Enter in a numeric input must keep editing the value');
  const cropBox = await page.locator('#develop-overlay').boundingBox();
  await page.mouse.move(cropBox.x + cropBox.width * .5, cropBox.y + cropBox.height * .5);
  await page.mouse.down();
  await page.mouse.move(cropBox.x + cropBox.width * .5, cropBox.y + cropBox.height * .53, {steps:3});
  await page.mouse.up();
  assert.equal(await page.evaluate(() => document.activeElement.id), 'develop-overlay', 'selecting a crop must leave the previous numeric field');
  await page.keyboard.press('Enter');
  assert.equal(await page.locator('#develop-overlay').isVisible(), false, 'Enter after a photo drag must confirm the crop');
  await page.locator('.develop-toolstrip [data-tool="crop"]').click();
  await page.evaluate(() => {
    document.activeElement.blur();
    const dialog = document.createElement('dialog'); dialog.id = 'test-crop-dialog';
    document.body.append(dialog); dialog.showModal();
  });
  await page.keyboard.press('Enter');
  assert.equal(await page.locator('#develop-overlay').isVisible(), true, 'dialog Enter must not confirm a background crop');
  await page.evaluate(() => document.getElementById('test-crop-dialog').remove());
  await page.evaluate(() => document.activeElement.blur());
  await page.keyboard.press('Enter');
  assert.equal(await page.locator('#develop-overlay').isVisible(), false, 'Enter after photo selection must finish cropping');
  await page.locator('.develop-toolstrip [data-tool="crop"]').click();
  await page.click('#tool-done');
  assert.equal(await page.locator('#develop-overlay').isVisible(), false);
  assert.equal(await page.locator('#rotation-options').isVisible(), false);
  console.log('Unified crop panel: lock, guides, reset isolation, auto/manual angle, Enter confirmation, input/dialog guards, close, narrow/wide layouts passed.');
};
