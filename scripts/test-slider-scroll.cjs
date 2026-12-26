const assert = require('node:assert/strict');

module.exports = async function testSliderScroll(page, url) {
  await page.goto(url);
  await page.click('#module-develop');
  await page.waitForFunction(() => document.querySelector('#full-image').src.includes('develop-'));
  const panel = page.locator('.develop-scroll');
  const slider = page.locator('#develop-exposure');
  // Metadata can arrive between moving onto the ticks and pressing the mouse.
  assert.equal(await page.evaluate(() => {
    const info = document.querySelector('#develop-photo-info span:last-child');
    const input = document.querySelector('#develop-exposure');
    const original = info.textContent;
    try {
      info.textContent = '—';
      const top = input.getBoundingClientRect().top;
      info.textContent = '1/250 秒';
      return input.getBoundingClientRect().top - top;
    } finally { info.textContent = original; }
  }), 0, 'loading camera metadata must not move the sliders');
  await slider.scrollIntoViewIfNeeded();
  const box = await slider.boundingBox();
  const scrollTop = () => panel.evaluate(node => node.scrollTop);
  assert.ok(box.height >= 20, 'thin rails must retain the full drag target');
  await page.mouse.move(box.x + box.width / 2, box.y + 2); // Start on the ticks above the rail.
  await page.mouse.down();
  const start = await scrollTop();
  const value = Number(await slider.inputValue());
  await page.mouse.move(box.x + box.width * .7, box.y + box.height / 2, {steps: 5});
  assert.ok(Number(await slider.inputValue()) > value, 'drag must still adjust the value');
  await page.mouse.wheel(0, 150);
  await page.waitForTimeout(200); // Let the browser apply wheel scrolling before inspecting it.
  assert.equal(await scrollTop(), start, 'wheel input during a slider drag must not scroll the panel');
  await page.mouse.up();
  await page.mouse.wheel(0, 150);
  await page.waitForFunction(start => document.querySelector('.develop-scroll').scrollTop > start, start);

  // Cancellation and loss of window focus must never leave scrolling locked.
  for (const end of ['pointercancel', 'lostpointercapture', 'blur']) {
    await slider.scrollIntoViewIfNeeded();
    const bounds = await slider.boundingBox();
    await page.mouse.move(bounds.x + bounds.width / 2, bounds.y + bounds.height / 2);
    await page.mouse.down();
    await page.evaluate(end => window.dispatchEvent(end === 'blur'
      ? new Event('blur') : new PointerEvent(end, {pointerId: 1})), end);
    const before = await scrollTop();
    await page.mouse.wheel(0, 120);
    await page.waitForFunction(before => document.querySelector('.develop-scroll').scrollTop > before, before);
    await page.mouse.up();
  }
  await page.locator('#module-develop').focus();
  await slider.evaluate(node => {
    const panel = node.closest('.develop-scroll');
    panel.scrollTop += node.getBoundingClientRect().top - panel.getBoundingClientRect().top + 4;
  });
  const partial = await slider.boundingBox();
  const beforeFocus = await scrollTop();
  await page.mouse.move(partial.x + partial.width / 2, partial.y + partial.height - 2);
  await page.mouse.down();
  assert.equal(await slider.evaluate(node => document.activeElement === node), true);
  assert.equal(await scrollTop(), beforeFocus, 'focusing a partially visible slider must not reposition the panel');
  await page.mouse.move(partial.x - 80, partial.y + partial.height - 2);
  await page.mouse.up();
  assert.equal(await slider.evaluate(node => document.activeElement === node), true, 'releasing outside the track must keep keyboard focus');
  const afterDrag = Number(await slider.inputValue());
  await page.keyboard.press('ArrowRight');
  assert.ok(Number(await slider.inputValue()) > afterDrag, 'arrow keys must adjust the slider immediately after a drag');
  await page.mouse.move(partial.x + partial.width / 2, partial.y + partial.height - 2);
  await page.mouse.wheel(0, 80);
  await page.waitForFunction(before => document.querySelector('.develop-scroll').scrollTop > before, beforeFocus);
  await slider.scrollIntoViewIfNeeded();
  await slider.focus();
  await page.keyboard.press('Home');
  const beforeKey = Number(await slider.inputValue());
  await page.keyboard.press('ArrowRight');
  const afterKey = Number(await slider.inputValue());
  assert.ok(afterKey > beforeKey, 'keyboard adjustment must remain available');
  for (const [key, expected] of [['Control+z', beforeKey], ['Control+Shift+z', afterKey]]) {
    await page.keyboard.press(key);
    assert.equal(Number(await slider.inputValue()), expected, 'history works while the range is focused');
    assert.equal(Number(await page.inputValue('#develop-exposure-value')), expected);
  }
  await page.fill('#develop-exposure-value', '0.25');
  await page.locator('#develop-exposure-value').blur();
  await page.waitForFunction(() => calls.some(c => c.command === 'save_develop' && c.args.settings.exposure === .25));
  const saveStart = await slider.evaluate(node => {
    window.failDevelopSave = true;
    const start = calls.length;
    node.value = '0.5';
    node.dispatchEvent(new Event('input', {bubbles:true}));
    node.dispatchEvent(new KeyboardEvent('keydown', {key:'s', ctrlKey:true, bubbles:true}));
    return start;
  });
  await page.waitForFunction(() => document.querySelector('#develop-status').textContent.includes('保存できません'));
  await page.waitForTimeout(700); // Finishing an active gesture normally schedules a save after 600 ms.
  assert.equal(await page.evaluate(start => calls.slice(start).filter(c => c.command === 'save_develop').length, saveStart), 1);
  assert.equal(await slider.inputValue(), '0.5');
  await page.evaluate(() => { window.failDevelopSave = false; });
  await page.click('#develop-save');
  await page.waitForFunction(() => document.querySelector('#develop-status').textContent === '保存済み');
  assert.equal(await page.evaluate(() => calls.findLast(c => c.command === 'save_develop').args.settings.exposure), .5);
  assert.equal(await slider.evaluate(node => getComputedStyle(node).touchAction), 'none', 'touch dragging must adjust the slider without panning');
  console.log('Slider scroll: drag, wheel suppression/recovery, cancellation, focus loss, keyboard and numeric input passed.');
};
