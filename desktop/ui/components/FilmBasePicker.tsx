import { useEffect, useRef, useState } from 'react';
import { PreviewSource, type Invoke } from '../backend';
import { context2d } from '../dom';
import { errorText, t } from '../i18n';
import type { Point, Settings } from '../models';

// Average a small patch at native preview resolution, ignoring transparent and clipped pixels.
export function sampleBase(image: HTMLImageElement, [x, y]: Point): Settings['film_base'] {
  const cx = Math.min(image.naturalWidth - 1, Math.floor(x * image.naturalWidth));
  const cy = Math.min(image.naturalHeight - 1, Math.floor(y * image.naturalHeight));
  const left = Math.max(0, cx - 2), top = Math.max(0, cy - 2);
  const canvas = document.createElement('canvas');
  canvas.width = Math.min(image.naturalWidth, cx + 3) - left;
  canvas.height = Math.min(image.naturalHeight, cy + 3) - top;
  const ctx = context2d(canvas);
  ctx.drawImage(image, -left, -top);
  const pixels = ctx.getImageData(0, 0, canvas.width, canvas.height).data;
  const sum = [0, 0, 0];
  let count = 0;
  for (let i = 0; i < pixels.length; i += 4) {
    const rgb = pixels.subarray(i, i + 3);
    if (pixels[i + 3] !== 255 || rgb.some(v => v <= 1 || v >= 254)) continue;
    for (let c = 0; c < 3; c++) sum[c] += rgb[c];
    count++;
  }
  if (count * 2 < canvas.width * canvas.height) return null;
  return [Math.round(sum[0] / count), Math.round(sum[1] / count), Math.round(sum[2] / count)];
}

export function FilmBasePicker({id, defaults, invoke, calibrated, apply, close}: {
  id: number; defaults: Settings; invoke: Invoke; calibrated: boolean;
  apply(base: Settings['film_base']): void; close(): void;
}) {
  const dialog = useRef<HTMLDialogElement>(null), image = useRef<HTMLImageElement>(null);
  const [url, setUrl] = useState('');
  const [message, setMessage] = useState(t('読み込み中…'));
  const [point, setPoint] = useState<Point>([.5, .5]);
  useEffect(() => {
    dialog.current!.showModal();
    const source = new PreviewSource();
    let active = true;
    // A unit base shows the same scan values the renderer will normalize, without crop or inversion.
    invoke('recipe_thumbnail', {id, bound:1600, settings:{...defaults, film_base:[255,255,255]}})
      .then(frame => { if (active) setUrl(source.get(frame)); })
      .catch(failure => { if (active) setMessage(errorText(failure)); });
    return () => { active = false; source.clear(); };
  }, [id, defaults, invoke]);
  function pick(p: Point) {
    if (!image.current?.naturalWidth) return;
    try {
      const base = sampleBase(image.current, p);
      if (base) apply(base);
      else setMessage(t('色を測れません。白飛びや黒つぶれのないフィルムの余白を選んでください。'));
    } catch (failure) { setMessage(errorText(failure)); }
  }
  return <dialog className="film-base-dialog" ref={dialog} onClose={close} aria-labelledby="film-base-title">
    <h2 id="film-base-title">{t('ネガの下地補正')}</h2>
    <p role="status">{message}</p>
    {url && <button className="film-base-image" aria-label={t('フィルムの余白を選択')}
      onKeyDown={e => {
        const offsets: Record<string, Point> = {ArrowLeft:[-1,0], ArrowRight:[1,0], ArrowUp:[0,-1], ArrowDown:[0,1]};
        const offset = offsets[e.key];
        if (!offset || !image.current?.naturalWidth) return;
        e.preventDefault();
        const step = e.shiftKey ? 10 : 1;
        setPoint(([x,y]) => [Math.max(0, Math.min(1, x + offset[0]*step/image.current!.naturalWidth)),
          Math.max(0, Math.min(1, y + offset[1]*step/image.current!.naturalHeight))]);
      }}
      onClick={e => {
        const rect = e.currentTarget.getBoundingClientRect();
        pick(e.detail ? [(e.clientX-rect.left)/rect.width, (e.clientY-rect.top)/rect.height] : point);
      }}>
      <img ref={image} src={url} alt="" crossOrigin="anonymous" draggable={false}
        onLoad={() => setMessage(t('コマの間など、何も写っていないフィルムの余白を選んでください。'))}
        onError={() => setMessage(t('画像を読み込めませんでした。'))} />
      <span aria-hidden="true" style={{left:point[0]*100+'%', top:point[1]*100+'%'}}>＋</span>
    </button>}
    <div className="recipe-actions">
      {calibrated && <button onClick={() => apply(null)}>{t('下地補正を解除')}</button>}
      <button onClick={close}>{t('キャンセル')}</button>
    </div>
  </dialog>;
}
