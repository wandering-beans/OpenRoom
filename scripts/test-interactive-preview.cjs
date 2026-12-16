const assert = require('node:assert/strict');

module.exports = async function testInteractivePreview(page) {
  await page.evaluate(() => {
    window.photoMetadataGate = new Promise(resolve => { window.releasePhotoMetadata = resolve; });
  });
  await page.click('#toggle-inspector');
  await page.waitForFunction(() => calls.some(c => c.command === 'photo_metadata' && c.args.id === 1));
  await page.evaluate(() => { for (const id of ['presets-panel','snapshots-panel','develop-history-panel']) document.getElementById(id).open = false; });
  await page.click('#module-develop');
  await page.waitForFunction(() => document.getElementById('full-image').src.includes('develop-1-0-1600'));
  await page.waitForFunction(() => calls.some(c => c.command === 'warm_develop_preview'));
  assert.equal(await page.evaluate(() => calls.some(c => c.command === 'develop_history' ||
    c.command === 'develop_workflow' && c.args.request.action === 'list')), false, 'hidden sidebar lists wait until opened');
  const metadataReads = () => page.evaluate(() => calls.filter(c => c.command === 'photo_metadata' && c.args.id === 1).length);
  assert.equal(await metadataReads(), 1, 'Develop joins the pending library metadata read');
  await page.evaluate(() => window.releasePhotoMetadata());
  await page.waitForFunction(() => document.querySelector('#develop-photo-info').textContent.includes('ISO 400'));
  await page.waitForTimeout(100);
  assert.ok((await page.locator('#full-image').getAttribute('src')).includes('develop-1-0-1600'),
    'warming the drag worker must not replace the displayed high-quality preview');
  // The initial fast preview must not cap later Fit renders on a large display.
  const initialViewport = page.viewportSize();
  await page.setViewportSize({width: 3000, height: 2500});
  await page.click('#develop-before');
  await page.waitForFunction(() => {
    const edge = calls.filter(c => c.command === 'develop_preview').at(-1)?.args.bound;
    return edge > 1600 && edge < 4096 && edge % 128 === 0 && document.getElementById('full-image').src.endsWith('-' + edge);
  });
  await page.setViewportSize(initialViewport);
  await page.click('#develop-before');
  await page.waitForFunction(() => document.getElementById('full-image').src.endsWith('-1600'));
  // Input arrives faster than the renderer. Hold each frame so the ordering is deterministic.
  const dragStart = await page.evaluate(async () => {
    const start = calls.length;
    window.holdDevelopPreview = true;
    const slider = document.getElementById('develop-exposure');
    slider.dispatchEvent(new PointerEvent('pointerdown', {bubbles:true,pointerId:9}));
    slider.value = '0.15'; slider.dispatchEvent(new Event('input', {bubbles:true}));
    await Promise.resolve();
    return {start, dispatched: calls.slice(start).some(c => c.command === 'develop_preview')};
  });
  assert.ok(dragStart.dispatched, 'the first drag preview must start before the next event or paint');
  await page.waitForFunction(() => typeof window.releaseDevelopPreview === 'function');
  await page.evaluate(() => {
    const slider = document.getElementById('develop-exposure');
    for (const value of ['0.25', '0.35']) {
      slider.value = value; slider.dispatchEvent(new Event('input', {bubbles:true}));
    }
    window.releaseDevelopPreview();
  });
  await page.waitForFunction(() => typeof window.releaseDevelopPreview === 'function');
  assert.ok((await page.locator('#full-image').getAttribute('src')).includes('-0.15-384'),
    'a continuous drag must show completed drafts while the latest input is rendering');
  await page.evaluate(() => {
    window.holdDevelopPreview = false;
    window.dispatchEvent(new PointerEvent('pointerup', {pointerId:9}));
  });
  await page.waitForFunction(() => document.getElementById('full-image').src.includes('-0.35-1600'));
  await page.evaluate(() => window.releaseDevelopPreview());
  assert.deepEqual(await page.evaluate(start => calls.slice(start).filter(c => c.command === 'develop_preview')
    .map(c => [c.args.bound,c.args.settings.exposure]), dragStart.start), [[384,.15],[384,.35],[1600,.35]]);
  // The RAW worker may yield a draft to a display request, even for the current edit.
  const interrupted = await page.evaluate(async () => {
    const start = calls.length;
    window.previewFailures = ['Preview cancelled', new Error('Preview cancelled')];
    const slider = document.getElementById('develop-exposure');
    slider.dispatchEvent(new PointerEvent('pointerdown', {bubbles:true,pointerId:10}));
    slider.value = '0.4';
    slider.dispatchEvent(new Event('input', {bubbles:true}));
    await new Promise(resolve => setTimeout(resolve, 0));
    const warning = document.querySelector('#error [role=alert]').textContent;
    window.dispatchEvent(new PointerEvent('pointerup', {pointerId:10}));
    return {start, warning};
  });
  assert.equal(interrupted.warning, '', 'a cancelled drag frame should not raise a warning');
  await page.waitForFunction(() => document.getElementById('full-image').src.includes('-0.4-1600'), null, {timeout:3000});
  assert.deepEqual(await page.evaluate(start => calls.slice(start).filter(c => c.command === 'develop_preview')
    .map(c => c.args.bound), interrupted.start), [384,1600,1600], 'only the latest settled frame should retry');
  assert.equal(await page.isVisible('#error'), false);
  const settle = value => page.evaluate(value => {
    const slider = document.getElementById('develop-exposure');
    slider.value = value;
    slider.dispatchEvent(new Event('input', {bubbles:true}));
    slider.dispatchEvent(new Event('change', {bubbles:true}));
  }, value);
  await page.evaluate(() => { window.previewFailures = ['現像対象が変更されました。', 'Preview cancelled', 'Injected decode failure']; });
  await settle('0.45');
  await page.waitForFunction(() => document.getElementById('develop-status').textContent === '現像プレビューを生成できません');
  assert.equal(await page.evaluate(() => window.previewFailures.length), 1, 'repeated cancellation must stop after one retry');
  assert.equal(await page.isVisible('#error'), false);
  const fitted = await page.locator('#full-image').boundingBox();
  await settle('0.35');
  await page.getByRole('alert').filter({hasText:'Injected decode failure'}).waitFor();
  await page.click('#error button');
  // The warning occupied a row. Wait for ResizeObserver to restore Fit before measuring the drag.
  await page.waitForFunction(({width, height}) => {
    const image = document.getElementById('full-image').getBoundingClientRect();
    return Math.abs(image.width - width) < 1 && Math.abs(image.height - height) < 1;
  }, fitted);
  for (const bound of [1600, 0]) {
    if (bound === 0) await page.click('#zoom-in');
    await page.waitForFunction(bound => document.getElementById('full-image').src.endsWith(`-${bound}`) && document.getElementById('full-image').complete, bound);
    const before = await page.locator('#full-image').boundingBox();
    await page.evaluate(() => {
      const slider = document.getElementById('develop-exposure');
      window.gestureCallStart = calls.length;
      slider.focus();
      slider.dispatchEvent(new PointerEvent('pointerdown', {bubbles:true,pointerId:7}));
      slider.value = '0.5';
      slider.dispatchEvent(new Event('input', {bubbles:true}));
      slider.blur(); // WebKit blurs ranges after mouse-down while the drag is still active.
    });
    await page.waitForFunction(() => document.getElementById('full-image').src.includes('develop-1-0.5-384'));
    const during = await page.locator('#full-image').boundingBox();
    assert.ok(Math.abs(before.width-during.width) < 1 && Math.abs(before.height-during.height) < 1,
      'interactive preview must preserve fitted size and 100% zoom');
    await page.waitForFunction(bound => document.getElementById('full-image').src.includes(`develop-1-0.5-${bound}`), bound);
    assert.ok(await page.evaluate(() => !calls.slice(gestureCallStart).some(c => c.command === 'save_develop')),
      'restoring sharp pixels while the pointer is held must not commit the gesture');
    await page.evaluate(() => {
      const slider = document.getElementById('develop-exposure');
      slider.value = '0.75'; slider.dispatchEvent(new Event('input', {bubbles:true}));
    });
    await page.waitForFunction(() => document.getElementById('full-image').src.includes('-0.75-384'));
    await page.waitForFunction(bound => document.getElementById('full-image').src.includes(`develop-1-0.75-${bound}`), bound);
    await page.evaluate(() => window.dispatchEvent(new PointerEvent('pointerup', {pointerId:7})));
    await page.waitForFunction(() => calls.some(c => c.command === 'save_develop' && c.args.settings.exposure === 0.75));
    assert.equal(await page.evaluate(bound => calls.slice(gestureCallStart).filter(c => c.command === 'develop_preview'
      && c.args.settings.exposure === .75 && c.args.bound === bound).length, bound), 1, 'release must reuse the settled frame');
    assert.equal(Number(await page.inputValue('#develop-exposure')), 0.75);
  }
  // A slow full-resolution request must not hold up a new drag or replace its newer image.
  await page.evaluate(() => {window.holdDevelopPreview = true;});
  await page.click('#high-quality');
  await page.waitForFunction(() => typeof window.releaseDevelopPreview === 'function');
  await page.evaluate(() => {
    window.holdDevelopPreview = false;
    const slider = document.getElementById('develop-exposure');
    slider.dispatchEvent(new PointerEvent('pointerdown', {bubbles:true}));
    slider.value = '1'; slider.dispatchEvent(new Event('input', {bubbles:true}));
  });
  await page.waitForFunction(() => document.getElementById('full-image').src.includes('develop-1-1-384'));
  assert.ok(await page.evaluate(() => calls.some(c => c.command === 'cancel_develop_preview')));
  await page.evaluate(() => {window.releaseDevelopPreview();});
  await page.evaluate(() => document.getElementById('develop-exposure').dispatchEvent(new Event('change', {bubbles:true})));
  await page.waitForFunction(() => document.getElementById('full-image').src.includes('develop-1-1-0'));
  // Comparing the same fixed reference across edits needs only the edited full-size frame.
  if (!await page.locator('#sidebar').isVisible()) await page.click('#toggle-sidebar');
  await page.click('#develop-history-panel > summary');
  await page.waitForFunction(() => calls.some(c => c.command === 'develop_history'));
  await page.waitForFunction(() => document.getElementById('navigator-image').src === document.getElementById('full-image').src);
  await page.click('#snapshots-panel > summary');
  await page.waitForFunction(() => calls.some(c => c.command === 'develop_workflow' && c.args.request.action === 'list' && c.args.request.item_id === 1));
  assert.equal(await page.evaluate(() => calls.some(c => c.command === 'develop_workflow' && c.args.request.action === 'list' && c.args.request.item_id == null)), false);
  await page.click('.comparison-options > summary');
  await page.selectOption('#compare-mode', 'side');
  await page.waitForFunction(() => document.getElementById('compare-image').src.endsWith('develop-1-0-0'));
  const reference = await page.locator('#compare-image').getAttribute('src');
  const comparisonStart = await page.evaluate(() => calls.length);
  await page.fill('#develop-exposure-value', '1.25');
  await page.locator('#develop-exposure-value').blur();
  await page.waitForFunction(() => document.getElementById('full-image').src.endsWith('develop-1-1.25-0'));
  await page.waitForFunction(() => document.getElementById('develop-status').textContent === '保存済み');
  assert.equal(await page.locator('#compare-image').getAttribute('src'), reference);
  assert.deepEqual(await page.evaluate(start => calls.slice(start).filter(c => c.command === 'develop_preview' && c.args.bound === 0)
    .map(c => c.args.settings.exposure), comparisonStart), [1.25]);
  const replacementStart = await page.evaluate(() => { window.developSourceVersion = 'replaced'; return calls.length; });
  await page.fill('#develop-exposure-value', '1.5');
  await page.locator('#develop-exposure-value').blur();
  await page.waitForFunction(start => calls.slice(start).some(c => c.command === 'develop_preview' && c.args.bound === 0
    && c.args.settings.exposure === 0), replacementStart);
  assert.deepEqual(await page.evaluate(start => calls.slice(start).filter(c => c.command === 'develop_preview' && c.args.bound === 0)
    .map(c => c.args.settings.exposure), replacementStart), [1.5, 0], 'replacing the original invalidates the fixed reference');
  await page.click('#compare-current');
  await page.waitForFunction(() => document.getElementById('compare-image').src.endsWith('develop-1-1.5-0'));
  await page.selectOption('#compare-mode', '');
  await page.waitForFunction(() => !document.getElementById('image-area').dataset.compare);
  const viewport = page.viewportSize();
  await page.setViewportSize({width: 2000, height: 1350});
  await page.click('#navigator-fit');
  const fitStart = await page.evaluate(() => { window.smallDevelopSource = true; return calls.length; });
  await page.click('#develop-before');
  await page.waitForFunction(() => document.getElementById('full-image').src.endsWith('develop-1-0-1600'));
  assert.deepEqual(await page.evaluate(start => calls.slice(start).filter(c => c.command === 'develop_preview').map(c => c.args.bound), fitStart),
    [1600], 'an original smaller than the Fit view cannot gain detail at a higher tier');
  await page.evaluate(() => {
    window.smallDevelopSource = false;
    window.holdFitUpgrade = new Promise(resolve => { window.releaseFitUpgrade = resolve; });
  });
  const fitEdit = await page.inputValue('#develop-exposure-value');
  await page.click('#develop-before');
  await page.waitForFunction(value => calls.filter(c => c.command === 'develop_preview').at(-1)?.args.bound > 1600 &&
    document.getElementById('full-image').src.endsWith(`develop-1-${value}-1600`), fitEdit);
  await page.evaluate(() => { window.holdFitUpgrade = null; window.releaseFitUpgrade(); });
  await page.waitForFunction(value => {
    const edge = calls.filter(c => c.command === 'develop_preview').at(-1)?.args.bound;
    return edge > 1600 && edge <= 4096 && document.getElementById('full-image').src.endsWith(`develop-1-${value}-${edge}`);
  }, fitEdit);
  await page.setViewportSize(viewport);
  // A warmup finishing after leaving Develop must not change the library image or show an error.
  await page.click('#module-library');
  await page.waitForFunction(() => document.getElementById('navigator-image').src.includes('preview-1-384'));
  await page.evaluate(() => { window.holdWarmup = true; });
  await page.click('#module-develop');
  await page.waitForFunction(() => typeof window.releaseWarmup === 'function');
  await page.click('#module-library');
  await page.waitForFunction(() => document.getElementById('full-image').src.includes('#preview-1-1600'));
  const libraryImage = await page.locator('#full-image').getAttribute('src');
  await page.evaluate(() => { window.holdWarmup=false; window.releaseWarmup(); });
  await page.waitForTimeout(100);
  assert.equal(await page.locator('#full-image').getAttribute('src'), libraryImage);
  assert.equal(await page.locator('#error').isVisible(), false);
  await page.click('#toggle-inspector');
  await page.waitForFunction(() => document.querySelector('#photo-details').textContent.includes('Camera 1'));
  assert.equal(await metadataReads(), 1, 'editing a photo preserves its original EXIF');
  // While reads are blocked, select B, C, then B again. Native code cancels the first B.
  await page.evaluate(() => {
    window.photoMetadataGate = new Promise(resolve => { window.releasePhotoMetadata = resolve; });
  });
  const start = await page.evaluate(() => calls.length);
  for (const [id, button] of [[2,'film-next'], [3,'film-next'], [2,'film-previous']]) {
    await page.click('#' + button);
    await page.waitForFunction(id => calls.filter(c => c.command === 'photo_metadata').at(-1).args.id === id, id);
  }
  await page.evaluate(() => window.releasePhotoMetadata());
  await page.waitForFunction(() => document.querySelector('#photo-details').textContent.includes('Camera 2'));
  assert.deepEqual(await page.evaluate(start => calls.slice(start).filter(c => c.command === 'photo_metadata').map(c => c.args.id), start), [2,3,2]);
  const scroll = await page.evaluate(() => {
    const strip = document.getElementById('filmstrip');
    window.thumbnailGate = new Promise(resolve => { window.releaseThumbnails = resolve; });
    const start = calls.length;
    strip.scrollLeft = Math.floor(strip.scrollWidth / 2);
    return {start, first:Math.floor(strip.scrollLeft / 83) + 1, last:Math.ceil((strip.scrollLeft + strip.clientWidth) / 83)};
  });
  await page.waitForFunction(({start}) => calls.slice(start).filter(c => c.command === 'preview' && !c.args.large).length === 8, scroll);
  const newThumbnails = () => page.evaluate(({start}) => calls.slice(start).filter(c => c.command === 'preview' && !c.args.large).map(c => c.args.id), scroll);
  const visible = await newThumbnails();
  assert.ok(visible.every(id => id >= scroll.first && id <= scroll.last), 'the first workers must serve photos inside the viewport');
  await page.click('#toggle-filmstrip');
  await page.evaluate(() => { window.thumbnailGate = null; window.releaseThumbnails(); });
  await page.waitForTimeout(100);
  assert.deepEqual(await newThumbnails(), visible, 'hiding the strip drops queued offscreen reads');
  await page.click('#toggle-filmstrip');
  await page.waitForFunction(() => [...document.querySelectorAll('.film-tile')].length > 8 &&
    [...document.querySelectorAll('.film-tile')].every(tile => tile.querySelector('img')?.naturalWidth));
  // A full-image request (e.g. a photo with a warp) can finish after we returned to Fit.
  await page.setViewportSize({width: 1200, height: 730});
  await page.goto(new URL('/', page.url()).href);
  await page.click('#module-develop');
  await page.waitForFunction(() => document.getElementById('full-image').src.endsWith('-1600'));
  const zoomStart = await page.evaluate(() => { window.holdOriginalLoad = true; return calls.length; });
  await page.click('#navigator-100');
  await page.waitForFunction(() => typeof window.releaseOriginalLoad === 'function');
  await page.click('#navigator-fit');
  await page.evaluate(() => window.releaseOriginalLoad());
  await page.waitForFunction(() => window.originalLoadFinished);
  await page.waitForTimeout(100);
  assert.ok((await page.locator('#full-image').getAttribute('src')).endsWith('-1600'),
    'a late original must not replace an unchanged Fit frame');
  assert.equal(await page.evaluate(start => calls.slice(start).filter(c => c.command === 'develop_preview').length, zoomStart),
    1, 'Fit should reuse its existing pixels');
  await page.setViewportSize(initialViewport);
  // At 100% the visible RAW tile must use the same rounded edge as the saved crop.
  for (const [turns, expected] of [[0, [494, 1045, 373, 254]], [1, [740, 697, 560, 169]]]) {
    await page.goto(new URL('/', page.url()).href);
    await page.evaluate(async turns => {
      window.rawFixture = true;
      const {settings, revision} = await __TAURI__.core.invoke('get_develop', {id:1});
      settings.crop = [.12331, .17411, .09331, .04231];
      settings.quarter_turns = turns; settings.flip_h = !!turns;
      if (turns) {
        settings.angle = -8.3;
        settings.distortion = 12;
        settings.repairs = [{mode:'heal', target:[.4,.5], source:[.51,.63], radius:.04, feather:.3, opacity:.8}];
      }
      settings.crop_from_end = [true, true];
      await __TAURI__.core.invoke('save_develop', {id:1, settings, expectedRevision:revision,
        steps:[{settings, label:'Crop'}], undo:[]});
    }, turns);
    await page.click('#module-develop');
    await page.waitForFunction(() => document.querySelector('#full-image').src.includes('develop-')
      && document.querySelector('#develop-status').textContent === '保存済み');
    await page.click('#navigator-100');
    await page.waitForFunction(() => calls.some(c => c.command === 'develop_preview' && c.args.region));
    const region = await page.evaluate(() => calls.find(c => c.command === 'develop_preview' && c.args.region).args.region);
    assert.deepEqual(region, expected, '100% RAW uses the oriented crop rounded from the far edges');
  }
  // A larger Fit should prepare its projection without waiting for an edit.
  await page.setViewportSize({width: 2048, height: 1012});
  await page.goto(new URL('/', page.url()).href);
  await page.evaluate(() => {
    window.rawFixture = true;
    window.holdFitUpgrade = new Promise(resolve => { window.releaseFitUpgrade = resolve; });
  });
  await page.click('#module-develop');
  await page.waitForFunction(() => document.querySelector('#full-image').src.endsWith('develop-1-0-1600'));
  const firstFit = await page.locator('#full-image').boundingBox();
  await page.evaluate(() => window.releaseFitUpgrade());
  await page.waitForFunction(() => calls.some(c => c.command === 'warm_develop_preview'));
  const sizes = await page.evaluate(() => calls.filter(c => c.command === 'develop_preview').map(c => c.args.bound));
  assert.equal(sizes[0], 1600);
  assert.equal(sizes.length, 2);
  assert.ok(sizes[1] > 1600 && sizes[1] <= 2048 && sizes[1] % 128 === 0);
  assert.ok((await page.locator('#full-image').getAttribute('src')).endsWith('-' + sizes[1]));
  assert.deepEqual(await page.locator('#full-image').boundingBox(), firstFit,
    'rounding the upgraded RAW preview must not shift or resize the fitted photo');
  console.log('Interactive preview: lightweight drag, final quality, stable zoom, and superseded render checks passed.');
};
