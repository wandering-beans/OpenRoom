import { useEffect, useLayoutEffect, useRef, useState, type RefObject } from 'react';
import { convertFileSrc, type DenoisePreview, type Invoke } from '../backend';
import { t, errorText } from '../i18n';
import type { Photo, Settings } from '../models';
import { createView } from './view';

interface Result { images: HTMLImageElement[]; metrics: DenoisePreview['metrics']; started: number }

function ComparePixels({ result, position }: { result: Result; position: RefObject<[number, number] | null> }) {
  const viewer = useRef<HTMLDivElement>(null);
  const pixels = useRef<HTMLDivElement>(null);
  const [after, setAfter] = useState(true);
  const [elapsed, setElapsed] = useState<number>();
  const [ratio, setRatio] = useState(window.devicePixelRatio);
  useEffect(() => {
    const resize = () => setRatio(window.devicePixelRatio);
    window.addEventListener('resize', resize);
    return () => window.removeEventListener('resize', resize);
  }, []);
  useLayoutEffect(() => {
    for (const [index, image] of result.images.entries()) {
      image.draggable = false;
      image.hidden = index !== Number(after);
      image.alt = t(index ? 'AIノイズ除去後' : '処理前（現在の現像設定）');
      image.style.width = (image.naturalWidth / ratio) + 'px';
      image.style.height = (image.naturalHeight / ratio) + 'px';
    }
  }, [after, ratio, result]);
  useLayoutEffect(() => {
    pixels.current!.replaceChildren(...result.images);
    const box = viewer.current!;
    const [left, top] = position.current ?? [(box.scrollWidth - box.clientWidth) / 2, (box.scrollHeight - box.clientHeight) / 2];
    box.scrollTo(left, top);
    // The two decoded images are in the DOM and have had a paint opportunity.
    let frame = requestAnimationFrame(() => {
      frame = requestAnimationFrame(() => setElapsed((performance.now() - result.started) / 1000));
    });
    return () => cancelAnimationFrame(frame);
  }, [result, position]);
  const images = result.images;
  const metric = result.metrics;
  const mib = (value: number) => (value / 1048576).toFixed(0);
  return <>
    <div className="denoise-switch" role="group" aria-label={t('等倍比較')}>
      <button aria-pressed={!after} onClick={() => setAfter(false)}>{t('処理前（現在の現像設定）')}</button>
      <button aria-pressed={after} onClick={() => setAfter(true)}>{t('AIノイズ除去後')}</button>
      <span>100%</span>
    </div>
    <div className="denoise-viewport" ref={viewer} onScroll={event => {
      position.current = [event.currentTarget.scrollLeft, event.currentTarget.scrollTop];
    }} tabIndex={0} aria-label={t('等倍比較')}>
      <div className="denoise-pixels" ref={pixels} style={{width: Math.min(...images.map(i => i.naturalWidth)) / ratio,
        height: Math.min(...images.map(i => i.naturalHeight)) / ratio}} />
    </div>
    <div className="denoise-metrics" role="status">
      {elapsed !== undefined && <span>{t('等倍表示まで {0} 秒', elapsed.toFixed(1))}</span>}
      {metric.peak_rss_bytes !== null && <span>{t('ワーカーのピークメモリ {0} MiB', mib(metric.peak_rss_bytes))}</span>}
      {metric.swap_delta_bytes !== null && <span>{t('システムのスワップ増減 {0} MiB', mib(metric.swap_delta_bytes))}</span>}
    </div>
  </>;
}

function Denoise({ invoke, photo, settings, dialog, close }: {
  invoke: Invoke; photo: Photo; settings: Settings; dialog: HTMLDialogElement; close(id: number | null): void;
}) {
  const [provider, setProvider] = useState<'coreml' | 'cpu'>('coreml');
  const [strength, setStrength] = useState(100);
  const [phase, setPhase] = useState<'idle' | 'running' | 'saving'>('idle');
  const [result, setResult] = useState<Result | null>(null);
  const [message, setMessage] = useState('');
  const active = useRef<string | null>(null);
  const position = useRef<[number, number] | null>(null);
  function discard() {
    const token = active.current;
    active.current = null;
    if (token) void invoke('discard_ai_denoise', {token}).catch(console.error);
  }
  useEffect(() => discard, []);
  useEffect(() => {
    const cancel = (event: Event) => { if (phase === 'saving') event.preventDefault(); };
    dialog.addEventListener('cancel', cancel);
    return () => dialog.removeEventListener('cancel', cancel);
  }, [dialog, phase]);
  async function run() {
    discard();
    const token = crypto.randomUUID();
    active.current = token;
    const started = performance.now();
    setPhase('running'); setResult(null); setMessage('');
    try {
      const preview = await invoke('preview_ai_denoise', {id: photo.id, token, settings, provider, strength});
      if (token !== active.current) return;
      const images = await Promise.all([preview.before, preview.after].map(async path => {
        const image = new Image();
        image.src = convertFileSrc(path);
        await image.decode();
        return image;
      }));
      if (token === active.current) setResult({images, metrics: preview.metrics, started});
    } catch (error) {
      if (token === active.current) setMessage(errorText(error));
    } finally {
      if (token === active.current) setPhase('idle');
    }
  }
  async function accept() {
    if (!result || !active.current || phase !== 'idle') return;
    setPhase('saving'); setMessage('');
    try {
      const id = await invoke('accept_ai_denoise', {id: photo.id, token: active.current});
      active.current = null;
      close(id);
    } catch (error) { setMessage(errorText(error)); setPhase('idle'); }
  }
  return <>
    <h2 id="denoise-title">{t('AIノイズ除去')}</h2><p>{photo.name}</p>
    <label>{t('推論に使う処理系')} <select value={provider} disabled={phase !== 'idle'} onChange={event => {
      setProvider(event.target.value === 'cpu' ? 'cpu' : 'coreml'); discard(); setResult(null); setMessage('');
    }}><option value="coreml">Core ML</option><option value="cpu">CPU</option></select></label>
    <label className="denoise-strength">
      {t('ノイズ除去の強さ')}
      <input type="range" min="0" max="100" step="1" value={strength} disabled={phase !== 'idle'}
        aria-valuetext={strength + '%'} onChange={event => {
          setStrength(event.currentTarget.valueAsNumber); discard(); setResult(null); setMessage('');
        }} />
      <span aria-hidden="true">{strength}%</span>
    </label>
    {phase === 'running' && <p role="status"><progress /> {t('原寸の比較画像を生成中…')}</p>}
    {result && <ComparePixels result={result} position={position} />}
    {message && <p role="alert">{message}</p>}
    <p className="panel-note">{t('採用すると、元のRAWと同じフォルダーに別のDNGを保存します。')}</p>
    <div className="denoise-actions">
      <button disabled={phase === 'saving'} onClick={() => close(null)}>{t('キャンセル')}</button>
      <button disabled={phase !== 'idle'} onClick={run}>{t('実行')}</button>
      <button disabled={!result || phase !== 'idle'} onClick={accept}>{t('採用して保存')}</button>
    </div>
  </>;
}

export function createAiDenoise(invoke: Invoke) {
  const dialog = document.createElement('dialog');
  dialog.id = 'ai-denoise-dialog';
  dialog.setAttribute('aria-labelledby', 'denoise-title');
  document.body.append(dialog);
  const view = createView(dialog);
  return (photo: Photo, settings: Settings) => new Promise<number | null>(resolve => {
    let accepted: number | null = null;
    dialog.addEventListener('close', () => { view.render(null); resolve(accepted); }, {once: true});
    view.render(<Denoise invoke={invoke} photo={photo} settings={settings} dialog={dialog}
      close={id => { accepted = id; dialog.close(); }} />);
    dialog.showModal();
  });
}
