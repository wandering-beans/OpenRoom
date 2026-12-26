import { useEffect, useImperativeHandle, useMemo, useRef, useState, type CSSProperties, type Ref } from 'react';
import { createRoot } from 'react-dom/client';
import { createPortal, flushSync } from 'react-dom';
import { command, listen, type CatalogRemoval, type ExportFormat, type ExportReport, type FolderSelection, type Unlisten } from '../backend';
import { errorText, revealLabel, t } from '../i18n';
import { rawExtensions, type Photo } from '../models';
import { ExportPreview, type ExportPreviewLoader } from './ExportPreview';

interface ExportActions {
  selectedItems(ids: number[]): Promise<Photo[]>;
  loadPreview: ExportPreviewLoader;
  adjusted(id: number): boolean;
  prepare(): Promise<boolean>;
  error(failure: unknown): void;
  relink(selection: FolderSelection): Promise<void>;
  remove(selection: CatalogRemoval, mode: 'catalog' | 'disk'): Promise<void>;
}
type MenuSelection = FolderSelection | { kind: 'photos'; id: number; ids: number[] };

interface PhotoExportHandle {
  readonly busy: boolean;
  open(ids: number[], trigger: HTMLElement): Promise<void>;
  menu(selection: MenuSelection, x: number, y: number, tile: HTMLElement): void;
}
type Phase = 'idle' | 'choosing' | 'running';
const exportFolderKey = 'openroom.export.folder';

function PhotoExport({ prepare, error, remove, relink, selectedItems, loadPreview, adjusted, ref }: ExportActions & { ref: Ref<PhotoExportHandle> }) {
  const dialog = useRef<HTMLDialogElement>(null);
  const menu = useRef<HTMLDivElement>(null);
  const browse = useRef<HTMLButtonElement>(null);
  const returnFocus = useRef<HTMLElement | null>(null);
  const [selection, setSelection] = useState<MenuSelection>({ kind: 'photos', id: 0, ids: [] });
  const opening = useRef(false);
  const phaseRef = useRef<Phase>('idle');
  const [phase, setPhase] = useState<Phase>('idle');
  const [menuOpen, setMenuOpen] = useState(false);
  const [position, setPosition] = useState({ left: 0, top: 0 });
  const [photos, setPhotos] = useState<Photo[]>([]);
  const [index, setIndex] = useState(0);
  const [longEdge, setLongEdge] = useState('0');
  const [maxKb, setMaxKb] = useState('0');
  const [ratio, setRatio] = useState(0);
  const [quality, setQuality] = useState('100');
  const [naming, setNaming] = useState('{name}-edited');
  const [format, setFormat] = useState<ExportFormat>('jpeg');
  const [border, setBorder] = useState<'none' | 'white' | 'black'>('none');
  const [folder, setFolder] = useState(() => {
    try { return localStorage.getItem(exportFolderKey) || ''; }
    catch { return ''; }
  });
  const [result, setResult] = useState('');
  const [cancelling, setCancelling] = useState(false);
  const batch = useRef(0);

  const raw = format === 'raw';
  const targets = useMemo(() => raw ? photos.filter(p => rawExtensions.has(p.extension.toLowerCase())) : photos, [photos, raw]);
  const current = targets[index];
  const action = targets.length === 1 ? t(raw ? '1枚をコピー' : '1枚を書き出す')
    : t(raw ? '{0}枚をコピー' : '{0}枚を書き出す', targets.length);
  const filename = !current ? '' : raw ? current.name : naming.replace(/\{(name|seq|id)\}/g, (_, token) =>
    token === 'name' ? current.name.replace(/\.[^.]+$/, '') : token === 'seq' ? String(index + 1).padStart(4, '0') : String(current.id))
    + '.' + ({jpeg:'jpg', png:'png', tiff:'tif'} as const)[format];

  function changePhase(value: Phase) {
    phaseRef.current = value;
    setPhase(value);
  }
  function focusPhoto() {
    const target = returnFocus.current?.isConnected ? returnFocus.current : document.getElementById('filmstrip');
    target?.focus({ preventScroll: true });
  }
  function closeMenu(restoreFocus = false) {
    setMenuOpen(false);
    if (restoreFocus) focusPhoto();
  }
  function removeSelection(mode: 'catalog' | 'disk') {
    closeMenu();
    const target = selection.kind === 'photos' ? { kind: selection.kind, ids: selection.ids } : selection;
    void remove(target, mode).catch(error).finally(focusPhoto);
  }
  useImperativeHandle(ref, () => ({
    get busy() { return dialog.current?.open ?? false; },
    open,
    menu(selection, x, y, tile) {
      if (opening.current || dialog.current?.open) return;
      returnFocus.current = tile;
      flushSync(() => { setSelection(selection); setMenuOpen(true); });
      const element = menu.current!;
      flushSync(() => setPosition({
        left: Math.max(0, Math.min(x, window.innerWidth - element.offsetWidth)),
        top: Math.max(0, Math.min(y, window.innerHeight - element.offsetHeight)),
      }));
      element.querySelector<HTMLButtonElement>('button:not([hidden])')?.focus();
    },
  }));

  useEffect(() => {
    const pointerDown = (event: PointerEvent) => {
      if (!menu.current?.contains(event.target as Node)) setMenuOpen(false);
    };
    const keyDown = (event: KeyboardEvent) => {
      // Keyboard context menus can leave focus on the photo on Linux.
      if (menu.current && !menu.current.hidden && (event.key === 'Escape' || event.key === 'Tab')) {
        event.preventDefault(); event.stopPropagation(); closeMenu(true);
      }
    };
    const blur = () => setMenuOpen(false);
    const beforeUnload = (event: BeforeUnloadEvent) => {
      if (phaseRef.current === 'running') { event.preventDefault(); event.returnValue = ''; }
    };
    let disposed = false;
    let unlisten: Unlisten | undefined;
    listen<Pick<ExportReport, 'completed' | 'total'>>('develop-export-progress', ({ payload }) => {
      if (phaseRef.current === 'running') setResult(t('{0}/{1}枚を書き出し中…', payload.completed, payload.total));
    }).then(stop => { if (disposed) stop(); else unlisten = stop; }).catch(error);
    document.addEventListener('pointerdown', pointerDown);
    document.addEventListener('keydown', keyDown, true);
    window.addEventListener('blur', blur);
    window.addEventListener('beforeunload', beforeUnload);
    return () => {
      disposed = true;
      unlisten?.();
      document.removeEventListener('pointerdown', pointerDown);
      document.removeEventListener('keydown', keyDown, true);
      window.removeEventListener('blur', blur);
      window.removeEventListener('beforeunload', beforeUnload);
    };
  }, [error]);

  async function open(ids: number[], trigger = returnFocus.current) {
    if (!ids.length || opening.current || dialog.current?.open) return;
    closeMenu();
    returnFocus.current = trigger;
    opening.current = true;
    try {
      if (!await prepare()) return;
      const items = await selectedItems(ids);
      flushSync(() => { setPhotos(items); setIndex(0); setResult(''); });
      dialog.current?.showModal();
    } catch (failure) { error(failure); }
    finally { opening.current = false; }
  }
  function close() {
    if (phaseRef.current !== 'idle') return;
    dialog.current?.close();
    setPhotos([]);
    focusPhoto();
  }
  async function chooseFolder() {
    if (phaseRef.current !== 'idle') return;
    // Finish WebView focus changes before the native sheet takes focus.
    flushSync(() => changePhase('choosing'));
    try {
      const chosen = await command('choose_export_folder');
      if (chosen) {
        setFolder(chosen);
        setResult('');
        try { localStorage.setItem(exportFolderKey, chosen); }
        catch { /* Export still works when local preferences cannot be saved. */ }
      }
    } catch (failure) { setResult(errorText(failure)); }
    finally { changePhase('idle'); }
  }
  async function cancel() {
    const currentBatch = batch.current;
    setCancelling(true);
    try { await command('cancel_batch_export'); }
    catch (failure) {
      if (currentBatch !== batch.current) return;
      setResult(errorText(failure));
      setCancelling(false);
    }
  }
  async function submit(form: HTMLFormElement) {
    if (phaseRef.current !== 'idle') return;
    if (!targets.length) return;
    if (!folder) {
      setResult(t('書き出し先のフォルダを選択してください。'));
      browse.current?.focus();
      return;
    }
    const values = new FormData(form);
    changePhase('running');
    setResult(t('0/{0}枚を書き出し中…', targets.length));
    try {
      const report = await command('export_develop_batch', { request: {
        ids: targets.map(p => p.id), folder, format, naming: raw ? '{name}' : naming,
        options: {
          quality: format === 'jpeg' ? Number(values.get('quality')) : 92,
          long_edge: Number(values.get('long_edge')),
          max_bytes: Number(values.get('max_kb')) * 1024,
          border: raw || border === 'none' ? null : { color: border, aspect_ratio: Number(values.get('aspect_ratio')) },
        },
      } });
      setResult(t('{0}/{1}枚を書き出しました{2}。\n{3}', report.completed, report.total,
        report.cancelled ? t('（中止）') : '', report.errors.join('\n')));
    } catch (failure) { setResult(errorText(failure)); }
    finally { batch.current++; setCancelling(false); changePhase('idle'); }
  }

  return <>
    <div id="photo-menu" ref={menu} role="menu" aria-label={selection.kind === 'photos' ? t('写真の操作') : t('フォルダの操作')} hidden={!menuOpen} style={position}
      onKeyDown={event => {
        if (!['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(event.key)) return;
        event.preventDefault();
        const buttons = [...event.currentTarget.querySelectorAll<HTMLButtonElement>('button:not([hidden])')];
        const index = buttons.indexOf(document.activeElement as HTMLButtonElement);
        buttons[event.key === 'Home' ? 0 : event.key === 'End' ? buttons.length - 1 : (index + (event.key === 'ArrowUp' ? -1 : 1) + buttons.length) % buttons.length]?.focus();
      }}>
      <button id="photo-export" role="menuitem" hidden={selection.kind !== 'photos'} onClick={() => {
        if (selection.kind === 'photos') void open(selection.ids);
      }}>{t('書き出し…')}</button>
      {selection.kind !== 'photos' && <button id="catalog-relink" role="menuitem" onClick={() => {
        closeMenu();
        void relink(selection).catch(error).finally(focusPhoto);
      }}>{t('見つからないファイルを検索')}</button>}
      <button id="catalog-reveal" role="menuitem" onClick={() => {
        closeMenu(true);
        const request = selection.kind === 'photos' ? command('reveal', { id: selection.id }) : command('reveal_folder', { selection });
        void request.catch(error);
      }}>{revealLabel}</button>
      <div role="separator" />
      <button id="catalog-remove" role="menuitem" onClick={() => removeSelection('catalog')}>{t('カタログから削除')}</button>
      <button id="disk-remove" role="menuitem" onClick={() => removeSelection('disk')}>{t('ディスクから削除')}</button>
    </div>
    <dialog id="export-dialog" ref={dialog} aria-labelledby="export-title"
      onCancel={event => { event.preventDefault(); close(); }}>
      <form id="export-form" onSubmit={event => { event.preventDefault(); void submit(event.currentTarget); }}>
        <div className="export-split">
          <ExportPreview photos={targets} index={index} select={setIndex} load={loadPreview} filename={filename}
            border={border} ratio={ratio} longEdge={Number(longEdge)} raw={raw} adjusted={!!current && adjusted(current.id)} />
          <div className="export-inspector">
            <header><h2 id="export-title">{t('写真の書き出し')}</h2><span id="export-selection">{photos.length === 1 ? t('1枚の写真を選択中') : t('{0}枚の写真を選択中', photos.length)}</span></header>
            <fieldset id="export-settings" disabled={phase !== 'idle'}>
              <section><h3>{t('形式と画質')}</h3>
              <label>{t('ファイル形式')}<select id="export-format" value={format} onChange={event => {
                setFormat(event.target.value as ExportFormat); setIndex(0); setResult('');
              }}>
                <option value="jpeg">JPEG</option><option value="png">PNG 16bit</option><option value="tiff">TIFF 16bit</option>
                <option value="raw">{t('RAW（原本コピー）')}</option>
              </select></label>
              {raw && <p className="panel-note">{t('元のRAWファイルをそのままコピーします。元の場所にも残ります。')}
                {photos.length !== targets.length && ' ' + t('RAW以外の{0}枚は対象外です。', photos.length - targets.length)}</p>}
              <div hidden={raw}><div className="export-quality-row"><label htmlFor="export-quality">{t('JPEG画質')}</label><span className="export-quality-controls">
                <input id="export-quality-slider" type="range" style={{'--range-track': `linear-gradient(to right, #abc9e6 ${quality}%, #515a62 ${quality}%)`} as CSSProperties} aria-label={t('JPEG画質')} min="1" max="100" value={quality || 1} disabled={format !== 'jpeg'} onChange={e => setQuality(e.target.value)} />
                <input id="export-quality" name="quality" type="number" min="1" max="100" value={quality} onChange={e => setQuality(e.target.value)} required disabled={format !== 'jpeg'} />
              </span></div>
              <div className="export-setting-row">
                <label htmlFor="export-limit-mode">{t('容量上限')}</label>
                <div className="export-measure">
                  <select id="export-limit-mode" value={maxKb === '0' ? 'none' : 'limit'} onChange={e => setMaxKb(e.target.value === 'none' ? '0' : '1024')}>
                    <option value="none">{t('制限なし')}</option><option value="limit">{t('上限を指定')}</option>
                  </select>
                  <label className="export-unit" hidden={maxKb === '0'}><input id="export-max-kb" aria-label={t('容量上限（KB）')} name="max_kb" type="number" min="1" max="1048576"
                    value={maxKb} onChange={e => setMaxKb(e.target.value)} required disabled={raw || maxKb === '0'} /> KB</label>
                </div>
              </div>
              <details><summary>{t('容量上限について')}</summary><p>{t('容量上限（1枚あたりのKB、0＝制限なし）')}<br/>{t('1 KB＝1,024バイト。JPEGは指定画質を上限に、容量に合わせて画質を下げます。PNG・TIFFは画質を保持します。上限に収まらない写真は保存せず、結果に表示します。')}</p></details>
              </div></section>
              <section hidden={raw}><h3>{t('サイズと余白')}</h3>
              <div className="export-setting-row">
                <label htmlFor="export-size-mode">{t('画像サイズ')}</label>
                <div className="export-measure">
                  <select id="export-size-mode" value={longEdge === '0' ? 'original' : 'long'} onChange={e => setLongEdge(e.target.value === 'original' ? '0' : '1200')}>
                    <option value="original">{t('元のサイズ')}</option><option value="long">{t('長辺を指定')}</option>
                  </select>
                  <label className="export-unit" hidden={longEdge === '0'}><input id="export-long-edge" aria-label={t('長辺（px）')} name="long_edge" type="number" min="1" max="65535"
                    value={longEdge} onChange={e => setLongEdge(e.target.value)} required disabled={raw || longEdge === '0'} /> px</label>
                </div>
              </div>
              <div className="export-mat-row"><label>{t('余白の枠')}<select id="export-border" value={border} onChange={event => setBorder(event.target.value as typeof border)}>
                <option value="none">{t('枠なし')}</option><option value="white">{t('白枠')}</option><option value="black">{t('黒枠')}</option>
              </select></label>
              <label hidden={border === 'none'}>{t('枠を含む比率')}<select id="export-border-ratio" name="aspect_ratio" value={ratio} onChange={e => setRatio(Number(e.target.value))} disabled={raw || border === 'none'}>
                <option value="0">{t('写真と同じ比率')}</option>
                <option value="1">1:1</option>
                <option value={3 / 2}>3:2</option><option value={2 / 3}>2:3</option>
                <option value={4 / 3}>4:3</option><option value={3 / 4}>3:4</option>
                <option value={5 / 4}>5:4</option><option value={4 / 5}>4:5</option>
                <option value={16 / 9}>16:9</option><option value={9 / 16}>9:16</option>
              </select></label>
              </div><details hidden={border === 'none'}><summary>{t('余白について')}</summary><p>{t('写真を切り抜かず中央に配置し、四辺に短辺の約4％以上の余白を加えます。長辺の指定は枠を含むサイズに適用します。0の場合は写真を縮小せず、枠の分だけ画像が大きくなります。')}</p></details></section>
              <section><h3>{t(raw ? '書き出し先フォルダ' : '保存先とファイル名')}</h3><div className="export-folder-row"><label aria-label={t('書き出し先フォルダ')}><input aria-label={t('書き出し先フォルダ')} id="export-folder" placeholder={t('保存先を選んでください')} value={folder} title={folder} readOnly /></label>
              <button id="export-browse" type="button" ref={browse} onClick={chooseFolder} disabled={phase !== 'idle'}>
                <svg className="ui-icon" viewBox="0 0 24 24" aria-hidden="true"><path d="M3 6h7l2 2h9v11H3z" /></svg>
                {t(folder ? '変更…' : '保存先を選ぶ…')}
              </button></div>
              {raw && <p className="panel-note">{t('同名のファイルがある場合は、コピーの末尾に番号を付けます。')}</p>}
              <label hidden={raw}>{t('命名規則')}<input id="export-naming" name="naming" disabled={raw} value={naming} onChange={e => setNaming(e.target.value)} maxLength={200} required /></label>
              <details hidden={raw}><summary>{t('命名規則（拡張子は自動で追加）')}</summary><p>{t('{name}＝元の名前、{seq}＝4桁の連番、{id}＝写真ID。同名ファイルがある場合は末尾に番号を付けます。')}</p></details></section>
            </fieldset>
          </div>
        </div>
        <p id="export-result" role="status" aria-live="polite">{cancelling ? t('書き出しを中止しています…') : result}</p>
        <div className="export-actions">
          {!folder && targets.length > 0 && <span id="export-hint">{t('保存先を指定すると書き出せます')}</span>}
          <button id="export-close" type="button" disabled={phase !== 'idle'} onClick={close}>{t('閉じる')}</button>
          <button id="export-cancel" type="button" hidden={phase !== 'running'} disabled={cancelling} onClick={cancel}>{t('書き出しを中止')}</button>
          <button id="export-start" type="submit" disabled={phase !== 'idle' || !targets.length || !folder}>{action}</button>
        </div>
      </form>
    </dialog>
  </>;
}

export function createPhotoExport(actions: ExportActions): PhotoExportHandle {
  const container = document.getElementById('photo-export-root');
  if (!container) throw new Error('Missing export root');
  const handle = { current: null as PhotoExportHandle | null };
  // Keep modal dialogs outside layout wrappers, as in the original native WebView page.
  flushSync(() => createRoot(container).render(createPortal(<PhotoExport {...actions} ref={handle} />, document.body)));
  return {
    get busy() { return handle.current!.busy; },
    open: (...args) => handle.current!.open(...args),
    menu: (...args) => handle.current!.menu(...args),
  };
}
