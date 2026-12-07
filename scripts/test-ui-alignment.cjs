const assert = require('node:assert/strict');

module.exports = async function testUiAlignment(page) {
  await page.goto(new URL('/', page.url()).href);
  await page.locator('.film-tile.active-photo').waitFor();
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
  await page.click('#module-develop');
  await page.locator('#develop-controls:not([disabled])').waitFor();
  await page.setViewportSize({width:900, height:600});
  await checkPanelEdges();
  for (const selector of ['#navigator-panel h2', '#film-looks > summary', '.histogram-panel > summary', '#tone-curve-panel > summary']) {
    assert.equal(await weight(selector), panelWeight, selector);
  }
  assert.equal(await weight('#develop-basic .adjustment-heading'), subsectionWeight);
  assert.equal(await weight('#film-looks button[aria-pressed=true]'), selectedWeight);
  await page.locator('#color-grading-panel > summary').click();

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
    await centered('.grading-modes button');
    await centered('#curve-channel-buttons button', true);
    await centered('.develop-toolstrip button');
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
    await centered('.crop-icon:has(svg)');
  }
  await page.click('[data-tool="brush"]');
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
