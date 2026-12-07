const assert = require('node:assert/strict');

module.exports = async function testReopenPhoto(page, url) {
  const catalog = '/catalogs/reopen.openroom';
  const open = path => page.goto(url + '?catalog=' + encodeURIComponent(path));
  const close = () => page.evaluate(() => window.listeners['close-requested']());
  async function displayed(id, module) {
    await page.waitForFunction(({id, module}) => {
      const image = document.querySelector('#full-image');
      const preview = module === 'develop' ? 'develop-' : 'preview-';
      return document.querySelector('#module-' + module).getAttribute('aria-current') === 'page'
        && document.querySelector('#view-title').textContent.startsWith('photo-' + String(id - 1).padStart(4, '0') + '.')
        && !image.hidden && image.complete && image.naturalWidth > 0 && image.src.includes(preview + id + '-');
    }, {id, module});
  }
  await open(catalog);
  await displayed(1, 'library');
  await page.locator('.film-tile[title="photo-0002.psd"]').click();
  await displayed(3, 'library');
  await close();
  await open('/catalogs/other.openroom');
  await displayed(1, 'library');
  await open(catalog);
  await displayed(3, 'library');

  await page.click('#grid-view');
  await page.click('#filter-tabs [data-mode="text"]');
  await page.fill('#search', 'photo-0420');
  await page.locator('.tile[title="photo-0420.tif"]').dblclick();
  await page.click('#module-develop');
  await displayed(421, 'develop');
  await close();
  await page.reload();
  await displayed(421, 'develop');
  assert.equal(await page.locator('.film-tile.active-photo').getAttribute('title'), 'photo-0420.tif');
  await page.click('#film-next');
  await displayed(422, 'develop');

  for (const invalid of ['{', JSON.stringify({id:99999, module:'develop'})]) {
    await page.evaluate(({catalog, invalid}) => localStorage.setItem('openroom.lastPhoto:' + catalog, invalid), {catalog, invalid});
    await page.reload();
    await displayed(1, 'library');
    assert.equal(await page.locator('#error').isVisible(), false);
  }
  console.log('Reopened the last library and develop photos, including a later page, separate catalogs and stale selections.');
};
