// Exercise native range events as well as the real RAW worker, including the first drag.
const assert = require('node:assert/strict');
const {writeFile} = require('node:fs/promises');
async function measure(page) {
  await page.click('#module-develop');
  const idle = () => page.waitForFunction(() => realPreviewPending === 0 && /^(?:data:image\/png|blob:)/.test(document.querySelector('#full-image').src) && document.querySelector('#full-image').complete, null, {timeout:120000});
  await idle();
  if (process.argv.includes('--viewport-race')) return checkViewportRace(page);
  await page.waitForTimeout(2500);
  const results = [];
  for (const field of ['exposure','exposure','shadows','highlights','raw_temperature','raw_tint','contrast','grading-0-2']) {
    if (field === 'grading-0-2') await page.click('#color-grading-panel > summary');
    const slider = page.locator(`#develop-${field}`);
    await slider.scrollIntoViewIfNeeded();
    const box = await slider.boundingBox();
    await page.evaluate(field => {
      const image = document.getElementById('full-image');
      const started = performance.now();
      window.dragMeasure = {started, frames:[], inputs:[], events:[], callStart:calls.length};
      window.dragLoaded = () => dragMeasure.frames.push(performance.now()-started);
      image.addEventListener('load', dragLoaded);
      const input = document.getElementById(`develop-${field}`);
      for (const type of ['input','change','pointerup','pointerdown','focus','blur']) input.addEventListener(type, event => {
        dragMeasure.events.push({type:event.type, time:performance.now()-dragMeasure.started});
        if (event.type==='input') dragMeasure.inputs.push(Number(input.value));
      }, {signal:(window.dragAbort = window.dragAbort || new AbortController()).signal});
    }, field);
    await page.mouse.move(box.x+box.width*.3, box.y+box.height/2);
    await page.mouse.down();
    for (let i=0; i<60; i++) {
      await page.mouse.move(box.x+box.width*(.3+.4*i/59), box.y+box.height/2);
      await page.waitForTimeout(16);
    }
    await page.mouse.up();
    const released = await page.evaluate(() => performance.now()-dragMeasure.started);
    await idle();
    await page.waitForTimeout(900);
    await idle();
    const result = await page.evaluate(({field,released}) => {
      const m=dragMeasure, image=document.getElementById('full-image');
      image.removeEventListener('load',dragLoaded); dragAbort.abort(); window.dragAbort=null;
      const requests=calls.slice(m.callStart).filter(c=>c.command==='develop_preview');
      const during=m.frames.filter(t=>t<released);
      const gaps=during.slice(1).map((v,i)=>v-during[i]).sort((a,b)=>a-b);
      return {field,inputs:m.inputs.length,first_frame_ms:m.frames[0],during:during.length,
        frame_interval_median_ms:gaps[Math.floor(gaps.length/2)],frame_interval_p95_ms:gaps[Math.floor(gaps.length*.95)],
        release_to_last_frame_ms:Math.max(0,m.frames.at(-1)-released),input_duration_ms:released,
        final_value:Number(document.getElementById(`develop-${field}-value`).value),
        final_rendered:field.split('-').reduce((value, key) => value?.[key], requests.at(-1)?.args.settings), final_bound:requests.at(-1)?.args.bound,
        bounds:requests.map(r=>r.args.bound),requests:requests.map(r=>({bound:r.args.bound,start:r.start-m.started,end:r.end-m.started,render_ms:r.render_ms})),events:m.events};
    }, {field,released});
    assert.ok(result.inputs>10, 'Native pointer drag must generate inputs');
    assert.equal(result.final_bound,1600, 'Release must restore display quality');
    assert.equal(result.final_value,result.final_rendered, 'Final render must use the final input');
    results.push(result); console.log(JSON.stringify(result));
  }
  await writeFile(process.env.AE_LATENCY_REPORT,JSON.stringify({surface:`${process.env.AE_WEBKIT?'WebKit':'Chromium'} native pointer events + real RAW worker; image load timestamps`,idle_after_initial_preview_ms:2500,results},null,2));
}
module.exports={measure};

// Requires the real RAW benchmark server. Hold a decoded viewport response across a change of zoom.
async function checkViewportRace(page) {
  const zoomStart = await page.evaluate(() => calls.length);
  await page.click('#navigator-100');
  await page.waitForFunction(() => {
    const image = document.getElementById('develop-region');
    return !image.hidden && image.complete && image.naturalWidth > 0;
  });
  await page.waitForTimeout(250);
  assert.ok(await page.evaluate(start => !calls.slice(start).some(c => c.command === 'develop_preview'
    && c.args.bound === 0 && !c.args.region), zoomStart), 'zoom must settle without a full-image render');
  // Hold a zoomed slider, then release it. The draft covers the same sensor pixels as
  // the sharp tile but carries at most 384 pixels on its longest edge.
  await page.evaluate(() => {
    const tile = document.getElementById('develop-region');
    window.zoomDraftSeen = false;
    const observe = () => {
      if (tile.hidden || !tile.naturalWidth || Math.max(tile.naturalWidth, tile.naturalHeight) > 384) return;
      window.zoomDraftSeen = true;
      tile.removeEventListener('load', observe);
    };
    tile.addEventListener('load', observe);
  });
  const shadowSlider = page.locator('#develop-shadows');
  await shadowSlider.scrollIntoViewIfNeeded();
  const shadowBox = await shadowSlider.boundingBox();
  await page.mouse.move(shadowBox.x + shadowBox.width * .66, shadowBox.y + shadowBox.height / 2);
  await page.mouse.down();
  await page.waitForFunction(() => window.zoomDraftSeen);
  await page.mouse.up();
  await page.waitForFunction(() => {
    const tile = document.getElementById('develop-region');
    return !realPreviewPending && !tile.hidden && tile.complete && Math.max(tile.naturalWidth, tile.naturalHeight) > 384;
  });
  // Stay within the overscan, then pan far enough to need another original-resolution tile.
  const panStart = await page.evaluate(() => {
    const area = document.getElementById('image-area');
    area.scrollLeft += 12;
    return calls.length;
  });
  await page.waitForTimeout(150);
  assert.ok(await page.evaluate(start => !calls.slice(start).some(c => c.args.region), panStart));
  await page.evaluate(() => { document.getElementById('image-area').scrollLeft += 1500; });
  await page.waitForFunction(start => calls.slice(start).some(c => c.command === 'develop_preview' && c.args.region && c.end)
    && !realPreviewPending, panStart);
  await page.waitForTimeout(100);
  await page.evaluate(() => {
    const native = window.__TAURI__.core.invoke;
    window.visibleTiles = 0;
    const tile = document.getElementById('develop-region');
    tile.addEventListener('load', () => { if (!tile.hidden && Math.max(tile.naturalWidth, tile.naturalHeight) > 384) ++window.visibleTiles; });
    window.__TAURI__.core.invoke = async (name, args) => {
      const result = await native(name, args);
      if (name === 'develop_preview' && args.bound === 0 && args.region && !window.releaseViewport)
        await new Promise(resolve => { window.releaseViewport = resolve; });
      return result;
    };
  });
  const slider = page.locator('#develop-exposure');
  await slider.scrollIntoViewIfNeeded();
  const box = await slider.boundingBox();
  await page.mouse.click(box.x + box.width * .72, box.y + box.height / 2);
  await page.waitForFunction(() => typeof window.releaseViewport === 'function');
  const start = await page.evaluate(() => calls.length);
  await page.locator('#navigator-fit').evaluate(button => button.click());
  await page.evaluate(() => window.releaseViewport());
  await page.waitForFunction(start => {
    const fit = calls.slice(start).filter(c => c.command === 'develop_preview' && c.args.bound >= 1600).at(-1);
    return fit?.end && document.getElementById('full-image').naturalWidth === fit.width;
  }, start);
  assert.equal(await page.evaluate(() => window.visibleTiles), 0);
  assert.ok(await page.locator('#develop-region').isHidden());
  await page.click('#navigator-100');
  await page.waitForFunction(() => {
    const tile = document.getElementById('develop-region');
    return !tile.hidden && tile.complete && tile.naturalWidth > 0;
  });
  const samples = await page.evaluate(() => {
    const tile = document.getElementById('develop-region');
    const rect = tile.getBoundingClientRect(), photo = document.getElementById('full-image').getBoundingClientRect();
    const canvas = document.createElement('canvas');
    canvas.width = canvas.height = 1;
    const ctx = canvas.getContext('2d', {willReadFrequently:true});
    return [[0,0], [.5,.5], [.99,.99]].map(([u,v]) => {
      const x = Math.floor(tile.naturalWidth*u), y = Math.floor(tile.naturalHeight*v);
      ctx.drawImage(tile, x, y, 1, 1, 0, 0, 1, 1);
      return {
        u: (rect.left-photo.left + (x+.5)*rect.width/tile.naturalWidth)/photo.width,
        v: (rect.top-photo.top + (y+.5)*rect.height/tile.naturalHeight)/photo.height,
        rgba: Array.from(ctx.getImageData(0,0,1,1).data),
      };
    });
  });
  const wholeStart = await page.evaluate(() => calls.length);
  await page.click('#high-quality');
  await page.waitForFunction(start => {
    const full = calls.slice(start).find(c => c.command === 'develop_preview' && c.args.bound === 0 && !c.args.region);
    return full?.end && document.getElementById('full-image').naturalWidth === full.width &&
      document.getElementById('develop-region').hidden;
  }, wholeStart, {timeout:120000});
  assert.ok(await page.evaluate(samples => {
    const image = document.getElementById('full-image'), canvas = document.createElement('canvas');
    canvas.width = canvas.height = 1;
    const ctx = canvas.getContext('2d', {willReadFrequently:true});
    return samples.every(({u,v,rgba}) => {
      ctx.drawImage(image, Math.floor(u*image.naturalWidth), Math.floor(v*image.naturalHeight), 1, 1, 0, 0, 1, 1);
      return ctx.getImageData(0,0,1,1).data.every((value,i) => value === rgba[i]);
    });
  }, samples), 'each tile pixel must be placed at the corresponding whole-photo coordinate');
}
