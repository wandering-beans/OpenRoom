import { projection, type MaskSpace } from './mask-space.ts';
import type { Crop, Mask, Shape, Point } from './models';
export const fullCrop: Crop = [0, 0, 1, 1];
const clamp = (value: number) => Math.max(0, Math.min(1, value));

function paintSegment(shape: Shape, start: Point, end: Point, width: number, height: number,
    weights: Float32Array, crop: Crop, changed?: (slot: number, weight: number) => void) {
  const [leftX, topY, cropWidth, cropHeight] = crop;
  const aspect = (width / cropWidth) / (height / cropHeight);
  const fade = (distance: number) => clamp((1 - distance) / Math.max(.001, shape.feather));
  const radiusX = shape.radius / aspect;
  const left = Math.max(0, Math.floor((Math.min(start[0], end[0]) - radiusX - leftX) / cropWidth * width));
  const right = Math.min(width, Math.ceil((Math.max(start[0], end[0]) + radiusX - leftX) / cropWidth * width));
  const top = Math.max(0, Math.floor((Math.min(start[1], end[1]) - shape.radius - topY) / cropHeight * height));
  const bottom = Math.min(height, Math.ceil((Math.max(start[1], end[1]) + shape.radius - topY) / cropHeight * height));
  const dx = (end[0] - start[0]) * aspect, dy = end[1] - start[1];
  for (let y = top; y < bottom; y++) for (let x = left; x < right; x++) {
    const px = (leftX + (x + .5) * cropWidth / width - start[0]) * aspect, py = topY + (y + .5) * cropHeight / height - start[1];
    const t = clamp((px * dx + py * dy) / Math.max(1e-12, dx * dx + dy * dy));
    const slot = y * width + x;
    const weight = Math.fround(fade(Math.hypot(px - t * dx, py - t * dy) / shape.radius));
    if (weight > weights[slot]) {
      weights[slot] = weight;
      changed?.(slot, weight);
    }
  }
}

function compose(previous: number, weight: number, shape: Shape, index: number) {
  const selection = weight * shape.opacity;
  const base = shape.on_inverted ? 1 - previous : previous;
  const result = shape.operation === 'subtract' ? base * (1 - selection)
    : shape.operation === 'intersect' && index > 0 ? base * selection : Math.max(base, selection);
  return shape.on_inverted ? 1 - result : result;
}

// The active stroke only appends points. Keep its unblended weights so crossing the
// same pixel twice still applies opacity, subtraction and intersection exactly once.
export function brushOverlay(mask: Mask | undefined, stroke: Shape, width: number, height: number,
    pixel: (slot: number, coverage: number) => void, crop: Crop = fullCrop, space?: MaskSpace, pixels?: Point) {
  const shapes = mask?.shapes ?? [];
  const base = maskCoverage({shapes}, width, height, crop, space, pixels);
  if (!base) return null;
  const weights = new Float32Array(base.length);
  function update(slot: number, weight: number) {
    const value = Math.fround(compose(base![slot], weight, stroke, shapes.length));
    pixel(slot, mask?.invert ? Math.fround(1 - value) : value);
  }
  for (let i = 0; i < base.length; i++) update(i, 0);
  let count = 0;
  return () => {
    while (count < stroke.points.length) {
      const end = stroke.points[count];
      paintSegment(stroke, stroke.points[Math.max(0, count - 1)], end, width, height, weights, crop, update);
      count++;
    }
  };
}

// Display-only coverage; development and export use masks.rs on the original pixels.
export function maskCoverage(mask: Pick<Mask, 'shapes'> & Partial<Pick<Mask, 'invert'>>, width: number, height: number, crop: Crop = fullCrop, space?: MaskSpace, pixels?: Point): Float32Array<ArrayBuffer> | null {
  if (mask.shapes.some(shape => !['brush', 'linear', 'radial', 'group'].includes(shape.kind))) return null;
  const [leftX, topY, cropWidth, cropHeight] = crop;
  const canvasWidth = width / cropWidth, canvasHeight = height / cropHeight;
  const combined = new Float32Array(width * height);
  for (const [index, shape] of mask.shapes.entries()) {
    const map = projection(shape, space, canvasWidth, canvasHeight, pixels);
    const aspect = map ? map.width / map.height : canvasWidth / canvasHeight;
    let weights = new Float32Array(combined.length);
    const fade = (distance: number) => clamp((1 - distance) / Math.max(.001, shape.feather));
    if (shape.group) {
      const nested = maskCoverage(shape.group, width, height, crop, space, pixels);
      if (!nested) return null;
      weights = nested;
    } else if (shape.kind === 'brush' && !map) {
      for (const [point, start] of shape.points.entries()) {
        paintSegment(shape, start, shape.points[point + 1] || start, width, height, weights, crop);
      }
    } else {
      const [sx, sy] = shape.start, [ex, ey] = shape.end;
      const dx = (ex - sx) * aspect, dy = ey - sy;
      const sin = Math.sin(shape.rotation || 0), cos = Math.cos(shape.rotation || 0);
      const length = dx * dx + dy * dy;
      const regions: {points: Point[]; left: number; right: number; top: number; bottom: number}[] = [];
      for (let i = 0; shape.kind === 'brush' && i < shape.points.length; i += 16) {
        const points = shape.points.slice(i,i+17);
        const xs = points.map(p => p[0]), ys = points.map(p => p[1]);
        regions.push({points, left:Math.min(...xs)-shape.radius/aspect, right:Math.max(...xs)+shape.radius/aspect,
          top:Math.min(...ys)-shape.radius, bottom:Math.max(...ys)+shape.radius});
      }
      const weightAt = (nx: number,ny: number) => {
        if (!Number.isFinite(nx) || !Number.isFinite(ny)) return 0;
        if (shape.kind === 'brush') {
          let distance = Infinity;
          for (const region of regions) {
            if (nx < region.left || nx > region.right || ny < region.top || ny > region.bottom) continue;
            for (const [i, start] of region.points.entries()) {
              const end = region.points[i+1] ?? start;
              const vx = (end[0]-start[0])*aspect, vy = end[1]-start[1];
              const px = (nx-start[0])*aspect, py = ny-start[1];
              const t = clamp((px*vx+py*vy)/Math.max(1e-12,vx*vx+vy*vy));
              distance = Math.min(distance, Math.hypot(px-t*vx,py-t*vy));
            }
          }
          return fade(distance/shape.radius);
        }
        return shape.kind === 'linear'
          ? length < 1e-10 ? 0 : clamp(1 - ((nx - sx) * aspect * dx + (ny - sy) * dy) / length)
          : fade(Math.hypot(((nx - sx) * cos + (ny - sy) * sin / aspect) / Math.max(.001, Math.abs(ex - sx)), ((ny - sy) * cos - (nx - sx) * sin * aspect) / Math.max(.001, Math.abs(ey - sy))));
      };
      for (let y = 0; y < height; y++) for (let x = 0; x < width; x++) {
        const nx = leftX + (x+.5)*cropWidth/width, ny = topY + (y+.5)*cropHeight/height;
        if (map) {
          let extra = 0;
          const [dx,dy] = map.toDrawing([nx,ny],p => { extra = Math.max(extra,weightAt(...p)); });
          weights[y*width+x] = Math.max(extra,weightAt(dx,dy));
        } else weights[y*width+x] = weightAt(nx,ny);
      }
    }
    for (let i = 0; i < combined.length; i++) {
      combined[i] = compose(combined[i], weights[i], shape, index);
    }
  }
  if (mask.invert) for (let i = 0; i < combined.length; i++) combined[i] = 1 - combined[i];
  return combined;
}
