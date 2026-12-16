const assert = require('node:assert/strict');

module.exports = async function testCatalogRemoval(page) {
  await page.goto(new URL(page.url()).origin);
  async function checkMenuSize() {
    const {excess, heights, height} = await page.locator('#photo-menu').evaluate(menu => {
      const rows = Array.from(menu.querySelectorAll('button')).filter(button => button.offsetWidth);
      const widths = rows.map(button => {
        const text = document.createRange();
        text.selectNodeContents(button);
        return text.getBoundingClientRect().width;
      });
      return {excess:menu.offsetWidth - Math.max(...widths), heights:rows.map(row => row.offsetHeight), height:menu.offsetHeight};
    });
    assert.ok(excess >= 0 && excess <= 32, `Menu exceeds its longest label by ${excess}px`);
    assert.ok(heights.every(h => h >= 24) && height <= 112, `Menu height ${height}px, rows ${heights}`);
  }
  const first = page.locator('.film-tile[title="photo-0000.jpg"]');
  const second = page.locator('.film-tile[title="photo-0001.jpeg"]');
  await first.waitFor();
  const revealLabel = await page.evaluate(() => /Mac/.test(navigator.platform) ? 'Finderで表示'
    : /^Win/.test(navigator.platform) ? 'エクスプローラで表示' : 'ファイルマネージャーで表示');
  assert.equal(await page.locator('#catalog-location').getAttribute('title'), revealLabel);
  async function reveal(row, command, args) {
    await row.click({button:'right'});
    await page.getByRole('menuitem', {name:revealLabel, exact:true}).click();
    await page.locator('#photo-menu').waitFor({state:'hidden'});
    assert.deepEqual(await page.evaluate(name => calls.filter(c => c.command === name).at(-1)?.args, command), args);
  }
  assert.equal(await page.locator('#search').evaluate(el =>
    ['c','v'].every(key => el.dispatchEvent(new KeyboardEvent('keydown',
      {key,ctrlKey:true,bubbles:true,cancelable:true})))),true);
  const drive = '\\\\?\\D:\\', share = '\\\\?\\UNC\\server\\photos\\';
  await page.evaluate(([drive,share]) => { window.folderChoices = [
    {id:5,path:share+'撮影B'}, {id:4,path:share+'撮影A'},
    {id:3,path:drive+'撮影B'}, {id:2,path:drive+'撮影A'}
  ]; }, [drive,share]);
  await page.evaluate(() => {
    window.extraFolders = ['Trip\\Day', 'Trip/Day', 'Trip/撮影10', 'Trip/撮影2'].map(path => ({root_id:1, path, count:1}));
  });
  await page.click('#add-small');
  assert.equal(await page.locator('.folder-row[data-folder="Trip/Day"]').count(), 0, 'an unopened branch defers its descendant rows');
  await page.locator('.folder-row[data-folder="Trip"] .folder-toggle').click();
  const topNames = page.locator('#roots > .folder-branch > .folder-row .folder-label span:last-child');
  const driveNames = page.locator('.folder-row[data-root="2"][data-folder=""] .folder-label, .folder-row[data-root="3"][data-folder=""] .folder-label');
  const tripNames = page.locator('.folder-row[data-folder^="Trip/撮影"] .folder-label');
  async function checkFolderOrder() {
    assert.deepEqual(await topNames.allTextContents(), ['D:\\', 'photo-library', 'photos']);
    assert.deepEqual(await driveNames.allTextContents(), ['撮影A', '撮影B']);
    assert.deepEqual(await tripNames.allTextContents(), ['撮影2', '撮影10']);
  }
  await checkFolderOrder();
  await page.click('#module-develop');
  await checkFolderOrder();
  await reveal(page.locator('.folder-row[data-folder="Trip/撮影2"] .folder-label'), 'reveal_folder',
    {selection:{kind:'folder', root_id:1, path:'Trip/撮影2'}});
  await page.click('#module-library');
  for (const name of ['Trip\\Day', 'Trip/Day']) {
    const row = page.locator('.folder-row').filter({has:page.locator('.folder-label', {hasText:name === 'Trip/Day' ? /^Day$/ : /^Trip\\Day$/})});
    await row.click({button:'right'});
    await page.click('#disk-remove');
    await page.waitForFunction(name => calls.filter(call => call.command === 'plan_disk_removal').at(-1)?.args.selection.path === name, name);
  }
  await page.waitForFunction(() => document.querySelectorAll('.folder-parent').length === 2 && !document.querySelector('#add-small').disabled);
  for (const [raw,title,label,rootId] of [[drive,'D:\\','D:\\',2], [share,'\\\\server\\photos','photos',4]]) {
    const row = page.locator('.folder-parent').filter({has:page.getByText(label,{exact:true})});
    assert.equal(await row.getAttribute('title'), title);
    assert.equal(await page.locator('.folder-row[data-root="'+rootId+'"][data-folder=""] .folder-label').getAttribute('title'),
      title.replace(/\\$/, '')+'\\撮影A');
    await row.click({button:'right'}); await page.click('#disk-remove');
    await page.locator('#discard-dialog[open]').waitFor();
    assert((await page.locator('#discard-message').textContent()).includes(title));
    assert(!(await page.locator('#discard-message').textContent()).includes('\\\\?\\'));
    assert.equal(await page.evaluate(() => calls.filter(c=>c.command==='plan_disk_removal').at(-1).args.selection.path),
      raw === drive ? drive : share.slice(0,-1));
    await page.click('#discard-dialog button[value="cancel"]');
  }
  await page.reload(); await first.waitFor();
  await page.evaluate(() => { window.folderChoices = [{id:2,path:'/albums/A'},{id:3,path:'/albums/B'}]; });
  await page.click('#add-small');
  const parent = page.locator('.folder-parent[title="/albums"]');
  await parent.waitFor();
  await page.waitForFunction(() => !document.querySelector('#add-small').disabled);
  await page.locator('.folder-row[data-root="2"][data-folder=""] .folder-label').click();
  await page.waitForFunction(() => document.querySelector('#result-count').textContent === '42枚の写真');
  await parent.click();
  await reveal(parent, 'reveal_folder', {selection:{kind:'parent', path:'/albums', root_ids:[2,3]}});
  for (const key of ['Shift+F10','ContextMenu']) {
    await parent.press(key);
    await page.locator('#photo-menu').waitFor();
    await checkMenuSize();
    await page.keyboard.press('Escape');
    assert(await parent.evaluate(el => el === document.activeElement));
    assert.equal(await parent.getAttribute('aria-expanded'), 'false');
  }
  await page.evaluate(() => { window.relinkReport = {linked:2, not_found:1, conflicts:0, unreadable:0, first_id:6000}; });
  await parent.click({button:'right'});
  await page.getByRole('menuitem', {name:'見つからないファイルを検索', exact:true}).click();
  await page.waitForFunction(() => document.querySelector('#status').textContent === '再接続 2枚・見つからない原本 1枚・候補の競合 0枚');
  assert.equal(await page.locator('#title').textContent(), 'すべての写真');
  assert.deepEqual(await page.evaluate(() => calls.filter(c => c.command === 'relink_folder').map(c => c.args.selection)),
    [{kind:'parent', path:'/albums', root_ids:[2,3]}]);
  await parent.click({button:'right'});
  await page.click('#disk-remove');
  await page.locator('#discard-dialog[open]').waitFor();
  assert.match(await page.locator('#discard-message').textContent(), /albums.*登録写真84枚/);
  await page.click('#discard-dialog button[value="cancel"]');
  assert.equal(await page.evaluate(() => calls.some(c => c.command === 'trash_photos')), false);
  await parent.click({button:'right'});
  await page.click('#catalog-remove');
  await page.click('#discard-dialog button[value="discard"]');
  await parent.waitFor({state:'detached'});
  assert.equal(await page.locator('#catalog-count').textContent(), '2,000');
  assert.deepEqual(await page.evaluate(() => calls.find(c => c.command === 'remove_from_catalog').args.selection),
    {kind:'parent', path:'/albums', root_ids:[2,3]});
  await page.reload(); await first.waitFor();
  const inspectorInitiallyHidden = !await page.locator('#library-inspector').isVisible();
  if (inspectorInitiallyHidden) await page.locator('#toggle-inspector').click();
  const fileSummary = page.locator('details:has(#selection-details) > summary');
  const fileInitiallyClosed = await fileSummary.evaluate(el=>!el.parentElement.open);
  if (fileInitiallyClosed) await fileSummary.click();
  await page.locator('#selection-details dd').first().waitFor({state:'attached'});
  const nativeCopy = await page.locator('#selection-details').evaluate(details => {
    const text = details.querySelector('dd') || details;
    const range = document.createRange();
    range.selectNodeContents(text);
    const selection = document.getSelection();
    selection.removeAllRanges(); selection.addRange(range);
    const selected = selection.toString();
    const shortcuts = text.dispatchEvent(new KeyboardEvent('keydown',{key:'c',ctrlKey:true,bubbles:true,cancelable:true}));
    const context = text.dispatchEvent(new MouseEvent('contextmenu',{bubbles:true,cancelable:true}));
    selection.removeAllRanges();
    return {selected,shortcuts,context};
  });
  assert(nativeCopy.selected && nativeCopy.shortcuts && nativeCopy.context);
  if (fileInitiallyClosed) await fileSummary.click();
  if (inspectorInitiallyHidden) await page.locator('#toggle-inspector').click();
  await first.focus();
  await page.keyboard.press('ContextMenu');
  await page.locator('#photo-menu').waitFor();
  assert.equal(await page.locator('#catalog-relink').isVisible(), false);
  await checkMenuSize();
  await page.keyboard.press('Escape');
  await first.click({button:'right'});
  await page.click('#disk-remove');
  await page.locator('#discard-dialog[open]').waitFor();
  assert.equal(await page.locator('#discard-dialog').evaluate(el =>
    el.dispatchEvent(new MouseEvent('contextmenu',{bubbles:true,cancelable:true}))),false);
  assert.match(await page.locator('#discard-message').textContent(), /photo-0000.jpg.*ゴミ箱/);
  await page.keyboard.press('Escape');
  assert.equal(await page.evaluate(() => calls.filter(c => c.command === 'trash_photos').length), 0);

  await first.click(); await second.click({modifiers:['Shift']});
  await reveal(second, 'reveal', {id:2});
  await reveal(first, 'reveal', {id:1});
  await first.click({button:'right'}); await page.click('#disk-remove');
  await page.locator('#discard-dialog[open]').waitFor();
  assert.match(await page.locator('#discard-message').textContent(), /2枚の写真/);
  await page.evaluate(() => window.failTrashId = 2);
  await page.click('#discard-dialog button[value="discard"]');
  await page.waitForFunction(() => document.querySelector('#status').textContent.includes('移動できなかった写真：1枚'));
  assert.equal(await first.count(), 0);
  assert.equal(await second.count(), 1);
  assert.equal(await page.locator('#error').isVisible(), true);
  assert.match(await page.locator('#error').textContent(), /Recycle bin unavailable/);

  const rootLabel = page.locator('.folder-row[data-folder=""] .folder-label');
  for (const key of ['Shift+F10','ContextMenu']) {
    await rootLabel.focus();
    await page.keyboard.press(key);
    await page.locator('#photo-menu').waitFor();
    await page.keyboard.press('Escape');
  }
  await rootLabel.click({button:'right'});
  await page.click('#catalog-relink');
  assert.deepEqual(await page.evaluate(() => calls.find(c => c.command === 'relink_folder').args.selection),
    {kind:'folder', root_id:1, path:''});
  await rootLabel.click({button:'right'}); await page.click('#disk-remove');
  await page.locator('#discard-dialog[open]').waitFor();
  assert.match(await page.locator('#discard-message').textContent(), /登録写真1999枚/);
  await page.click('#discard-dialog button[value="cancel"]');
  assert.equal(await page.evaluate(() => calls.filter(c => c.command === 'trash_photos').length), 1);

  await page.reload(); await first.waitFor();
  await first.click({button:'right'});
  await page.click('#catalog-remove');
  await page.locator('#discard-dialog[open]').waitFor();
  assert.match(await page.locator('#discard-message').textContent(), /原本ファイルは削除しません/);
  await page.click('#discard-dialog button[value="cancel"]');
  assert.equal(await page.evaluate(() => calls.filter(call => call.command === 'remove_from_catalog').length), 0);

  await first.click();
  await second.click({modifiers:['Shift']});
  await first.click({button:'right'});
  await page.click('#catalog-remove');
  await page.locator('#discard-dialog[open]').waitFor();
  assert.match(await page.locator('#discard-message').textContent(), /2枚の写真/);
  await page.click('#discard-dialog button[value="discard"]');
  await page.waitForFunction(() => document.querySelector('#catalog-count').textContent === '1,998');
  assert.equal(await first.count(), 0);
  assert.equal(await second.count(), 0);
  assert.deepEqual(await page.evaluate(() => calls.find(call => call.command === 'remove_from_catalog').args.selection), {kind:'photos',ids:[1,2]});

  const nested = page.locator('.folder-row[data-folder="20261019撮影/選定"] .folder-label');
  await page.locator('.folder-row[data-folder="20261019撮影"] .folder-toggle').click();
  await nested.click();
  await page.waitForFunction(() => document.querySelector('#result-count').textContent === '398枚の写真');
  await nested.focus();
  await page.keyboard.press('Shift+F10');
  await page.locator('#photo-menu').waitFor({state:'visible'});
  assert.equal(await page.locator('#photo-export').isVisible(), false);
  await page.evaluate(() => {
    const invoke = window.__TAURI__.core.invoke;
    window.__TAURI__.core.invoke = (command, args) => {
      if (command === 'cancel_scan' && window.cancelRelink) {
        window.cancelRelink(null);
        return Promise.resolve();
      }
      if (command !== 'relink_folder') return invoke(command, args);
      if (!window.cancelRelink) return new Promise(resolve => { window.cancelRelink = resolve; });
      window.relinkTarget = args;
      return Promise.resolve({ linked: 1, not_found: 2, conflicts: 1, unreadable: 0, first_id: 4 });
    };
  });
  await page.locator('#catalog-relink').click();
  await page.locator('#relink-cancel').click();
  await page.locator('#relink-dialog').waitFor({state:'hidden'});
  assert.equal(await page.locator('#result-count').textContent(), '398枚の写真');
  await nested.click({button:'right'});
  await page.locator('#catalog-relink').click();
  await page.waitForFunction(() => document.querySelector('#status').textContent === '再接続 1枚・見つからない原本 2枚・候補の競合 1枚');
  assert.deepEqual(await page.evaluate(() => window.relinkTarget.selection), {kind:'folder', root_id:1, path:'20261019撮影/選定'});
  await nested.click({button:'right'});
  await page.locator('#catalog-remove').focus();
  await page.keyboard.press('Enter');
  await page.locator('#discard-dialog[open]').waitFor();
  await page.click('#discard-dialog button[value="discard"]');
  await page.waitForFunction(() => document.querySelector('#catalog-count').textContent === '1,600');
  assert.equal(await nested.count(), 0);
  assert.equal(await page.locator('.folder-row[data-folder="20261020撮影"]').count(), 1);

  await page.click('#module-develop');
  await page.locator('#develop-controls:not([disabled])').waitFor();
  await page.evaluate(() => { window.failRemoval = true; });
  await page.locator('.film-tile.active-photo').click({button:'right'});
  await page.click('#catalog-remove');
  await page.locator('#discard-dialog[open]').waitFor();
  await page.click('#discard-dialog button[value="discard"]');
  await page.waitForFunction(() => !document.querySelector('#error').hidden && document.querySelector('#error').textContent.includes('Injected catalog removal failure'));
  assert.equal(await page.locator('#catalog-count').textContent(), '1,600');
  await page.locator('#develop-controls:not([disabled])').waitFor();
  await page.evaluate(() => { window.failRemoval = false; });

  await page.click('#module-library');
  await page.locator('.folder-row[data-folder=""] .folder-label').click({button:'right'});
  await page.click('#catalog-remove');
  await page.locator('#discard-dialog[open]').waitFor();
  await page.click('#discard-dialog button[value="discard"]');
  await page.waitForFunction(() => document.querySelector('#catalog-count').textContent === '0' && document.querySelector('#result-count').textContent === '0枚の写真');
  assert.equal(await page.locator('#roots .folder-row').count(), 0);
  assert.equal(await page.locator('.film-tile').count(), 0);
  assert.equal(await page.locator('#full-image').isVisible(), false);
};
