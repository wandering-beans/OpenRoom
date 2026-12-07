import type { Crop, Point, Shape } from './models';

export type GradientHandle = 'center' | 'start' | 'end' | 'left' | 'right' | 'top' | 'bottom' | 'rotate';
const clamp = (value: number, min = 0, max = 1) => Math.max(min, Math.min(max, value));

export function gradientHandles(shape: Shape, width: number, height: number, [left, top, w, h]: Crop = [0, 0, 1, 1]): [GradientHandle, Point][] {
  const [cx, cy] = shape.start, [ex, ey] = shape.end;
  if (shape.kind === 'linear') return [
    ['start', shape.start], ['end', shape.end], ['center', [(cx + ex) / 2, (cy + ey) / 2]],
  ];
  const angle = shape.rotation ?? 0;
  const cos = Math.cos(angle), sin = Math.sin(angle);
  const dx = Math.abs(ex - cx) * width, dy = Math.abs(ey - cy) * height;
  const point = (x: number, y: number): Point => [cx + (x * cos - y * sin) / width, cy + (x * sin + y * cos) / height];
  const sides: [GradientHandle, Point, Point][] = [
    ['top', point(0, -dy), point(0, -dy - 22)], ['bottom', point(0, dy), point(0, dy + 22)],
    ['left', point(-dx, 0), point(-dx - 22, 0)], ['right', point(dx, 0), point(dx + 22, 0)],
  ];
  // Keep the rotation control reachable when its usual edge is outside the photo.
  const visible = sides.find(([, , [x, y]]) => (x - left) * width >= 8 && (left + w - x) * width >= 8 && (y - top) * height >= 8 && (top + h - y) * height >= 8);
  const rotation: Point = visible?.[2] ?? [cx + (cx < left + w / 2 ? 22 : -22) / width, cy];
  return [...sides.map(([side, pos]): [GradientHandle, Point] => [side, pos]), ['rotate', rotation], ['center', shape.start]];
}

export function editGradient(original: Shape, handle: GradientHandle, from: Point, to: Point, aspect: number): Shape {
  const [sx, sy] = original.start, [ex, ey] = original.end;
  const dx = to[0] - from[0], dy = to[1] - from[1];
  if (handle === 'center') {
    const linear = original.kind === 'linear';
    const x = clamp(dx, -Math.min(sx, linear ? ex : sx), 1 - Math.max(sx, linear ? ex : sx));
    const y = clamp(dy, -Math.min(sy, linear ? ey : sy), 1 - Math.max(sy, linear ? ey : sy));
    return {...original, start:[sx + x, sy + y], end:[ex + x, ey + y]};
  }
  if (handle === 'start' || handle === 'end') {
    const [x, y] = original[handle];
    return {...original, [handle]:[clamp(x + dx), clamp(y + dy)]};
  }
  const angle = original.rotation ?? 0;
  if (handle === 'rotate') {
    const bearing = (p: Point) => Math.atan2(p[1] - sy, (p[0] - sx) * aspect);
    const a = angle + bearing(to) - bearing(from);
    return {...original, rotation: Math.atan2(Math.sin(a), Math.cos(a))};
  }
  const cos = Math.cos(angle), sin = Math.sin(angle);
  const end: Point = [ex, ey];
  if (handle === 'left' || handle === 'right') {
    const delta = (dx * cos + dy * sin / aspect) * (handle === 'left' ? -1 : 1);
    end[0] = sx + clamp(Math.abs(ex - sx) + delta, .001, 1);
  } else {
    const delta = (dy * cos - dx * sin * aspect) * (handle === 'top' ? -1 : 1);
    end[1] = sy + clamp(Math.abs(ey - sy) + delta, .001, 1);
  }
  return {...original, end};
}
