const assert = require('node:assert/strict');

module.exports = async function testGrayPoint(page, url) {
  await page.goto(url);
  await page.locator('#full-image:not([hidden])').waitFor();
  await page.evaluate(() => { window.rasterTemperatureFixture = 5200; });
  await page.click('#module-develop');
  const picker = page.locator('#gray-picker');
  await picker.waitFor();
  const photo = page.locator('#full-image');
  const clickPatch = async () => {
    const r = await photo.boundingBox();
    await page.mouse.click(r.x + r.width*.25, r.y + r.height*.6);
  };
  const latest = () => page.evaluate(() => calls.filter(c => c.command === 'gray_point_balance').at(-1));
  await picker.click();
  await page.keyboard.press('Escape');
  assert.equal(await picker.getAttribute('aria-pressed'), 'false');
  assert.equal(await latest(), undefined);
  await picker.click();
  await clickPatch();
  await page.waitForFunction(() => document.querySelector('#develop-raw_temperature-value').value === '4450');
  const { args } = await latest();
  assert.ok(Math.abs(args.point[0]-.25) < .015 && Math.abs(args.point[1]-.6) < .015);
  assert.equal(await picker.getAttribute('aria-pressed'), 'false');
  const savedWb = async key => {
    await page.waitForFunction(key => calls.some(c => c.command === 'save_develop' && c.args.settings[key] === 4450), key);
    return page.evaluate(key => calls.findLast(c => c.command === 'save_develop' && c.args.settings[key] === 4450).args.settings, key);
  };
  const raster = await savedWb('raster_temperature');
  assert.equal(raster.raster_tint, -9);
  assert.equal(raster.raster_reference_temperature, 5200);
  assert.equal(raster.raw_temperature, null);
  await page.click('#develop-undo');
  assert.equal(await page.locator('#develop-raw_temperature-value').inputValue(), '5200');
  await page.click('#develop-before');
  assert.equal(await picker.isDisabled(), true);
  await page.locator('#develop-exposure').press('ArrowRight');
  assert.equal(await picker.isEnabled(), true, 'editing leaves Before mode and restores the gray picker');

  await page.evaluate(() => { window.rawFixture = true; });
  await page.click('#film-next');
  await page.waitForFunction(() => document.querySelector('#develop-raw_temperature-value').value === '4668');
  await picker.click();
  await clickPatch();
  const raw = await savedWb('raw_temperature');
  assert.equal(raw.raw_tint, -9);
  assert.equal(raw.raster_temperature, null);
  await page.click('#raw-reset');
  await page.evaluate(() => { window.holdGrayPoint = true; });
  await picker.click();
  await clickPatch();
  await page.waitForFunction(() => !!window.releaseGrayPoint);
  await page.keyboard.press('Escape');
  await page.evaluate(() => window.releaseGrayPoint());
  assert.equal(await page.locator('#develop-raw_temperature-value').inputValue(), '4668');
};
