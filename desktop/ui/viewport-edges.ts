import { PreviewSource } from './backend';
import type { DevelopedPreview, PreviewRegion } from './models';
import { covers, placeRegion, visibleRect } from './viewport';

export type EdgeRequest = (region: PreviewRegion, idle: boolean) => Promise<DevelopedPreview>;

export async function decodeRegion(frame: DevelopedPreview, className: string) {
  const rect = frame.region;
  if (!rect || rect[2] !== frame.info.width || rect[3] !== frame.info.height) throw Error('Invalid viewport');
  const layer = new Image(), source = new PreviewSource();
  layer.className = className;
  layer.alt = '';
  layer.src = source.get(frame);
  try { await layer.decode(); }
  catch (error) { source.clear(); throw error; }
  return {layer, source, rect};
}

// Extend one complete side at a time. The union stays rectangular even if a
// diagonal drag reverses or the next request fails halfway through.
export class ViewportEdges {
  private layers: (Awaited<ReturnType<typeof decodeRegion>> & {axis: 0 | 1; delta: number})[] = [];
  private following = false;
  private lastView?: PreviewRegion;
  private pixels: number;
  private timer?: ReturnType<typeof setTimeout>;
  private disposed = false;
  private pending?: Promise<boolean>;

  constructor(private image: HTMLImageElement, private anchor: HTMLImageElement, private bounds: PreviewRegion,
    private crop: PreviewRegion, private version: string, private request: EdgeRequest) {
    this.bounds = [...bounds];
    this.pixels = bounds[2] * bounds[3];
  }

  covers(view: PreviewRegion) { return covers(this.bounds, view); }

  // While dragging towards a cached boundary, give the worker a few frames
  // to extend that side before it comes on screen.
  follow(view: PreviewRegion) {
    const last = this.lastView;
    this.lastView = view;
    if (!last || !this.following || this.pending || this.disposed || document.hidden) return;
    const [x,y,w,h] = this.bounds, [cx,cy,cw,ch] = this.crop;
    const [left,top,width,height] = view;
    if (Math.abs(left-last[0]) > 192 || Math.abs(top-last[1]) > 96) return;
    const dx = left < last[0] && left-x < 192 && x > cx ? -448 :
      left+width > last[0]+last[2] && x+w-left-width < 192 && x+w < cx+cw ? 448 : 0;
    const dy = top < last[1] && top-y < 96 && y > cy ? -224 :
      top+height > last[1]+last[3] && y+h-top-height < 96 && y+h < cy+ch ? 224 : 0;
    if (!dx && !dy) return;
    void this.add(dx ? 0 : 1, dx || dy, true).then(ok => { if (!ok) this.following = false; });
  }

  place() {
    for (const {layer,rect} of this.layers) placeRegion(this.image, layer, this.crop, rect);
  }

  clear() {
    clearTimeout(this.timer);
    this.disposed = true;
    for (const {layer,source} of this.layers) {
      layer.remove();
      source.clear();
    }
    this.layers = [];
  }

  // Only the opposite, outermost strip can leave without making a hole.
  // Perpendicular strips may overhang the smaller rectangle.
  private makeRoom(axis: 0 | 1, amount: number, pixels: number) {
    const fits = () => this.layers.length < 8 && this.pixels + pixels <= 16_000_000;
    if (fits()) return true;
    const view = visibleRect(this.image, this.crop);
    if (!view) return false;
    for (let i = this.layers.length-1; i >= 0; --i) {
      const edge = this.layers[i];
      if (edge.axis !== axis || edge.delta*amount >= 0) continue;
      const length = Math.abs(edge.delta);
      if (edge.delta < 0) {
        if (this.bounds[axis]+length > view[axis]) return false;
        this.bounds[axis] += length;
      } else if (this.bounds[axis]+this.bounds[axis+2]-length < view[axis]+view[axis+2]) return false;
      this.bounds[axis+2] -= length;
      this.pixels -= edge.rect[2]*edge.rect[3];
      edge.source.clear();
      edge.layer.remove();
      this.layers.splice(i,1);
      if (fits()) return true;
    }
    return false;
  }

  private async add(axis: 0 | 1, amount: number, idle: boolean) {
    // Idle and visible strips must agree on the same starting rectangle.
    this.pending = this.load(axis, amount, idle);
    try { return await this.pending; }
    finally { this.pending = undefined; }
  }

  private async load(axis: 0 | 1, amount: number, idle: boolean) {
    const [x,y,w,h] = this.bounds;
    const start = axis ? y : x, end = start + (axis ? h : w);
    const available = amount < 0 ? start-this.crop[axis] : this.crop[axis]+this.crop[axis+2]-end;
    const length = Math.min(Math.abs(amount), available);
    if (length <= 0) return true;
    // Overlap by two real pixels for bilinear filtering at fractional zoom.
    const first = amount < 0 ? start-length : end-2;
    const rect: PreviewRegion = axis ? [x,first,w,length+2] : [first,y,length+2,h];
    const pixels = rect[2]*rect[3];
    if (!idle && !this.makeRoom(axis,amount,pixels)) return false;
    try {
      const frame = await this.request(rect, idle);
      if (this.disposed || frame.source_version !== this.version || !frame.region || frame.region.some((n,i) => n !== rect[i])) return false;
      // A skipped prefetch or a reversal must not discard the opposite side.
      if (idle && !this.makeRoom(axis,amount,pixels)) return false;
      const edge = await decodeRegion(frame, this.anchor.id === 'develop-region' ? 'develop-edge' : 'library-region');
      if (this.disposed) { edge.source.clear(); return false; }
      placeRegion(this.image, edge.layer, this.crop, edge.rect);
      this.anchor.after(edge.layer);
      this.layers.push({...edge, axis, delta:Math.sign(amount)*length});
      this.pixels += pixels;
      this.bounds[axis] = Math.min(first, this.bounds[axis]);
      this.bounds[axis+2] += length;
      return true;
    } catch { return false; }
  }

  prepare(delay = 48) {
    if (this.pixels > 8_000_000 || this.bounds[2] < 2 || this.bounds[3] < 2) return;
    // Let the center paint and any immediate scroll reach the worker first.
    this.timer = setTimeout(() => requestAnimationFrame(() => this.warm(false)), delay);
  }

  private async warm(outer: boolean) {
    if (this.disposed || !this.timer || document.hidden) return;
    const view = visibleRect(this.image, this.crop);
    if (!view || !this.covers(view)) return;
    const [left,top,width,height] = view;
    // Expand each side in two passes. Leave room for overlaps in the
    // 16 MP budget, including the center and all four corners.
    let limit = Math.min(1024, width, height*2);
    while (limit > 0 && (width+2*limit)*(height+limit) > 15_900_000) limit -= 32;
    const [x,y,w,h] = this.bounds;
    // Spend the first pass mostly on horizontal travel. Defer the rest so
    // a new command need not wait for the far side of the photo.
    const dx = outer ? limit : Math.floor(limit*.75);
    const dy = Math.floor(limit/(outer ? 2 : 4));
    const sides = [left+width+dx-x-w, top+height+dy-y-h, left-dx-x, top-dy-y];
    for (const [i,delta] of sides.entries()) {
      if (this.disposed || document.hidden || !this.timer) return;
      if (i < 2 ? delta <= 0 : delta >= 0) continue;
      if (!await this.add(i%2 ? 1 : 0, delta, true)) return;
    }
    if (!outer && this.timer && !this.disposed) {
      this.timer = setTimeout(() => this.warm(true), 80);
      return;
    }
    if (!this.disposed && this.timer) this.following = true;
  }

  async extend(view: PreviewRegion) {
    clearTimeout(this.timer);
    this.timer = undefined;
    // Never queue another ring after a miss. Reuse a side already in flight.
    if (this.pending) {
      await this.pending;
      if (this.disposed) return true;
      view = visibleRect(this.image, this.crop) ?? view;
    }
    if (this.covers(view)) return true;
    const [x,y,w,h] = this.bounds, [left,top,width,height] = view;
    if (width > w || height > h || w < 2 || h < 2) return false;
    const dx = Math.min(0,left-x) || Math.max(0,left+width-x-w);
    const dy = Math.min(0,top-y) || Math.max(0,top+height-y-h);
    const overlap = Math.max(0,width-Math.abs(dx)) * Math.max(0,height-Math.abs(dy));
    if (overlap < width*height/2) return false;
    // A drag can start before the idle pass. Follow the pointer from here.
    this.lastView = view;
    this.following = true;
    // Leave enough margin to continue a drag without decoding a new strip
    // for each pointer event. A large jump needs less extra space.
    const step = (n: number, size: number) => Math.sign(n) * Math.max(size, Math.abs(n)+32);
    // Both views recheck coverage on completion, so a diagonal drag always
    // uses the latest pointer position for its second strip.
    return dx ? this.add(0,step(dx,384),false) : this.add(1,step(dy,128),false);
  }
}
