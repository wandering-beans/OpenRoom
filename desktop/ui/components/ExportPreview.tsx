import { useEffect, useState } from 'react';
import { convertFileSrc } from '../backend';
import { t } from '../i18n';
import type { Photo, Preview } from '../models';

export type ExportPreviewLoader = (photo: Photo, large: boolean, edited: boolean) => Promise<Preview & { blob?: Blob }>;
type Props = {
  photos: Photo[]; index: number; select(index: number): void; load: ExportPreviewLoader;
  filename: string; border: 'none' | 'white' | 'black'; ratio: number; longEdge: number;
  raw: boolean; adjusted: boolean;
};

function usePreview(photo: Photo | undefined, large: boolean, load: ExportPreviewLoader, edited = false) {
  const [result, setResult] = useState<{ photo: Photo; edited: boolean; frame?: Preview; onError?: () => void }>();
  useEffect(() => {
    setResult(undefined);
    if (!photo) return;
    let active = true;
    let url: string | undefined;
    const onError = () => { if (active) setResult({photo, edited}); };
    load(photo, large, edited).then(frame => {
      if (!active) return;
      if (frame.blob) url = URL.createObjectURL(frame.blob);
      setResult({photo, edited, onError, frame: url ? {...frame, inline_image: url} : frame});
    }).catch(onError);
    return () => {
      active = false;
      if (url) URL.revokeObjectURL(url);
    };
  }, [photo, large, load, edited]);
  return result && result.photo === photo && result.edited === edited ? result : undefined;
}

function Thumb({photo, selected, select, load}: {
  photo: Photo; selected: boolean; select(): void; load: ExportPreviewLoader;
}) {
  const result = usePreview(photo, false, load);
  const frame = result?.frame;
  return <button type="button" aria-label={photo.name} title={photo.name} aria-pressed={selected} onClick={select}>
    {frame ? <img src={frame.inline_image || convertFileSrc(frame.path)} alt="" onError={result.onError} /> : '▧'}
  </button>;
}

export function ExportPreview({photos, index, select, load, filename, border, ratio, longEdge, raw, adjusted}: Props) {
  const photo = photos[index];
  const result = usePreview(photo, true, load, adjusted && !raw);
  const frame = result?.frame;
  const start = Math.max(0, Math.min(index - 2, photos.length - 5));
  const framed = !raw && border !== 'none';
  // The library stores original dimensions and the aspect ratio of the rendered edit separately.
  const renderWidth = frame?.render_width || 1;
  const renderHeight = frame?.render_height || 1;
  const rotated = frame && (frame.width > frame.height) !== (renderWidth > renderHeight);
  const originalWidth = frame && (rotated ? frame.height : frame.width);
  const originalHeight = frame && (rotated ? frame.width : frame.height);
  const knownSize = !adjusted && originalWidth && originalHeight &&
    Math.abs(originalWidth / originalHeight * renderHeight - renderWidth) <= 2;
  const width = knownSize ? originalWidth : renderWidth;
  const height = knownSize ? originalHeight : renderHeight;
  const margin = framed ? Math.ceil(Math.min(width, height) * .04) : 0;
  const outputRatio = ratio || width / height;
  const canvasWidth = framed ? Math.ceil(Math.max(width + 2 * margin, (height + 2 * margin) * outputRatio)) : width;
  const canvasHeight = framed ? Math.ceil(canvasWidth / outputRatio) : height;
  const scale = longEdge > 0 ? Math.min(1, longEdge / Math.max(canvasWidth, canvasHeight)) : 1;
  const dimensions = knownSize ? `${Math.round(canvasWidth * scale)} × ${Math.round(canvasHeight * scale)} px` :
    (longEdge ? t('長辺の上限 {0} px', longEdge) : t('元のサイズ'));
  return <aside className="export-proof">
    <header><strong>{t(raw ? 'カタログのプレビュー' : 'プレビュー')}</strong>
      {photos.length > 0 && <nav><button type="button" aria-label={t('前の写真')} disabled={!index} onClick={() => select(index - 1)}>‹</button>
        {index + 1} / {photos.length}
        <button type="button" aria-label={t('次の写真')} disabled={index + 1 >= photos.length} onClick={() => select(index + 1)}>›</button></nav>}
    </header>
    <div className="export-proof-area"><div className="export-proof-stage">
      {frame && canvasHeight > 0 ?
        <div className="export-paper" style={{aspectRatio: canvasWidth / canvasHeight,
          width: `min(100cqw, ${100 * canvasWidth / canvasHeight}cqh)`, background: framed ? border : 'transparent'}}>
          <img alt={photo.name} src={frame.inline_image || convertFileSrc(frame.path)} onError={result.onError}
            style={{width: `${100 * width / canvasWidth}%`, height: `${100 * height / canvasHeight}%`}} />
        </div> : <span>{photo ? t(result ? 'プレビューを表示できません' : 'プレビューを読み込み中…') : t('RAWファイルが選択されていません。')}</span>}
    </div><div className="export-caption"><span title={filename}>{filename}</span>{frame && !raw && <span>{dimensions}</span>}</div></div>
    <div className="export-film">{photos.slice(start, start + 5).map((p, i) =>
      <Thumb key={p.id} photo={p} load={load} selected={start+i === index} select={() => select(start+i)} />)}</div>
  </aside>;
}
