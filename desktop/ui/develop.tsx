import { rotatePhotoSettings, flipPhotoSettings, anchorMasks, maskSpace } from './mask-space';
import type { EdgeRequest } from './viewport-edges';
import { covers } from './viewport';
import { createAiDenoise } from "./components/AiDenoise";
import { flushSync } from 'react-dom';
import { createView } from './components/view';
import { AdjustmentSlider, type SliderHandle } from './components/AdjustmentSlider';
import { ColorGrading } from './components/ColorGrading';
import type { ReactNode } from 'react';
import type { Invoke } from './backend';
import { filmLooks, isMonochromeFilm, rawExtensions } from './models';
import type { Recipe, Settings, SettingsPatch, SettingKey, NumericSetting, Photo, PhotoMetadata, DevelopedPreview, PreviewRegion, RawInfo, HistoryRow, ErrorHandler } from './models';
type SliderPath = [NumericSetting] | ['local', string] | ['curves' | 'mixer' | 'grading', number, number] | ['crop', number];
import { element as $ } from './dom';
import { t, language, metadataValue } from './i18n';
import { createToneCurve } from "./tone-curve";
import { createDevelopTools } from "./develop-tools";
import { createCopySettings } from './components/CopySettings';
// Rust owns image processing; this controller only edits recipes and displays results.

// Preserve Lensfun's full lookup key in recipes, even when its model repeats the maker.
const lensLabel = (name: string) => name.replace(/^(\S+) \1 /i, '$1 ');
const clone = <T,>(value: T): T => structuredClone(value);
const equal = (a: unknown, b: unknown) => a === b || JSON.stringify(a) === JSON.stringify(b);
const fields: Record<string, [NumericSetting, string, number, number, number?][]> = {
  film: [['film_grain', t('粒子（%）'), 0, 100]],
  basic: [
    ['raw_temperature', t("色温度（K）"), 2000, 60000], ['raw_tint', t("色かぶり補正"), -150, 150],
    ['exposure', t("露光量"), -5, 5, .05], ['contrast', t("コントラスト"), -100, 100],
    ['highlights', t("ハイライト"), -100, 100], ['shadows', t("シャドウ"), -100, 100],
    ['whites', t("白レベル"), -100, 100], ['blacks', t("黒レベル"), -100, 100],
    ['texture', t("テクスチャ"), -100, 100], ['clarity', t("明瞭度"), -100, 100],
    ['dehaze', t("かすみの除去"), -100, 100], ['vibrance', t("自然な彩度"), -100, 100], ['saturation', t("彩度"), -100, 300],
  ],
  detail: [
    ['sharpen', t("シャープ量"), 0, 150], ['sharpen_radius', t("半径"), .5, 3, .1], ['sharpen_detail', t("ディテール"), 0, 100],
    ['sharpen_masking', t("エッジ保護"), 0, 100], ['noise_luma', t("輝度ノイズ低減"), 0, 100], ['noise_color', t("カラーノイズ低減"), 0, 100],
  ],
  lens: [
    ['ca_red', t('赤の色ずれ'), -100, 100], ['ca_blue', t('青の色ずれ'), -100, 100],
    ['distortion', t('手動の歪曲補正'), -100, 100],
  ],
  fringe: [
    ['defringe_radius', t('フリンジの半径'), .5, 5, .1], ['defringe_threshold', t('しきい値'), 0, 100],
  ],
  geometry: [
    ['angle', t("角度"), -45, 45, .01], ['perspective_v', t("垂直方向"), -100, 100], ['perspective_h', t("水平方向"), -100, 100],
    ['scale', t("拡大・縮小"), 50, 200], ['aspect',t("縦横比の変形"),-100,100], ['offset_x',t("水平移動"),-100,100], ['offset_y',t("垂直移動"),-100,100],
  ],
  effects: [
    ['vignette', t("周辺光量"), -100, 100], ['vignette_midpoint', t("中心点"), 0, 100], ['vignette_feather', t("ぼかし"), 0, 100],
    ['grain', t("粒子の適用量"), 0, 100], ['grain_size', t("粒子サイズ"), 0, 100], ['grain_roughness', t("粒子の粗さ"), 0, 100],
  ],
};
export function createDevelop({
  invoke, show, viewport, zoomTarget, showRegion, extendRegion, checkCoverage, clearRegion, restoreRegion, placeholder, showStored, selectedKey, compare, saved, synced, error, selectedIds, photoInfo, fitPreviewBound, addedPhoto,
}: {
  invoke: Invoke;
  show(result: DevelopedPreview, interactive: boolean, current: () => boolean, recipe: Settings, mode: 'replace' | 'overview' | 'upgrade'): Promise<boolean>;
  viewport(visibleOnly?: boolean): PreviewRegion | undefined;
  zoomTarget(idle: boolean): PreviewRegion | undefined;
  showRegion(result: DevelopedPreview, current: () => boolean, mode: 'warm' | 'pan' | 'draft' | 'sharp', request?: EdgeRequest): Promise<boolean>;
  extendRegion(): boolean | Promise<boolean>;
  checkCoverage(): void;
  clearRegion(): void;
  restoreRegion(): boolean;
  placeholder(item: Photo | null, current: () => boolean): void;
  showStored(item: Photo, revision: number, current: () => boolean): Promise<void>;
  selectedKey(): string | null;
  compare(result: DevelopedPreview | null, mode?: string): void;
  saved(id: number, refreshPreview: boolean, recipe: Pick<Recipe, 'settings' | 'defaults'>): void;
  synced(ids: number[], adjusted: number[]): void;
  addedPhoto(id: number): Promise<void>;
  error: ErrorHandler;
  selectedIds(): number[];
  photoInfo(item: Photo): Promise<PhotoMetadata>;
  fitPreviewBound(size?: {width: number; height: number}, renderedBound?: number, estimate?: boolean): number;
}) {
  let active = false, item: Photo | null = null, settings: Settings | null = null, defaults: Settings | null = null, baseline: Settings | null = null, revision = 0;
  let conflict: Recipe | null = null;
  let loading = false, saving = false, exporting = false, before = false;
  let bound: 0 | 1600 | 'fit' = 1600;
  type Flight = { bound: number; viewport?: PreviewRegion };
  let epoch = 0, renderToken = 0, running: false | Flight = false, pending = false;
  let gestureTimer: ReturnType<typeof setTimeout> | undefined, saveTimer: ReturnType<typeof setTimeout> | undefined, saveTask: Promise<boolean> | null = null, saveFailed = false, leaving = false;
  let pendingSync: (() => Promise<void>) | undefined;
  let undo: Settings[] = [], redo: Settings[] = [], clipboard: SettingsPatch | null = null, gesture: Settings | null = null, gestureOwner: HTMLElement | null = null;
  let gestureFields: SettingKey[] | undefined;
  let interacting = false, refiningGesture = false;
  let refineTimer: ReturnType<typeof setTimeout> | undefined;
  let interactivePrepared = false, showingDraft = false;
  let warming: {region: PreviewRegion; recipe: Settings; result: Promise<DevelopedPreview | null>} | undefined;
  let requestWhole = false;
  let lastDraft: {recipe: Settings; result: Promise<DevelopedPreview>} | null = null;
  let overviewRecipe: Settings | null = null, tiled = false;
  let fitFrame: {width: number; height: number; bound: number; original: boolean} | null = null;
  let pendingStep: {label: string} | null = null, historyRows: HistoryRow[] = [], historyToken = 0;
  const chooseCopySettings = createCopySettings();
  const chooseDenoise = createAiDenoise(invoke);
  const controls = new Map<string, SliderHandle>();
  const controlRef = (key: string) => (handle: SliderHandle | null) => {
    if (handle) controls.set(key, handle); else controls.delete(key);
  };
  const historyView = createView($('develop-history-list'));
  let historyNeedsRefresh = false;
  let rawInfo: RawInfo | null = null, rasterTemperature: number | null = null, whiteBalanceReady = false;
  let grayMode: 'off' | 'pick' | 'measure' = 'off';
  let grayRequest = 0;
  function setGrayMode(mode: typeof grayMode, finished = false) {
    if (grayMode === mode) return;
    if (grayMode === 'measure' && !finished) void invoke('cancel_develop_preview', {referenceOnly:true}).catch(error);
    grayMode = mode;
    ++grayRequest;
    $('gray-picker').setAttribute('aria-pressed', String(mode !== 'off'));
    $('image-area').classList.toggle('gray-picking', mode === 'pick');
    $('gray-hint').hidden = mode === 'off';
    $('gray-hint').textContent = mode === 'measure' ? t('グレーポイントを測定中…') : t('写真のグレーの部分をクリックしてください。Escで解除できます。');
  }
  async function sampleGray(point: [number, number]) {
    if (grayMode !== 'pick' || !item || !settings || !active || leaving || exporting || loading) return;
    if (before || tools.comparison() || !tools.matchesDisplayedGeometry(settings)) {
      $('gray-hint').textContent = t('現在の現像プレビューが表示されてから指定してください。');
      return;
    }
    setGrayMode('measure');
    const request = grayRequest;
    const measured = clone(settings);
    try {
      const [kelvin, tint] = await invoke('gray_point_balance', {id:item.id, settings:measured, point});
      if (request !== grayRequest) return;
      setGrayMode('off', true);
      if (before || leaving || exporting || tools.comparison() || !equal(settings, measured)) return;
      edit(() => { put(['raw_temperature'], kelvin); put(['raw_tint'], tint); }, t('グレーポイントでホワイトバランスを設定'));
    } catch (failure) {
      if (request !== grayRequest) return;
      setGrayMode('pick', true);
      error(failure);
    }
  }
  let lensProfiles: [string, number][] = [];
  let autoCaSupported = false;
  function setLensProfiles(profiles: [string, number][]) {
    if (equal(profiles, lensProfiles)) return;
    lensProfiles = profiles;
    $('develop-lens-model').replaceChildren(new Option(t('自動'), ''), ...profiles.map(([name]) => new Option(lensLabel(name), name)));
  }
  const tools = createDevelopTools({ invoke, error, edit, refresh:schedule, save, status, synced, selectedIds,
    selectionChanged() {
      setGrayMode('off');
      if (before) { before = false; schedule(); }
      finishGesture(); sync();
    },
    get:()=>({settings,defaults}),
    rendering: () => Boolean(running || pending || loading || interacting),
    finishGesture() { if (gestureOwner === null) finishGesture(); },
    interact(change) {
      if (!settings || loading || leaving || exporting) return;
      beginGesture(); change(settings); changed();
    },
    busy(value){if(value!==undefined){exporting=value;buttons();}return exporting||leaving;},
  });
  function prepareGesture(owner: HTMLElement | null, keys?: SettingKey[]) {
    if (gesture && gestureOwner !== owner) finishGesture();
    gestureOwner = owner;
    if (!gesture && settings) { gesture = clone(settings); gestureFields = keys; }
  }
  function beginGesture(owner: HTMLElement | null = null, keys?: SettingKey[]) {
    if (!settings || loading || leaving || exporting) return;
    prepareGesture(owner, keys);
    if (interacting) return;
    interacting = true;
    // Keep sharp pixels on screen until the first slider response replaces them.
    ++renderToken;
    clearTimeout(saveTimer);
    if (running && running.bound !== 384) {
      invoke('cancel_develop_preview', {gesture:true}).catch(error);
      running = false;
    }
  }
  const toneCurve = createToneCurve({
    get: () => settings,
    change(fn) {
      if (!settings || loading || leaving || exporting) return;
      beginGesture(null, ['point_curves']);
      fn(settings);
      changed([]); // The curve draws its own handles. No slider values changed.
    },
    end: finishGesture, edit, blocked: () => !settings || loading || leaving || exporting,
  });
  function wbField(key: 'raw_temperature'): 'raw_temperature' | 'raster_temperature';
  function wbField(key: 'raw_tint'): 'raw_tint' | 'raster_tint';
  function wbField(key: 'raw_temperature' | 'raw_tint') {
    return rawInfo ? key : key === 'raw_temperature' ? 'raster_temperature' : 'raster_tint';
  }
  function numericValue(recipe: Settings, path: Exclude<SliderPath, ['local', string]>): number {
    if (path.length === 3) return recipe[path[0]][path[1]][path[2]];
    if (path.length === 2) return recipe.crop[path[1]];
    return recipe[path[0]] ?? 0;
  }
  function get(path: SliderPath): number {
    if (!settings) return 0;
    if (path[0] === 'local') return tools.selectedMask()?.adjustments[path[1]] ?? 0;
    if (path[0] === 'raw_temperature') return settings[wbField('raw_temperature')]
      ?? Math.max(2000, Math.min(60000, (rawInfo?.as_shot?.[0] ?? rasterTemperature ?? 6504) * 2 ** (settings.temperature / 200)));
    if (path[0] === 'raw_tint') return settings[wbField('raw_temperature')] == null
      ? Math.max(-150, Math.min(150, (rawInfo?.as_shot?.[1] ?? 0) + settings.tint)) : settings[wbField('raw_tint')];
    return numericValue(settings, path);
  }
  function put(path: SliderPath, value: number) {
    if (!settings) return;
    if (path[0] === 'local') {
      const mask = tools.selectedMask();
      if (mask) mask.adjustments[path[1]] = value;
      return;
    }
    if (path[0] === 'raw_temperature' || path[0] === 'raw_tint') {
      if (!rawInfo && settings.raster_reference_temperature == null) {
        settings.raster_reference_temperature = settings.raster_temperature == null ? rasterTemperature ?? 6504 : 6504;
      }
      if (settings[wbField('raw_temperature')] == null) {
        const temperature = get(['raw_temperature']), tint = get(['raw_tint']);
        settings[wbField('raw_temperature')] = Math.round(temperature);
        settings[wbField('raw_tint')] = Math.round(tint);
      }
      settings.temperature = 0; settings.tint = 0;
      if (path[0] === 'raw_temperature') settings[wbField('raw_temperature')] = value;
      else settings[wbField('raw_tint')] = value;
    } else if (path.length === 3) settings[path[0]][path[1]][path[2]] = value;
    else if (path.length === 2) settings.crop[path[1]] = value;
    else settings[path[0]] = value;
    if (path[0] === 'crop') {
      settings.crop_from_end = [false,false];
      settings.crop[0] = Math.min(settings.crop[0], 1 - settings.crop[2]);
      settings.crop[1] = Math.min(settings.crop[1], 1 - settings.crop[3]);
    }
  }
  function dirty() {
    if (!settings || !baseline) return Boolean(settings);
    if (pendingStep) return true;
    // A changed slider alone proves the recipe is dirty. Returning it to its saved
    // value still needs the complete check for edits made before this gesture.
    if (gesture && gestureFields?.some(key => !equal(settings![key], baseline![key]))) return true;
    return !equal(settings, baseline);
  }
  function setLabel(element: HTMLElement, text: string) {
    if (element.textContent !== text) element.textContent = text;
  }
  function status(text: string) {
    const label = $('develop-status');
    if (label.textContent === text) return;
    label.textContent = text;
    label.title = text;
    label.classList.toggle('saved', text === t("保存済み"));
  }
  function buttons() {
    const ready = Boolean(item && settings && !loading && !leaving && !exporting);
    // Reassigning disabled on an unchanged fieldset invalidates all its
    // descendants before the next viewport measurement in WebKit.
    for (const id of ['develop-controls', 'sync-bar', 'mask-palette', 'develop-left-controls',
      'develop-reset', 'develop-history-more']) $(id).toggleAttribute('disabled', !ready);
    $('develop-reload').toggleAttribute('hidden', !conflict);
    $('develop-reload').toggleAttribute('disabled', !ready || saving);
    setLabel($('develop-save'), conflict ? t("自分の変更を適用") : t("今すぐ保存"));
    $('develop-save').toggleAttribute('disabled', !ready || (!dirty() && !pendingSync) || saving);
    $('develop-undo').toggleAttribute('disabled', !ready || !undo.length);
    $('develop-redo').toggleAttribute('disabled', !ready || !redo.length);
    $('develop-paste').toggleAttribute('disabled', !ready || !clipboard);
    const compare = $('develop-before');
    if (compare.getAttribute('aria-pressed') !== String(before)) compare.setAttribute('aria-pressed', String(before));
    setLabel(compare, before ? t("変更前を表示中") : t("変更前と比較"));
    $('develop-history-list').toggleAttribute('inert', !ready);
  }
  function remember(previous: Settings, label?: string, keys?: SettingKey[]) {
    if (!settings) return;
    const candidates = keys ?? [...new Set([...Object.keys(previous), ...Object.keys(settings)])] as SettingKey[];
    const changedKeys = candidates.filter(key => !equal(previous[key], settings![key]));
    if (changedKeys.length) {
      undo.push(previous); if (undo.length > 10) undo.shift(); redo = [];
      const field = changedKeys.length === 1 && Object.values(fields).flat().find(row => row[0] === changedKeys[0]);
      pendingStep = { label: label ?? (field ? field[1] : changedKeys[0] === 'repairs' ? t('スポット修復') : t("設定変更")) };
    }
    buttons();
  }
  function finishGesture() {
    clearTimeout(gestureTimer);
    clearTimeout(refineTimer);
    if (gesture && settings) remember(gesture, undefined, gestureFields);
    gesture = null; gestureOwner = null; gestureFields = undefined;
    if (interacting) {
      interacting = false;
      if (!refiningGesture || (running && running.bound === 384)) requestSettledFrame();
      refiningGesture = false;
      if (dirty()) saveTimer = setTimeout(save, 600);
    }
  }
  function sync() {
    if (!settings) { buttons(); return; }
    // MCP completion and native close guards must observe the committed controls.
    flushSync(() => { for (const control of controls.values()) control.sync(); });
    for (const button of $('film-looks').querySelectorAll<HTMLButtonElement>('button[data-film-look]')) {
      const family = (id: string) => id.replace(/-v\d+$/, '');
      button.setAttribute('aria-pressed', String(family(button.dataset.filmLook ?? '') === family(settings.film_look ?? '')));
    }
    $('develop-film').hidden = !settings.film_look;
    $('film-grain-override').hidden = !settings.film_look || settings.grain === 0;
    $('develop-mono').checked = settings.monochrome;
    const profile = settings.lens_model ? lensProfiles.find(([name]) => name === settings!.lens_model)
      : lensProfiles.length === 1 ? lensProfiles[0] : lensProfiles.find(([, flags]) => (flags & 8) !== 0);
    const selector = $('develop-lens-model');
    selector.hidden = lensProfiles.length < 2 && !(settings.lens_model && !profile && lensProfiles.length);
    selector.disabled = !settings.lens_profile;
    selector.value = settings.lens_model ?? '';
    $('develop-lens-profile').checked = settings.lens_profile;
    $('develop-lens-profile').disabled = !lensProfiles.length;
    const flags = profile?.[1] ?? 0;
    const effects = [flags & 1 && t('歪曲'), flags & 2 && t('倍率色収差'), t(flags & 4 ? '周辺光量' : '周辺光量のデータなし')].filter(Boolean);
    const lensStatus = $('develop-lens-status');
    lensStatus.textContent = !whiteBalanceReady ? t('写真の対応状況を確認中…')
      : !lensProfiles.length ? t('対応するレンズプロファイルがありません')
      : !settings.lens_profile ? ''
      : profile ? [lensLabel(profile[0]), ...effects].join(' · ') : t('撮影に使用したレンズを選んでください');
    lensStatus.hidden = !lensStatus.textContent;
    $('develop-ca-auto').checked = settings.ca_auto;
    const profileCorrectsCa = settings.lens_profile && Boolean(flags & 2);
    $('develop-ca-auto').disabled = !autoCaSupported || profileCorrectsCa;
    $('develop-ca-auto').title = whiteBalanceReady && !autoCaSupported ? t('Bayer RAWのみ対応') : '';
    $('develop-defringe').checked = settings.defringe;
    $('develop-flip-h').checked = settings.flip_h;
    $('develop-flip-v').checked = settings.flip_v;
    rawReset.hidden = !whiteBalanceReady;
    $('gray-picker').hidden = !whiteBalanceReady;
    $<HTMLButtonElement>('gray-picker').disabled = before || Boolean(tools.comparison());
    rawProfile.hidden = whiteBalanceReady ? !rawInfo : !item || !rawExtensions.has(item.extension.toLowerCase());
    drawCurve();
    tools.sync();
    buttons();
  }
  function requestSettledFrame() {
    if (running && running.bound === 384) running = false;
    // The last zoom draft covers this same view while its full-resolution tile renders.
    if (tiled) ++renderToken;
    schedule(tiled);
  }
  function changed(controlKeys?: string[]) {
    setGrayMode('off');
    if (refiningGesture) {
      refiningGesture = false;
      if (!running || running.bound !== 384) {
        ++renderToken;
        if (running) {
          running = false;
          invoke('cancel_develop_preview', {gesture:true}).catch(error);
        }
      }
    }
    const wasBefore = before;
    before = false;
    if (!conflict) {
      saveFailed = false;
      status(interacting || dirty() ? t("編集中") : t("保存済み"));
    }
    clearTimeout(saveTimer);
    if (!conflict && !interacting && dirty()) saveTimer = setTimeout(save, 600);
    if (controlKeys && !wasBefore) {
      if (controlKeys.length) flushSync(() => { for (const key of controlKeys) controls.get(key)?.sync(); });
      buttons();
    } else sync();
    // A drag may produce input faster than a frame can render. Present its drafts in
    // order and coalesce pending inputs. Typed numbers supersede the previous value.
    const continuous = interacting && !(gestureOwner instanceof HTMLInputElement && gestureOwner.type === 'number');
    schedule(continuous);
    clearTimeout(refineTimer);
    if (continuous && gestureOwner) {
      refineTimer = setTimeout(() => {
        if (!active || !interacting) return;
        refiningGesture = true;
        // Let a slow drag frame appear while held. Releasing the pointer can
        // always start final quality immediately, even if the draft is still busy.
        if (running && running.bound === 384) pending = true;
        else requestSettledFrame();
      }, 120);
    }
  }
  function edit(change: (settings: Settings) => void, label?: string) {
    if (!settings || leaving || exporting) return;
    finishGesture();
    const previous = clone(settings);
    change(settings);
    if (settings.masks.length) anchorMasks(settings.masks, maskSpace(settings));
    remember(previous, label); changed();
  }
  function gradingControls(zone: number) {
    return ['grading-wheels', ...[0, 1, 2].map(channel => `grading-${zone}-${channel}`)];
  }
  function resetGrading(zone: number) {
    edit(s => { s.grading[zone] = [...(defaults?.grading[zone] ?? [0, 0, 0])]; }, t('カラーグレーディングをリセット'));
  }
  function slider(path: SliderPath, label: string, min: number, max: number, step = 1, factor = 1) {
    const kelvin = path[0] === 'raw_temperature', key = path.join('-'), local = path[0] === 'local';
    const editedFields: SettingKey[] = local ? ['masks'] : path[0] === 'curves' ? ['curves', 'point_curves']
      : path[0] === 'raw_temperature' || path[0] === 'raw_tint'
        ? ['raw_temperature', 'raw_tint', 'raster_temperature', 'raster_tint', 'raster_reference_temperature', 'temperature', 'tint']
        : path[0] === 'crop' ? ['crop','crop_from_end'] : [path[0]];
    const directions: Record<string, string> = {
      raw_temperature: t("左：青く／右：黄色く"), raw_tint: t("左：緑へ／右：マゼンタへ"),
      exposure: t("左：暗く／右：明るく"), contrast: t("左：柔らかく／右：強く"),
      highlights: t("左：明部を暗く／右：明部を明るく"), shadows: t("左：暗部を暗く／右：暗部を明るく"),
      whites: t("左：白を抑える／右：白を明るく"), blacks: t("左：黒を深く／右：黒を持ち上げる"),
      texture: t("左：模様を滑らかに／右：模様を強調"), clarity: t("左：柔らかく／右：局所的なコントラストを強調"),
      dehaze: t("左：かすみを加える／右：かすみを除去"),
      saturation: t("左：彩度を下げる／右：彩度を上げる"), vibrance: t("左：彩度を下げる／右：淡い色を鮮やかに"),
      sharpen_radius: t("シャープ量が0より大きいときに適用"), sharpen_detail: t("シャープ量が0より大きいときに適用"),
      sharpen_masking: t("シャープ量が0より大きいときに適用"),
      vignette_midpoint: t("周辺光量が0以外のときに適用"), vignette_feather: t("周辺光量が0以外のときに適用"),
      grain_size: t("粒子の適用量が0より大きいときに適用"), grain_roughness: t("粒子の適用量が0より大きいときに適用"),
      grading_blending: t("カラーグレーディングの明部・中間調・暗部の効果を混ぜる"),
      grading_balance: t("カラーグレーディングの明部・中間調・暗部の重みを変える"),
    };
    let title = directions[local ? path[1] : key] || '';
    if (path[0] === 'grading' && path[2] === 0) title = t('彩度が0より大きいときに色相を適用');
    function track() {
      if (path[0] !== 'mixer' && path[0] !== 'grading') return undefined;
      const mixerHue = [0, 30, 60, 120, 180, 240, 270, 300][path[1]];
      if (path[2] === 0) return path[0] === 'mixer'
        ? `linear-gradient(90deg,hsl(${mixerHue - 45} 60% 55%),hsl(${mixerHue} 60% 55%),hsl(${mixerHue + 45} 60% 55%))`
        : 'linear-gradient(90deg,#cb5858,#cecd58,#58c959,#58c8cb,#585acb,#c758cb,#cb5858)';
      const color = `hsl(${path[0] === 'mixer' ? mixerHue : settings?.grading[path[1]][0] ?? 0} 65% 55%)`;
      return path[2] === 1 ? `linear-gradient(90deg,#888,${color})` : `linear-gradient(90deg,#171717,${color},#eee)`;
    }
    const controlKeys = path[0] === 'raw_temperature' || path[0] === 'raw_tint' ? ['raw_temperature', 'raw_tint']
      : path[0] === 'grading' ? gradingControls(path[1])
      : ['crop', 'curves', 'grain'].includes(path[0]) ? undefined : [key];
    return <AdjustmentSlider key={key} ref={controlRef(key)} id={local ? key : `develop-${key}`} label={label} title={title}
      min={min} max={max} step={step} kelvin={kelvin} local={local} angle={key === 'angle'}
      state={() => ({ value: Number((get(path) * factor).toFixed(path[0].startsWith('raw_') ? 0 : 3)), disabled: (local && !tools.selectedMask()) || (key === 'film_grain' && !!settings?.grain) || (path[0].startsWith('defringe_') && !settings?.defringe), hidden: path[0].startsWith('raw_') && !whiteBalanceReady, track: track() })}
      prepare={input => prepareGesture(input, editedFields)} input={(value, input, numeric) => {
        if (!settings || leaving || exporting || (local && !tools.selectedMask())) return;
        beginGesture(input, editedFields); put(path, value / factor);
        if (path[0] === 'curves') settings.point_curves[path[1]] = [];
        changed(controlKeys);
        if (numeric) { clearTimeout(gestureTimer); gestureTimer = setTimeout(finishGesture, 150); }
      }} finish={input => { if (gestureOwner === input) finishGesture(); }} sync={sync} levelGrid={tools.showLevelGrid}
      reset={() => {
        if (path[0].startsWith('raw_')) resetRawWb();
        else edit(() => { if (defaults) put(path, path[0] === 'local' ? 0 : numericValue(defaults, path)); });
      }} />;
  }
  function resetRawWb() {
    edit(settings => {
      settings[wbField('raw_temperature')] = null; settings[wbField('raw_tint')] = 0;
      if (!rawInfo) settings.raster_reference_temperature = null;
      settings.temperature = 0; settings.tint = 0;
    }, t("撮影時のホワイトバランス"));
  }
  for (const [group, rows] of Object.entries(fields)) {
    const content: ReactNode[] = [];
    const headings: Partial<Record<SettingKey, string>> = { exposure: t('階調'), texture: t('外観') };
    for (const [key, label, min, max, step] of rows) {
      if (group === 'basic' && headings[key]) content.push(<h3 key={`heading-${key}`} className="adjustment-heading">{headings[key]}</h3>);
      if (key === 'raw_temperature') content.push(
        <div key="profile" id="raw-profile" className="develop-profile" hidden>
          <span>{t('プロファイル')}</span><strong id="raw-profile-name"></strong>
        </div>,
        <div key="wb" className="basic-wb-heading tool-row"><h3>{t('ホワイトバランス')}</h3>
          <button id="gray-picker" type="button" hidden aria-pressed="false" title={t('グレーポイントでホワイトバランスを設定')}
            onClick={() => {
              if (grayMode !== 'off') { setGrayMode('off'); return; }
              if (before || tools.comparison()) return;
              tools.closeTool();
              setGrayMode('pick');
            }}>
            <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" strokeWidth="1.7" aria-hidden="true">
              <path d="m14 6 3-3a2.1 2.1 0 0 1 3 3l-3 3m-5-5 8 8M13 7 4 16l-1 5 5-1 9-9"/>
            </svg>{t('スポイト')}
          </button>
          <button id="raw-reset" type="button" title={t('撮影時のホワイトバランス')} onClick={resetRawWb} hidden>
            <svg className="ui-icon" viewBox="0 0 24 24" aria-hidden="true"><path d="M4 4v6h6M4 10a8 8 0 1 1 1 7" /></svg>{t('撮影時に戻す')}
          </button>
        </div>,
        <p key="gray-hint" id="gray-hint" className="panel-note" role="status" hidden />
      );
      const control = slider([key], label, min, max, step);
      if (key === 'angle') createView($('straighten-adjustments')).render(control);
      else content.push(control);
    }
    createView($(`develop-${group}`)).render(content);
  }
  const rawProfile = $('raw-profile'), rawReset = $('raw-reset');
  createView($('local-adjustments')).render(fields.basic.map(([key, label, min, max, step]) => {
    const wb = key.startsWith('raw_');
    return slider(['local', key.replace('raw_', '')], key === 'raw_temperature' ? t('色温度（相対）') : label, wb ? -100 : min, wb ? 100 : max, step);
  }));
  createView($('local-detail')).render(fields.detail.filter(([key]) => ['sharpen', 'noise_luma', 'noise_color'].includes(key)).map(row => slider(['local', row[0]], row[1], row[2], row[3], row[4])));
  createView($('develop-curves')).render(Array.from({length: 4}, (_, channel) => <div key={channel} data-curve={channel} hidden={channel !== 0}>
    {Array.from({length: 5}, (_, point) => slider(['curves', channel, point], `${point * 25}%`, 0, 100, 1, 100))}
  </div>));
  createView($('develop-mixer')).render(Array.from({length: 8}, (_, color) => <div key={color} data-mixer={color} hidden={color !== 0}>
    {[t('色相'), t('彩度'), t('輝度')].map((label, index) => slider(['mixer', color, index], label, -100, 100))}
  </div>));
  createView($('develop-grading')).render(<ColorGrading ref={controlRef('grading-wheels')}
    values={() => (settings?.grading ?? Array.from({length: 4}, () => [0, 0, 0])).map(value => [...value])}
    blocked={() => !settings || loading || leaving || exporting} begin={owner => beginGesture(owner, ['grading'])} finish={finishGesture}
    beginPointer={(owner, zone) => {
      beginGesture(owner, ['grading']);
      const start = gesture, model = settings, saved = baseline, token = epoch;
      const initialUndo = undo.slice(), initialRedo = redo, initialStep = pendingStep;
      // A double-click includes two single clicks. Undo the reset as one gesture.
      return () => {
        if (!start || !settings || token !== epoch || loading || leaving || exporting) return;
        if (settings !== model) { resetGrading(zone); return; }
        undo = initialUndo; redo = initialRedo; pendingStep = baseline === saved ? initialStep : null;
        settings.grading[zone] = [...start.grading[zone]];
        resetGrading(zone);
      };
    }}
    change={(zone, hue, saturation) => {
      if (!settings || loading || leaving || exporting) return;
      const grade = settings.grading[zone];
      if (grade[0] === hue && grade[1] === saturation) return;
      grade[0] = hue; grade[1] = saturation; changed(gradingControls(zone));
    }}
    reset={resetGrading}
    sliders={Array.from({length: 4}, (_, zone) => [slider(['grading', zone, 0], t('色相'), 0, 360), slider(['grading', zone, 1], t('彩度'), 0, 100), slider(['grading', zone, 2], t('輝度'), -100, 100)])}
    blending={slider(['grading_blending'], t('ブレンド'), 0, 100)} balance={slider(['grading_balance'], t('バランス'), -100, 100)} />);
  createView($('develop-crop')).render([t('左位置 %'), t('上位置 %'), t('幅 %'), t('高さ %')].map((label, index) => slider(['crop', index], label, index < 2 ? 0 : 1, index < 2 ? 99 : 100, .1, 100)));
  function chooseGroup(select: HTMLSelectElement, attribute: string) {
    for (const panel of document.querySelectorAll<HTMLElement>(`[data-${attribute}]`)) panel.hidden = panel.dataset[attribute] !== select.value;
    drawCurve();
  }
  for (const name of ['curve', 'mixer']) $(`develop-${name}-channel`).onchange = event => chooseGroup(event.target as HTMLSelectElement, name);
  for (const button of document.querySelectorAll<HTMLButtonElement>('#curve-channel-buttons button')) button.onclick=()=>{
    $('develop-curve-channel').value=button.dataset.channel!;chooseGroup($('develop-curve-channel'),'curve');
  };
  function drawCurve() {
    if (!settings) return;
    toneCurve.draw();
    for(const button of document.querySelectorAll<HTMLButtonElement>('#curve-channel-buttons button'))button.setAttribute('aria-pressed',String(button.dataset.channel===$('develop-curve-channel').value));
  }
  function clippingIndicators(histogram: number[][] | null) {
    for (const [name, label, bin] of [['shadows', t("黒つぶれ"), 0], ['highlights', t("白飛び"), 255]] as const) {
      const indicator = $(`develop-clip-${name}`);
      const channels = histogram?.map(channel => channel[bin] > 0);
      const clipped = channels?.some(Boolean);
      const color = clipped ? `rgb(${channels!.map(value => value ? 220 : 35).join(', ')})` : '';
      if (indicator.style.color !== color) {
        indicator.style.color = color;
        indicator.classList.toggle('clipped', !!clipped);
      }
      const description = `${label}：${channels ? clipped ? t("あり") : t("なし") : t("未取得")}`;
      if (indicator.title === description) continue;
      indicator.title = description;
      indicator.setAttribute('aria-label', description);
    }
  }
  let pendingHistogram: DevelopedPreview['info']['histogram'] | null = null;
  const histogramPanel = $('develop-histogram').closest('details')!;
  histogramPanel.addEventListener('toggle', drawHistogram);
  let histogramVisible = false;
  new IntersectionObserver(([entry]) => {
    histogramVisible = entry.isIntersecting;
    drawHistogram();
  }).observe($('develop-histogram'));
  function histogram(result: DevelopedPreview) {
    const base = result.base, profiles = base.lens_profiles ?? [];
    const controlsChanged = !whiteBalanceReady || Boolean(rawInfo) !== Boolean(base.raw)
      || !equal(rawInfo?.as_shot, base.raw?.as_shot) || !equal(lensProfiles, profiles)
      || autoCaSupported !== (base.auto_ca_supported === true) || rasterTemperature !== (base.raster_wb_temperature ?? null);
    rawInfo = base.raw ?? null;
    autoCaSupported = base.auto_ca_supported === true;
    rasterTemperature = base.raster_wb_temperature ?? null;
    whiteBalanceReady = true;
    const colorNote = result.base.color_note.split(' / ').map(part => t(part)).join(' / ');
    $('raw-profile-name').textContent = colorNote.split(" / ").slice(1).join(" / ");
    if (controlsChanged) { setLensProfiles(profiles); sync(); }
    $('develop-histogram').setAttribute('title', t("{0}\n{1} × {2}・描画 {3} ms", colorNote, result.info.width, result.info.height, Math.round(result.info.elapsed_ms)));
    pendingHistogram = result.info.histogram;
    clippingIndicators(pendingHistogram);
    drawHistogram();
  }
  function drawHistogram() {
    if (!histogramPanel.open || !histogramVisible || !pendingHistogram) return;
    const binsByChannel = pendingHistogram;
    pendingHistogram = null;
    const [red, green, blue] = binsByChannel;
    const maximum = Math.sqrt(Math.max(1, ...red, ...green, ...blue));
    const point = (value: number, i: number) => `${i},${90 - Math.sqrt(value) / maximum * 85}`;
    for (const [channel, bins] of binsByChannel.entries()) {
      const points = bins.map(point).join(' ');
      $(`develop-hist-${channel}`).setAttribute('points', `0,90 ${points} 255,90`);
    }
    const common = red.map((value, i) => point(Math.min(value, green[i], blue[i]), i)).join(' ');
    $('develop-hist-common').setAttribute('points', `0,90 ${common} 255,90`);
  }
  function previewCancelled(failure: unknown) {
    const message = String(failure).replace(/^Error: /, '');
    return message === 'Preview cancelled' || message === t('現像対象が変更されました。');
  }
  function edgeRequest(id: number, recipe: Settings): EdgeRequest | undefined {
    if (!rawInfo) return;
    return (region, idle) => {
      if (!active || !tiled || interacting || before || pending || (idle && running) || item?.id !== id)
        return Promise.reject(Error('Preview cancelled'));
      return invoke('develop_preview', {id, settings:recipe, bound:0, region, idle});
    };
  }
  function prepareZoom(idleTime = false) {
    if (!active || !item || !settings || !overviewRecipe || !rawInfo || before || interacting || running || pending
        || showingDraft || tools.comparison() || !equal(tools.previewSettings({...settings}), overviewRecipe)) return;
    const region = zoomTarget(idleTime);
    if (!region || (warming && covers(warming.region, region) && equal(overviewRecipe, warming.recipe))) return;
    const recipe = overviewRecipe, token = renderToken, id = item.id;
    const result = invoke('develop_preview', {id:item.id, settings:recipe, bound:0, region, idle:true}).catch(() => null);
    const job = warming = {region, recipe, result};
    const idle = () => warming === job && active && renderToken === token && !interacting && !running && !pending;
    void result.then(frame => frame && idle() && showRegion(frame, idle, 'warm', edgeRequest(id, recipe))).catch(() => {}).finally(() => {
      if (warming === job) warming = undefined;
    });
  }
  function schedule(continuous = false) {
    pending = true;
    if (!continuous) { ++renderToken; clearRegion(); }
    if (running) return;
    // Coalesce synchronous input/change pairs before paint. If the gesture
    // already ended, the worker should receive only the settled frame.
    queueMicrotask(render);
  }
  let comparisonFrame: {settings: Settings; requested: number; size: number; result: DevelopedPreview} | null = null;
  async function render(pan = false) {
    if (!active || !item || !settings || running || !pending) return;
    const gestureRender = interacting && !refiningGesture;
    // Drafts need no layout measurement. Open new photos quickly and size later edits to the display.
    let previewBound: number = 384;
    if (!gestureRender) {
      previewBound = bound === 'fit' || (bound === 1600 && interactivePrepared) ? fitPreviewBound() : bound;
    }
    const whole = requestWhole;
    requestWhole = false;
    // An early click can supersede Fit before it publishes the sensor size.
    // Establish the oriented crop before choosing the 1:1 viewport.
    if (!whole && previewBound === 0 && !whiteBalanceReady && !before && !settings.constrain_crop
        && rawExtensions.has(item.extension.toLowerCase())) previewBound = 1600;
    const flight: Flight = {bound: previewBound};
    running = flight; pending = false;
    const token = renderToken, selection = epoch, key = selectedKey(), id = item.id, showingBefore = before;
    const sameEdit = () => active && selection === epoch && token === renderToken && key === selectedKey();
    const current = () => running === flight && sameEdit();
    function draft(recipe: Settings, reuse = true) {
      if (reuse && lastDraft && equal(lastDraft.recipe, recipe)) return lastDraft.result;
      const entry = {recipe, result: invoke('develop_preview', {id, settings:recipe, bound:384})};
      lastDraft = entry;
      void entry.result.catch(() => { if (lastDraft === entry) lastDraft = null; });
      return entry.result;
    }
    function nextSize(result: DevelopedPreview, size: number) {
      // A crop may leave too few pixels for Fit. Stop once the original is exhausted.
      if (size < 1600 || size > 4096
          || Math.max(result.base.source_width, result.base.source_height) <= size) return size;
      if (bound === 'fit' || (bound === 1600 && interactivePrepared && result.base.raw)) return fitPreviewBound(result.info, size);
      // Retain the fast cached first image. Prepare the actual HiDPI projection
      // before the first slider edit, but never start a disk or full-size render here.
      if (bound === 1600 && size === 1600 && !interactivePrepared && result.base.raw) {
        const fit = fitPreviewBound(result.info, size);
        if (fit > size && fit <= 2048) return fit;
      }
      return size;
    }
    async function display(recipe: Settings, result: DevelopedPreview, size: number, preserveSize = false, keepTile = false) {
      const valid = keepTile ? () => sameEdit() && tiled : current;
      if (!valid()) return false;
      const mode = keepTile ? 'overview' : size === 0 && overviewRecipe && equal(recipe, overviewRecipe) ? 'upgrade' : 'replace';
      if (!await show(result, gestureRender || preserveSize, valid, recipe, mode) || !valid()) return false;
      overviewRecipe = recipe;
      // A draft of the same crop has different rounding. Keep the last measured
      // input/output ratio for the next high-quality request.
      if (size >= 1600) {
        fitFrame = {width: result.info.width, height: result.info.height, bound: size,
          original: size >= Math.max(result.base.source_width, result.base.source_height)};
      } else if (size !== 384 || !tools.matchesDisplayedGeometry(recipe)) {
        fitFrame = null;
      }
      if (!keepTile) tiled = false;
      showingDraft = size === 384;
      tools.rememberSurround(recipe, result);
      tools.displayed(recipe, result.info, showingBefore);
      histogram(result);
      return true;
    }
    async function preview(recipe: Settings, size: number, main = false) {
      try {
        return await previewOnce(recipe, size, main);
      } catch (failure) {
        // A draft can yield to the display worker. Only retry a still-needed settled frame.
        if (gestureRender || !current() || pending || !previewCancelled(failure)) throw failure;
        return previewOnce(recipe, size, main);
      }
    }
    async function previewOnce(recipe: Settings, size: number, main: boolean) {
      const args = {id, settings: recipe, bound: size};
      let region = main && (size === 0 || (gestureRender && rawInfo)) && !whole && !recipe.constrain_crop
        && !showingBefore && !tools.comparison() && (!gestureRender || tools.matchesDisplayedGeometry(recipe))
        ? viewport() : undefined;
      let result: DevelopedPreview;
      if (region) {
        flight.viewport = region;
        // The overview supplies current colors while panning and a whole-photo histogram.
        // A finished drag draft or a prior pan usually already supplies it.
        if (!gestureRender && (!overviewRecipe || !tools.matchesDisplayedGeometry(recipe))) {
          // The old viewport is in the wrong coordinate system after rotating,
          // cropping or warping. Present the new canvas before measuring it.
          const overview = await draft(recipe);
          if (!await display(recipe, overview, 384, true)) throw new Error('Preview cancelled');
          region = viewport();
          flight.viewport = region;
        }
        if (region) {
          const warm = warming;
          warming = undefined;
          const visible = warm && size === 0 && equal(warm.recipe, recipe) && viewport(true);
          const ready = warm && visible && covers(warm.region, visible) ? await warm.result : null;
          if (!current()) throw new Error('Preview cancelled');
          const first = ready ?? await invoke('develop_preview', {...args, region}).catch(() => null);
          if (!current()) throw new Error('Preview cancelled');
          if (first && !first.region) return {result:first, size};
          if (first && await showRegion(first, current, gestureRender ? 'draft' : pan ? 'pan' : 'sharp',
            gestureRender ? undefined : edgeRequest(id, recipe)).catch(() => false)) {
            tiled = true;
            if (!gestureRender && (!overviewRecipe || !equal(recipe, overviewRecipe))) {
              // A slow whole-photo draft must never delay sharp pixels or the next pan.
              void draft(recipe).then(overview => display(recipe, overview, 384, true, true)).catch(() => {});
            }
            return {result:first, size};
          }
          if (!current()) throw new Error('Preview cancelled');
        }
      }
      if (main && size === 0 && !region && showingDraft) {
        // When the whole original is requested without a visible RAW tile, restore
        // screen detail first. Keep the selected zoom while the original is rendering.
        const displayBound = fitPreviewBound() || 1600;
        const intermediate = await invoke('develop_preview', {...args, bound: displayBound}).catch(() => null);
        if (!current()) throw new Error('Preview cancelled');
        const full = invoke('develop_preview', args);
        [result] = await Promise.all([full, intermediate && display(recipe, intermediate, displayBound, true).catch(() => false)]);
      } else {
        result = size === 384 ? await draft(recipe, !gestureRender) : await invoke('develop_preview', args);
      }
      while (current()) {
        const next = nextSize(result, size);
        if (next === size) break;
        const previousSize = size;
        size = next;
        // Fit can need another tier after cropping. Show the available pixels during that render.
        const upgrade = invoke('develop_preview', {...args, bound: size});
        [result] = await Promise.all([upgrade, main && display(recipe, result, previousSize)]);
      }
      return {result, size};
    }
    let extended = false;
    try {
      if (pan) {
        extended = await extendRegion();
        if (extended || !current()) return;
      }
      if (!saveFailed) status(interacting ? t("編集中") : t("原本を読み込み・現像中…"));
      // Reuse the immutable pre-drag snapshot for fields this control cannot edit.
      // Each in-flight preview still owns the values its slider can change.
      let snapshot: Settings;
      if (!before && gesture && gestureFields) {
        snapshot = {...gesture};
        for (const key of gestureFields) Object.assign(snapshot, {[key]: clone(settings[key])});
      } else snapshot = clone(before ? defaults! : settings);
      const recipe = tools.previewSettings(snapshot);
      if (previewBound >= 1600 && fitFrame && !fitFrame.original
          && (recipe.constrain_crop || recipe.crop[2] < 1 || recipe.crop[3] < 1)
          && tools.matchesDisplayedGeometry(recipe)) {
        // Request enough source pixels for this crop in one pass. nextSize
        // still verifies the actual result after rotations and viewport changes.
        previewBound = flight.bound = fitPreviewBound(fitFrame, fitFrame.bound, true);
      }
      const source = tools.missingSurround(recipe);
      const frame = await preview(recipe, previewBound, true);
      const {result} = frame;
      if (result.region) {
        if (current() && !saveFailed) status(interacting || dirty() ? t("編集中") : t("保存済み"));
        return;
      }
      if (await display(recipe, result, frame.size) && current()) {
        if (!interactivePrepared) {
          interactivePrepared = true;
          if (!gestureRender && !whole && !before && !tools.comparison() && frame.size >= 1600 && viewport()) {
            // Navigation preserves zoom. Fit supplies the histogram, the tile supplies detail.
            bound = 0;
            schedule(true);
          } else if (!gestureRender) {
            void invoke('warm_develop_preview', {id, settings:recipe}).catch(() => {});
            if (rawInfo && frame.size >= 1600 && !before && !whole) setTimeout(() => { if (sameEdit()) prepareZoom(true); }, 350);
          }
        }
        const comparison=tools.comparison();
        if (comparison && !gestureRender) {
          let cached = comparisonFrame;
          if (!cached || !result.source_version || cached.result.source_version !== result.source_version
              || cached.settings !== comparison.settings || cached.requested !== previewBound
              || nextSize(cached.result, cached.size) !== cached.size) {
            const other = equal(recipe, comparison.settings) ? frame : await preview(comparison.settings, previewBound);
            if (!current()) return;
            comparisonFrame = cached = {settings: comparison.settings, requested: previewBound, ...other};
          }
          compare(cached.result, comparison.mode);
        } else if (!comparison) { comparisonFrame = null; compare(null); }

        if (source && !pending) {
          const context = await invoke('develop_preview', {id, settings: source, bound: 384}).catch(() => null);
          if (!current()) return;
          if (context) { tools.rememberSurround(source, context); tools.displayed(recipe, result.info, showingBefore); }
        }
        if (!saveFailed) status(before ? t("変更前を表示中") : interacting || dirty() ? t("編集中") : t("保存済み"));
      }
    } catch (failure) {
      if (!current() || pending) return;
      const cancelled = previewCancelled(failure);
      if (cancelled && gestureRender) return;
      refiningGesture = false;
      if (!saveFailed) status(t("現像プレビューを生成できません"));
      if (!cancelled) error(failure);
    } finally {
      if (running === flight) {
        running = false;
        if (pending) queueMicrotask(render);
        else if (extended && sameEdit()) checkCoverage();
      }
    }
  }
  async function select(next: Photo | null | undefined) {
    warming = undefined;
    setGrayMode('off');
    clearRegion();
    clearTimeout(refineTimer);
    refiningGesture = false;
    lastDraft = null; overviewRecipe = null; fitFrame = null; tiled = false; requestWhole = false;
    clearTimeout(gestureTimer);
    clearTimeout(saveTimer);
    const selection = ++epoch;
    running = false;
    comparisonFrame = null;
    ++renderToken; pending = false; interactivePrepared = false; showingDraft = false;
    invoke('cancel_develop_preview', {}).catch(error);
    tools.select(next?.id); compare(null);
    rawInfo = null;
    setLensProfiles([]);
    autoCaSupported = false;
    rasterTemperature = null;
    whiteBalanceReady = false;
    $('raw-profile-name').textContent = '—';
    placeholder(next ?? null, () => active && selection === epoch);
    pendingHistogram = null;
    $('develop-histogram').removeAttribute('title');
    for (const channel of [0, 1, 2, 'common']) $(`develop-hist-${channel}`).setAttribute('points','0,90 255,90');
    clippingIndicators(null);
    item = next ?? null; settings = baseline = null; undo = []; redo = []; gesture = null; gestureOwner = null; interacting = false; before = false; bound = 1600;
    conflict = null; pendingStep = null; historyRows = []; ++historyToken; historyNeedsRefresh = false;
    historyView.render(null); $('develop-history-more').hidden = true;
    $('develop-history-empty').hidden = false;
    $('develop-ai-denoise').hidden = true;
    loading = Boolean(item); saveFailed = false; pendingSync = undefined; buttons();
    status(item ? t("現像設定を読み込み中…") : t("写真を選択してください"));
    for (const field of $('develop-photo-info').querySelectorAll<HTMLElement>(':scope > *')) { field.textContent = '—'; field.title = t("{0}：情報なし", t(field.dataset.photoField!)); }
    if (!item) return;
    photoInfo(item).then(fields => {
      if (selection !== epoch) return;
      for (const field of $('develop-photo-info').querySelectorAll<HTMLElement>(':scope > *')) {
        const name = field.dataset.photoField!;
        field.textContent = fields[name] ? (name === 'ISO' ? `ISO ${fields[name]}` : metadataValue(name, fields[name])) : '—';
        field.title = `${t(name)}: ${metadataValue(name, fields[name]) || t("情報なし")}`;
      }
    }).catch(() => {});
    try {
      const result = await invoke('get_develop', { id: item.id });
      if (selection !== epoch) return;
      $('develop-ai-denoise').hidden = !result.ai_denoise || item.missing;
      settings = clone(result.settings); defaults = result.defaults; baseline = result.settings; revision = result.revision;
      undo = (result.undo || []).slice(-10);
      loading = false; sync(); schedule(); refreshHistory();
      const token = renderToken;
      void showStored(item, revision, () => active && selection === epoch && token === renderToken && !whiteBalanceReady).catch(() => {});
    } catch (failure) { if (selection === epoch) { loading = false; status(t("現像設定を取得できません")); error(failure); buttons(); } }
  }
  function save() {
    finishGesture();
    clearTimeout(saveTimer);
    if (saveTask) return saveTask;
    if (conflict) return Promise.resolve(false);
    if (!item || !settings || (!dirty() && !pendingSync)) return Promise.resolve(true);
    saving = true; saveFailed = false; buttons();
    const selection = epoch, id = item.id;
    // Coalesce edits made during a write, and let navigation await the latest revision.
    saveTask = Promise.resolve().then(async () => {
      try {
        do {
          if (selection !== epoch || !settings) return false;
          if (!pendingSync && dirty() && !interacting) {
            finishGesture();
            clearTimeout(saveTimer);
            const step = pendingStep;
            const snapshot = clone(settings), savedRecipe = {settings: snapshot, defaults: defaults!};
            const autoSync = tools.prepareAutoSync(baseline!, snapshot);
            const steps = [{settings: snapshot, label: pendingStep?.label || t("現像設定")}];
            const undoSnapshot = undo.slice(-10);
            status(t("カタログに保存中…"));
            const nextRevision = await invoke('save_develop', { id, settings: snapshot, expectedRevision: revision, steps, undo: undoSnapshot }).catch(async failure => {
              const latest = await invoke('get_develop', {id}).catch(() => null);
              if (selection === epoch && latest && latest.revision !== revision) conflict = latest;
              throw failure;
            });
            saved(id, false, savedRecipe);
            if (selection !== epoch) return false;
            revision = nextRevision; baseline = snapshot; if (pendingStep === step) pendingStep = null;
            pendingSync = autoSync;
            tools.afterSave();
          }
          if (pendingSync) {
            await pendingSync();
            pendingSync = undefined;
          }
          if (selection !== epoch) return false;
        } while (dirty() && !interacting);
        status(interacting || dirty() ? t("編集中") : t("保存済み"));
        refreshHistory();
        return true;
      } catch (failure) {
        saveFailed = true;
        error(failure);
        status(conflict ? t("別の画面で編集されました。自分が変更した項目を適用するか、変更を破棄して読み直してください。")
          : t("保存できませんでした。編集内容は保持しています。「今すぐ保存」で再試行してください。"));
        return false;
      } finally { saving = false; saveTask = null; buttons(); if(dirty() && !saveFailed && !interacting) saveTimer=setTimeout(save,0); }
    });
    return saveTask;
  }
  async function refreshHistory(more = false) {
    if (!item) return;
    historyNeedsRefresh = Boolean($('sidebar').hidden) || !$('develop-history-panel').open;
    if (historyNeedsRefresh) return;
    const token = ++historyToken, selection = epoch, id = item.id;
    try {
      const rows = await invoke('develop_history', { id, before: more ? historyRows.at(-1)?.id ?? null : null });
      if (token !== historyToken || selection !== epoch) return;
      historyRows = more ? historyRows.concat(rows) : rows;
      $('develop-history-more').hidden = true;
      historyView.render(historyRows.map(row => <button key={row.id} className="history-row" title={new Date(row.created).toLocaleString(language)} onClick={() => { void restoreHistory(row); }}>
        {row.label}<small>{new Date(row.created).toLocaleString(language)}</small>
      </button>));
      $('develop-history-empty').hidden = historyRows.length > 0;
    } catch (failure) { if (selection === epoch && token === historyToken) error(failure); }
  }
  function revealHistory() { if (active && historyNeedsRefresh) void refreshHistory(); }
  $('develop-history-panel').addEventListener('toggle', revealHistory);
  async function restoreHistory(row: HistoryRow) {
    if (!item || !settings || loading || leaving || exporting) return;
    leaving = true; buttons();
    try {
      const restored = await invoke('history_settings', { id: item.id, historyId: row.id });
      if (!await save()) return;
      if($('history-action').value==='rename'){await tools.historyRename(row.id);await refreshHistory();return;}
      if($('history-action').value==='reference'){tools.reference(restored);return;}
      const previous = clone(settings); settings = restored;
      remember(previous, t("履歴から復元：{0}", row.label.replace(/^履歴から復元：/, '')));
      changed(); await save();
    } catch (failure) { error(failure); }
    finally { leaving = false; buttons(); }
  }
  $('develop-history-more').onclick = () => refreshHistory(true);
  $('develop-reload').onclick = async () => {
    if (!conflict || !item || saving || loading) return;
    const selection = epoch;
    loading = true; buttons();
    try {
      const latest = await invoke('get_develop', {id:item.id});
      if (epoch !== selection || !conflict) return;
      finishGesture();
      settings = clone(latest.settings); baseline = latest.settings; revision = latest.revision;
      undo = latest.undo.slice(-10); redo = []; pendingStep = null;
      conflict = null; saveFailed = false; pendingSync = undefined;
      sync(); schedule(); refreshHistory(); saved(item.id, true, latest); status(t("保存済み"));
    } catch (failure) { error(failure); }
    finally { if (epoch === selection) { loading = false; buttons(); } }
  };
  $('develop-save').onclick = () => {
    if (conflict && settings && baseline) {
      finishGesture();
      const latest = conflict;
      const merged = clone(latest.settings);
      for (const key of Object.keys(settings) as (keyof Settings)[]) {
        if (!equal(settings[key], baseline[key])) Object.assign(merged, {[key]: clone(settings[key])});
      }
      baseline = clone(latest.settings); revision = latest.revision; settings = merged;
      undo = [...latest.undo, clone(baseline)].slice(-10); redo = [];
      conflict = null;
      sync(); schedule();
    }
    return save();
  };
  $('develop-reset').onclick = () => edit(() => { settings = clone(defaults); }, t("リセット"));
  $('develop-undo').onclick = () => {
    finishGesture(); if (!settings || !undo.length) return;
    redo.push(settings); settings = clone(undo.pop()!); pendingStep = {label: t("取り消し")}; changed();
  };
  $('develop-redo').onclick = () => {
    finishGesture(); if (!settings || !redo.length) return;
    undo.push(settings); settings = clone(redo.pop()!); pendingStep = {label: t("やり直し")}; changed();
  };
  async function copySettings(id: number) {
    if (loading || leaving || exporting) return;
    finishGesture();
    exporting = true; buttons();
    try {
      const source = active && item?.id === id && settings ? clone(settings) : (await invoke('get_develop', {id})).settings;
      const patch = await chooseCopySettings(source);
      if (patch) {
        clipboard = patch;
        const message = t('現像設定をコピーしました');
        if (active) status(message);
        else $('status').textContent = message;
      }
    } catch (failure) { error(failure); }
    finally { exporting = false; buttons(); }
  }
  async function pasteSettings(id: number) {
    if (!clipboard || loading || leaving || exporting) return false;
    if (active) {
      if (item?.id !== id || !settings) return false;
      tools.paste(clipboard);
      exporting = true; buttons();
      try { return await save(); }
      finally { exporting = false; buttons(); }
    }
    exporting = true; buttons();
    let persisted = false;
    try {
      const recipe = await invoke('get_develop', {id});
      const next = Object.assign(clone(recipe.settings), clone(clipboard));
      await invoke('save_develop', {id, settings: next, expectedRevision: recipe.revision,
        steps: [{settings: next, label: t('設定を貼り付け')}], undo: [...(recipe.undo || []), recipe.settings].slice(-10)});
      persisted = true;
      try { await invoke('refresh_library_preview', {id}); }
      finally { saved(id, true, {settings: next, defaults: recipe.defaults}); }
      $('status').textContent = t('現像設定を貼り付けました');
      return true;
    } catch (failure) {
      error(persisted ? t('設定は保存済みですが、表示を更新できませんでした。{0}', failure) : failure);
      return false;
    } finally { exporting = false; buttons(); }
  }
  let sliderPointer: number | null = null;
  const preventSliderScroll = (event: WheelEvent) => event.preventDefault();
  function releaseSliderScroll() {
    sliderPointer = null;
    document.removeEventListener('wheel', preventSliderScroll, true);
  }
  $('develop-panel').addEventListener('pointerdown', event => {
    const input = event.target;
    if (event.button !== 0 || !(input instanceof HTMLInputElement) || input.type !== 'range' || input.disabled) return;
    // Keep a partially visible slider in place without cancelling its native drag behavior.
    input.focus({preventScroll: true});
    sliderPointer = event.pointerId;
    document.addEventListener('wheel', preventSliderScroll, {capture: true, passive: false});
  }, true);
  for (const event of ['pointerup', 'pointercancel', 'lostpointercapture'] as const) {
    window.addEventListener(event, event => {
      if (event.pointerId === sliderPointer) releaseSliderScroll();
    }, true);
  }
  window.addEventListener('blur', releaseSliderScroll);
  $('develop-copy').onclick = () => { if (item) void copySettings(item.id); };
  $('develop-paste').onclick = () => { if (item) void pasteSettings(item.id); };
  $('develop-ai-denoise').onclick = async () => {
    if (!item || !settings || loading || exporting || leaving) return;
    exporting = true; buttons();
    let copy: number | null = null;
    try {
      if (await save()) copy = await chooseDenoise(item, clone(settings));
    } catch (failure) { error(failure); }
    finally { exporting = false; buttons(); }
    if (copy !== null) {
      try { await addedPhoto(copy); } catch (failure) { error(failure); }
    }
  };
  $('develop-before').onclick = () => {
    if (!settings) return;
    if (!before) tools.closeTool();
    setGrayMode('off');
    before = !before; sync(); schedule();
  };
  $('develop-lens-profile').onchange = () => edit(s => { s.lens_profile = $('develop-lens-profile').checked; }, t('レンズプロファイル補正'));
  $('develop-lens-model').onchange = () => edit(s => { s.lens_model = $('develop-lens-model').value || null; }, t('レンズプロファイル補正'));
  $('develop-ca-auto').onchange = () => { if (autoCaSupported) edit(s => { s.ca_auto = $('develop-ca-auto').checked; }, t('色収差補正')); };
  $('develop-defringe').onchange = () => edit(s => { s.defringe = $('develop-defringe').checked; }, t('フリンジ除去'));
  $('develop-mono').onchange = event => edit(value => { value.monochrome = (event.target as HTMLInputElement).checked; });
  for (const axis of ['h', 'v'] as const) $(`develop-flip-${axis}`).onchange = event => edit(value => { flipPhotoSettings(value, axis, (event.target as HTMLInputElement).checked); });
  $('develop-rotate').onclick = () => edit(value => { rotatePhotoSettings(value, 1); });
  $('film-looks').onclick = event => {
    const button = (event.target as HTMLElement).closest<HTMLButtonElement>('button[data-film-look]');
    if (!button || !settings) return;
    const id = (button.dataset.filmLook || null) as keyof typeof filmLooks | null;
    const restoreColor = id !== null && !isMonochromeFilm(id) && settings.monochrome;
    if (settings.film_look === id && !restoreColor) return;
    edit(s => {
      s.film_look = id;
      if (restoreColor) s.monochrome = false;
      if (!id && defaults) s.film_grain = defaults.film_grain;
    }, t('フィルムルック：{0}', id ? filmLooks[id] : t('なし')));
  };
  document.addEventListener('keydown', event => {
    if ($('app-shell').inert || $('workspace').inert || document.querySelector('dialog[open]') || !$('photo-menu').hidden || document.body.dataset.catalogBusy) return;
    if (!active || event.defaultPrevented || event.isComposing) return;
    if (event.key.toLowerCase() === 'q' && !event.metaKey && !event.ctrlKey && !event.altKey && !event.shiftKey
        && settings && !loading && !exporting && !leaving && !(event.target as Element).closest('input,textarea,select,[contenteditable="true"]')) {
      event.preventDefault();
      tools.toggleRepair();
      return;
    }
    if (event.key === 'Enter' && !event.metaKey && !event.ctrlKey && !event.altKey && !event.shiftKey
        && !loading && !exporting && !leaving
        && !(event.target as Element).closest('input:not(#develop-angle), textarea, select, button:not([data-tool="crop"]), summary, a[href], [contenteditable]:not([contenteditable="false"]), [role="textbox"]')
        && tools.finishCrop()) {
      // Prevent Enter from clicking the still-focused crop toolbar button and reopening it.
      event.preventDefault();
      return;
    }
    if (!(event.metaKey || event.ctrlKey)) return;
    const key = event.key.toLowerCase();
    if (key === 's') { event.preventDefault(); save(); }
    if (key === 'z' && !(event.target as Element).matches('input:not([type=range]),textarea')) { event.preventDefault(); $(event.shiftKey ? 'develop-redo' : 'develop-undo').click(); }
  });
  document.addEventListener('keydown', event => {
    if (grayMode !== 'off' && event.key === 'Escape' && !document.querySelector('dialog[open]')) {
      event.preventDefault(); event.stopImmediatePropagation(); setGrayMode('off');
    }
  }, true);
  window.addEventListener('beforeunload', event => { if (dirty() || pendingSync || saving || exporting) { event.preventDefault(); event.returnValue = ''; } });
  buttons();
  return {
    get active() { return active; },
    get ready() { return active && !!settings && !loading; },
    get grayPicking() { return grayMode !== 'off'; },
    sampleGray,
    applyBuiltin: tools.applyBuiltin,
    compareSettings: tools.reference,
    get dirty() { return dirty() || Boolean(pendingSync); },
    get busy() { return loading || saving || exporting || leaving || Boolean(gesture); },
    select,
    updateSyncSelection: tools.updateSyncSelection,
    revealSidebar() { if (active) { revealHistory(); tools.loadVisibleLists(); } },
    copySettings,
    pasteSettings,
    rotate(turns: number) { if (active && settings) edit(value => { rotatePhotoSettings(value, turns); }); },
    async activate(value: boolean, next: Photo | null) {
      setGrayMode('off');
      active = value;
      $('develop-panel').hidden = !value;
      $('develop-history-panel').hidden = !value;
      if (value) await select(next);
      else { tools.select(null); comparisonFrame = null; compare(null); ++epoch; ++renderToken; pending = false; invoke('cancel_develop_preview', {}).catch(error); }
    },
    async allowChange() {
      if (exporting || leaving) return false;
      // Leaving Develop already saved its recipe. Library navigation has no edit to flush.
      if (!active) return saveTask ?? true;
      leaving = true; buttons();
      try { return await save(); }
      finally { leaving = false; buttons(); }
    },
    prepareZoom,
    highQuality(whole = false, covered = false) {
      if (!active || !settings) return;
      bound = 0;
      if (!whole && !before && !interacting && !pending && !tools.comparison()) {
        if (running && running.bound === 0 && running.viewport && equal(running.viewport, viewport())) return;
        if (!running && (tiled ? covered : restoreRegion())) {
          tiled = true;
          return;
        }
      }
      requestWhole = whole;
      // Keep the current 1:1 pixels until their whole-photo replacement is decoded.
      if (whole && tiled) requestSettledFrame();
      else schedule();
    },
    refreshViewport() {
      if (active && settings && tiled && !interacting && !running && !pending) {
        pending = true;
        void render(true);
      }
    },
    fitToView() {
      const zoomFlight = running && (running.viewport || running.bound === 0);
      if (bound !== 0 && !tiled && !zoomFlight) return;
      bound = 'fit';
      requestWhole = false;
      if (!tiled && !zoomFlight && !pending) return;
      tiled = false;
      if (zoomFlight) {
        running = false;
        invoke('cancel_develop_preview', {gesture:true}).catch(error);
      }
      // Reuse the unchanged Fit frame even if the original is still loading.
      if (!running && !before && !interacting && !showingDraft && settings && fitFrame && overviewRecipe
          && !tools.comparison() && equal(tools.previewSettings({...settings}), overviewRecipe)
          && (fitFrame.original || fitPreviewBound(fitFrame, fitFrame.bound) === fitFrame.bound)) {
        ++renderToken;
        pending = false;
        if (!saveFailed && !saving && !conflict) status(dirty() ? t("編集中") : t("保存済み"));
        return;
      }
      schedule();
    },
  };
}
