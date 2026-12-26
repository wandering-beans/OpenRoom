const assert = require('node:assert/strict');

module.exports = async function testPagination(page, url) {
  async function start() {
    await page.goto(url);
    await page.waitForFunction(() => document.querySelector('#full-image').src.includes('preview-1-1600'));
  }
  async function nextPage() {
    await page.locator('#filmstrip').evaluate(node => { node.scrollLeft = 200 * 83; });
  }
  await start();
  await page.evaluate(() => { window.holdSearchPage = true; });
  await nextPage();
  await page.waitForFunction(() => window.releaseSearchPage);
  await page.locator('.film-tile').last().click();
  await page.keyboard.press('ArrowRight');
  await page.keyboard.press('ArrowLeft');
  await page.waitForFunction(() => document.querySelector('.film-tile.active-photo .film-number')?.textContent === '199');
  await page.evaluate(() => window.releaseSearchPage());
  await page.waitForFunction(() => document.querySelector('#filmstrip-track').offsetWidth > 200 * 83);
  assert.equal(await page.textContent('.film-tile.active-photo .film-number'), '199',
    'a delayed move past the last loaded photo must not override a newer keypress');

  await start();
  await page.click('#grid-view');
  await page.locator('#viewport').evaluate(view => { view.scrollTop = view.scrollHeight / 2; });
  await page.waitForFunction(() => !document.querySelector('#grid .active-photo'));
  await page.keyboard.press('ArrowRight');
  await page.waitForFunction(() => {
    const view = document.querySelector('#viewport').getBoundingClientRect();
    const tile = document.querySelector('#grid .active-photo')?.getBoundingClientRect();
    return tile && tile.top >= view.top && tile.bottom <= view.bottom + 1;
  }, null, {timeout: 4000});
  await page.locator('#viewport').evaluate(view => {
    const rowHeight = view.querySelector('.grid-cell').getBoundingClientRect().height;
    view.style.height = `${rowHeight - 70}px`;
    view.scrollTop = 30;
  });
  await page.keyboard.press('ArrowLeft');
  await page.waitForFunction(() => document.querySelector('#grid .active-photo .grid-number')?.textContent === '1');
  assert.equal(await page.locator('#viewport').evaluate(view => view.scrollTop), 30, 'a row taller than the viewport stays in place');
  await start();
  await page.click('#toggle-inspector');
  await page.waitForFunction(() => !document.querySelector('#annotation-save').disabled);
  await page.fill('#annotation-memo', 'Unsaved pagination draft');
  const image = await page.getAttribute('#full-image', 'src');
  const startCall = await page.evaluate(() => { window.invalidateSearchPages = 3; return calls.length; });
  await nextPage();
  await page.waitForFunction(() => [...document.querySelectorAll('.film-number')].some(node => Number(node.textContent) > 200));
  assert.equal(await page.locator('#error').isVisible(), false);
  assert.equal(await page.locator('#discard-dialog').isVisible(), false);
  assert.equal(await page.getAttribute('#full-image', 'src'), image, 'retries must retain the selected photo');
  assert.equal(await page.inputValue('#annotation-memo'), 'Unsaved pagination draft');
  assert.deepEqual(await page.evaluate(start => calls.slice(start).filter(c => c.command === 'search').map(c => c.args.cursor?.offset || 0), startCall),
    [200, 0, 200, 0, 200, 0, 200], 'every invalid generation must restart from page one');
  assert.equal(await page.locator('.film-tile').evaluateAll(tiles => new Set(tiles.map(tile => tile.title)).size === tiles.length), true);

  await start();
  await page.evaluate(() => { window.invalidateSearchPages = 100; });
  await nextPage();
  await page.waitForFunction(() => window.invalidateSearchPages < 99);
  await page.keyboard.press('Control+f');
  await page.fill('#search', 'photo-0001');
  await page.waitForFunction(() => document.querySelector('#result-count').textContent === '1枚の写真');
  const afterSwitch = await page.evaluate(() => calls.filter(c => c.command === 'search').length);
  await page.waitForTimeout(1200); // Exceed the retry delay to catch obsolete requests resuming.
  assert.equal(await page.evaluate(() => calls.filter(c => c.command === 'search').length), afterSwitch,
    'changing the query must stop the previous retry loop');
  assert.equal(await page.locator('#error').isVisible(), false);

  await start();
  await page.evaluate(() => {
    const search = document.querySelector('#search');
    search.value = 'photo-0001';
    search.dispatchEvent(new Event('input'));
    document.querySelector('#descending').click();
  });
  await page.waitForFunction(() => document.querySelector('#result-count').textContent === '1枚の写真');
  await page.waitForTimeout(180); // Allow a stale 120 ms debounce timer to fire.
  assert.equal(await page.evaluate(() => calls.filter(c => c.command === 'search' && c.args.query.text === 'photo-0001').length), 1,
    'changing sort order must consume the pending search');
  assert.equal(await page.evaluate(() => calls.filter(c => c.command === 'count' && c.args.query.text === 'photo-0001').length), 0,
    'a complete page is its own count');

  await start();
  const errorStart = await page.evaluate(() => { window.failSearchPage = true; return calls.length; });
  await nextPage();
  await page.waitForFunction(() => !document.querySelector('#error').hidden);
  assert.match(await page.textContent('#error'), /search unavailable/);
  assert.equal(await page.evaluate(start => calls.slice(start).filter(c => c.command === 'search').length, errorStart), 1,
    'unrelated search failures must not be silently retried');

  await start();
  await page.evaluate(() => __TAURI__.core.invoke('set_photo_attributes', {
    ids: Array.from({length:202}, (_, index) => index * 2 + 1), rating:5, flag:null, label:null,
  }));
  await page.selectOption('#rating-filter', '5');
  await page.waitForFunction(() => document.querySelector('#result-count').textContent === '202枚の写真');
  await page.click('#module-develop');
  await nextPage();
  await page.locator('.film-tile[title="photo-0400.jpg"]').click();
  async function waitForDevelopPhoto(id) {
    await page.waitForFunction(id => document.querySelector('#full-image').src.includes(`develop-${id}-`)
      && !document.querySelector('#annotation-rating').disabled, id);
  }
  await waitForDevelopPhoto(401);
  await page.keyboard.press('0');
  await waitForDevelopPhoto(403); // Right neighbor, on the second page of filtered results.
  await page.keyboard.press('0');
  await waitForDevelopPhoto(399); // Left neighbor after removing the last photo.
  console.log('Pagination: repeated invalidation, retained photo/draft, query cancellation, unrelated failures and filtered develop navigation passed.');
};
