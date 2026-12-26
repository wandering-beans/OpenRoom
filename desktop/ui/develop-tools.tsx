import { maskSpace, projection, type MaskSpace } from './mask-space';
import { isMonochromeFilm } from './models';
import { createRepairTool } from './repair-tool';
import { RecipeThumbnail } from './components/RecipeThumbnail';
import { FilmBasePicker } from './components/FilmBasePicker';
import { MaskLayerActions, MaskToolIcon, maskTools, operationLabels, type MaskOperation } from './components/MaskLayerActions';
import { createView } from './components/view';
import { DevelopToolsLayout } from './components/DevelopToolsLayout';
import { createElement, type ReactNode } from 'react';
import { PreviewSource, workflow as nativeWorkflow } from './backend';
import type { Invoke } from './backend';
import type { Settings, SettingsPatch, SettingKey, Mask, Shape, Point, Crop, Edit, ErrorHandler, SavedRecipe, WorkflowRequest, DevelopedPreview } from './models';
interface ToolOptions { invoke: Invoke; get(): { settings: Settings | null; defaults: Settings | null }; edit: Edit; interact(change: (settings: Settings) => void): void; finishGesture(): void; refresh(): void; error: ErrorHandler; selectedIds(): number[]; selectionChanged(): void; save(): Promise<boolean>; busy(value?: boolean): boolean; rendering(): boolean; status(text: string): void; synced(ids: number[], adjusted: number[]): void }
import { gradientHandles, editGradient, type GradientHandle } from './gradient-geometry';
interface GradientEdit { original: Shape; index: number; handle: GradientHandle }
interface Drag { pointerId: number; overlay?: ReturnType<typeof liveBrush>; gradient?: GradientEdit; start: Point; end: Point; original?: Crop; crop?: Crop; anchor?: Point; direction?: Point; ratio?: number; handle?: string; shape?: Shape; pan?: { bounds: DOMRect; offset: Point } }
import { element as $, context2d } from './dom';
import { t } from './i18n';
import { straightenedAngle } from "./straighten";
import { brushOverlay, fullCrop, maskCoverage } from "./mask-preview";
export const repairGeometry = {angle:0, perspective_h:0, perspective_v:0, scale:100, distortion:0, aspect:0, aspect_vertical:false, offset_x:0, offset_y:0};

// Interaction tools share the same recipe edits and undo/save path as the sliders.

function liveBrush(mask: Mask | undefined, stroke: Shape, width: number, height: number, crop: Crop, space: MaskSpace, pixels?: Point) {
  const canvas = document.createElement('canvas');
  canvas.width = width;
  canvas.height = height;
  const context = context2d(canvas);
  const image = context.createImageData(width, height);
  let left = width, top = height, right = 0, bottom = 0;
  const append = brushOverlay(mask, stroke, width, height, (slot, coverage) => {
    const x = slot % width, y = Math.floor(slot / width);
    left = Math.min(left, x); top = Math.min(top, y);
    right = Math.max(right, x + 1); bottom = Math.max(bottom, y + 1);
    const i = slot * 4;
    image.data[i] = 255;
    image.data[i + 1] = 65;
    image.data[i + 2] = 40;
    image.data[i + 3] = Math.round(Math.round(coverage * 255) * .45);
  }, crop, space, pixels);
  return {mask, crop, canvas, draw: append && (() => {
    append();
    if (right > left) context.putImageData(image, 0, 0, left, top, right - left, bottom - top);
    left = width; top = height; right = 0; bottom = 0;
  })};
}

const copy = <T,>(value: T) => structuredClone(value);
const clamp = (value: number) => Math.max(0, Math.min(1, value));
const cropCorners = [['nw', 0, 0], ['ne', 1, 0], ['sw', 0, 1], ['se', 1, 1]] as const;
export function createDevelopTools({
  invoke,
  get,
  edit,
  interact,
  finishGesture,
  refresh,
  error,
  selectedIds,
  selectionChanged,
  save,
  busy,
  rendering,
  status,
  synced,
}: ToolOptions) {
  const workflow = <R extends WorkflowRequest,>(request: R) => nativeWorkflow(request, invoke);
  let mode = "",
    maskIndex = -1,
    drag: Drag | null = null,
    reference: Settings | null = null;
  let partIndex = -1;
  let ratioLocked = true;
  let angleAdjusting = false;
  const surroundSource = new PreviewSource();
  let surround: {recipe: Settings; frame: DevelopedPreview} | null = null;
  let displayedAngle = 0;
  let photoOffset: Point = [0, 0];
  const maskImages = new Map<string, string>();
  let layerSignature = '';
  function maskImage(mask: Pick<Mask, 'shapes' | 'invert'>, width: number, height: number, overlay = false, crop = fullCrop) {
    const space = maskSpace(get().settings!);
    const key = JSON.stringify([mask.shapes, mask.invert, width, height, overlay, crop, space, displayedCanvas]);
    if (maskImages.has(key)) return maskImages.get(key)!;
    const coverage = maskCoverage(mask, width, height, crop, space, displayedCanvas);
    if (!coverage) return '';
    const canvas = document.createElement('canvas');
    canvas.width = width; canvas.height = height;
    const context = context2d(canvas);
    const image = context.createImageData(width, height);
    for (let i = 0; i < coverage.length; i++) {
      const gray = Math.round(coverage[i] * 255);
      image.data.set(overlay ? [255, 65, 40, Math.round(gray * .45)] : [gray, gray, gray, 255], i * 4);
    }
    context.putImageData(image, 0, 0);
    const url = canvas.toDataURL();
    if (maskImages.size >= 64) maskImages.delete(maskImages.keys().next().value!);
    maskImages.set(key, url);
    return url;
  }
  let presets: SavedRecipe[] = [],
    snapshots: SavedRecipe[] = [],
    currentId: number | null = null;
  const layoutHost = $('develop-tools-layout');
  createView(layoutHost).render(<DevelopToolsLayout />);
  let operation: MaskOperation = 'add';
  const sections = [$('crop-tool-panel') as HTMLDetailsElement, $('mask-tool-panel') as HTMLDetailsElement];
  const maskPalette = $<HTMLFieldSetElement>('mask-palette');
  const layersView = createView($('mask-layers'));
  const toolbar = $('develop-toolstrip');
  const tools = [
    {tool: '', name: t('補正'), path: 'M3 5h4m5 0h9M3 12h10m5 0h3M3 19h4m5 0h9M12 5a2.5 2.5 0 1 1-5 0 2.5 2.5 0 1 1 5 0m6 7a2.5 2.5 0 1 1-5 0 2.5 2.5 0 1 1 5 0m-6 7a2.5 2.5 0 1 1-5 0 2.5 2.5 0 1 1 5 0'},
    {tool: 'crop', name: t('切り抜き'), label: t('切り抜きと角度補正'), path: 'M6 2v14q0 2 2 2h14M2 6h14q2 0 2 2v14M10 14l4-4'},
    {tool: 'repair', name: t('修復'), label: t('スポット修復'), path: 'M3 14 14 3a3 3 0 0 1 4 4L10 18 4 20 2 18zM6 11l7 7m1-10 2 2M14 21h7'},
    {tool: 'brush', name: t('マスク'), path: 'M21 12a9 9 0 0 1-9 9M3 12a9 9 0 0 1 9-9m3 .5 1.4.7m2.5 2.5.8 1.4M3.5 15l.7 1.4m2.5 2.5 1.4.8M12 3v18m3-10 2-2m-2 6 3-3'},
  ] as const;
  createView(toolbar).render(tools.map(entry => {
    const {tool, name, path} = entry;
    const label = 'label' in entry ? entry.label : name;
    return <button key={tool} data-tool={tool} aria-pressed={tool === ''} aria-label={label}
      aria-keyshortcuts={tool === 'repair' ? 'Q' : undefined} data-tip={tool === 'repair' ? label + '　Q' : label} onClick={() => {
        const selected = get().settings?.masks[maskIndex]?.shapes[partIndex];
        setMode(tool === 'brush' && selected && ['linear','radial'].includes(selected.kind) ? selected.kind : tool);
        if (tool === 'brush' || tool === 'repair') $('develop-panel').querySelector('.develop-scroll')!.scrollTop = 0;
        else if (tool) sections[0].scrollIntoView({block:'nearest'});
      }}>
      <svg className="ui-icon" viewBox="0 0 24 24" aria-hidden="true"><path d={path} /></svg>{name}
    </button>;
  }));
  const groups: Record<string, SettingKey[]> = {
    basic: [
      "exposure",
      "temperature",
      "raw_temperature",
      "raw_tint",
      "raster_temperature",
      "raster_reference_temperature",
      "raster_tint",
      "tint",
      "contrast",
      "highlights",
      "shadows",
      "whites",
      "blacks",
      "texture",
      "clarity",
      "dehaze",
      "vibrance",
      "saturation",
      "monochrome",
    ],
    color: [
      "film_look",
      "film_grain",
      "curves",
      "point_curves",
      "film_base",
      "mixer",
      "grading",
      "grading_balance",
      "grading_blending",
    ],
    detail: [
      "sharpen",
      "sharpen_radius",
      "sharpen_detail",
      "sharpen_masking",
      "noise_luma",
      "noise_color",
    ],
    geometry: [
      "crop",
      "crop_from_end",
      "angle",
      "quarter_turns",
      "flip_h",
      "flip_v",
      "perspective_h",
      "perspective_v",
      "scale",
      "distortion",
      "aspect",
      "aspect_vertical",
      "offset_x",
      "offset_y",
      "constrain_crop",
    ],
    effects: [
      "vignette",
      "vignette_midpoint",
      "vignette_feather",
      "grain",
      "grain_size",
      "grain_roughness",
    ],
    masks: ["masks"],
    repairs: ["repairs"],
  };
  const labels = [
    t("基本補正"),
    t("色・カーブ"),
    t("ディテール"),
    t("切り抜き・変形"),
    t("効果"),
    t("部分補正"),
    t("スポット修復"),
  ];
  for (const host of ['copy-fields', 'sync-fields']) {
    createView($(host)).render(Object.keys(groups).map((key, index) => <label key={key}><input type="checkbox" defaultChecked={key !== 'repairs'} data-group={key} />{labels[index]}</label>));
  }
  function fields(host = "copy-fields") {
    return [...$(host).querySelectorAll<HTMLInputElement>("input:checked")].flatMap(
      (input) => groups[input.dataset.group!],
    );
  }
  function merge(value: Settings, patch: SettingsPatch) {
    for (const [key, entry] of Object.entries(patch))
      if (key !== "version" && key in value) Object.assign(value, { [key]: copy(entry) });
  }
  const svg = $<SVGSVGElement>('develop-overlay');
  const overlayView = createView(svg);
  const repair = createRepairTool(() => get().settings, toolViewReady, edit, interact, finishGesture, () => setMode(''), redrawOverlay, status);
  // Work in original coordinates so changing geometry later cannot move a repair off its blemish.

  const warped = (s: Settings) => Object.entries(repairGeometry).some(([key,v]) => s[key as keyof typeof repairGeometry] !== v);
  const uncroppedTool = (tool: string) => tool === 'crop' || tool === 'straighten' || tool === 'repair';
  const maskMode = () => Boolean(mode) && !uncroppedTool(mode);
  let displayedCrop = fullCrop;
  let displayedCanvas: Point | undefined;
  let displayedRecipe: Settings | null = null;
  const warpKeys = Object.keys(repairGeometry) as (keyof typeof repairGeometry)[];
  function toolViewReady(settings: Settings, tool = mode) {
    // A pending render can leave a previous crop or orientation under the pointer.
    const frame = displayedRecipe;
    const uncropped = uncroppedTool(tool);
    const crop = uncropped ? fullCrop : settings.crop;
    const warp = tool === 'repair' ? repairGeometry : settings;
    return frame !== null && crop.every((n, i) => n === frame.crop[i])
      && (uncropped || [0,1].every(i => crop[i+2] === 1 || Boolean(frame.crop_from_end?.[i]) === Boolean(settings.crop_from_end?.[i])))
      && frame.constrain_crop === (!uncropped && settings.constrain_crop)
      && frame.quarter_turns === settings.quarter_turns && frame.flip_h === settings.flip_h && frame.flip_v === settings.flip_v
      && frame.lens_profile === settings.lens_profile && frame.lens_model === settings.lens_model
      && warpKeys.every(key => (frame[key] ?? repairGeometry[key]) === (warp[key] ?? repairGeometry[key]));
  }
  svg.addEventListener('keydown', e => {
    if (mode !== 'repair' || drag || busy()) return;
    if (e.key === 'Delete' || e.key === 'Backspace') repair.remove();
    else if (e.key === 'Escape') setMode('');
    else return;
    e.preventDefault(); e.stopPropagation();
  });
  function draw() {
    $('snapshot-end').hidden = !$('compare-mode').value;
    const state = get();
    const cropping = mode === 'crop' || mode === 'straighten';
    const repairing = mode === 'repair';
    const masking = Boolean(mode && !cropping && !repairing);
    $('repair-tool-panel').hidden = !repairing;
    maskPalette.hidden = !masking || !state?.settings;
    sections[0].open = cropping;
    sections[1].open = masking;
    for (const section of $('develop-controls').querySelectorAll<HTMLElement>(':scope > details'))
      if (section.tagName === 'DETAILS' && section !== sections[0] && section !== sections[1]) section.hidden = masking || repairing;
    for (const id of ['develop-reset', 'develop-copy', 'develop-paste']) $(id).hidden = masking;
    $('mask-radius-row').hidden = mode !== 'brush';
    $('mask-feather-row').hidden = mode === 'linear';
    sections[0].classList.toggle('crop-panel', cropping);
    $('photo-tool-heading').textContent = cropping ? t("切り抜きと角度補正") : mode ? $('photo-tool').selectedOptions[0].textContent : t("編集ツール");
    $('photo-tool-picker').hidden = cropping;
    $('crop-reset').hidden = !cropping;
    $('crop-options').hidden = !cropping;
    $('crop-straighten').setAttribute('aria-pressed', String(mode === 'straighten'));
    $('crop-lock').setAttribute('aria-pressed', String(ratioLocked));
    $('rotation-options').hidden = mode !== 'crop' && mode !== 'straighten';
    $('straighten-help').hidden = mode !== 'straighten';
    const overlay: ReactNode[] = [];
    svg.classList.toggle('active', Boolean(state?.settings && mode));
    const image = $("full-image");
    if (!state?.settings || !cropping) photoOffset = [0, 0];
    if (photoOffset.some(value => value !== 0)) {
      const size = image.getBoundingClientRect();
      image.style.translate = `${photoOffset[0] * size.width}px ${photoOffset[1] * size.height}px`;
    } else image.style.translate = '';
    if (!state?.settings || !mode) { overlayView.render(null); return; }
    const rect = image.getBoundingClientRect();
    Object.assign(svg.style, {
      left: `${rect.left}px`,
      top: `${rect.top}px`,
      width: `${rect.width}px`,
      height: `${rect.height}px`,
    });
    const crop = masking ? displayedCrop : fullCrop;
    svg.setAttribute("viewBox", crop.join(' '));
    const ready = toolViewReady(state.settings);
    if (cropping) {
      for (const id of ['crop-ratio', 'crop-orientation', 'crop-landscape', 'crop-portrait'] as const)
        if ($(id).disabled === ready) $(id).disabled = !ready;
    }
    if (!ready && !angleAdjusting) { overlayView.render(null); return; }
    const canvasWidth = rect.width / crop[2], canvasHeight = rect.height / crop[3];
    svg.setAttribute("preserveAspectRatio", "none");
    const shape = (tag: string, attrs: Record<string, string | number>) => {
      const properties = Object.fromEntries(Object.entries(attrs).map(([key, value]) => [key.startsWith('data-') ? key : key.replace(/-([a-z])/g, (_, letter: string) => letter.toUpperCase()), value]));
      if (typeof properties.style === 'string') {
        overlay.push(createElement(tag, {...properties, key: overlay.length, style: {cursor: properties.style.slice('cursor:'.length)}}));
      } else overlay.push(createElement(tag, {...properties, key: overlay.length}));
    };
    if (repairing) {
      overlay.push(repair.overlay(state.settings,rect));
    } else if (cropping) {
      if (surround && displayedAngle && rect.width && rect.height) {
        // The renderer rotates and enlarges the photo to cover the unchanged output canvas.
        // Show the missing edges only; the entire central rectangle keeps its native pixels.
        const radians = displayedAngle * Math.PI / 180;
        const aspect = rect.width / rect.height;
        const pixelAspect = Math.max(1, image.naturalWidth - 1) / Math.max(1, image.naturalHeight - 1);
        const scale = (Math.cos(radians) + Math.abs(Math.sin(radians)) * Math.max(pixelAspect, 1 / pixelAspect)) * 1.000001;
        const a = scale * Math.cos(radians), b = scale * Math.sin(radians) * aspect, c = -scale * Math.sin(radians) / aspect;
        const extent = 1 + Math.max(Math.abs(a) + Math.abs(c), Math.abs(b) + Math.abs(a));
        overlay.push(<g key="crop-surround" pointerEvents="none">
          <defs>
            <clipPath id="crop-outside-canvas"><path clipRule="evenodd" d={`M${-extent} ${-extent}H${extent}V${extent}H${-extent}Z M0 0V1H1V0Z`} /></clipPath>
            <filter id="crop-surround-dim" colorInterpolationFilters="sRGB">
              <feColorMatrix values=".4667 0 0 0 0  0 .4667 0 0 0  0 0 .4667 0 0  0 0 0 1 0" />
            </filter>
          </defs>
          <g clipPath="url(#crop-outside-canvas)"><image data-crop-surround="" href={surroundSource.get(surround.frame)} width="1" height="1" preserveAspectRatio="none"
            filter="url(#crop-surround-dim)" transform={`matrix(${a} ${b} ${c} ${a} ${(1-a-c)/2} ${(1-b-a)/2})`} /></g>
        </g>);
      }
      const ratio = currentCropRatio();
      if ($('crop-ratio').value !== '0' && Math.abs(ratio / presetCropRatio() - 1) > .001) {
        $('crop-ratio').value = 'custom';
      }
      for (const [id, portrait] of [['crop-landscape', false], ['crop-portrait', true]] as const) {
        $(id).setAttribute('aria-pressed', String(portrait ? ratio < 1 : ratio > 1));
        $(id).disabled = !Number.isFinite(ratio) || Math.abs(ratio - 1) < 1e-6;
      }
      const [x, y, w, h] = drag?.crop || state.settings.crop;
      shape("path", {
        "data-crop-shade": "",
        d: `M0 0H1V1H0Z M${x} ${y}V${y + h}H${x + w}V${y}Z`,
        fill: "#0008",
        "fill-rule": "evenodd",
        stroke: "none",
      });
      shape("rect", {
        x,
        y,
        width: w,
        height: h,
        fill: "none",
        stroke: "white",
        "stroke-width": 0.003,
      });
      svg.dataset.cropOverlay = $('crop-overlay').value;
      for (const t of angleAdjusting ? [] : [1 / 3, 2 / 3])
        shape("path", {
          'data-crop-grid': '',
          d: `M${x + w * t} ${y}V${y + h} M${x} ${y + h * t}H${x + w}`,
          stroke: "#fff9",
          "stroke-width": 0.001,
        });
      for (const [name, right, bottom] of mode === 'crop' ? cropCorners : []) {
        const width = Math.min(w, 8 / rect.width), height = Math.min(h, 8 / rect.height);
        shape('rect', {
          'data-crop-corner': name,
          x: x + right * (w - width), y: y + bottom * (h - height), width, height,
          fill: 'white', style: `cursor:${right === bottom ? 'nwse' : 'nesw'}-resize`,
        });
      }
      if (mode === 'straighten' && drag) shape('line', {
        x1:drag.start[0], y1:drag.start[1], x2:drag.end[0], y2:drag.end[1], stroke:'white', 'stroke-width':.003,
      });
    } else {
      const mask = state.settings.masks?.[maskIndex];
      const shapes = [...(mask?.shapes ?? [])];
      if (drag?.shape) {
        if (drag.gradient) shapes[drag.gradient.index] = drag.shape;
        else shapes.push(drag.shape);
      }
      if (masking && $('mask-overlay').checked && shapes.length) {
        const scale = Math.min(1, 320 / Math.max(rect.width, rect.height));
        const w = Math.max(1, Math.round(rect.width * scale)), h = Math.max(1, Math.round(rect.height * scale));
        if (drag?.shape?.kind === 'brush') {
          let live = drag.overlay;
          if (!live || live.mask !== mask || live.crop !== crop || live.canvas.width !== w || live.canvas.height !== h)
            drag.overlay = live = liveBrush(mask, drag.shape, w, h, crop, maskSpace(state.settings), displayedCanvas);
          if (live.draw) {
            live.draw();
            const canvas = live.canvas;
            overlay.push(<foreignObject key="live-brush" data-mask-overlay="" width={w} height={h}
              transform={`translate(${crop[0]} ${crop[1]}) scale(${crop[2] / w} ${crop[3] / h})`} pointerEvents="none"
              ref={node => { if (node && canvas.parentNode !== node) node.replaceChildren(canvas); }} />);
          }
        } else {
          const preview = maskImage({shapes, invert: mask?.invert ?? false}, w, h, true, crop);
          if (preview) shape('image', { 'data-mask-overlay': '', href: preview, x: crop[0], y: crop[1], width: crop[2], height: crop[3], preserveAspectRatio: 'none', 'pointer-events': 'none' });
        }
      }
      for (const s of shapes) {
        if (masking && !$('mask-overlay').checked && !drag) continue;
        const attrs = {
          fill: "none",
          stroke: s.operation === "subtract" ? "#4ff" : "#f55",
          "stroke-width": 1.5,
          "vector-effect": "non-scaling-stroke",
        };
        const map = projection(s, maskSpace(state.settings), canvasWidth, canvasHeight, displayedCanvas);
        if (map && ['brush','linear','radial'].includes(s.kind)) {
          let path: Point[];
          if (s.kind === 'radial') {
            const [cx,cy] = s.start, rx = Math.abs(s.end[0]-cx), ry = Math.abs(s.end[1]-cy);
            const a = s.rotation ?? 0, aspect = map.width / map.height;
            path = Array.from({length:97}, (_,i) => {
              const t = i*Math.PI/48, u = rx*Math.cos(t), v = ry*Math.sin(t);
              return [cx + Math.cos(a)*u - Math.sin(a)*v/aspect, cy + Math.sin(a)*u*aspect + Math.cos(a)*v];
            });
          } else if (s.kind === 'linear') {
            path = Array.from({length:33}, (_,i) => [s.start[0]+(s.end[0]-s.start[0])*i/32,s.start[1]+(s.end[1]-s.start[1])*i/32]);
          } else path = s.points;
          let move = true;
          const d = path.map(map.toView).map(([x,y]) => {
            if (!Number.isFinite(x+y)) { move = true; return ''; }
            const op = move ? 'M' : 'L'; move = false; return `${op}${x} ${y}`;
          }).join(' ');
          shape('path',{...attrs,d});
        } else if (s.kind === "brush")
          shape("polyline", {
            ...attrs,
            points: s.points.map((p) => p.join(",")).join(" "),
            "stroke-width": 1,
            opacity: 0.65,
          });
        else if (s.kind === "radial")
          shape("ellipse", {
            ...attrs,
            transform: radialTransform(s, canvasWidth / canvasHeight),
            cx: s.start[0],
            cy: s.start[1],
            rx: Math.abs(s.end[0] - s.start[0]),
            ry: Math.abs(s.end[1] - s.start[1]),
          });
        else if (s.kind === "linear")
          shape("line", {
            ...attrs,
            x1: s.start[0],
            y1: s.start[1],
            x2: s.end[0],
            y2: s.end[1],
          });
      }
    }
    if (masking && rect.width && rect.height) {
      const gradient = drag?.gradient ? drag.shape : state.settings.masks[maskIndex]?.shapes[partIndex];
      if (gradient && ['linear', 'radial'].includes(gradient.kind)) {
        const map = projection(gradient, maskSpace(state.settings), canvasWidth, canvasHeight, displayedCanvas);
        const handles = gradientHandles(gradient, map?.width ?? canvasWidth, map?.height ?? canvasHeight, map ? fullCrop : crop);
        if (map) for (const handle of handles) handle[1] = map.toView(handle[1]);
        const center = map?.toView(gradient.start) ?? gradient.start;
        const rotation = handles.find(([key]) => key === 'rotate')?.[1];
        if (rotation && rotation.every(Number.isFinite) && center.every(Number.isFinite)) shape('line', {x1:center[0], y1:center[1], x2:rotation[0], y2:rotation[1],
          stroke:'#fffd', 'stroke-width':1, 'stroke-dasharray':'3 3', 'vector-effect':'non-scaling-stroke'});
        for (const [key, [cx, cy]] of handles) {
          if (!Number.isFinite(cx+cy)) continue;
          shape('ellipse', {cx, cy, rx:10 / canvasWidth, ry:10 / canvasHeight, fill:'transparent',
            'data-gradient-handle':key, style:'cursor:grab'});
          shape('ellipse', {cx, cy, rx:4.5 / canvasWidth, ry:4.5 / canvasHeight,
            fill:key === 'center' ? '#96d7ff' : 'white', stroke:'#202020', 'stroke-width':1.5,
            'vector-effect':'non-scaling-stroke', 'pointer-events':'none'});
        }
      }
    }
    if (cropping && angleAdjusting && rect.width > 0 && rect.height > 0) {
      const [x, y, w, h] = state.settings.crop;
      const lines = [];
      // Keep guides level and 32 screen pixels apart, including at 100% zoom.
      for (let offset = 32; offset < w * rect.width; offset += 32)
        lines.push(`M${x + offset / rect.width} ${y}v${h}`);
      for (let offset = 32; offset < h * rect.height; offset += 32)
        lines.push(`M${x} ${y + offset / rect.height}h${w}`);
      for (const [stroke, width] of [['#0008', 2], ['#fffb', 1]])
        shape('path', {
          'data-level-grid': '', d: lines.join(' '), fill: 'none', stroke,
          'stroke-width': width, 'vector-effect': 'non-scaling-stroke', 'pointer-events': 'none',
        });
    }
    overlayView.render(overlay);
  }
  let overlayFrame = 0;
  function redrawOverlay() {
    if (!mode || overlayFrame) return;
    overlayFrame = requestAnimationFrame(() => {
      overlayFrame = 0;
      if (mode) draw();
    });
  }
  const resize = new ResizeObserver(redrawOverlay);
  resize.observe($("full-image"));
  $("image-area").addEventListener("scroll", redrawOverlay);
  window.addEventListener("resize", redrawOverlay);
  $("full-image").addEventListener("load", redrawOverlay);
  function point(event: MouseEvent, r = svg.getBoundingClientRect()): Point {
    return [
      clamp((event.clientX - r.left) / r.width),
      clamp((event.clientY - r.top) / r.height),
    ];
  }
  function maskPoint([x, y]: Point): Point {
    return [displayedCrop[0] + x * displayedCrop[2], displayedCrop[1] + y * displayedCrop[3]];
  }
  function radialTransform(shape: Shape, aspect: number) {
    const [x, y] = shape.start;
    const angle = shape.rotation ?? 0;
    const c = Math.cos(angle), s = Math.sin(angle);
    return `matrix(${c} ${s * aspect} ${-s / aspect} ${c} ${x - c*x + s*y/aspect} ${y - s*x*aspect - c*y})`;
  }
  function canPanPhoto(p: Point, [x, y, width, height]: Crop) {
    return p[0] > x && p[0] < x + width && p[1] > y && p[1] < y + height && (width < 1 || height < 1);
  }
  function cropCornerAt(point: Point, crop: Crop) {
    const rect = svg.getBoundingClientRect();
    const [x, y, width, height] = crop;
    // Use screen pixels so the corner hit area stays usable at any zoom level.
    return cropCorners.map(([name, right, bottom]) => ({
      name, right, bottom,
      distance: Math.hypot((point[0] - x - right * width) * rect.width, (point[1] - y - bottom * height) * rect.height),
    })).filter(corner => corner.distance <= 14).sort((a, b) => a.distance - b.distance)[0];
  }
  function newMask(shape: Shape): Mask {
    return {
      name: t("マスク {0}", get().settings!.masks.length + 1),
      enabled: true,
      invert: false,
      amount: 1,
      shapes: [shape],
      adjustments: {},
    };
  }
  function canAddMaskContent(shapes: Shape[], newMaskCount = 0) {
    const masks = get().settings!.masks;
    function count(items: Shape[], depth = 0): {parts: number; points: number; depth: number} {
      const result = {parts:items.length, points:0, depth};
      for (const item of items) {
        result.points += item.points.length;
        if (item.group) {
          const size = count(item.group.shapes, depth + 1);
          result.parts += size.parts;
          result.points += size.points;
          result.depth = Math.max(result.depth, size.depth);
        }
      }
      return result;
    }
    const extra = count(shapes);
    const current = !newMaskCount && masks[maskIndex] ? count(masks[maskIndex].shapes).parts : 0;
    const points = masks.reduce((sum, m) => sum + count(m.shapes).points, extra.points);
    if (masks.length + newMaskCount > 32 || points > 32768 || current + extra.parts > 256 || extra.depth > 8) {
      status(t("マスクの上限に達しました。不要なマスクや描画を削除してください。"));
      return false;
    }
    return true;
  }
  function colorAt(p: Point): [number, number, number] {
    let image = $("full-image"), [u,v] = p;
    const bounds = image.getBoundingClientRect();
    const x = bounds.left + p[0]*bounds.width, y = bounds.top + p[1]*bounds.height;
    for (const tile of $("image-area").querySelectorAll<HTMLImageElement>("#develop-region, .develop-edge")) {
      if (tile.hidden || !tile.complete || !tile.naturalWidth) continue;
      const region = tile.getBoundingClientRect();
      if (x < region.left || x >= region.right || y < region.top || y >= region.bottom) continue;
      image = tile;
      u = (x-region.left)/region.width;
      v = (y-region.top)/region.height;
      break;
    }
    const sx = Math.min(image.naturalWidth-1, Math.max(0, Math.floor(u*image.naturalWidth)));
    const sy = Math.min(image.naturalHeight-1, Math.max(0, Math.floor(v*image.naturalHeight)));
    const canvas = document.createElement("canvas");
    canvas.width = canvas.height = 1;
    const ctx = context2d(canvas);
    ctx.drawImage(image, sx, sy, 1, 1, 0, 0, 1, 1);
    const [r,g,b] = ctx.getImageData(0,0,1,1).data;
    return [r/255,g/255,b/255];
  }
  svg.onpointerdown = (event) => {
    const settings = get()?.settings;
    if (!settings || !mode || busy() || drag || event.button !== 0 || !event.isPrimary) return;
    if (!toolViewReady(settings)) return;
    event.preventDefault();
    svg.focus({preventScroll:true});
    svg.setPointerCapture(event.pointerId);
    const screenPoint = point(event);
    const start = maskMode() ? maskPoint(screenPoint) : screenPoint;
    drag = { pointerId: event.pointerId, start, end: start };
    if (mode === 'repair') {
      repair.begin(start,event.target as Element);
    } else if (mode === "crop") {
      const c = get().settings!.crop;
      drag.crop = drag.original = copy(c);
      const corner = cropCornerAt(start, c);
      drag.ratio = selectedCropRatio();
      if (corner) {
        drag.anchor = [c[0] + (1 - corner.right) * c[2], c[1] + (1 - corner.bottom) * c[3]];
        drag.direction = [corner.right ? 1 : -1, corner.bottom ? 1 : -1];
      }
      drag.handle =
        corner
          ? "resize"
          : canPanPhoto(start, c)
            ? "pan"
            : "new";
      if (drag.handle === 'pan') {
        // The SVG can round a translated image's fractional width to another CSS pixel.
        const bounds = $('full-image').getBoundingClientRect();
        drag.start = point(event, bounds);
        drag.pan = {bounds, offset: [...photoOffset]};
        svg.style.cursor = 'grabbing';
      }
    } else if (mode !== "straighten") {
      const handle = (event.target as Element).getAttribute('data-gradient-handle') as GradientHandle | null;
      const mask = get().settings!.masks[maskIndex];
      if (handle && mask?.shapes[partIndex]) {
        const original = mask.shapes[partIndex];
        drag.gradient = {original, index:partIndex, handle};
        drag.shape = original;
        return;
      }
      drag.shape = {
        kind: mode,
        ...(['brush','linear','radial'].includes(mode) ? {space:maskSpace(settings)} : {}),
        operation: mask ? operation : 'add',
        ...(mask?.invert ? {on_inverted:true} : {}),
        start,
        end: start,
        radius: Number($("mask-radius").value),
        feather: Number($("mask-feather").value),
        opacity: 1,
        points: [start],
        color: [0.5, 0.5, 0.5],
        range: [0.25, 0.75],
      };
      if (mode === "color") {
        try {
          drag.shape.color = colorAt(screenPoint);
        } catch (failure) {
          drag = null;
          error(failure);
          return;
        }
      }
    }
    draw();
  };
  svg.onpointermove = (event) => {
    if (drag && drag.pointerId !== event.pointerId) return;
    // Measure against the image before the drag; its displayed position now follows the pointer.
    const screenPoint = point(event, drag?.pan?.bounds);
    const p = maskMode() ? maskPoint(screenPoint) : screenPoint;
    if (!drag) {
      if (mode === 'repair') { repair.hover(p); redrawOverlay(); }
      const crop = mode === 'crop' && get()?.settings?.crop;
      const corner = crop && cropCornerAt(p, crop);
      svg.style.cursor = corner ? `${corner.right === corner.bottom ? 'nwse' : 'nesw'}-resize`
        : crop && canPanPhoto(p, crop) ? 'grab' : 'crosshair';
      return;
    }
    drag.end = p;
    if (mode === 'repair') {
      repair.move(p,svg.getBoundingClientRect());
    } else if (mode === "crop") {
      const [x, y, w, h] = drag.original!;
      if (drag.pan) {
        drag.crop = [
          Math.max(0, Math.min(1 - w, x - (p[0] - drag.start[0]))),
          Math.max(0, Math.min(1 - h, y - (p[1] - drag.start[1]))),
          w,
          h,
        ];
        photoOffset = [drag.pan.offset[0] + x - drag.crop[0], drag.pan.offset[1] + y - drag.crop[1]];
      } else {
        const anchor = drag.anchor || drag.start;
        const [directionX, directionY] = drag.direction || [p[0] < anchor[0] ? -1 : 1, p[1] < anchor[1] ? -1 : 1];
        const maxWidth = directionX > 0 ? 1 - anchor[0] : anchor[0];
        const maxHeight = directionY > 0 ? 1 - anchor[1] : anchor[1];
        let width = (p[0] - anchor[0]) * directionX;
        let height = (p[1] - anchor[1]) * directionY;
        const ratio = drag.ratio;
        const image = $('full-image');
        const aspect = Number(image.getAttribute('width')) / Number(image.getAttribute('height'));
        if (ratio) {
          const target = ratio / aspect;
          const minimum = Math.max(.01, .01 / target);
          const maximum = Math.min(maxHeight, maxWidth / target);
          if (maximum < minimum) return;
          const rect = svg.getBoundingClientRect();
          // Project the pointer onto the fixed-ratio diagonal in screen pixels.
          height = (width * target * rect.width ** 2 + height * rect.height ** 2) / ((target * rect.width) ** 2 + rect.height ** 2);
          height = Math.max(minimum, Math.min(maximum, height));
          width = height * target;
        } else {
          if (maxWidth < .01 || maxHeight < .01) return;
          width = Math.max(.01, Math.min(maxWidth, width));
          height = Math.max(.01, Math.min(maxHeight, height));
        }
        drag.crop = [anchor[0] - (directionX < 0 ? width : 0), anchor[1] - (directionY < 0 ? height : 0), width, height];
      }
    } else if (drag.gradient) {
      const {original, handle} = drag.gradient;
      const rect = svg.getBoundingClientRect();
      const w = rect.width / displayedCrop[2], h = rect.height / displayedCrop[3];
      const map = projection(original, maskSpace(get().settings!), w, h, displayedCanvas);
      const anchor = map && gradientHandles(original,map.width,map.height).find(([id]) => id === handle)?.[1];
      const from = map?.toDrawing(drag.start,undefined,anchor) ?? drag.start, to = map?.toDrawing(p,undefined,from) ?? p;
      if (from.every(Number.isFinite) && to.every(Number.isFinite))
        drag.shape = editGradient(original, handle, from, to, map ? map.width / map.height : w / h);
    } else if (drag.shape) {
      drag.shape.end = p;
      if (mode === "brush" && drag.shape.points.length < 4096) {
        const last = drag.shape.points.at(-1)!;
        if (Math.hypot((p[0] - last[0]) / displayedCrop[2], (p[1] - last[1]) / displayedCrop[3]) > 0.002)
          drag.shape.points.push(p);
      }
    }
    draw();
  };
  svg.onpointerup = (event) => {
    if (drag?.pointerId !== event.pointerId) return;
    const settings = get().settings;
    if (!settings || !toolViewReady(settings)) { cancelDrag(); return; }
    const value = drag;
    drag = null;
    if (value.pan) svg.style.cursor = 'grab';
    svg.releasePointerCapture(event.pointerId);
    if (mode === 'repair') {
      repair.move(point(event),svg.getBoundingClientRect());
      repair.commit();
    } else if (mode === "crop") {
      const crop = value.crop!;
      if (crop[2] >= 0.01 && crop[3] >= 0.01 && crop.some((n, i) => n !== value.original![i]))
        edit((s) => {
          s.crop = crop;
          s.crop_from_end = [false,false];
        }, t("切り抜き"));
    } else if (mode === "straighten") {
      const r = svg.getBoundingClientRect(),
        dx = (value.end[0] - value.start[0]) * r.width,
        dy = (value.end[1] - value.start[1]) * r.height;
      if (Math.hypot(dx, dy) > 5) {
        let angle = (Math.atan2(dy, dx) * 180) / Math.PI;
        angle = ((angle + 225) % 90) - 45;
        edit((s) => {
          s.angle = Math.max(-45, Math.min(45, s.angle - angle));
        }, t("水平線の補正"));
      }
      setMode("crop");
    } else if (value.gradient && value.shape) {
      const index = value.gradient.index, updated = value.shape;
      if (value.gradient.original !== updated)
        edit(s => { s.masks[maskIndex].shapes[index] = updated; }, t('範囲を編集'));
    } else if (
      value.shape && (mode === 'brush' || mode === 'color' || mode === 'luminance' ||
        value.shape.start.some((n, axis) => Math.abs(n - value.shape!.end[axis]) > .0001)) &&
      canAddMaskContent([value.shape], get().settings!.masks[maskIndex] ? 0 : 1)
    )
      edit((s) => {
        if (maskIndex < 0 || !s.masks[maskIndex]) {
          s.masks.push(newMask(value.shape!));
          maskIndex = s.masks.length - 1;
        } else s.masks[maskIndex].shapes.push(value.shape!);
        partIndex = s.masks[maskIndex].shapes.length - 1;
      }, t("マスクを描画"));
    draw();
  };
  svg.onpointerenter = () => svg.classList.add('crop-hover');
  svg.onpointerleave = () => { svg.classList.remove('crop-hover'); if (mode === 'repair') { repair.hover(null); redrawOverlay(); } };
  $('crop-overlay').onchange = draw;
  function cancelDrag() {
    if (mode === 'repair') repair.cancel();
    if (drag?.pan) { photoOffset = drag.pan.offset; svg.style.cursor = 'grab'; }
    drag = null;
    draw();
  }
  svg.onpointercancel = svg.onlostpointercapture = event => {
    if (drag?.pointerId === event.pointerId) cancelDrag();
  };
  function previewSettings(value: Settings) {
    if (mode === 'repair') Object.assign(value, repairGeometry);
    if (uncroppedTool(mode)) {
      value.crop = [0, 0, 1, 1];
      value.constrain_crop = false;
    }
    return value;
  }
  function setMode(value: string) {
    finishGesture();
    const settings = get().settings;
    const changedCropPreview = uncroppedTool(mode) !== uncroppedTool(value) && settings &&
      (settings.constrain_crop || settings.crop.some((component, index) => component !== (index < 2 ? 0 : 1)));
    const changedRepairView = settings && (mode === 'repair') !== (value === 'repair') && warped(settings);
    repair.cancel();
    const wasCropping = mode === 'crop' || mode === 'straighten';
    const hadComparison = Boolean($('compare-mode').value);
    photoOffset = [0, 0];
    drag = null;
    mode = value;
    angleAdjusting = false;
    $("crop-feedback").hidden = true;
    $("photo-tool").value = value;
    const selectedTool = value === 'repair' ? 'repair' : !value ? '' : ['crop', 'straighten'].includes(value) ? 'crop' : 'brush';
    for (const button of toolbar.querySelectorAll('button'))
      button.setAttribute("aria-pressed", String(button.dataset.tool === selectedTool));
    reference = null;
    $("compare-mode").value = "";
    // Switching tools alone must not reopen a photo on a disconnected drive.
    if (settings && (hadComparison || changedCropPreview || changedRepairView
        || (!wasCropping && selectedTool === 'crop' && settings.angle !== 0))) {
      refresh();
    }
    selectionChanged();
    if (!settings) draw();
  }
  $("photo-tool").onchange = (event) => setMode((event.target as HTMLInputElement).value);
  $("tool-done").onclick = () => setMode("");
  function currentCropRatio() {
    const image = $('full-image');
    const [, , width, height] = get().settings!.crop;
    return width * Number(image.getAttribute('width')) / (height * Number(image.getAttribute('height')));
  }
  function selectedCropRatio() {
    return ratioLocked ? currentCropRatio() : 0;
  }
  function presetCropRatio() {
    const image = $('full-image');
    const value = $('crop-ratio').value;
    if (value === 'original') return Number(image.getAttribute('width')) / Number(image.getAttribute('height'));
    if (value === 'custom') return currentCropRatio();
    const ratio = Number(value);
    return currentCropRatio() < 1 ? 1 / ratio : ratio;
  }
  function applyCropRatio(ratio: number) {
    if (!['crop', 'straighten'].includes(mode) || busy()) return;
    const image = $('full-image');
    const target = ratio * Number(image.getAttribute('height')) / Number(image.getAttribute('width'));
    if (!Number.isFinite(target) || target < .01 || target > 100) {
      status(t("この縦横比では、切り抜き範囲を写真内に収められません。"));
      return;
    }
    edit(settings => {
      const [x, y, width, height] = settings.crop;
      // Preserve area and center where the image bounds and minimum crop size allow it.
      const nextHeight = Math.min(1, 1 / target, Math.max(.01, .01 / target, Math.sqrt(width * height / target)));
      const nextWidth = nextHeight * target;
      settings.crop_from_end = [false,false];
      settings.crop = [
        Math.max(0, Math.min(1 - nextWidth, x + width / 2 - nextWidth / 2)),
        Math.max(0, Math.min(1 - nextHeight, y + height / 2 - nextHeight / 2)),
        nextWidth, nextHeight,
      ];
    }, t("切り抜きの縦横比"));
  }
  $('crop-ratio').onchange = () => {
    ratioLocked = $('crop-ratio').value !== '0';
    const ratio = ratioLocked ? presetCropRatio() : 0;
    if (ratio) applyCropRatio(ratio);
    draw();
  };
  for (const [id, portrait] of [['crop-landscape', false], ['crop-portrait', true]] as const) {
    $(id).onclick = () => {
      if (portrait === (currentCropRatio() < 1)) return;
      const ratio = Math.max(selectedCropRatio() || currentCropRatio(), 1 / (selectedCropRatio() || currentCropRatio()));
      applyCropRatio(portrait ? 1 / ratio : ratio);
    };
  }
  $('crop-lock').onclick = () => {
    ratioLocked = !ratioLocked;
    if (ratioLocked && $('crop-ratio').value === '0') $('crop-ratio').value = 'custom';
    draw();
  };
  $('crop-orientation').onclick = () => {
    applyCropRatio(1 / currentCropRatio());
  };
  $('crop-straighten').onclick = () => setMode(mode === 'straighten' ? 'crop' : 'straighten');
  $('crop-reset').onclick = () => {
    ratioLocked = true; $('crop-ratio').value = 'original';
    edit(s => { s.crop = [0, 0, 1, 1]; s.crop_from_end = [false,false]; s.angle = 0; s.constrain_crop = false; }, t("切り抜きと角度をリセット"));
    setMode('crop');
  };
  $('crop-auto').onclick = () => {
    const feedback = $('crop-feedback');
    const message = (text: string) => { feedback.textContent = text; feedback.hidden = false; };
    const settings = get().settings;
    if (!settings || busy() || rendering() || !toolViewReady(settings)) { message(t("描画が完了してから自動補正を実行してください。")); return; }
    try {
      const image = $('full-image');
      if (!image.complete || !image.naturalWidth) return;
      const angle = straightenedAngle(image, settings.angle);
      if (angle == null) { message(t("水平・垂直の基準を判定できません。定規で線を指定してください。")); return; }
      edit(s => { s.angle = angle; }, t("角度の自動補正"));
      message(t("写真の直線を基準に角度を補正しました。"));
    } catch (failure) { error(failure); }
  };
  $("crop-clear").onclick = () =>
    edit((s) => {
      photoOffset = [0, 0];
      s.crop = [0, 0, 1, 1]; s.crop_from_end = [false,false];
    }, t("切り抜き解除"));
  $("constrain-crop").onchange = (event) =>
    edit((s) => {
      s.constrain_crop = (event.target as HTMLInputElement).checked;
    }, t("画像に固定"));
  const newMaskButton = $('mask-new'), newMaskTools = $('mask-types');
  function showNewTools(open: boolean) {
    newMaskTools.hidden = !open;
    newMaskButton.setAttribute('aria-expanded', String(open));
    if (open) newMaskTools.querySelector('button')?.focus({preventScroll: true});
  }
  newMaskButton.onclick = () => showNewTools(Boolean(newMaskTools.hidden));
  document.addEventListener('pointerdown', event => {
    if (!newMaskTools.hidden && !newMaskButton.contains(event.target as Node) && !newMaskTools.contains(event.target as Node)) showNewTools(false);
  });
  maskPalette.addEventListener('keydown', event => {
    if (event.key === 'Escape' && !newMaskTools.hidden) {
      event.preventDefault(); event.stopPropagation();
      showNewTools(false); newMaskButton.focus();
    }
  });
  for (const button of newMaskTools.querySelectorAll('button')) button.onclick = () => {
    finishGesture();
    maskIndex = partIndex = -1;
    operation = 'add';
    showNewTools(false);
    setMode(button.dataset.maskType!);
  };
  function selectPart(index: number, part: number) {
    maskIndex = index; partIndex = part;
    const shape = get().settings!.masks[index].shapes[part];
    operation = shape.operation as MaskOperation;
    setMode(Object.hasOwn(maskTools, shape.kind) ? shape.kind : 'brush');
  }
  function chooseTool(op: MaskOperation, kind: string) {
    partIndex = -1;
    operation = op;
    setMode(kind);
  }
  function combineMask(op: MaskOperation, sourceIndex: number) {
    const masks = get().settings?.masks;
    const source = masks?.[sourceIndex], target = masks?.[maskIndex];
    if (!source || !target || target === source) return;
    const combined: Shape = {
      kind:'group', operation:op, on_inverted:target.invert,
      group:{...copy(source), amount:1, enabled:true, adjustments:{}},
      start:[0,0], end:[0,0], points:[], radius:1, opacity:1, feather:0, color:[0,0,0], range:[0,1],
    };
    if (!canAddMaskContent([combined])) return;
    operation = op;
    edit(s => { s.masks[maskIndex].shapes.push(combined); partIndex = s.masks[maskIndex].shapes.length - 1; }, t('範囲の合成'));
  }
  $('mask-overlay').onchange = draw;
  for (const key of ['radius', 'feather'] as const) {
    const input = $(`mask-${key}`);
    input.oninput = () => {
      if (!get().settings!.masks[maskIndex]?.shapes[partIndex]) return;
      interact(s => {
        const selected = s.masks[maskIndex].shapes[partIndex];
        if (selected?.kind === mode) selected[key] = Number(input.value);
      });
    };
    input.onchange = input.onblur = input.onpointercancel = finishGesture;
  }
  $('mask-done').onclick = () => setMode('');
  $('mask-reset').onclick = () => edit(s => {
    if (s.masks[maskIndex]) s.masks[maskIndex].adjustments = {};
  }, t("マスクの補正をリセット"));
  $('local-monochrome').onchange = event => edit(s => {
    if (s.masks[maskIndex]) s.masks[maskIndex].adjustments.monochrome = (event.target as HTMLInputElement).checked ? 1 : 0;
  }, t("マスクの白黒"));
  function reorderMask(direction: number) {
    edit(s => {
      const next = maskIndex + direction;
      if (maskIndex < 0 || next < 0 || next >= s.masks.length) return;
      [s.masks[maskIndex], s.masks[next]] = [s.masks[next], s.masks[maskIndex]];
      maskIndex = next;
    }, t("マスクの順序を変更"));
  }
  function duplicateMask() {
    const source = get().settings!.masks[maskIndex];
    if (!source || !canAddMaskContent(source.shapes, 1)) return;
    edit((s) => {
      if (s.masks[maskIndex]) {
        const mask = copy(s.masks[maskIndex]);
        mask.name = mask.name.slice(0, 70) + t(" コピー");
        s.masks.push(mask);
        maskIndex = s.masks.length - 1;
      }
    }, t("マスク複製"));
  }
  function removeMask() {
    edit((s) => {
      if (maskIndex >= 0) s.masks.splice(maskIndex, 1);
      maskIndex = -1;
    }, t("マスク削除"));
  }
  $('mask-name').onchange = event => edit(value => {
    if (value.masks[maskIndex]) value.masks[maskIndex].name = (event.target as HTMLInputElement).value;
  }, t('マスク設定'));
  $("mask-amount").oninput = event => interact(s => {
    if (s.masks[maskIndex]) s.masks[maskIndex].amount = Number((event.target as HTMLInputElement).value);
  });
  $("mask-amount").onchange = $("mask-amount").onblur = $("mask-amount").onpointercancel = finishGesture;
  const imageAspect = () => Number($('full-image').getAttribute('width')) / Number($('full-image').getAttribute('height')) * displayedCrop[3] / displayedCrop[2] || 1;
  let layerAspect = 1;
  const partNames: Record<string,string> = {...maskTools, color:'色域マスク', luminance:'輝度域マスク', group:'結合した範囲'};
  function partRows(shapes: Shape[], index: number) {
    const counts = new Map<string, number>();
    const signs: Record<string, string> = {add:'＋', subtract:'−', intersect:'∩'};
    return shapes.map((shape, part) => {
      const number = (counts.get(shape.kind) ?? 0) + 1;
      counts.set(shape.kind, number);
      const label = shape.group?.name || t(partNames[shape.kind]) + ' ' + number;
      const action = t(operationLabels[shape.operation as MaskOperation]);
      return <button key={part} data-mask-part={part} aria-pressed={partIndex === part}
        aria-label={part ? `${label} (${action})` : label} onClick={() => selectPart(index, part)}>
        <MaskToolIcon kind={shape.kind}/><span>{label}</span>
        {part > 0 && <small title={action} aria-hidden="true">{signs[shape.operation]}</small>}
      </button>;
    });
  }
  function sync() {
    const state = get();
    if (!state?.settings) return;
    const s = state.settings;
    if (mode === 'repair') repair.sync();
    if (maskIndex >= s.masks.length) maskIndex = -1;
    const aspect = layerAspect = imageAspect();
    const thumbWidth = Math.max(1, Math.round(40 * Math.min(1, aspect)));
    const thumbHeight = Math.max(1, Math.round(40 * Math.min(1, 1 / aspect)));
    const signature = JSON.stringify([maskIndex, partIndex, thumbWidth, thumbHeight, maskSpace(s),
      s.masks.map(mask => [mask.name, mask.enabled, mask.invert, mask.shapes])]);
    if (signature !== layerSignature) {
      layerSignature = signature;
      layersView.render(s.masks.map((mask, index) => <div key={index} className="mask-layer-row">
        <button className="mask-layer" data-mask-index={index} aria-pressed={index === maskIndex} onClick={() => {
          selectPart(index, 0);
        }}><img draggable={false} alt="" width={40} height={40} src={maskImage(mask, thumbWidth, thumbHeight) || undefined} /><span>{mask.name + (mask.enabled ? '' : t('（無効）'))}</span></button>
        {index === maskIndex && <>
        <div className="mask-parts" role="group" aria-label={t('編集する範囲')}>
          {partRows(mask.shapes, index)}
        </div>
        <MaskLayerActions masks={s.masks} index={index} choose={chooseTool} combine={combineMask} reorder={reorderMask} duplicate={duplicateMask} remove={removeMask}/>
        <div id="mask-layer-settings">
          <label><input id="mask-enabled" type="checkbox" checked={mask.enabled} onChange={event => edit(value => { value.masks[index].enabled = event.target.checked; }, t('マスク設定'))} />{t('有効')}</label>
          <label><input id="mask-invert" type="checkbox" checked={mask.invert} onChange={event => edit(value => { value.masks[index].invert = event.target.checked; }, t('マスク設定'))} />{t('反転')}</label>
        </div></>}
      </div>).reverse());
    }
    const mask = s.masks[maskIndex];
    if (!mask || partIndex >= mask.shapes.length) partIndex = -1;
    const selected = mask?.shapes[partIndex];
    let help = mode === 'brush' ? t('写真の上をドラッグして範囲を塗ります。') : t('写真をドラッグして新しいマスクの範囲を指定してください。');
    if (mask) {
      help = operation === 'subtract' ? t('写真をドラッグして範囲を消去します。') :
        operation === 'intersect' ? t('写真をドラッグして、重なる範囲だけを残します。') : t('写真をドラッグして範囲を追加します。');
      if (selected?.kind === 'linear') help += t('中心で移動、両端で向きと幅を調整できます。');
      if (selected?.kind === 'radial') help += t('中心で移動、四辺で半径、外側の点で回転を調整できます。');
    }
    $('mask-draw-help').textContent = help;
    const placeholder = mask ? '' : t('範囲を作ると入力できます');
    if ($('mask-name').placeholder !== placeholder) $('mask-name').placeholder = placeholder;
    $('local-heading').textContent = mask ? t("{0}の基本補正", mask.name) : t("マスクの基本補正");
    for (const id of ['mask-reset', 'local-monochrome'] as const) $(id).disabled = !mask;
    $('local-monochrome').checked = Boolean(mask?.adjustments.monochrome);
    const shape = selected?.kind === mode ? selected : undefined;
    if (shape) for (const key of ['radius', 'feather'] as const) {
      const input = $(`mask-${key}`);
      if (document.activeElement !== input) input.value = String(shape[key]);
    }
    for (const key of ["name", "amount"] as const) {
      const input = $(`mask-${key}`);
      input.disabled = !mask;
      input.value = String(mask?.[key] ?? (key === "amount" ? 1 : ""));
    }
    $("constrain-crop").checked = s.constrain_crop;
    draw();
  }

  type ListKind = 'preset' | 'snapshot';
  const listVersions = {preset:0, snapshot:0};
  const selectedRow: Record<ListKind, string> = {preset:'', snapshot:''};
  const listViews = {preset:createView($('user-presets')), snapshot:createView($('snapshot-list'))};
  const builtinPresets = [
    {id:'neutral', name:t('初期設定')}, {id:'mono', name:t('モノクロ・コントラスト')}, {id:'vivid', name:t('鮮やか')},
    {id:'negative', name:t('ネガ反転')},
  ];
  let thumbRevision = 0;
  let pickingFilmBase = false;
  function invertedMaster(settings: Settings) {
    const points = settings.point_curves[0];
    return points.length ? points[0][1] > points[points.length - 1][1] : settings.curves[0][0] > settings.curves[0][4];
  }
  function recipeSettings(kind: ListKind, key: string, base: Settings, defaults: Settings) {
    if (key === 'neutral') return copy(defaults);
    if (key === 'mono' || key === 'vivid' || key === 'negative') {
      const result = copy(base);
      // These built-ins replace one another's treatment while keeping independent photo edits.
      result.monochrome = key === 'mono';
      result.contrast = {mono:20, vivid:12, negative:defaults.contrast}[key];
      result.vibrance = key === 'vivid' ? 25 : defaults.vibrance;
      result.sharpen = key === 'vivid' ? 30 : defaults.sharpen;
      if (!result.monochrome && isMonochromeFilm(result.film_look)) {
        result.film_look = null;
        result.film_grain = defaults.film_grain;
      }
      if (key === 'negative') {
        result.point_curves[0] = [[0, 1], [1, 0]];
      } else {
        if (invertedMaster(result)) {
          result.point_curves[0] = [];
          // Empty points reveal the legacy master curve in older catalog recipes.
          if (invertedMaster(result)) result.curves[0] = [...defaults.curves[0]];
        }
        result.film_base = null;
      }
      return result;
    }
    const record = (kind === 'preset' ? presets : snapshots).find(r => String(r.id) === key)!;
    return Object.assign(copy(kind === 'preset' ? base : defaults), JSON.parse(record.recipe));
  }
  function renderList(kind: ListKind) {
    const preset = kind === 'preset';
    const rows = preset ? [...builtinPresets, ...presets] : snapshots;
    if (!rows.some(r => String(r.id) === selectedRow[kind])) selectedRow[kind] = '';
    const selected = row(kind);
    for (const action of preset ? ['rename','delete','export'] : ['restore','compare','rename','delete']) {
      $<HTMLButtonElement>(kind+'-'+action).disabled = !selected;
    }
    listViews[kind].render(rows.map(record => {
      const key = String(record.id), id = currentId;
      const button = <button key={key} className="recipe-row" aria-pressed={selectedRow[kind] === key}
        onClick={() => {
          selectedRow[kind] = key;
          const input = $(preset ? 'recipe-name' : 'snapshot-name');
          if (input.closest('.recipe-editor[data-mode=manage]')) input.value = record.name;
          else if (preset) edit(s => Object.assign(s, recipeSettings(kind,key,s,get().defaults!)), t('プリセット：{0}', record.name));
          renderList(kind);
        }}>
        {id && <RecipeThumbnail version={id+':'+key+':'+(preset ? thumbRevision : 0)} waiting={rendering}
          load={() => invoke('recipe_thumbnail', {id, settings:recipeSettings(kind,key,get().settings!,get().defaults!)})} />}
        <span>{record.name}</span>{!preset && 'created' in record && record.created && <small>{new Date(record.created).toLocaleTimeString([], {hour:'2-digit',minute:'2-digit'})}</small>}
      </button>;
      if (key !== 'negative' || !id) return button;
      const close = () => { pickingFilmBase = false; renderList('preset'); };
      return <div className="negative-preset" key={key}>{button}
        <button className="film-base-open" onClick={() => { pickingFilmBase = true; renderList('preset'); }}>{t('下地を指定…')}</button>
        {pickingFilmBase && get().defaults && <FilmBasePicker id={id} defaults={get().defaults!} invoke={invoke}
          calibrated={!!get().settings?.film_base} close={close} apply={base => {
            if (id !== currentId) return;
            selectedRow.preset = key;
            edit(s => {
              if (base && !s.film_base && !invertedMaster(s)) Object.assign(s, recipeSettings(kind, key, s, get().defaults!));
              s.film_base = base;
            }, t('ネガの下地補正'));
            close();
          }} />}
      </div>;
    }));
  }
  async function loadList(kind: ListKind, onLoaded?: () => void) {
    const id = currentId;
    const version = ++listVersions[kind];
    if (!id || $('sidebar').hidden || !$<HTMLDetailsElement>(kind === 'preset' ? 'presets-panel' : 'snapshots-panel').open) return;
    try {
      const rows = await workflow({action:'list', item_id:kind === 'preset' ? null : id});
      if (id !== currentId || version !== listVersions[kind]) return;
      if (kind === 'preset') presets = rows; else snapshots = rows;
      onLoaded?.();
      renderList(kind);
    } catch (failure) {
      if (id === currentId && version === listVersions[kind]) error(failure);
    }
  }
  function loadVisibleLists() { void loadList('preset'); void loadList('snapshot'); }
  function name(kind: ListKind | 'history') {
    return checkedName($(kind === 'preset' ? 'recipe-name' : kind === 'snapshot' ? 'snapshot-name' : 'history-name').value);
  }
  function checkedName(input: string) {
    const value = input.trim();
    if (!value) throw new Error(t("保存名を入力してください"));
    return value;
  }
  function action(id: string, handler: () => void | Promise<void>) {
    $(id).onclick = async () => {
      try {
        await handler();
      } catch (failure) {
        error(failure);
      }
    };
  }
  function row(kind: ListKind) {
    return (kind === 'preset' ? presets : snapshots).find(record => String(record.id) === selectedRow[kind]);
  }
  for (const kind of ["preset", "snapshot"] as const) {
    const panel = $(kind === 'preset' ? 'user-presets' : 'snapshot-list').closest('details')!;
    const saveButton = $<HTMLButtonElement>(kind+'-save');
    let editorVersion = 0;
    panel.addEventListener('toggle', () => { if (panel.open) void loadList(kind); });
    panel.addEventListener('input', () => ++editorVersion);
    panel.addEventListener('click', event => {
      if (event.target !== saveButton && (event.target as Element).closest('button')) ++editorVersion;
    });
    action(saveButton.id, async () => {
      const source = currentId, version = editorVersion, listVersion = listVersions[kind];
      const create = panel.querySelector<HTMLButtonElement>('.recipe-commands button[aria-expanded=true]');
      saveButton.disabled = true;
      try {
        const savedId = await workflow({
          action: "store",
          item_id: kind === "snapshot" ? source : null,
          name: name(kind),
          settings: get().settings!,
          fields: fields(),
        });
        if (kind === 'snapshot' && source !== currentId) return;
        const selectSaved = () => {
          if (version !== editorVersion) return;
          selectedRow[kind] = String(savedId);
          create?.click();
        };
        // Reopening the same photo also starts a fresh list and editor.
        await loadList(kind, listVersion === listVersions[kind] ? selectSaved : undefined);
      } finally { saveButton.disabled = false; }
    });
    action(`${kind}-rename`, async () => {
      const value = row(kind);
      if (value) {
        await workflow({ action: "rename", id: value.id, name: name(kind) });
        await loadList(kind);
      }
    });
    action(`${kind}-delete`, async () => {
      const value = row(kind);
      if (value) {
        await workflow({ action: "delete", id: value.id });
        await loadList(kind);
      }
    });
  }
  $('snapshot-end').onclick = () => {
    $('compare-mode').value = '';
    refresh();
    draw();
  };
  action("snapshot-restore", () => {
    const value = row("snapshot");
    if (value)
      edit(
        (s) => Object.assign(s, copy(get().defaults!), JSON.parse(value.recipe)),
        t("スナップショット：{0}", value.name),
      );
  });
  action("snapshot-compare", () => {
    const value = row("snapshot");
    if (value) {
      reference = { ...copy(get().defaults!), ...JSON.parse(value.recipe) };
      mode = "";
      $("photo-tool").value = "";
      if (!$("compare-mode").value) $("compare-mode").value = "split";
      refresh();
      draw();
    }
  });
  action("preset-export", async () => {
    const value = row("preset");
    if (value)
      await invoke("preset_file", {
        write: true,
        value: JSON.parse(value.recipe),
      });
  });
  action("preset-import", async () => {
    const importName = $('recipe-name').value, defaults = get().defaults!;
    const value = await invoke("preset_file", { write: false, value: null });
    if (value) {
      await workflow({
        action: "store",
        item_id: null,
        name: checkedName(importName),
        settings: { ...copy(defaults), ...value },
        fields: Object.keys(value).filter((key) => key !== "version"),
      });
      await loadList('preset');
    }
  });
  for (const [button, host] of [['fields-modified','copy-fields'], ['sync-modified','sync-fields']]) {
    $(button).onclick = () => {
      const s = get();
      for (const input of $(host).querySelectorAll('input')) input.checked = groups[input.dataset.group!].some(
        key => JSON.stringify(s.settings![key]) !== JSON.stringify(s.defaults![key]));
      $('develop-sync').disabled = !fields('sync-fields').length;
    };
  }
  $('history-action').onchange = () => { $('history-name').hidden = $('history-action').value !== 'rename'; };
  const syncDialog = $<HTMLDialogElement>('sync-dialog');
  const syncOpen = $<HTMLButtonElement>('sync-open');
  let syncKeys = fields('sync-fields');
  let manualSync = false;
  function updateSyncSelection(source: string, count: number) {
    $('sync-targets').textContent = t('{0} → ほかの選択写真 {1}枚', source, count);
    $('develop-sync').textContent = t('{0}枚に同期', count);
    const overLimit = count > 10_000;
    $('sync-limit').hidden = !overLimit;
    $('sync-hint').hidden = count > 0;
    syncOpen.title = overLimit ? t('同期先は10,000枚まで選択できます。')
      : count ? t('ほかの{0}枚に同期…', count) : t('同期する写真を複数選択してください');
    syncOpen.disabled = $('auto-sync').disabled = !count || overLimit;
    if (!count || overLimit) { $('auto-sync').checked = false; syncDialog.close(); }
  }
  function positionSyncDialog() {
    if (!syncDialog.open) return;
    const anchor = syncOpen.getBoundingClientRect();
    syncDialog.style.left = Math.max(8, Math.min(innerWidth - syncDialog.offsetWidth - 8, anchor.right - syncDialog.offsetWidth)) + 'px';
    syncDialog.style.top = Math.max(8, anchor.top - syncDialog.offsetHeight - 4) + 'px';
  }
  syncOpen.onclick = () => {
    for (const input of $('sync-fields').querySelectorAll('input')) input.checked = syncKeys.includes(groups[input.dataset.group!][0]);
    $('develop-sync').disabled = !syncKeys.length;
    syncDialog.showModal();
    positionSyncDialog();
  };
  window.addEventListener('resize', positionSyncDialog);
  $('sync-fields').onchange = () => { $('develop-sync').disabled = !fields('sync-fields').length; };
  async function synchronize(settings: Settings, ids: number[], keys: SettingKey[]) {
    if (!ids.length) return;
    const adjusted = await workflow({action:'apply', ids, settings, fields:keys});
    synced(ids, adjusted);
    status(t("{0}枚に設定を同期しました", ids.length));
  }
  action("develop-sync", async () => {
    if (busy()) return;
    const source = currentId, ids = selectedIds().filter(id => id !== source), keys = fields('sync-fields');
    if (!keys.length) throw new Error(t('補正項目を選択してください'));
    manualSync = true;
    busy(true);
    try {
      if (!await save() || source !== currentId) return;
      await synchronize(get().settings!, ids, keys);
      syncKeys = keys;
      syncDialog.close();
    } finally { manualSync = false; busy(false); }
  });
  $("compare-mode").onchange = () => {
    mode = "";
    $("photo-tool").value = "";
    refresh();
    draw();
  };
  $("compare-current").onclick = () => {
    reference = copy(get().settings!);
    refresh();
  };
  $("compare-default").onclick = () => {
    reference = null;
    refresh();
  };
  return {
    applyBuiltin(key: string) {
      const preset = builtinPresets.find(row => row.id === key);
      if (!preset) throw Error(t("プリセットが見つかりません"));
      edit(s => Object.assign(s, recipeSettings('preset', key, s, get().defaults!)), t('プリセット：{0}', preset.name));
    },
    closeTool() { if (mode) setMode(''); },
    toggleRepair() { setMode(mode === 'repair' ? '' : 'repair'); },
    finishCrop() {
      if (!get().settings || drag || !['crop', 'straighten'].includes(mode)) return false;
      setMode('');
      return true;
    },
    selectedMask() { return get()?.settings?.masks[maskIndex]; },
    sync,
    fields,
    paste(patch: SettingsPatch) {
      edit((s) => merge(s, patch), t("設定を貼り付け"));
    },
    previewSettings,
    missingSurround(recipe: Settings) {
      if ((mode !== 'crop' && mode !== 'straighten') || !recipe.angle) return null;
      const source = {...recipe, angle: 0};
      if (surround && JSON.stringify(surround.recipe) === JSON.stringify(source)) return null;
      surroundSource.clear();
      surround = null;
      return source;
    },
    rememberSurround(recipe: Settings, result: DevelopedPreview) {
      if (!recipe.angle && !recipe.constrain_crop && recipe.crop[2] === 1 && recipe.crop[3] === 1) {
        surroundSource.clear();
        surround = {recipe, frame:result};
      }
    },
    matchesDisplayedGeometry: (recipe: Settings) => toolViewReady(recipe, ''),
    displayed(recipe: Settings, info: DevelopedPreview['info'], before: boolean) {
      displayedRecipe = before ? null : recipe;
      displayedCrop = info.mask_crop ?? recipe.crop;
      displayedCanvas = [info.width / displayedCrop[2],info.height / displayedCrop[3]];
      displayedAngle = recipe.angle;
      if (recipe.masks.length && imageAspect() !== layerAspect) sync();
      else redrawOverlay();
    },
    comparison() {
      return $("compare-mode").value
        ? {
            settings: reference || get().defaults!,
            mode: $("compare-mode").value,
          }
        : null;
    },
    reference(settings: Settings) {
      reference = copy(settings);
      $("compare-mode").value = "side";
      setModeForReference();
    },
    async historyRename(id: number) {
      await workflow({
        action: "rename_history",
        item_id: currentId!,
        id,
        name: name("history"),
      });
    },
    updateSyncSelection,
    prepareAutoSync(previous: Settings, next: Settings) {
      if (manualSync || !$("auto-sync").checked) return;
      const keys = syncKeys.filter(key => JSON.stringify(previous[key]) !== JSON.stringify(next[key]));
      for (const [field, companion] of [['crop','crop_from_end'], ['aspect','aspect_vertical']] as const)
        if (keys.includes(field) && !keys.includes(companion)) keys.push(companion);
      if (!keys.length) return;
      const ids = selectedIds().filter(id => id !== currentId);
      return () => synchronize(next, ids, keys);
    },
    afterSave() {
      thumbRevision++;
      if (currentId && !$("sidebar").hidden) renderList("preset");
    },
    select(id: number | null | undefined) {
      currentId = id ?? null;
      pickingFilmBase = false;
      snapshots = [];
      selectedRow.snapshot = selectedRow.preset = '';
      $('snapshot-name').value = $('recipe-name').value = $('history-name').value = '';
      renderList('snapshot'); renderList('preset');
      syncDialog.close();
      surroundSource.clear();
      surround = null;
      displayedAngle = 0;
      displayedCrop = fullCrop; displayedCanvas = undefined; displayedRecipe = null;
      ratioLocked = true; $('crop-ratio').value = 'original';
      repair.reset();
      maskIndex = partIndex = -1;
      operation = 'add';
      mode = "";
      reference = null;
      drag = null;
      angleAdjusting = false;
      $("photo-tool").value = "";
      $("compare-mode").value = "";
      $("auto-sync").checked = false;
      draw();
      if (id) loadVisibleLists();
    },
    loadVisibleLists,
    showLevelGrid(value: boolean) {
      if (angleAdjusting === value) return;
      angleAdjusting = value;
      draw();
    },
  };
  function setModeForReference() {
    mode = "";
    $("photo-tool").value = "";
    refresh();
    draw();
  }
}
