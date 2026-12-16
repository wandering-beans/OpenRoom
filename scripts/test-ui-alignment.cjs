const assert = require('node:assert/strict');

module.exports = async function testUiAlignment(page) {
  const url = new URL('/', page.url());
  const catalog = '/catalogs/2026年の撮影記録と作品展の候補写真.openroom';
  url.searchParams.set('catalog', catalog);
  await page.goto(url.href);
  await page.locator('.film-tile.active-photo').waitFor();
  assert.equal(await page.getAttribute('#catalog-name', 'title'), catalog);
  assert.ok(await page.locator('#catalog-name').evaluate(el => el.scrollWidth > el.clientWidth));
  const checkTools = async () => {
    const clipped = await page.locator('.view-tools, .navigator h2, .catalog-identity, .develop-scroll, .develop-bottom').evaluateAll(
      rows => rows.filter(node => node.scrollWidth > node.clientWidth + 1).map(node => node.className || node.tagName));
    assert.deepEqual(clipped, [], 'visible controls must fit without horizontal scrolling');
  };
  const nav = await page.locator('#navigator-100').boundingBox();
  assert.ok(nav.width >= 39 && nav.height >= 27, '100% zoom must have an accessible click target');
  assert.equal(await page.getAttribute('#navigator-fit', 'aria-pressed'), 'true');
  await page.click('#navigator-100');
  assert.equal(await page.getAttribute('#navigator-100', 'aria-pressed'), 'true');
  assert.equal(await page.getAttribute('#navigator-fit', 'aria-pressed'), 'false');
  await page.click('#navigator-fit');
  assert.equal(await page.textContent('#zoom-level'), '全体');
  const weight = selector => page.locator(selector).first().evaluate(el => getComputedStyle(el).fontWeight);
  const panelWeight = await weight('#folder-panel > summary h2');
  assert.equal(await weight('#library-inspector .panel > summary'), panelWeight);
  const subsectionWeight = await weight('.filter-heading strong');
  const selectedWeight = await weight('.folder-row.active');
  async function checkPanelEdges() {
    for (const [side, dx, dy] of [['sidebar', -1, 0], ['inspector', 1, 0], ['filmstrip', 0, 1]]) {
      const button = page.locator('#toggle-' + side);
      const wasClosed = await button.getAttribute('aria-expanded') === 'false';
      if (wasClosed) await button.click();
      const before = await page.locator('#viewer').boundingBox();
      for (const expanded of [true, false]) {
        assert.equal(await button.getAttribute('aria-expanded'), String(expanded));
        const arrow = await button.evaluate(el => {
          const m = new DOMMatrixReadOnly(getComputedStyle(el, '::before').transform);
          return [Math.round(m.a), Math.round(m.b)];
        });
        const sign = expanded ? 1 : -1;
        assert.ok(arrow[0] === dx * sign && arrow[1] === dy * sign, side + ' arrow direction');
        for (const id of (await button.getAttribute('aria-controls')).split(' '))
          assert.equal(await page.locator('#' + id).isVisible(), expanded);
        if (!expanded) {
          const after = await page.locator('#viewer').boundingBox();
          assert.ok(dy ? after.height > before.height : after.width > before.width, side + ' releases photo space');
        }
        await button.click();
      }
      if (wasClosed) await button.click();
    }
  }
  await checkPanelEdges();
  await page.setViewportSize({width:900, height:600});
  await checkTools();
  await page.click('#toggle-filmstrip');
  for (let i = 1; i <= 14; i++) {
    await page.keyboard.press('ArrowRight');
    await page.waitForFunction(i => document.querySelector('#view-title').textContent.startsWith('photo-' + String(i).padStart(4,'0') + '.'), i);
  }
  await page.click('#toggle-filmstrip');
  await page.locator('.film-tile').first().waitFor();
  const selectedTile = await page.locator('.film-tile.active-photo').boundingBox();
  const strip = await page.locator('#filmstrip').boundingBox();
  assert.ok(selectedTile && selectedTile.x >= strip.x && selectedTile.x + selectedTile.width <= strip.x + strip.width,
    'Opening the filmstrip after navigating must reveal the current photo');
  const height = async selector => (await page.locator(selector).boundingBox()).height;
  const folderGrip = page.locator('#folder-resize');
  const foldersAfterCatalog = page.locator('#navigator-panel + .sidebar-scroll > .catalog-panel:first-child + #folder-panel');
  assert.ok(await foldersAfterCatalog.isVisible());
  await folderGrip.press('End');
  const libraryHeight = await height('#folder-content');
  await page.click('#module-develop');
  await page.locator('#develop-controls:not([disabled])').waitFor();
  assert.ok(await foldersAfterCatalog.isVisible());
  assert.equal(await page.isVisible('#folder-search'), false);
  assert.deepEqual(await page.locator('#develop-left-controls details.panel, #develop-history-panel')
    .evaluateAll(panels => panels.map(panel => [panel.id, panel.open])), [
    ['presets-panel', true], ['film-looks', false], ['snapshots-panel', false], ['develop-history-panel', false],
  ]);
  const compact = await height('#folder-content');
  assert.ok(compact < libraryHeight && Math.abs(compact - await height('#roots')) < 10,
    'Develop should size the folder panel to its rows independently of Library');
  await folderGrip.press('ArrowDown');
  assert.equal(await height('#folder-content'), compact + 10);
  await folderGrip.press('Enter');
  assert.equal(await height('#folder-content'), compact);
  await page.locator('#navigator-image:visible').waitFor();
  assert.ok(Math.abs(await height('#navigator-preview') - await height('#navigator-image')) < 3,
    'The navigator should fit the photo without extra vertical space');
  await page.setViewportSize({width:900, height:600});
  await checkPanelEdges();
  for (const selector of ['#navigator-panel h2', '#film-looks > summary', '.histogram-panel > summary', '#tone-curve-panel > summary']) {
    assert.equal(await weight(selector), panelWeight, selector);
  }
  assert.equal(await weight('#develop-basic .adjustment-heading'), subsectionWeight);
  assert.equal(await weight('#film-looks button[aria-pressed=true]'), selectedWeight);
  await checkTools();
  const jumps = await page.locator('.library-main').evaluate(stage => {
    const status = stage.querySelector('#develop-status'), zoom = stage.querySelector('#zoom-in');
    const flex = stage.style.flex, original = status.textContent, saved = status.classList.contains('saved');
    const jumps = [330, 620, 650, 770].filter(width => {
      stage.style.flex = '0 0 ' + width + 'px';
      const positions = ['編集中', '保存済み', 'Loading and developing original…'].map(text => {
        status.textContent = text;
        status.classList.toggle('saved', text === '保存済み');
        return zoom.getBoundingClientRect().top + '/' + status.parentElement.parentElement.offsetHeight;
      });
      return new Set(positions).size !== 1;
    });
    stage.style.flex = flex;
    status.textContent = original;
    status.classList.toggle('saved', saved);
    return jumps;
  });
  assert.deepEqual(jumps, [], 'changing save status must not move zoom controls or resize the photo');
  assert.ok((await page.locator('#develop-exposure-value').boundingBox()).height >= 22);
  assert.deepEqual(await page.locator('.develop-toolstrip button').allTextContents(), ['補正', '切り抜き', '修復', 'マスク']);
  await page.hover('[data-tool="repair"]');
  await page.waitForFunction(() => getComputedStyle(document.querySelector('[data-tool="repair"]'), '::before').visibility === 'visible');
  assert.equal(await page.getAttribute('[data-tool="repair"]', 'aria-keyshortcuts'), 'Q');
  assert.equal(await page.getAttribute('[data-tool=""]', 'aria-pressed'), 'true', 'hover must preserve the active tool');
  await page.locator('#color-grading-panel > summary').click();
  assert.deepEqual(await page.locator('.grading-modes button').allTextContents(), ['3方向', 'シャドウ', '中間調', 'ハイライト', '全体']);

  async function centered(selector, square = false) {
    const measurements = await page.locator(selector).evaluateAll((buttons, square) => buttons.map(button => {
      const box = button.getBoundingClientRect();
      const icon = button.querySelector(square ? 'svg circle' : 'svg').getBoundingClientRect();
      return { dx: icon.x + icon.width / 2 - box.x - box.width / 2,
        dy: icon.y + icon.height / 2 - box.y - box.height / 2,
        width: box.width, height: box.height };
    }), square);
    assert.ok(measurements.length > 0, selector);
    for (const box of measurements) {
      assert.ok(Math.abs(box.dx) < .1 && Math.abs(box.dy) < .1,
        `${selector}: icon must share the button center (${box.dx}, ${box.dy})`);
      if (square) assert.ok(Math.abs(box.width - box.height) < .1, `${selector}: circular button must be square`);
    }
  }

  for (const width of [900, 1320, 2048]) {
    await page.setViewportSize({width, height: 1000});
    await checkTools();
    const labelsFit = await page.locator('.grading-modes button, .develop-toolstrip button').evaluateAll(buttons => buttons.every(button => {
      const box = button.getBoundingClientRect(), row = button.parentElement.getBoundingClientRect();
      const text = document.createRange();
      text.selectNodeContents(button.lastChild);
      const label = text.getBoundingClientRect();
      const icon = button.querySelector('svg')?.getBoundingClientRect();
      return box.left >= row.left && box.right <= row.right && label.width <= box.width &&
        Math.abs(label.left + label.width / 2 - box.left - box.width / 2) < 1 &&
        (!icon || (icon.bottom <= label.top && Math.abs(icon.left + icon.width / 2 - box.left - box.width / 2) < .1));
    }));
    assert.ok(labelsFit, 'grading tabs and tool labels fit and stay centered at ' + width);
    await centered('#curve-channel-buttons button', true);
    const wheels = await page.locator('.grading-wheel:visible').evaluateAll(buttons => buttons.map(button => {
      const wheel = button.getBoundingClientRect();
      const handle = button.querySelector('.grading-wheel-handle').getBoundingClientRect();
      return { square: Math.abs(wheel.width - wheel.height),
        dx: handle.x + handle.width / 2 - wheel.x - wheel.width / 2,
        dy: handle.y + handle.height / 2 - wheel.y - wheel.height / 2 };
    }));
    for (const wheel of wheels) {
      assert.ok(wheel.square < .1 && Math.abs(wheel.dx) < .1 && Math.abs(wheel.dy) < .1,
        'neutral grading handle must share the wheel center');
    }
  }
  for (const channel of [0, 1, 2, 3]) {
    await page.click(`#curve-channel-buttons [data-channel="${channel}"]`);
    assert.equal(await page.locator('#develop-curve-channel').inputValue(), String(channel));
    assert.equal(await page.locator(`#curve-channel-buttons [data-channel="${channel}"]`).getAttribute('aria-pressed'), 'true');
  }
  if (process.env.AE_UI_SCREENSHOT) await page.locator('#curve-channel-buttons').screenshot({path: process.env.AE_UI_SCREENSHOT.replace('.png', '-channels.png')});
  await page.click('[data-tool="crop"]');
  for (const width of [900, 1320, 2048]) {
    await page.setViewportSize({width, height: 1000});
    await centered('#crop-orientation, #crop-lock');
    assert.equal(await page.locator('#crop-straighten').innerText(), '水平線を指定');
    assert.ok((await page.locator('.crop-ratio-row').boundingBox()).height <= 30, 'aspect ratio label stays on one line');
  }
  await page.click('[data-tool="brush"]');
  assert.equal(await page.isDisabled('#mask-name'), true);
  assert.equal(await page.getAttribute('#mask-name', 'placeholder'), '範囲を作ると入力できます');
  const createMask = page.getByRole('button', {name:'新しいマスクを作成', exact:true});
  for (const zoom of [1, 1.25, 1.5, 2]) {
    await createMask.evaluate((button, zoom) => { button.style.zoom = zoom; }, zoom);
    const ring = await createMask.locator('circle').boundingBox();
    const plus = await createMask.locator('path').boundingBox();
    assert.ok(ring && plus && plus.width > 0 && plus.height > 0);
    assert.ok(Math.abs(ring.x + ring.width / 2 - plus.x - plus.width / 2) < .1
      && Math.abs(ring.y + ring.height / 2 - plus.y - plus.height / 2) < .1, `Mask plus must be centered at ${zoom}x`);
  }
  await createMask.evaluate(button => button.style.removeProperty('zoom'));
  await createMask.click();
  assert.equal(await createMask.getAttribute('aria-expanded'), 'true');
  console.log('UI alignment passed for channels, grading, crop and the create-mask icon.');
};
