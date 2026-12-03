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

function sampleNear(target: Point, rx: number, ry: number): Point {
  const candidates: Point[] = [];
  for (let i = 0; i < 12; i++) {
    const a = (i * Math.PI) / 6;
    const x = target[0] + 2.4 * rx * Math.cos(a),
      y = target[1] + 2.4 * ry * Math.sin(a);
    if (x >= rx && x <= 1 - rx && y >= ry && y <= 1 - ry) candidates.push([x, y]);
  }
  if (!candidates.length) return [target[0] < 0.5 ? 1 - rx : rx, target[1] < 0.5 ? 1 - ry : ry];
  // Compare the perimeter on a small preview. The blemish in the center should not influence the choice.
  const image = $('full-image');
  if (!image.naturalWidth) return candidates[0];
  const canvas = document.createElement('canvas');
  const scale = 256 / Math.max(image.naturalWidth, image.naturalHeight);
  canvas.width = Math.max(1, Math.round(image.naturalWidth * scale));
  canvas.height = Math.max(1, Math.round(image.naturalHeight * scale));
  const ctx = canvas.getContext('2d', { willReadFrequently: true });
  if (!ctx) return candidates[0];
  let data: Uint8ClampedArray;
  try {
    ctx.drawImage(image, 0, 0, canvas.width, canvas.height);
    data = ctx.getImageData(0, 0, canvas.width, canvas.height).data;
  } catch {
    return candidates[0];
  }
  function index(x: number, y: number) {
    const col = Math.max(0, Math.min(canvas.width - 1, Math.floor(x * canvas.width)));
    const row = Math.max(0, Math.min(canvas.height - 1, Math.floor(y * canvas.height)));
    return 4 * (row * canvas.width + col);
  }
  let best = candidates[0],
    min = Infinity;
  for (const candidate of candidates) {
    let score = 0;
    for (let i = 0; i < 16; i++) {
      const x = rx * Math.cos((i * Math.PI) / 8),
        y = ry * Math.sin((i * Math.PI) / 8);
      const a = index(target[0] + x, target[1] + y),
        b = index(candidate[0] + x, candidate[1] + y);
      for (let c = 0; c < 3; c++) score += (data[a + c] - data[b + c]) ** 2;
    }
    if (score < min) {
      min = score;
      best = candidate;
    }
  }
  return best;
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
        <div className="repair-modes" role="group" aria-label={t('モード')}>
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
          {t('消したい箇所をクリックするか、ドラッグでなぞります。参照元は円をドラッグして変更できます。')}
        </p>
        <div className="develop-actions">
          <button disabled={!selected} onClick={remove}>
            {t('修復箇所を削除')}
          </button>
          <button onClick={close}>{t('閉じる')}</button>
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
    begin(point: Point, element: Element, rect: DOMRect) {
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
      const radius = brush.radius * Math.min(rect.width, rect.height);
      const spot: RepairSpot = fresh
        ? {
            ...brush,
            target: orient(point, s, true),
            source: orient(sampleNear(point, radius / rect.width, radius / rect.height), s, true),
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
                  {i === index && (
                    <>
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
