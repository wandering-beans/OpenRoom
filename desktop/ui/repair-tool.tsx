import { element as $ } from './dom';
import { t } from './i18n';
import type { Edit, Point, RepairSpot, Settings } from './models';
import { createView } from './components/view';

type Handle = 'source' | 'target';
type Brush = Pick<RepairSpot, 'mode' | 'radius' | 'feather' | 'opacity'>;
type Slider = Exclude<keyof Brush, 'mode'>;
const sliders: [Slider, string, number, number][] = [
  ['radius', 'サイズ', 1, 250],
  ['feather', 'ぼかし', 0, 100],
  ['opacity', '不透明度', 0, 100],
];

// The tool displays the full photo, retaining its rotation and flips.
function orient([x, y]: Point, s: Settings, inverse: boolean): Point {
  if (inverse) {
    if (s.flip_h) x = 1 - x;
    if (s.flip_v) y = 1 - y;
  }
  const turns = inverse ? (4 - s.quarter_turns) % 4 : s.quarter_turns;
  for (let i = 0; i < turns; i++) [x, y] = [1 - y, x];
  if (!inverse) {
    if (s.flip_h) x = 1 - x;
    if (s.flip_v) y = 1 - y;
  }
  return [x, y];
}

function previewPixels(image: HTMLImageElement) {
  if (!image.naturalWidth) return null;
  const canvas = document.createElement('canvas');
  const scale = 256 / Math.max(image.naturalWidth, image.naturalHeight);
  canvas.width = Math.max(1, Math.round(image.naturalWidth * scale));
  canvas.height = Math.max(1, Math.round(image.naturalHeight * scale));
  const ctx = canvas.getContext('2d', { willReadFrequently: true });
  if (!ctx) return null;
  let data: Uint8ClampedArray;
  try {
    ctx.drawImage(image, 0, 0, canvas.width, canvas.height);
    data = ctx.getImageData(0, 0, canvas.width, canvas.height).data;
  } catch {
    return null;
  }
  function index(x: number, y: number) {
    const col = Math.max(0, Math.min(canvas.width - 1, Math.floor(x * canvas.width)));
    const row = Math.max(0, Math.min(canvas.height - 1, Math.floor(y * canvas.height)));
    return 4 * (row * canvas.width + col);
  }
  return { data, index };
}

export function sampleSource(spot: RepairSpot, s: Settings, retry = false, image = $('full-image'),
  rect: Pick<DOMRect, 'width' | 'height'> = $('develop-overlay').getBoundingClientRect()): Point {
  if (!rect.width || !rect.height) return spot.source;
  const previous = retry ? orient(spot.source, s, false) : undefined;
  const radius = spot.radius * Math.min(rect.width, rect.height);
  const rx = radius / rect.width, ry = radius / rect.height;
  const target = orient(spot.target, s, false);
  const path = [target, ...(spot.stroke ?? []).map(([x, y]) =>
    orient([spot.target[0] + x, spot.target[1] + y], s, false))];
  const xs = path.map(p => p[0]), ys = path.map(p => p[1]);
  // A stroke that spans a whole axis can only be translated along the other axis.
  function bounds(values: number[], margin: number) {
    const min = Math.min(...values), max = Math.max(...values);
    const inset = Math.min(margin, (1 - max + min) / 2);
    return [inset - min, 1 - inset - max];
  }
  const [left, right] = bounds(xs, rx), [top, bottom] = bounds(ys, ry);
  const pixels = previewPixels(image);
  // Match the brush perimeter at several positions along the finished stroke.
  const probes: Point[] = [];
  for (let j = 0, count = Math.min(9, path.length); j < count; j++) {
    const p = path[Math.round(j * (path.length - 1) / Math.max(1, count - 1))];
    for (let i = 0; i < 12; i++) {
      const a = i * Math.PI / 6;
      const x = p[0] + rx * Math.cos(a), y = p[1] + ry * Math.sin(a);
      if (x >= 0 && x <= 1 && y >= 0 && y <= 1) probes.push([x, y]);
    }
  }
  const angles = Array.from({length: 16}, (_, i) => i * Math.PI / 8);
  const last = path[path.length - 1];
  if (path.length > 1) {
    const normal = Math.atan2((last[1] - target[1]) / ry, (last[0] - target[0]) / rx) + Math.PI / 2;
    angles.push(normal, normal + Math.PI);
  }
  let best: Point | null = null, bestGap = -Infinity, bestScore = Infinity;
  for (const angle of angles) {
    const x = Math.cos(angle), y = Math.sin(angle);
    const projected = path.map(p => (p[0] - target[0]) * x / rx + (p[1] - target[1]) * y / ry);
    const span = Math.max(...projected) - Math.min(...projected);
    for (const distance of [span + 2.5, span + 5]) {
      const dx = Math.max(left, Math.min(right, distance * x * rx));
      const dy = Math.max(top, Math.min(bottom, distance * y * ry));
      const source: Point = [target[0] + dx, target[1] + dy];
      if (source.some(v => v < 0 || v > 1)) continue;
      if (previous && Math.hypot((source[0] - previous[0]) / rx, (source[1] - previous[1]) / ry) < 1)
        continue;
      // A gap of two radii on any projection keeps the entire pair of brush footprints apart.
      const gap = Math.min(2, dx * x / rx + dy * y / ry - span);
      if (gap < bestGap) continue;
      let score = Math.hypot(dx / rx, dy / ry) * 0.01;
      if (pixels) {
        for (const [px, py] of probes) {
          const a = pixels.index(px, py), b = pixels.index(px + dx, py + dy);
          for (let c = 0; c < 3; c++) score += (pixels.data[a + c] - pixels.data[b + c]) ** 2;
        }
      }
      if (gap > bestGap || score < bestScore) {
        best = source;
        bestGap = gap;
        bestScore = score;
      }
    }
  }
  return best ? orient(best, s, true) : spot.source;
}

function Range({
  field,
  label,
  min,
  max,
  brush,
  change,
  end,
}: {
  field: Slider;
  label: string;
  min: number;
  max: number;
  brush: Brush;
  change(value: number): void;
  end(): void;
}) {
  const id = `repair-${field}`;
  const scale = field === 'radius' ? 1000 : 100;
  const value = Math.round(brush[field] * scale);
  return (
    <label className="repair-range" htmlFor={id}>
      {t(label)}
      <input
        id={id}
        data-repair-field={field}
        type="range"
        min={min}
        max={max}
        value={value}
        onChange={(e) => change(e.currentTarget.valueAsNumber / scale)}
        onPointerUp={end}
        onPointerCancel={end}
        onKeyUp={end}
        onBlur={end}
      />
      <output>{field === 'radius' ? value : value + '%'}</output>
    </label>
  );
}

export function createRepairTool(
  get: () => Settings | null,
  viewReady: (s: Settings) => boolean,
  edit: Edit,
  interact: (fn: (s: Settings) => void) => void,
  end: () => void,
  close: () => void,
  redraw: () => void,
  status: (message: string) => void,
) {
  let index = -1;
  let showPins = true;
  let brush: Brush = { mode: 'heal', radius: 0.025, feather: 0.5, opacity: 1 };
  let draft: { spot: RepairSpot; handle: Handle; origin: Point; start: Point; fresh: boolean } | null = null;
  let hover: Point | null = null;
  const panel = createView($('repair-controls'));
  function remove() {
    if (!get()?.repairs[index]) return;
    const old = index;
    index = -1;
    edit((s) => {
      s.repairs.splice(old, 1);
    }, t('修復箇所を削除'));
  }
  function resample() {
    const s = get();
    const spot = s?.repairs[index];
    if (!s || !spot) return;
    if (!viewReady(s)) return;
    const source = sampleSource(spot, s, true);
    if (source[0] === spot.source[0] && source[1] === spot.source[1]) return;
    edit((current) => { current.repairs[index].source = source; }, t('参照元を選び直す'));
  }
  function sync() {
    const spots = get()?.repairs ?? [];
    if (!draft?.fresh && index >= spots.length) index = -1;
    const selected = spots[index];
    if (selected) {
      const { mode, radius, feather, opacity } = selected;
      brush = { mode, radius, feather, opacity };
    }
    function update(patch: Partial<Brush>, live = false) {
      brush = { ...brush, ...patch };
      if (selected) {
        const apply = (s: Settings) => Object.assign(s.repairs[index], patch);
        if (live) interact(apply);
        else edit(apply, t('スポット修復'));
      } else {
        sync();
        redraw();
      }
    }
    panel.render(
      <>
        <div className="repair-modes tool-row" role="group" aria-label={t('モード')}>
          {(['heal', 'clone'] as const).map((mode) => (
            <button
              key={mode}
              data-repair-mode={mode}
              aria-pressed={brush.mode === mode}
              onClick={() => update({ mode })}
            >
              {t(mode === 'heal' ? '修復' : 'クローン')}
            </button>
          ))}
        </div>
        {sliders.map(([field, label, min, max]) => (
          <Range
            key={field}
            {...{ field, label, min, max, brush, end }}
            change={(value) => update({ [field]: value }, true)}
          />
        ))}
        <label className="repair-pin-toggle">
          <input
            type="checkbox"
            checked={showPins}
            onChange={(e) => {
              showPins = e.currentTarget.checked;
              sync();
              redraw();
            }}
          />
          {t('修復ピンを表示')}
        </label>
        <p className="panel-note">
          {t('消したい部分をクリックするか、なぞります。参照元は円をドラッグして移動できます。')}
        </p>
        <div className="develop-actions tool-row">
          <button disabled={!selected} onClick={resample}>
            {t('参照元を選び直す')}
          </button>
          <button disabled={!selected} onClick={remove}>
            {t('修復箇所を削除')}
          </button>
          <button onClick={close}>{t('完了')}</button>
        </div>
      </>,
    );
  }
  return {
    sync,
    remove,
    reset() {
      index = -1;
      draft = null;
      hover = null;
    },
    cancel() {
      draft = null;
      hover = null;
    },
    hover(point: Point | null) {
      hover = point;
    },
    begin(point: Point, element: Element) {
      const s = get()!;
      const pin = element.closest<SVGGElement>('[data-spot]');
      const spots = s.repairs;
      const fresh = !pin;
      if (fresh && spots.length >= 256) {
        status(t('修復箇所は256個まで追加できます。'));
        return;
      }
      index = pin ? Number(pin.dataset.spot) : spots.length;
      const handle: Handle = pin?.dataset.handle === 'target' ? 'target' : 'source';
      const spot: RepairSpot = fresh
        ? {
            ...brush,
            target: orient(point, s, true),
            source: orient(point, s, true),
          }
        : structuredClone(spots[index]);
      draft = { spot, handle, start: point, origin: orient(spot[handle], s, false), fresh };
      hover = null;
      if (!fresh) sync();
    },
    move(point: Point, rect: DOMRect) {
      if (!draft) return;
      const { fresh, start, origin, handle, spot } = draft;
      if (fresh) {
        const absolute = orient(point, get()!, true);
        const offset: Point = [absolute[0] - spot.target[0], absolute[1] - spot.target[1]];
        const stroke = spot.stroke ?? [];
        const last = stroke.at(-1) ?? [0, 0];
        const lastScreen = orient([spot.target[0] + last[0], spot.target[1] + last[1]], get()!, false);
        const spacing = Math.max(2, spot.radius * Math.min(rect.width, rect.height) * 0.15);
        if (
          Math.hypot((point[0] - lastScreen[0]) * rect.width, (point[1] - lastScreen[1]) * rect.height) <
          spacing
        )
          return;
        if (stroke.length >= 512) spot.stroke = stroke.filter((_, i) => i % 2 === 0);
        (spot.stroke ??= []).push(offset);
        return;
      }
      const clamp = (v: number) => Math.max(0, Math.min(1, v));
      if (point[0] === start[0] && point[1] === start[1]) {
        spot[handle] = get()!.repairs[index][handle];
        return;
      }
      const next: Point = [clamp(origin[0] + (point[0] - start[0])), clamp(origin[1] + (point[1] - start[1]))];
      spot[handle] = orient(next, get()!, true);
    },
    commit() {
      if (!draft) return;
      const { spot, fresh } = draft;
      draft = null;
      if (
        fresh &&
        get()!.repairs.reduce((n, s) => n + (s.stroke?.length ?? 0), spot.stroke?.length ?? 0) > 16384
      ) {
        index = -1;
        status(t('修復ブラシの上限に達しました。不要な修復箇所を削除してください。'));
        sync();
        return;
      }
      if (fresh) spot.source = sampleSource(spot, get()!);
      if (fresh || JSON.stringify(get()?.repairs[index]) !== JSON.stringify(spot))
        edit((s) => {
          s.repairs[index] = spot;
        }, t('スポット修復'));
      sync();
    },
    overlay(s: Settings, rect: DOMRect) {
      if (!rect.width || !rect.height) return null;
      const spots = s.repairs.slice();
      if (draft) spots[index] = draft.spot;
      const short = Math.min(rect.width, rect.height);
      function ring(p: Point, r: number) {
        return (
          <ellipse
            cx={p[0]}
            cy={p[1]}
            rx={r / rect.width}
            ry={r / rect.height}
            fill="none"
            vectorEffect="non-scaling-stroke"
          />
        );
      }
      function pin(i: number, handle: Handle, p: Point, radius: number) {
        return (
          <g
            data-spot={i}
            data-handle={handle}
            className="repair-pin"
            tabIndex={0}
            role="button"
            aria-label={t(handle === 'source' ? '参照元 {0}' : '修復箇所 {0}', i + 1)}
            onKeyDown={(e) => {
              const deltas: Record<string, Point> = {
                ArrowUp: [0, -1],
                ArrowDown: [0, 1],
                ArrowLeft: [-1, 0],
                ArrowRight: [1, 0],
              };
              const delta = deltas[e.key];
              if (!delta && e.key !== 'Enter' && e.key !== ' ') return;
              e.preventDefault();
              e.stopPropagation();
              index = i;
              if (delta) {
                const next: Point = [
                  Math.max(0, Math.min(1, p[0] + delta[0] / rect.width)),
                  Math.max(0, Math.min(1, p[1] + delta[1] / rect.height)),
                ];
                edit((s) => {
                  s.repairs[i][handle] = orient(next, s, true);
                }, t('スポット修復'));
              } else {
                sync();
                redraw();
              }
            }}
          >
            {ring(p, radius)}
            <ellipse
              cx={p[0]}
              cy={p[1]}
              rx={5 / rect.width}
              ry={5 / rect.height}
              fill={handle === 'source' ? '#333' : 'white'}
              vectorEffect="non-scaling-stroke"
            />
          </g>
        );
      }
      return (
        <g key="repairs" className="repair-overlay">
          {showPins &&
            spots.map((spot, i) => {
              const target = orient(spot.target, s, false),
                source = orient(spot.source, s, false),
                radius = spot.radius * short;
              const path =
                spot.stroke?.length && i === index
                  ? [
                      spot.target,
                      ...spot.stroke.map(([x, y]): Point => [spot.target[0] + x, spot.target[1] + y]),
                    ]
                      .map((p) => orient(p, s, false).join(','))
                      .join(' ')
                  : '';
              return (
                <g key={i} opacity={i === index ? 1 : 0.7}>
                  {path && (
                    <polyline
                      points={path}
                      fill="none"
                      strokeWidth={Math.max(1, 2 * radius)}
                      vectorEffect="non-scaling-stroke"
                      strokeLinecap="round"
                      strokeLinejoin="round"
                      opacity=".18"
                      pointerEvents="none"
                    />
                  )}
                  {i === index && !draft?.fresh && (
                    <>
                      {path && (
                        <polyline
                          points={path}
                          transform={`translate(${source[0] - target[0]} ${source[1] - target[1]})`}
                          fill="none"
                          strokeDasharray="3 3"
                          vectorEffect="non-scaling-stroke"
                          pointerEvents="none"
                        />
                      )}
                      <line
                        x1={target[0]}
                        y1={target[1]}
                        x2={source[0]}
                        y2={source[1]}
                        vectorEffect="non-scaling-stroke"
                        pointerEvents="none"
                      />
                      {pin(i, 'source', source, radius)}
                    </>
                  )}
                  {pin(i, 'target', target, i === index ? radius : 5)}
                </g>
              );
            })}
          {hover && !draft && (
            <g pointerEvents="none" opacity=".8">
              {ring(hover, brush.radius * short)}
            </g>
          )}
        </g>
      );
    },
  };
}
