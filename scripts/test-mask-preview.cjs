const assert = require('node:assert/strict');
const {readFileSync} = require('node:fs');
const path = require('node:path');

(async () => {
  const {maskCoverage, brushOverlay} = await import('../desktop/ui/mask-preview.ts');
  const shape = {kind:'linear', operation:'add', start:[0,0], end:[0,.5], radius:.15, feather:.5, opacity:1, points:[]};
  const mask = {shapes:[shape], invert:false};
  assert.deepEqual([...maskCoverage(mask, 4, 4)], [.75,.75,.75,.75,.25,.25,.25,.25,0,0,0,0,0,0,0,0]);
  for (const kind of ['linear','radial','brush']) {
    const selection = {...shape, kind, start:[.5,.5], end:[.8,.8], points:[[.3,.5],[.7,.5]]};
    const original = maskCoverage({shapes:[selection]}, 64, 32);
    assert.ok(original.some(v => v > .9)); assert.ok(original.some(v => v === 0));
    for (const operation of ['add','subtract','intersect']) {
      const combined = maskCoverage({shapes:[selection,{...selection,operation}]}, 64, 32);
      for (let i=0; i<original.length; i++) {
        const expected = operation==='add' ? original[i] : operation==='subtract' ? original[i]*(1-original[i]) : original[i]**2;
        assert.ok(Math.abs(combined[i]-expected)<1e-6, `${kind} ${operation}`);
      }
    }
    const inverted = maskCoverage({shapes:[selection],invert:true}, 64, 32);
    for (let i=0; i<original.length; i++) assert.ok(Math.abs(inverted[i]+original[i]-1)<1e-6);
  }
  const ellipse = {...shape, kind:'radial', start:[.5,.5], end:[.70,.55], rotation:Math.PI/2, feather:0};
  const raster = maskCoverage({shapes:[ellipse]}, 100, 50);
  assert.ok(raster[12*100+50] > .99 && raster[25*100+63] === 0);
  const invertedMask = {shapes:[ellipse], invert:true};
  const brush = {...shape, kind:'brush', points:[[.3,.4]], radius:.2, feather:.6};
  const brushPixels = maskCoverage({shapes:[brush]},100,50);
  const erased = maskCoverage({shapes:[ellipse,{...brush,operation:'subtract',on_inverted:true}],invert:true},100,50);
  const grouped = maskCoverage({shapes:[brush,{...shape,kind:'group',group:invertedMask,operation:'intersect'}]},100,50);
  for (let i=0;i<raster.length;i++) {
    assert.ok(Math.abs(erased[i]-(1-raster[i])*(1-brushPixels[i]))<1e-6);
    assert.ok(Math.abs(grouped[i]-(1-raster[i])*brushPixels[i])<1e-6);
  }
  for (const operation of ['add','subtract','intersect']) for (const invert of [false,true]) {
    const stroke = {...brush,operation,on_inverted:invert,opacity:.37,points:[]};
    const mask = {shapes:[ellipse],invert};
    const pixels = new Float32Array(40*24);
    const append = brushOverlay(mask,stroke,40,24,(i,coverage)=>{ pixels[i]=coverage; });
    for (const point of [[.3,.4],[.7,.5],[.3,.4],[.3,.4],[.2,.65]]) {
      stroke.points.push(point);
      append();
      assert.deepEqual(pixels,maskCoverage({shapes:[ellipse,stroke],invert},40,24));
    }
  }
  // An offset, non-square crop must match the same pixels in the full overlay.
  const crop = [.25, .25, .5, .375];
  const stroke = {...brush, points:[[.3,.3],[.65,.5]]};
  const croppedMask = {shapes:[ellipse, {...shape,kind:'group',group:{shapes:[stroke]}}]};
  const full = maskCoverage(croppedMask, 96, 64);
  const cropped = maskCoverage(croppedMask, 48, 24, crop);
  const live = new Float32Array(48*24);
  brushOverlay({shapes:[ellipse]}, stroke, 48, 24, (i,v) => {live[i]=v;}, crop)();
  for (let y=0; y<24; y++) for (let x=0; x<48; x++) {
    assert.ok(Math.abs(full[(16+y)*96+24+x]-cropped[y*48+x]) < 1e-6);
    assert.ok(Math.abs(live[y*48+x]-cropped[y*48+x]) < 1e-6);
  }
  const dot = {...shape,kind:'brush',points:[[.5,.5]],radius:.2,feather:0};
  const pixels = maskCoverage({shapes:[dot]}, 80, 40);
  const horizontal = [...pixels.slice(20*80,21*80)].filter(v=>v>0).length;
  const vertical = Array.from({length:40},(_,y)=>pixels[y*80+40]).filter(v=>v>0).length;
  assert.equal(horizontal,vertical,'a brush must stay round on a non-square photo');
  assert.equal(maskCoverage({shapes:[{...shape,kind:'color'}]},4,4),null,'retain legacy masks without inventing a selection preview');
  console.log('Mask overlay coverage: gradients, brush aspect, add/subtract/intersection and inversion passed.');
})().catch(error=>{console.error(error);process.exitCode=1;});
