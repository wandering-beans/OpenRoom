import type { PreviewRegion } from './models';

// Keep the uncompressed viewport below 128 MiB even with an alpha plane.
const maxViewportPixels = 32_000_000;
type Overscan = 'idle' | 'zoom';

// Match the 100% click anchor. Keep speculative work to one small viewport.
export function zoomTarget(image: HTMLImageElement, crop: PreviewRegion, pointer?: [number, number], ready?: PreviewRegion | null, overscan?: Overscan) {
  const area = image.parentElement!, box = image.getBoundingClientRect();
  const w = area.clientWidth, h = area.clientHeight;
  if (!box.width || !box.height || !w || !h) return;
  const [cx,cy,width,height] = crop;
  const x = pointer ? (pointer[0]-box.left)/box.width : .5;
  const y = pointer ? (pointer[1]-box.top)/box.height : .5;
  if (x < 0 || y < 0 || x > 1 || y > 1) return;
  // The image has half a viewport of margin, so even a corner can be
  // centered. Only request the part of the viewport that intersects it.
  const left = Math.max(0, Math.floor(x*width - w/2)), top = Math.max(0, Math.floor(y*height - h/2));
  const right = Math.min(width, Math.ceil(x*width + w/2)), bottom = Math.min(height, Math.ceil(y*height + h/2));
  const view: PreviewRegion = [cx+left,cy+top,right-left,bottom-top];
  if ((view[2] === width && view[3] === height) || (ready && covers(ready, view))) return;
  const rect = paddedRect(view, crop, null, overscan);
  // A single prepared viewport can cover a 4K screen.
  if (rect[2]*rect[3] <= 8_000_000) return rect;
}

export function visibleRect(image: HTMLImageElement, [cx,cy,w,h]: PreviewRegion): PreviewRegion | undefined {
  const photo = image.getBoundingClientRect(), area = image.parentElement!, view = area.getBoundingClientRect();
  if (!photo.width || !photo.height) return;
  const dx = view.left + area.clientLeft - photo.left, dy = view.top + area.clientTop - photo.top;
  const left = Math.max(0, Math.floor(dx * w / photo.width));
  const top = Math.max(0, Math.floor(dy * h / photo.height));
  const right = Math.min(w, Math.ceil((dx + area.clientWidth) * w / photo.width));
  const bottom = Math.min(h, Math.ceil((dy + area.clientHeight) * h / photo.height));
  const width = right-left, height = bottom-top;
  if (width > 0 && height > 0 && width*height <= maxViewportPixels) return [cx+left,cy+top,width,height];
}

export function placeRegion(image: HTMLImageElement, layer: HTMLImageElement, [cx,cy,w,h]: PreviewRegion, rect: PreviewRegion) {
  const area = image.parentElement!, photo = image.getBoundingClientRect(), view = area.getBoundingClientRect();
  Object.assign(layer.style, {
    left: `${area.scrollLeft + photo.left - view.left - area.clientLeft + (rect[0]-cx)*photo.width/w}px`,
    top: `${area.scrollTop + photo.top - view.top - area.clientTop + (rect[1]-cy)*photo.height/h}px`,
    width: `${rect[2]*photo.width/w}px`, height: `${rect[3]*photo.height/h}px`,
  });
}

export function covers([x,y,w,h]: PreviewRegion, [left,top,width,height]: PreviewRegion) {
  return left >= x && top >= y && left+width <= x+w && top+height <= y+h;
}

const padding = 16;
export function paddedRect(view: PreviewRegion, crop: PreviewRegion, previous?: PreviewRegion | null, overscan?: Overscan): PreviewRegion {
  // When there is time to look ahead, cover a short drag in any direction.
  // Cap both the additional work and the total size of the parked frame.
  const pixels = view[2] * view[3];
  const limit = overscan === 'idle' ? 1.5 : 4/3;
  const scale = overscan ? Math.min(limit, Math.sqrt(Math.min(4_000_000, pixels + 1_500_000) / pixels)) : 1;
  // Equal dimensions let the renderer project only the exposed strips.
  // Keep an axis stationary when a diagonal pan still fits its margin.
  function axis(i: 0 | 1) {
    const size = view[i+2], edge = view[i] + size;
    // Give the longer axis more room for panning within the same pixel budget.
    const share = size / (view[2] + view[3]);
    const margin = Math.max(padding, Math.floor(size * Math.min(.25, (scale-1) * share)));
    let length = Math.min(crop[i+2], size + 2*margin);
    let start = view[i] - margin;
    if (previous && Math.abs(previous[i+2] - length) <= 2 && previous[i+2] >= size) {
      length = previous[i+2];
      const back = Math.min(2, length-size);
      start = edge > previous[i]+length ? view[i]-back
        : view[i] < previous[i] ? edge-length+back : previous[i];
    }
    return [Math.max(crop[i], Math.min(start, crop[i]+crop[i+2]-length)), length];
  }
  const [x,pw] = axis(0), [y,ph] = axis(1);
  if (overscan && pw*ph > 4_000_000) return paddedRect(view, crop, previous);
  return pw*ph <= maxViewportPixels ? [x,y,pw,ph] : view;
}

export function reusableTile(tile: PreviewRegion, view: PreviewRegion) {
  // Allow for one pixel of scroll rounding on each edge, but release
  // oversized projections when the user zooms in.
  const margin = 2 * padding + 2;
  return covers(tile, view) && tile[2] <= view[2] + margin && tile[3] <= view[3] + margin;
}
