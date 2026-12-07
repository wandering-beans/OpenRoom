import type { Mask, Point, Settings, Shape } from './models';

const defaults = {quarter_turns:0, flip_h:false, flip_v:false, angle:0, perspective_h:0,
  perspective_v:0, scale:100, distortion:0, aspect:0, aspect_vertical:false, offset_x:0, offset_y:0};
export type MaskSpace = typeof defaults;
const keys = Object.keys(defaults) as (keyof MaskSpace)[];
export function maskSpace(s: Partial<MaskSpace>): MaskSpace {
  return Object.fromEntries(keys.map(key => [key, s[key] ?? defaults[key]])) as MaskSpace;
}
export function anchorMasks(masks: Mask[], space: MaskSpace) {
  for (const mask of masks) for (const shape of mask.shapes) {
    if (shape.group) anchorMasks([shape.group], space);
    else if (['brush','linear','radial'].includes(shape.kind)) shape.space ??= space;
  }
}
function turn([x,y]: Point, turns: number): Point {
  switch (turns % 4) {
    case 1: return [1-y,x];
    case 2: return [1-x,1-y];
    case 3: return [y,1-x];
    default: return [x,y];
  }
}
const flip = ([x,y]: Point, s: MaskSpace): Point => [s.flip_h ? 1-x : x, s.flip_v ? 1-y : y];
const orient = (p: Point, s: MaskSpace) => flip(turn(p,s.quarter_turns),s);
const unorient = (p: Point, s: MaskSpace) => turn(flip(p,s),4-s.quarter_turns);
function originalAxes(s: MaskSpace) {
  const x = s.flip_h ? -1 : 1, y = s.flip_v ? -1 : 1;
  let ox = s.offset_x*x, oy = s.offset_y*y, ph = s.perspective_h*x, pv = s.perspective_v*y;
  for (let i = 0; i < s.quarter_turns; i++) {
    [ox,oy] = [oy,-ox]; [ph,pv] = [pv,-ph];
  }
  return [ox,oy,ph,pv,s.angle*x*y,s.scale,s.distortion,s.aspect,
    Boolean(s.aspect && s.aspect_vertical !== Boolean(s.quarter_turns%2))];
}
// Rotate the finished composition, including the axes of any existing manual warp.
export function rotatePhotoSettings(s: Settings, turns: number) {
  anchorMasks(s.masks, maskSpace(s));
  for (let i = 0; i < (turns % 4 + 4) % 4; i++) {
    const [x,y,w,h] = s.crop;
    s.crop = [Math.max(0,1-y-h),x,h,w];
    const [fromRight,fromBottom] = s.crop_from_end ?? [false,false];
    s.crop_from_end = [h < 1 && !fromBottom, w < 1 && fromRight];
    s.quarter_turns = (s.quarter_turns+1)%4;
    [s.flip_h,s.flip_v] = [s.flip_v,s.flip_h];
    [s.offset_x,s.offset_y] = [-s.offset_y || 0,s.offset_x];
    [s.perspective_h,s.perspective_v] = [-s.perspective_v || 0,s.perspective_h];
    s.aspect_vertical = Boolean(s.aspect && !s.aspect_vertical);
  }
}
export function flipPhotoSettings(s: Settings, axis: 'h' | 'v', enabled: boolean) {
  if (s[`flip_${axis}`] === enabled) return;
  anchorMasks(s.masks, maskSpace(s));
  const i = axis === 'h' ? 0 : 1;
  s.crop_from_end ??= [false,false];
  s.crop_from_end[i] = s.crop[i+2] < 1 && !s.crop_from_end[i];
  s.crop[i] = Math.max(0,1-s.crop[i]-s.crop[i+2]);
  s[`flip_${axis}`] = enabled;
  s.angle = -s.angle || 0;
  s[`perspective_${axis}`] = -s[`perspective_${axis}`] || 0;
  const offset = axis === 'h' ? 'offset_x' : 'offset_y';
  s[offset] = -s[offset] || 0;
}

// Mirrors CanvasMap in develop-core. Coordinates are relative to the full oriented canvas.
function canvasMap(s: MaskSpace, width: number, height: number) {
  const aspect = width/height;
  const pixelAspect = Math.max(1,width-1)/Math.max(1,height-1);
  const angle = -s.angle*Math.PI/180, sin = Math.sin(angle), cos = Math.cos(angle);
  const zoom = s.scale/100*(s.angle ? (Math.abs(cos)+Math.abs(sin)*Math.max(pixelAspect,1/pixelAspect))*1.000001 : 1);
  const xs = s.aspect_vertical ? 1 : 2**(s.aspect/100), ys = s.aspect_vertical ? 2**(s.aspect/100) : 1;
  return {
    source([x,y]: Point): Point {
      const nx = (2*x-1-s.offset_x/100)/xs, ny = (2*y-1-s.offset_y/100)/ys;
      const k = (1+s.distortion/200*(nx*nx+ny*ny))/zoom/(1+s.perspective_h/250*nx+s.perspective_v/250*ny);
      return unorient([.5+(cos*nx-sin*ny/aspect)*k/2,.5+(sin*nx*aspect+cos*ny)*k/2],s);
    },
    display(p: Point, extra?: (p: Point) => void, near?: Point): Point {
      const q = orient(p,s), x = q[0]*2-1, y = q[1]*2-1;
      const u = (cos*x+sin*y/aspect)*zoom, v = (-sin*x*aspect+cos*y)*zoom;
      const a = s.distortion/200*(u*u+v*v), b = 1-s.perspective_h/250*u-s.perspective_v/250*v;
      const point = (k: number): Point => [(1+s.offset_x/100+u*k*xs)/2,(1+s.offset_y/100+v*k*ys)/2];
      if (!a) return point(1/b);
      const third = b/(3*a), half = .5/a, disc = half*half+third**3;
      if (disc > 0) {
        const root = Math.cbrt(half+Math.sign(half)*Math.sqrt(disc));
        return point(root-third/root);
      }
      const r = Math.sqrt(-third), theta = Math.acos(Math.max(-1,Math.min(1,half/(r**3))))/3;
      const first = 2*r*Math.cos(theta), side = Math.sqrt(3)*r*Math.sin(theta);
      const roots = [first,-first/2+side,-first/2-side].sort((a,b) => (a<0 ? Infinity : a)-(b<0 ? Infinity : b));
      const visible = roots.map(point).filter(p => p.every(n => n >= 0 && n <= 1));
      if (near) visible.sort((p,q) => Math.hypot(p[0]-near[0],p[1]-near[1])-Math.hypot(q[0]-near[0],q[1]-near[1]));
      if (extra) visible.slice(1).forEach(extra);
      return visible[0] ?? point(roots[0]);
    }
  };
}
export function projection(shape: Shape, current: MaskSpace | undefined, width: number, height: number, pixels?: Point) {
  if (!shape.space || !current || keys.every(key => (shape.space![key] ?? defaults[key]) === current[key])) return;
  const saved = maskSpace(shape.space);
  const swap = (saved.quarter_turns-current.quarter_turns)%2 !== 0;
  const size = {width:swap ? height : width, height:swap ? width : height};
  const axes = originalAxes(current);
  if (originalAxes(saved).every((value,i) => value === axes[i])) {
    return {...size, toDrawing:(p: Point) => orient(unorient(p,current),saved),
      toView:(p: Point) => orient(unorient(p,saved),current)};
  }
  const [w,h] = pixels ?? [width,height];
  const screen = canvasMap(current,w,h);
  const drawing = canvasMap(saved,swap ? h : w,swap ? w : h);
  return { ...size,
    toDrawing:(p: Point, extra?: (p: Point) => void, near?: Point) => drawing.display(screen.source(p),extra,near),
    toView:(p: Point) => screen.display(drawing.source(p)) };
}
