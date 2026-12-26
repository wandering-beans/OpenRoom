import { rotatePhotoSettings } from './mask-space';
import { bindTouchPinch } from './touch-pinch';
import { createView } from './components/view';
import { bindWarningBanner } from './components/WarningBanner';
import { PhotoTile, PhotoRotationButtons, FolderTree, Properties, displayFolderPath, folderLabel, type FolderNode, type ThumbnailLoader } from './components/Library';
import type { ReactNode, CSSProperties } from 'react';
import type { CatalogRemoval, Commands, FolderSelection, TrashPlan } from './backend';
import type { Detail, Photo, Root, Cursor, Preview, PhotoMetadata, ViewMode, Module, Focus, Query, UiState, PreviewProgress, ScanProgress, Recipe, PreviewRegion, Settings, DevelopedPreview } from './models';
interface Anchor extends Focus { clientX: number; clientY: number }
interface ThumbnailJob { item: Photo; key: string; token: number; alive(): boolean; visible(): boolean; complete(result: Preview): void; failed(error: unknown): void; repair: boolean }
import { element as $ } from './dom';
import { t, language, errorText } from './i18n';
import { createLibraryFilters } from "./library-filters";
import { createDevelop } from "./develop";
import { createPhotoExport } from "./components/PhotoExport";
import { startMcp } from "./mcp";
import { prepareWorkspaceAction, requireInput, isPoint, visibleFilter, requestedFolder } from './mcp-workspace';
import type { McpRequest } from './models';
import { workflow } from './backend';
import { createPreferences } from "./components/Preferences";
import { initSidebar } from "./sidebar";
import { createReview } from "./review";
import { LibraryZoom, librarySize } from './library-zoom';
import { ViewportEdges } from './viewport-edges';
import { covers, paddedRect, placeRegion, reusableTile, visibleRect, zoomTarget } from './viewport';
import { invoke as nativeInvoke, convertFileSrc, listen, PreviewSource, setWindowTitle } from './backend';
function invoke<K extends keyof Commands>(name: K, ...args: Commands[K]['args'] extends undefined ? [] : [Commands[K]['args']]): Promise<Commands[K]['result']> {
  return nativeInvoke(name, ...args).catch(error => Promise.reject(errorText(error)));
}

const viewport = $('viewport');
const grid = $('grid');
const filmstrip = $('filmstrip');
const filmTrack = $('filmstrip-track');
const navigatorZoom = [[$('navigator-fit'), 0], [$('navigator-100'), 1], [$('navigator-50'), .5]] as const;
const FILM_TILE_WIDTH = 83;
const gridView = createView(grid), filmView = createView(filmTrack), foldersView = createView($('roots'));
const detailViews = new Map<HTMLElement, ReturnType<typeof createView>>();
let items: Photo[] = [], roots: Root[] = [];
let folderTrees: {root: Root; node: FolderNode}[] = [];
let cursor: Cursor | null = null, hasMore = false, loading = false, scanning = false;
let pageQuery: Query;
let pageTask: Promise<void> | null = null;
let rootId: number | null = null, folderPath: string | null = null, selected = -1;
let allFoldersSelected = false, selectionTarget: 'folders' | 'photos' = 'photos';
let selectionIntent = 0, selectingAll: number | null = null;
let aiIds: number[] = [], developSelectionTask = Promise.resolve();
const selectedPhotos = new Set<number>();
const adjustedPhotos = new Set<number>();
let libraryImageKey: string | null = null;
const libraryZoom = new LibraryZoom();
let viewMode: ViewMode = 'loupe', zoom = 0, currentPreview: (Preview & {navigatorSrc?: string; version?: string}) | null = null;
let zoomAnchor: Anchor | null = null;
let pendingPhotoAnchor: Anchor | null = null;
// Each module keeps its own panel layout during the session.
const sidebarVisible = { library: true, develop: true };
let epoch = 0, selectionEpoch = 0, viewEpoch = 0, qualityEpoch = 0;
let metadataDirty = false, metadataReady = false, saving = false;
let appliedFilters: ReturnType<typeof filterState> | null = null, searchTimer: ReturnType<typeof setTimeout> | undefined, drawFrame = 0;
const thumbnailRequests = new Map<string, { first?: Promise<Preview>; final: Promise<Preview> }>();
const readyThumbnails = new Map<string, Preview>();
const largePreviews = new Map<string, Preview>(), photoMetadata = new Map<string, Promise<PhotoMetadata>>();
let pendingPhotoKey: string | null = null;
let fullDrawPending = false;
const gridTiles = {first: 0, end: 0, visibleStart: 0, visibleEnd: 0};
const filmTiles = {first: 0, end: 0, visibleStart: 0, visibleEnd: 0};
let revealFilmSelection = false;
let gridViewportWidth = -1;
const thumbnailJobs = new Set<ThumbnailJob>();
let thumbnailWorkers = 0;
let thumbnailPumpScheduled = false;
let preparingPreviews = false;
const previewBatches: { rootId: number | null; pendingOnly: boolean; ids?: number[] }[] = [];
let previewProgress = '';
let avifSupport: Promise<boolean>;
const importBusy = () => scanning || preparingPreviews;
let scanCancelled = false;
const developVersions = new Map<number, number>();
const sourceKey = (item: Photo) => `${item.id}:${item.root_id}:${item.path}:${item.modified}:${item.size}`;
const itemKey = (item: Photo) => `${sourceKey(item)}:${developVersions.get(item.id) || 0}`;
const bytes = (size: number) => size >= 1048576 ? `${(size / 1048576).toFixed(1)} MB` : `${Math.max(1, Math.round(size / 1024))} KB`;

const workspaceWarning = bindWarningBanner($('error'));
const setupWarning = bindWarningBanner($('catalog-setup-error'));
const libraryFilters = createLibraryFilters({invoke, query, refresh, colorsUpdated: refreshColorResults, error:showError, resize:scheduleDraw});
async function setPhotoAttributes(attributes: Partial<Pick<Photo, 'rating' | 'flag' | 'label'>>) {
  const item=items[selected];
  if (!item || !await allowChange()) return;
  try {
    const ids=review.active ? [item.id] : selectedPhotos.size?[...selectedPhotos]:[item.id];
    await invoke('set_photo_attributes',{ids,rating:null,flag:null,label:null,...attributes});
    const changed = new Set(ids);
    for (const photo of items) if (changed.has(photo.id)) Object.assign(photo, attributes);
    draw(); updateRatingStars(); updatePhotoAttributes(); syncReview();
    const filters = query();
    if ((attributes.flag != null && filters.flags.length)
      || (attributes.label != null && filters.labels.length)) await refresh(item.id);
    else libraryFilters.refresh();
  } catch (failure) {showError(failure);}
}
let visibleDevelopSource = new PreviewSource();
const comparisonSource = new PreviewSource();
let regionSource = new PreviewSource();
let nativeCrop: PreviewRegion | null = null;
let sourcePixels = 0;
let visibleTile: PreviewRegion | null = null;
let coveredTile: PreviewRegion | null = null;
let fitLongEdge = 0;
let parkedTile: PreviewRegion | null = null;
let sharpTile = false;
let developEdges: ViewportEdges | undefined;
let createEdges: (() => ViewportEdges) | undefined;
let panTimer: ReturnType<typeof setTimeout> | undefined;
function previewCrop(result: DevelopedPreview, recipe: Settings): PreviewRegion | null {
  if (recipe.constrain_crop || !(result.base.raw || result.base.source_kind?.startsWith('raster-'))) return null;
  const {source_width, source_height} = result.base;
  const [w,h] = recipe.quarter_turns % 2 ? [source_height,source_width] : [source_width,source_height];
  // Match the RAW renderer's f32 crop rounding at exact pixel boundaries.
  if (recipe.crop[2] === 1 && recipe.crop[3] === 1 && !recipe.crop[0] && !recipe.crop[1]) return [0,0,w,h];
  function axis(index: 0 | 1, size: number) {
    const f32 = Math.fround, fromEnd = recipe.crop_from_end?.[index];
    const start = f32(recipe.crop[index]), extent = f32(recipe.crop[index + 2]);
    const edge = f32((fromEnd ? f32(f32(1 - start) - extent) : start) * size);
    const rounded = Math.round(edge);
    const margin = Math.max(0, Math.min(size - 1,
      fromEnd && Math.abs(edge - rounded) < size * 2 ** -23 ? rounded : Math.floor(edge)));
    const length = Math.min(size - margin, Math.max(1, Math.round(f32(extent * size))));
    return [fromEnd ? size - length - margin : margin, length];
  }
  const [x, width] = axis(0, w), [y, height] = axis(1, h);
  return [x, y, width, height];
}
function visibleSourceRect(padded = false): PreviewRegion | undefined {
  if (!zoom || !nativeCrop || $('full-image').hidden) return;
  // Scroll, zoom and resize recheck coverage. Color-only edits can start
  // without forcing layout of the entire control panel on every input.
  if (padded && visibleTile && coveredTile === visibleTile) return visibleTile;
  const view = visibleRect($('full-image'), nativeCrop);
  if (!view || view[2] * view[3] >= sourcePixels) return;
  if (!padded) return view;
  if (visibleTile && reusableTile(visibleTile, view)) return visibleTile;
  return paddedRect(view, nativeCrop, visibleTile);
}
function placeTile(rect: PreviewRegion) {
  if (nativeCrop) placeRegion($('full-image'), $('develop-region'), nativeCrop, rect);
  developEdges?.place();
}
function tileCoversView(tile = visibleTile, follow = false) {
  const rect = tile && visibleSourceRect();
  coveredTile = tile && rect && reusableTile(tile, rect) ? tile : null;
  if (!tile || !rect) return false;
  if (!developEdges) return covers(tile, rect);
  if (!developEdges.covers(rect)) return false;
  if (follow) developEdges.follow(rect);
  return true;
}
function checkTileCoverage() {
  if (!visibleTile || !zoom) return;
  if (tileCoversView(visibleTile, true)) {
    clearTimeout(panTimer);
    panTimer = undefined;
  } else if (!panTimer) {
    panTimer = setTimeout(() => { panTimer = undefined; develop.refreshViewport(); }, 0);
  }
}
function clearDevelopRegion() {
  if (!visibleTile && !parkedTile && panTimer === undefined) return;
  developEdges?.clear();
  developEdges = createEdges = undefined;
  visibleTile = coveredTile = null;
  parkedTile = null;
  sharpTile = false;
  clearTimeout(panTimer);
  panTimer = undefined;
  const image = $('develop-region');
  image.hidden = true;
  image.removeAttribute('src');
  regionSource.clear();
}
const develop = createDevelop({
  async addedPhoto(id) {
    await loadFolders();
    await refresh(id);
    $('status').textContent = t('AIノイズ除去した写真をカタログに追加しました。');
  },
  invoke, error: showError,
  clearRegion: clearDevelopRegion,
  restoreRegion() {
    if (!parkedTile || !tileCoversView(parkedTile)) return false;
    visibleTile = parkedTile;
    parkedTile = null;
    sharpTile = true;
    placeTile(visibleTile);
    $('develop-region').hidden = false;
    developEdges = createEdges?.();
    developEdges?.prepare();
    return true;
  },
  viewport: visibleOnly => visibleSourceRect(!visibleOnly),
  zoomTarget: idle => !zoom && nativeCrop && !document.hidden
    ? zoomTarget($('full-image'), nativeCrop, loupePointer, parkedTile, idle ? 'idle' : undefined) : undefined,
  extendRegion() {
    const view = developEdges && visibleSourceRect();
    if (!view || !developEdges) return false;
    return developEdges.extend(view);
  },
  checkCoverage: checkTileCoverage,
  async showRegion(result, current, mode, request) {
    const draft = mode === 'draft', park = mode === 'warm';
    const rect = result.region;
    if (!rect) return false;
    if (draft && Math.max(result.info.width, result.info.height) > 384) return false;
    const skip = draft ? Math.max(Math.ceil(rect[2] / result.info.width), Math.ceil(rect[3] / result.info.height)) : 1;
    if (result.info.width !== Math.ceil(rect[2] / skip) || result.info.height !== Math.ceil(rect[3] / skip)) return false;
    const candidate = new PreviewSource();
    try {
      // A pan can reverse while the worker or decoder is busy. Only a pan
      // keeps the same edits, so never suppress a new slider result here.
      if (mode === 'pan' && sharpTile && tileCoversView()) return true;
      const decoded = new Image();
      decoded.src = candidate.get(result);
      await decoded.decode();
      if (!current() || (park ? zoom : !zoom) || !nativeCrop || $('full-image').hidden) return false;
      if (mode === 'pan' && sharpTile && tileCoversView()) return true;
      const image = $('develop-region');
      const replacing = !!visibleTile;
      clearDevelopRegion();
      if (request) {
        const crop = nativeCrop, version = result.source_version;
        createEdges = () => new ViewportEdges($('full-image'), image, rect, crop, version, request);
      }
      regionSource = candidate;
      image.src = decoded.src;
      if (park) {
        parkedTile = rect;
        image.hidden = true;
        return true;
      }
      visibleTile = rect;
      sharpTile = !draft;
      developEdges = createEdges?.();
      // Give consecutive slider edits priority over fetching offscreen pixels.
      if (mode === 'sharp') developEdges?.prepare(replacing ? 400 : undefined);
      placeTile(rect);
      image.hidden = false;
      checkTileCoverage();
      return true;
    } finally { if (regionSource !== candidate) candidate.clear(); }
  },
  fitPreviewBound(size, renderedBound = 1600, estimate = false) {
    if (zoom) return 0;
    let needed = fitLongEdge * window.devicePixelRatio;
    if (size && estimate && needed) {
      needed *= renderedBound / Math.max(size.width, size.height);
    } else if (size || !needed) {
      const photo = size ?? $('full-image');
      if (!photo.width || !photo.height) return 0;
      const view = loupeViewport();
      const scale = Math.min(view.width / photo.width, view.height / photo.height) * window.devicePixelRatio;
      if (size && !estimate && scale <= 1) return renderedBound;
      needed = scale * (size ? renderedBound : Math.max(photo.width, photo.height));
    }
    if (needed <= 1600) return 1600;
    return needed <= 4096 ? Math.ceil(needed / 128) * 128 : 0;
  },
  photoInfo: photoJob,
  selectedKey: () => items[selected] ? sourceKey(items[selected]) : null,
  selectedIds,
  compare(result,mode){
    const image=$('compare-image');
    if (!result && image.hidden) return;
    const src = result && comparisonSource.get(result);
    if (!result) comparisonSource.clear();
    if (src && !image.hidden && image.getAttribute('src') === src && $('image-area').dataset.compare === mode) return;
    image.hidden=!result; $('image-area').dataset.compare=result?mode:'';
    if (result && src) {
      image.width = result.info.width; image.height = result.info.height;
      if (image.getAttribute('src') !== src) image.src = src;
      zoom = 0;
    } else image.removeAttribute('src');
    applyZoom();
  },
  placeholder(item, current) {
    nativeCrop = null;
    const key = item && itemKey(item);
    const image = $('full-image');
    image.onload = image.onerror = null;
    if (key && key === libraryImageKey && !image.hidden) {
      // A fitted Library placeholder uses source coordinates for zoom. Develop
      // measures its first gesture against the actual preview until RAW is ready.
      if (!zoom && currentPreview) {
        image.width = currentPreview.render_width;
        image.height = currentPreview.render_height;
      }
      return;
    }
    visibleDevelopSource.clear();
    currentPreview = null;
    const preview = key && (largePreviews.get(`${key}:1600`) || readyThumbnails.get(key));
    if (preview && item) {
      currentPreview = preview;
      setPreviewImage(preview, key);
      image.alt = item.name;
      $('view-message').hidden = true;
    } else {
      libraryImageKey = null;
      image.hidden = true;
      image.removeAttribute('src');
      if (item) {
        const showThumbnail = (frame: Preview) => {
          if (!current() || currentPreview || key !== itemKey(item)) return;
          currentPreview = frame;
          setPreviewImage(frame, key);
          image.alt = item.name;
          $('view-message').hidden = true;
        };
        thumbnail(item, false, showThumbnail).then(showThumbnail).catch(() => {});
      }
    }
  },
  async showStored(item, revision, current) {
    const preview = await invoke('stored_develop_preview', {id:item.id, revision, navigation:true});
    if (!preview || !current()) return;
    const src = convertFileSrc(preview.path);
    const image = $('full-image');
    if (image.src === src) return;
    const decoded = new Image();
    decoded.crossOrigin = 'anonymous';
    decoded.src = src;
    await decoded.decode();
    if (!current()) return;
    visibleDevelopSource.clear();
    currentPreview = {...preview, bound:1600};
    setPreviewImage(currentPreview, itemKey(item));
    image.alt = item.name;
    $('view-message').hidden = true;
  },
  async show(result, interactive, current, recipe, mode) {
    const candidate = new PreviewSource();
    const src = candidate.get(result);
    const image = $('full-image');
    // WebKit can evict a large disk preview between decode and display. For an
    // unchanged edit, upgrade in place and keep the fitted image for the navigator.
    const previous = mode === 'upgrade' && !result.blob && !image.hidden && currentPreview?.inline_image &&
      result.source_version && currentPreview.version === result.source_version &&
      (currentPreview.navigatorSrc || currentPreview.width < result.info.width) ? currentPreview : null;
    const decoded = previous ? image : new Image();
    if (!previous) decoded.crossOrigin = 'anonymous';
    if (decoded.getAttribute('src') !== src) decoded.src = src;
    let ready = false;
    try {
      await decoded.decode();
      ready = current();
    } finally {
      if (!ready) {
        candidate.clear();
        if (previous && previous === currentPreview && image.getAttribute('src') === src && previous.inline_image)
          image.src = previous.inline_image;
      }
    }
    if (!ready) return false;
    if (mode !== 'overview') clearDevelopRegion();
    nativeCrop = previewCrop(result, recipe);
    sourcePixels = result.base.source_width * result.base.source_height;
    if (!previous) {
      visibleDevelopSource.clear();
      visibleDevelopSource = candidate;
    }
    // Fit and zoom share the exact RAW crop. Rounded preview pixels would shift the frame on upgrade.
    const displayScale = !nativeCrop && interactive && currentPreview
      ? Math.max(currentPreview.render_width, currentPreview.render_height) / Math.max(result.info.width, result.info.height) : 1;
    const sameAspect = !nativeCrop && interactive && currentPreview && Math.abs(result.info.height - result.info.width * currentPreview.render_height / currentPreview.render_width) <= 1;
    currentPreview = { path: result.path, inline_image: src, width: result.info.width, height: result.info.height,
      version: result.source_version, navigatorSrc: previous?.navigatorSrc ?? previous?.inline_image,
      render_width: nativeCrop?.[2] ?? Math.round(result.info.width * displayScale),
      render_height: nativeCrop?.[3] ?? (sameAspect ? currentPreview!.render_height : Math.round(result.info.height * displayScale)), bound: 1600 };
    image.alt = items[selected]?.name || t("現像プレビュー");
    $('view-message').hidden = true;
    image.onload = () => { $('view-message').hidden = true; };
    image.onerror = () => { $('view-message').textContent = t("現像画像を読み込めません"); $('view-message').hidden = false; };
    setPreviewImage(currentPreview);
    showDevelopNavigator();
    return true;
  },
  synced(ids, adjusted) {
    const targets = new Set(ids);
    for (const id of targets) adjustedPhotos.delete(id);
    for (const id of adjusted) adjustedPhotos.add(id);
    invalidatePhotoPreviews(targets);
  },
  saved(id, refreshPreview, recipe) {
    workspaceWarning.dismiss();
    updateAdjustmentBadge(id, recipe);
    if (refreshPreview) invalidatePhotoPreviews(new Set([id]));
  },
});
function updateAdjustmentBadge(id: number, {settings, defaults}: Pick<Recipe, 'settings' | 'defaults'>) {
  const adjusted = (Object.keys(defaults) as (keyof typeof defaults)[])
    .some(key => JSON.stringify(settings[key]) !== JSON.stringify(defaults[key]));
  if (adjustedPhotos.has(id) === adjusted) return;
  if (adjusted) adjustedPhotos.add(id); else adjustedPhotos.delete(id);
  scheduleDraw();
}
function invalidatePhotoPreviews(ids: Set<number>) {
  // In-flight results keep their old key and cannot replace the newly saved recipe.
  for (const id of ids) developVersions.set(id, (developVersions.get(id) || 0) + 1);
  for (const cache of [thumbnailRequests, readyThumbnails, largePreviews]) {
    for (const key of cache.keys()) if (ids.has(parseInt(key, 10))) cache.delete(key);
  }
  scheduleDraw();
  if (!develop.active && items[selected] && ids.has(items[selected].id)) showLibraryNavigator(items[selected]);
}
let rotating = false;
async function rotatePhoto(turns: number, item = items[selected]) {
  if (!item || rotating || !await allowChange()) return;
  if (develop.active) { develop.rotate(turns); return; }
  rotating = true;
  if (viewMode === 'grid') drawGrid();
  for (const button of $('photo-rotation').querySelectorAll('button')) button.disabled = true;
  let saved = false;
  try {
    const recipe = await invoke('get_develop', {id:item.id});
    const settings = structuredClone(recipe.settings);
    rotatePhotoSettings(settings, turns);
    await invoke('save_develop', {id:item.id, settings, expectedRevision:recipe.revision,
      steps:[{settings, label:turns === 1 ? t("時計回りに90度回転") : t("反時計回りに90度回転")}],
      undo:[...(recipe.undo || []), recipe.settings].slice(-10)});
    saved = true;
    updateAdjustmentBadge(item.id, {settings, defaults: recipe.defaults});
    await invoke('refresh_library_preview', {id:item.id});
    invalidatePhotoPreviews(new Set([item.id]));
    if (review.active) syncReview();
    if (items[selected]?.id === item.id && !develop.active) {
      updateSelection();
      if (pendingPhotoAnchor) {
        const {x, y} = pendingPhotoAnchor;
        Object.assign(pendingPhotoAnchor, turns === 1 ? {x:1-y, y:x} : {x:y, y:1-x});
      }
      await displayPhoto();
    }
  } catch (failure) {
    showError(saved ? t("回転は保存済みですが、表示を更新できませんでした。{0}", failure) : failure);
  } finally {
    rotating = false;
    if (viewMode === 'grid') drawGrid();
    for (const button of $('photo-rotation').querySelectorAll('button')) button.disabled = false;
  }
}
const photoExport = createPhotoExport({
  async selectedItems(ids) {
    const current = items[selected];
    if (ids.length === 1 && current?.id === ids[0]) return [current];
    const byId = new Map(items.map(item => [item.id, item]));
    return Promise.all(ids.map(async id => byId.get(id) ?? (await invoke('detail', {id})).item));
  },
  adjusted: id => adjustedPhotos.has(id),
  async loadPreview(item, large, edited) {
    if (!large) return thumbnail(item);
    if (!edited) return largeJob(item, 1600);
    const id = item.id;
    const recipe = await invoke('get_develop', {id});
    const stored = await invoke('stored_develop_preview', {id, revision: recipe.revision});
    if (stored) return stored;
    const frame = await invoke('develop_preview', {id, settings: recipe.settings, bound: 1600});
    return {
      path: frame.path, inline_image: frame.inline_image, blob: frame.blob,
      width: frame.base.source_width, height: frame.base.source_height,
      render_width: frame.info.width, render_height: frame.info.height,
    };
  },
  prepare: allowChange, error: showError, remove: removeLibraryItems, relink: async selection => { await relinkFolder(selection); } });
const review = createReview({
  preview: largeJob, src: convertFileSrc, key: itemKey,
  activate: id => selectPhoto(items.findIndex(item => item.id === id), { reviewFocus: true }),
  async remove(id) {
    if (selectedPhotos.size <= 1 || !await allowChange()) return;
    selectedPhotos.delete(id);
    if (items[selected]?.id === id) selected = items.findIndex(item => selectedPhotos.has(item.id));
    updateSelection(); syncReview(); draw();
  },
  menu(id, event) { photoMenu(items.findIndex(item => item.id === id), event).catch(showError); },
  next: id => navigate(1, id), zoomed: updateZoomControls, navigation: updateNavigation,
});
function syncReview(replaceActive = false) {
  if (review.active) {
    review.update(items.filter(item => selectedPhotos.has(item.id)), items[selected]?.id, replaceActive);
  }
}

async function photoMenu(index: number, event: { preventDefault(): void; currentTarget: EventTarget | null; clientX?: number; clientY?: number }) {
  event.preventDefault();
  if (photoExport.busy || !items[index]) return;
  const tile = event.currentTarget instanceof HTMLElement ? event.currentTarget : null;
  const rect = tile?.getBoundingClientRect();
  const id = items[index].id;
  if (!selectedPhotos.has(id) && !await selectPhoto(index)) return;
  photoExport.menu({ kind: 'photos', id, ids: selectedIds() }, (event.clientX ?? 0) || rect?.left || 0, (event.clientY ?? 0) || rect?.bottom || 0, tile ?? grid);
}
$('viewer').addEventListener('contextmenu', event => {
  const image = $('full-image');
  const rect = image.getBoundingClientRect();
  if (!image.hidden && event.clientX >= rect.left && event.clientX < rect.right &&
      event.clientY >= rect.top && event.clientY < rect.bottom) {
    void photoMenu(selected, event).catch(showError);
  }
});
$('viewer').addEventListener('keydown', event => {
  if (event.target === $('viewer') && (event.key === 'ContextMenu' || (event.shiftKey && event.key === 'F10'))) {
    void photoMenu(selected, event).catch(showError);
  }
});

async function relinkFolder(selection: FolderSelection) {
  if (!await allowChange()) return null;
  const dialog = $('relink-dialog');
  const cancel = () => invoke('cancel_scan').catch(showError);
  $('relink-cancel').onclick = cancel;
  dialog.oncancel = event => { event.preventDefault(); void cancel(); };
  document.body.dataset.catalogBusy = 'true';
  dialog.showModal();
  let report: Commands['relink_folder']['result'];
  try {
    report = await invoke('relink_folder', { selection });
  } finally {
    delete document.body.dataset.catalogBusy;
    dialog.close();
  }
  if (!report) return null;
  if (report.linked > 0) {
    libraryImageKey = null; readyThumbnails.clear(); thumbnailRequests.clear(); largePreviews.clear(); photoMetadata.clear();
    const sourceRoots = selection.kind === 'parent' ? selection.root_ids : [selection.root_id];
    if (rootId !== null && sourceRoots.includes(rootId)) {
      rootId = null; folderPath = null; allFoldersSelected = false;
      $('title').textContent = t('すべての写真');
    }
    await loadFolders();
    await refresh(report.first_id, true);
  }
  $('status').textContent = t('再接続 {0}枚・見つからない原本 {1}枚・候補の競合 {2}枚', report.linked, report.not_found, report.conflicts);
  if (report.unreadable) $('status').textContent += t('・読み取り不可 {0}件', report.unreadable);
  return report;
}
async function removeLibraryItems(selection: CatalogRemoval, mode: 'catalog' | 'disk') {
  if (!await allowChange()) return;
  const folderName = selection.kind === 'photos' ? '' : displayFolderPath(selection.kind === 'parent' ? selection.path
    : selection.path || roots.find(root => root.id === selection.root_id)?.path || '');
  const target = selection.kind === 'photos' ? t('{0}枚の写真', selection.ids.length) : t('フォルダー「{0}」内のすべての写真（サブフォルダーを含む）', folderName);
  let plan: TrashPlan | undefined;
  confirmingChange = true;
  try {
    if (mode === 'disk') {
      plan = await invoke('plan_disk_removal', { selection });
      if (!plan.ids.length) { $('status').textContent = t('削除する登録写真がありません。'); return; }
      const [firstId] = plan.ids;
      const selected = selection.kind !== 'photos'
        ? t('フォルダー「{0}」内の登録写真{1}枚（サブフォルダーを含む）', folderName, plan.ids.length)
        : plan.ids.length === 1 ? items.find(item => item.id === firstId)?.name || target : target;
      if (!await confirmDiscard(t('{0}の原本をゴミ箱に移動します。プレビュー、現像設定、編集履歴、評価もカタログから削除します。原本をゴミ箱から戻しても、これらの登録情報は戻りません。', selected), t('ディスクから削除'), t('ゴミ箱に移動'))) return;
    } else if (!await confirmDiscard(t('{0}をカタログから削除します。原本ファイルは削除しません。プレビュー、現像設定、編集履歴、評価などの登録情報は削除され、元に戻せません。', target), t('カタログから削除'), t('カタログから削除'))) return;
  } finally { confirmingChange = false; }
  await executeLibraryRemoval(selection, plan);
}

async function executeLibraryRemoval(selection: CatalogRemoval, plan?: TrashPlan, generation?: number) {
  const priorInert = $('app-shell').inert;
  document.body.dataset.catalogBusy = 'true';
  $('app-shell').inert = true;
  ++epoch; ++selectionEpoch; ++viewEpoch; ++qualityEpoch;
  libraryZoom.clear();
  clearTimeout(searchTimer);
  thumbnailJobs.clear();
  let failure: unknown, status = '', problems = '';
  let result: {removed:number; failed?:number; errors?:string[]} = {removed:0};
  try {
    await developSelectionTask;
    await develop.select(null);
    await invoke('set_develop_prefetch', { ids: [] });
    if (plan) {
      $('status').textContent = t('ゴミ箱に移動しています…');
      const report = await invoke('trash_photos', { plan });
      result = report;
      status = t('ゴミ箱に移動した写真：{0}枚、移動できなかった写真：{1}枚', report.removed, report.failed);
      problems = report.errors.map(errorText).join('\n');
    } else {
      const count = await invoke('remove_from_catalog', { selection, generation });
      result = {removed:count};
      status = t('{0}枚をカタログから削除しました。原本は残しています。', count);
    }
    if (selection.kind !== 'photos') {
      allFoldersSelected = false;
      rootId = null; folderPath = null;
      $('title').textContent = t('すべての写真');
    }
    if (aiIds.length) $('title').textContent = t('すべての写真');
    aiIds = []; $('ai-selection').hidden = true;
  } catch (error) { failure = error; }
  finally {
    libraryImageKey = null; readyThumbnails.clear(); thumbnailRequests.clear(); largePreviews.clear(); photoMetadata.clear();
    delete document.body.dataset.catalogBusy;
    $('app-shell').inert = priorInert;
  }
  try { await loadFolders(); await refresh(null, true); await developSelectionTask; }
  catch (error) {
    if (failure) throw failure;
    showError(error);
    return {...result, ui_updated:false, ui_error:String(error)};
  }
  if (failure) throw failure;
  $('status').textContent = status;
  if (problems) showError(problems);
  return {...result, ui_updated:true};
}
async function setModule(name: Module, throwErrors = false) {
  const isDevelop = name === 'develop';
  if (develop.active === isDevelop || !await allowChange()) return;
  workspaceWarning.dismiss();
  if (!isDevelop && items[selected]) {
    confirmingChange = true;
    const wasInert = $('app-shell').inert;
    $('app-shell').inert = true;
    $('status').textContent = t("ライブラリのプレビューを更新中…");
    try {
      // Leaving Develop ends this edit session, even when the photo stays selected.
      await invoke('refresh_library_preview', {id:items[selected].id});
      invalidatePhotoPreviews(new Set([items[selected].id]));
    } catch (failure) {
      if (throwErrors) throw failure;
      showError(failure);
      return;
    } finally {
      confirmingChange = false;
      $('app-shell').inert = wasInert;
      $('status').textContent = t("{0}枚を読み込み済み", items.length);
    }
  }
  sidebarVisible[develop.active ? 'develop' : 'library'] = !$('sidebar').hidden;
  selectionTarget = 'photos';
  ++selectionIntent;
  $('sidebar').hidden = !sidebarVisible[name];
  updatePanelButton('sidebar');
  ++viewEpoch; ++qualityEpoch;
  libraryZoom.clear();
  if (!isDevelop) { $('full-image').hidden = true; visibleDevelopSource.clear(); clearDevelopRegion(); }
  $('library-inspector').hidden = true;
  document.body.classList.toggle('develop-mode', isDevelop);
  switchSidebarHeights(isDevelop);
  $('toggle-folder-search').setAttribute('aria-expanded', String(!!$('folder-search').value));
  for (const module of ['library', 'develop']) {
    const button = $('module-' + module);
    if (module === name) button.setAttribute('aria-current', 'page'); else button.removeAttribute('aria-current');
  }
  document.title = 'OpenRoom — ' + (isDevelop ? t("現像") : t("ライブラリ"));
  void setWindowTitle(document.title).catch(showError);
  $('high-quality').hidden = !isDevelop;
  if (isDevelop) {
    $('view-message').hidden = true;
    review.show('', [], null);
  }
  const activation = develop.activate(isDevelop, items[selected] || null);
  if (isDevelop) await setViewMode('loupe', true);
  await activation;
  updateDevelopPrefetch();
  updatePanelButton(isDevelop ? 'develop-panel' : 'library-inspector');
  if (!isDevelop) {
    if (items[selected]) showLibraryNavigator(items[selected]);
    await setViewMode('loupe', true);
  }
}
$('module-library').onclick = () => setModule('library');
$('module-develop').onclick = () => setModule('develop');
$('catalog-location').onclick = () => invoke('reveal_catalog').catch(showError);
async function saveCatalogCopy() {
  if (importBusy() || !await allowChange()) return;
  try {
    const path = await invoke('save_catalog_copy');
    if (path) $('status').textContent = t("カタログのコピーを保存しました：{0}", path);
  } catch (failure) { showError(failure); }
}

async function switchCatalog(create: boolean) {
  if (importBusy() || document.body.dataset.catalogBusy) return;
  if (!await allowChange()) return;
  document.body.dataset.catalogBusy = 'true';
  $('workspace').inert = true; $('module-bar').inert = true; $('filmstrip').inert = true;
  $('catalog-setup-new').disabled = true; $('catalog-setup-open').disabled = true;
  setupWarning.dismiss();
  let restarting = false;
  try {
    const path = await invoke('choose_catalog', { create });
    if (path) {
      $('status').textContent = t("カタログを切り替えています：{0}", path);
      rememberOpenPhoto();
      await invoke('restart_catalog'); restarting = true;
    }
  } catch (failure) {
    if ($('catalog-setup').hidden) showError(failure);
    else setupWarning.show(failure);
  }
  finally {
    if (!restarting) {
      delete document.body.dataset.catalogBusy;
      $('workspace').inert = false; $('module-bar').inert = false; $('filmstrip').inert = false;
      $('catalog-setup-new').disabled = false; $('catalog-setup-open').disabled = false;
    }
  }
}
$('catalog-open').onclick = () => switchCatalog(false);
$('catalog-new').onclick = () => switchCatalog(true);
$('catalog-setup-new').onclick = () => switchCatalog(true);
$('catalog-setup-open').onclick = () => switchCatalog(false);

function remember<K, V>(map: Map<K, V>, key: K, value: V, limit: number) {
  map.set(key, value);
  if (map.size > limit) map.delete(map.keys().next().value!);
  return value;
}
function showError(error: unknown) {
  workspaceWarning.show(error);
}
function confirmDiscard(message: string, title = t('未保存の変更'), action = t('変更を破棄'), timeout?: number, signal?: AbortSignal) {
  if (signal?.aborted) return Promise.resolve(false);
  const dialog = $('discard-dialog');
  dialog.querySelector('h2')!.textContent = title;
  dialog.querySelector('button[value="discard"]')!.textContent = action;
  $('discard-message').textContent = message;
  dialog.returnValue = 'cancel';
  return new Promise<boolean>(resolve => {
    dialog.showModal();
    const cancel = () => { if (dialog.open) dialog.close('cancel'); };
    const timer = timeout && setTimeout(cancel, timeout);
    signal?.addEventListener('abort', cancel, {once:true});
    dialog.addEventListener('close', () => {
      clearTimeout(timer);
      signal?.removeEventListener('abort', cancel);
      resolve(dialog.returnValue === 'discard');
    }, { once: true });
  });
}
let confirmingChange = false;
async function allowChange() {
  if (photoExport.busy || saving || rotating || confirmingChange || document.body.dataset.catalogBusy) return false;
  confirmingChange = true;
  try {
    if (metadataDirty && !await confirmDiscard(t("未保存のタグ・評価・メモを破棄しますか？"))) return false;
    if (!await develop.allowChange()) return false;
    metadataDirty = false;
    return true;
  } catch (error) { showError(error); return false; }
  finally { confirmingChange = false; }
}

let colorRefreshTimer: ReturnType<typeof setTimeout> | undefined;
function refreshColorResults() {
  if (!libraryFilters.query().photo_color || colorRefreshTimer !== undefined) return;
  colorRefreshTimer = setTimeout(() => {
    colorRefreshTimer = undefined;
    if (libraryFilters.query().photo_color && !develop.active && !develop.dirty && !metadataDirty && !saving && !confirmingChange)
      void refresh(items[selected]?.id);
  }, 250);
}

function query(): Query {
  return {
    ...libraryFilters.query(),
    ids: aiIds,
    text: $('search').value,
    root_id: rootId,
    folder: folderPath,
    rating: $('rating-filter').value === '' ? null : Number($('rating-filter').value),
    sort: $('sort').value,
    descending: $('descending').getAttribute('aria-pressed') === 'true',
  };
}
function filterState() {
  return { library:libraryFilters.snapshot(), rootId, folderPath, allFoldersSelected, aiIds: [...aiIds], text: $('search').value,
    rating: $('rating-filter').value, sort: $('sort').value,
    descending: $('descending').getAttribute('aria-pressed'), title: $('title').textContent };
}
function restoreFilters() {
  if (!appliedFilters) return;
  ({ rootId, folderPath, allFoldersSelected } = appliedFilters);
  aiIds = appliedFilters.aiIds || [];
  $('ai-selection').hidden = !aiIds.length;
  for (const [id, key] of [['search', 'text'], ['rating-filter', 'rating'], ['sort', 'sort']] as const) $(id).value = appliedFilters[key];
  $('descending').setAttribute('aria-pressed', appliedFilters.descending ?? 'false');
  $('descending').textContent = appliedFilters.descending === 'true' ? '↓' : '↑';
  $('title').textContent = appliedFilters.title;
  libraryFilters.restore(appliedFilters.library);
  renderFolders();
}
function updateEmpty() {
  const empty = !items.length && !loading;
  $('empty').hidden = !empty;
  $('empty-title').textContent = roots.length ? t("該当する写真がありません") : t("写真またはフォルダーを読み込んでください");
  $('empty-description').textContent = roots.length ? t("検索条件を変えるか、フォルダを再読み込みしてください。") : t("原本を移動せず、写真をカタログで管理できます。");
  $('empty-add').hidden = roots.length > 0;
}
async function refresh(keepId: number | null = null, throwErrors = false, { restoreDevelop = false, retainSelection = review.active } = {}) {
  clearTimeout(searchTimer);
  if (!await allowChange()) { restoreFilters(); return; }
  appliedFilters = filterState();
  const wanted = new Set(keepId && retainSelection && selectedPhotos.size > 1 ? selectedPhotos : undefined);
  const fallbackIndex = develop.active && items[selected]?.id === keepId ? selected : 0;
  const token = ++epoch;
  ++selectionIntent;
  ++viewEpoch;
  libraryZoom.clear();
  invoke('cancel_preview').catch(showError);
  items = [];
  adjustedPhotos.clear();
  cursor = null;
  hasMore = true;
  loading = false;
  selected = -1; selectedPhotos.clear();
  viewport.scrollTop = 0;
  filmstrip.scrollLeft = 0;
  clearTiles();
  thumbnailJobs.clear();
  updateSelection();
  const selection = selectionEpoch;
  workspaceWarning.dismiss();
  $('result-count').textContent = t("検索中…");
  libraryFilters.refresh();
  // A pending edit in the search box must never be paired with the previous cursor.
  pageQuery = query();
  await more(token, throwErrors);
  if (token !== epoch) return;
  const found = new Set<number>();
  if (keepId) {
    wanted.add(keepId);
    if (pageQuery.ids.length) {
      const scope = new Set(pageQuery.ids);
      for (const id of wanted) if (!scope.has(id)) wanted.delete(id);
    }
    let count = wanted.size;
    let pageItems = items, checked = 0;
    while (token === epoch && selection === selectionEpoch) {
      if (pageItems !== items) { // A stale cursor replaced the previously loaded pages.
        pageItems = items; checked = 0; found.clear();
      }
      const firstPage = checked === 0;
      for (; checked < items.length; checked++) {
        const id = items[checked].id;
        if (wanted.has(id)) found.add(id);
      }
      if (!hasMore) break;
      // Larger selections exceed the catalog's ID filter limit. Read until all match or the pages end.
      if (firstPage && found.size < wanted.size && wanted.size <= 10000) {
        count = await invoke('count', { query: { ...pageQuery, ids: [...wanted] } });
        if (selection !== selectionEpoch) break;
      }
      if (found.size >= count && (found.has(keepId) || items.length > fallbackIndex)) break;
      await more(token, throwErrors);
    }
    if (token !== epoch) return;
  }
  if (items.length && selection === selectionEpoch) {
    const kept = items.findIndex(item => item.id === keepId);
    if (restoreDevelop && kept >= 0 && !items[kept].missing) await setModule('develop');
    const retained = kept < 0 && found.size ? items.findIndex(item => found.has(item.id)) : kept;
    await selectPhoto(retained >= 0 ? retained : Math.min(fallbackIndex, items.length - 1));
    if (token !== epoch) return;
    if (found.size > 1) {
      for (const id of found) selectedPhotos.add(id);
      updateSelectionCount(); draw();
    }
  }
  syncReview();
}
function updateResultCount() {
  const page = items;
  const show = (n: number) => { $('result-count').textContent = t("{0}枚の写真", n.toLocaleString()); };
  // A complete result already contains the exact count, including a search with no matches.
  if (!cursor) { show(page.length); return; }
  invoke('count', { query: pageQuery }).then(count => {
    if (page === items && cursor) show(count);
  }).catch(error => { if (page === items && cursor) showError(error); });
}
function staleCursor(error: unknown) {
  return String(error).includes('stale or incompatible cursor; restart pagination');
}
function more(token = epoch, throwErrors = false): Promise<void> {
  if (token !== epoch || (!loading && !hasMore)) return Promise.resolve();
  if (!loading) pageTask = loadPage(token);
  const task = pageTask ?? Promise.resolve();
  return throwErrors ? task : task.catch(() => {});
}
async function loadPage(token: number) {
  loading = true;
  let appended = false;
  try {
    const requestedCursor = cursor;
    const result = await invoke('search', { query: pageQuery, cursor: requestedCursor }).catch(async error => {
      if (token !== epoch) return null;
      if (!requestedCursor || !staleCursor(error)) throw error;
      await restartPages(token);
      return null;
    });
    if (!result) return;
    if (token !== epoch) return;
    appended = requestedCursor !== null;
    items.push(...result.items);
    for (const id of result.adjusted_ids) adjustedPhotos.add(id);
    cursor = result.next;
    hasMore = Boolean(cursor);
    if (!appended || !cursor) updateResultCount();
    $('status').textContent = t("{0}枚を読み込み済み", items.length.toLocaleString());
  } catch (error) {
    if (token === epoch) {
      hasMore = false;
      if (!cursor) $('result-count').textContent = '';
      showError(error);
    }
    throw error;
  } finally {
    if (token === epoch) {
      loading = false; pageTask = null;
      updateEmpty();
      if (!hasMore) updateNavigation();
      draw(appended && !fullDrawPending);
    }
  }
}
async function restartPages(token: number) {
  const scope = pageQuery, loadedCount = items.length;
  const replacement: Photo[] = [], adjusted = new Set<number>();
  let next: Cursor | null = null;
  let retries = 0;
  // Rebuild offscreen; never mix catalog generations or discard an unsaved edit.
  while (token === epoch) {
    let page: Commands['search']['result'];
    try {
      page = await invoke('search', {query: scope, cursor: next});
    } catch (error) {
      if (token !== epoch) return;
      if (!next || !staleCursor(error)) throw error;
      replacement.length = 0;
      adjusted.clear();
      next = null;
      // Import/source updates can invalidate even a restarted page; avoid a tight retry loop.
      await new Promise(resolve => setTimeout(resolve, Math.min(++retries * 250, 1000)));
      continue;
    }
    if (token !== epoch) return;
    replacement.push(...page.items);
    for (const id of page.adjusted_ids) adjusted.add(id);
    next = page.next;
    if (!next || replacement.length > loadedCount) break;
  }
  if (token !== epoch) return;
  const activeId = items[selected]?.id;
  const kept = replacement.findIndex(item => item.id === activeId);
  if (activeId != null && kept < 0 && !await allowChange()) { hasMore = false; return; }
  if (token !== epoch) return;
  items = replacement;
  cursor = next;
  hasMore = Boolean(next);
  updateResultCount();
  selected = kept;
  const ids = new Set(items.map(item => item.id));
  for (const id of selectedPhotos) if (!ids.has(id)) selectedPhotos.delete(id);
  adjustedPhotos.clear();
  for (const id of adjusted) adjustedPhotos.add(id);
  if (activeId != null && kept < 0) {
    if (items.length) await selectPhoto(0);
    else updateSelection();
  }
  updateDevelopPrefetch();
  updateSelectionCount();
  updateNavigation();
  updateRatingStars();
  updatePhotoAttributes();
  syncReview();
  $('status').textContent = t("{0}枚を読み込み済み", items.length.toLocaleString());
}
function clearTiles() {
  gridTiles.end = filmTiles.end = 0;
  gridView.render(null); filmView.render(null);
}
function scheduleDraw() {
  fullDrawPending = true;
  scheduleScrollDraw();
}
function scheduleScrollDraw() {
  if (!drawFrame) drawFrame = requestAnimationFrame(() => {
    drawFrame = 0;
    draw(!fullDrawPending);
  });
}
function draw(scrollOnly = false) {
  // A synchronous draw already covers the queued refresh. Let the next scroll reuse these tiles.
  if (drawFrame) {
    cancelAnimationFrame(drawFrame);
    drawFrame = 0;
  }
  fullDrawPending = false;
  if (viewMode === 'grid') drawGrid(scrollOnly);
  if (!filmstrip.hidden) drawFilmstrip(scrollOnly);
  if (thumbnailJobs.size && !thumbnailPumpScheduled) pumpThumbnails();
}
const loadThumbnail: ThumbnailLoader = (item, complete, failed, alive, visible, repair) => {
  const key = itemKey(item);
  const cached = !repair && readyThumbnails.get(key);
  if (cached) { complete(cached); return; }
  const job = { item, key, token: epoch, complete, failed, alive, visible, repair };
  thumbnailJobs.add(job);
  // Both views enqueue their tiles during the same draw.
  if (!thumbnailPumpScheduled) {
    thumbnailPumpScheduled = true;
    queueMicrotask(() => { thumbnailPumpScheduled = false; pumpThumbnails(); });
  }
  return () => { thumbnailJobs.delete(job); };
};
function photoTile(index: number, film: boolean, style: CSSProperties) {
  const item = items[index];
  const range = film ? filmTiles : gridTiles;
  const key = itemKey(item);
  const tile = <PhotoTile key={key} photo={item} index={index} film={film} selected={selectedPhotos.has(item.id)} active={selected === index}
    adjusted={adjustedPhotos.has(item.id)} visible={() => index >= range.visibleStart && index < range.visibleEnd}
    style={film ? style : undefined} source={convertFileSrc} load={loadThumbnail} sizeLabel={bytes(item.size)}
    select={event => selectPhoto(index, event, film)} menu={event => { photoMenu(index, event).catch(showError); }}
    open={async preview => {
      if (items[index] !== item) return;
      if ((selected !== index || (!review.active && selectedPhotos.size > 1)) && !await selectPhoto(index)) return;
      if (viewMode === 'loupe' || !await allowChange() || items[selected] !== item) return;
      await setViewMode('loupe', true, key === itemKey(item) ? preview : null);
    }} />;
  if (film) return tile;
  return <div key={item.id} className="grid-cell" style={style}>
    {tile}
    {selected === index && <div className="grid-rotation" role="group" aria-label={t('写真の回転')}>
      <PhotoRotationButtons grid disabled={rotating} rotate={turns => rotatePhoto(turns, item)} />
    </div>}
  </div>;
}
function gridLayout() {
  const available = viewport.clientWidth;
  const columns = Math.max(1, Math.floor(available / Number($('tile-size').value)));
  const width = available / columns;
  return { columns, width, rowHeight: Math.max(170, Math.round(width)) };
}
function updateTileRange(range: typeof gridTiles, start: number, end: number, step: number, scrollOnly: boolean) {
  range.visibleStart = start;
  range.visibleEnd = end;
  // Keep one row ready ahead of the viewport, refreshing the two-row buffer only when needed.
  if (scrollOnly && range.first <= Math.max(0, start - step) && range.end >= Math.min(items.length, end + step)) return false;
  range.first = Math.max(0, start - 2 * step);
  range.end = Math.min(items.length, end + 2 * step);
  return true;
}
function drawGrid(scrollOnly = false) {
  const { columns, width, rowHeight } = gridLayout();
  const height = Math.ceil(items.length / columns) * rowHeight;
  const resized = gridViewportWidth !== viewport.clientWidth;
  if (!scrollOnly || resized) {
    gridViewportWidth = viewport.clientWidth;
    grid.style.setProperty('--thumb-height', `${rowHeight - 90}px`);
  }
  if (grid.style.height !== `${height}px`) grid.style.height = `${height}px`;
  const visibleStart = Math.floor(viewport.scrollTop / rowHeight) * columns;
  const visibleEnd = Math.ceil((viewport.scrollTop + viewport.clientHeight) / rowHeight) * columns;
  if (hasMore && !loading && viewport.scrollTop + viewport.clientHeight > height - 500) more();
  if (!updateTileRange(gridTiles, visibleStart, visibleEnd, columns, scrollOnly && !resized)) return;
  const tiles: ReactNode[] = [];
  for (let index = gridTiles.first; index < gridTiles.end; index++) tiles.push(photoTile(index, false, {
    width: `${width}px`, height: `${rowHeight}px`, left: `${index % columns * width}px`, top: `${Math.floor(index / columns) * rowHeight}px`,
  }));
  gridView.render(tiles);
}
function drawFilmstrip(scrollOnly = false) {
  const width = items.length * FILM_TILE_WIDTH;
  if (filmTrack.style.width !== `${width}px`) filmTrack.style.width = `${width}px`;
  if (revealFilmSelection) {
    revealFilmSelection = false;
    if (selected >= 0) ensureFilmVisible();
  }
  const visibleStart = Math.floor(filmstrip.scrollLeft / FILM_TILE_WIDTH);
  const visibleEnd = Math.ceil((filmstrip.scrollLeft + filmstrip.clientWidth) / FILM_TILE_WIDTH);
  if (hasMore && !loading && filmstrip.scrollLeft + filmstrip.clientWidth > width - 350) more();
  if (!updateTileRange(filmTiles, visibleStart, visibleEnd, 1, scrollOnly)) return;
  const tiles: ReactNode[] = [];
  for (let index = filmTiles.first; index < filmTiles.end; index++) tiles.push(photoTile(index, true, { left: `${index * FILM_TILE_WIDTH}px` }));
  filmView.render(tiles);
}
function ensureFilmVisible() {
  if (filmstrip.hidden) { revealFilmSelection = true; return; }
  const left = selected * FILM_TILE_WIDTH;
  if (left < filmstrip.scrollLeft) filmstrip.scrollLeft = left;
  else if (left + FILM_TILE_WIDTH > filmstrip.scrollLeft + filmstrip.clientWidth) filmstrip.scrollLeft = left + FILM_TILE_WIDTH - filmstrip.clientWidth;
}
function thumbnail(item: Photo, repair = false, showCamera?: (preview: Preview) => void) {
  const key = itemKey(item);
  const cached = !repair && readyThumbnails.get(key);
  if (cached) return Promise.resolve(cached);
  let request = thumbnailRequests.get(key);
  if (!request || (repair && request.first)) {
    const final = () => invoke('preview', { id: item.id, large: false });
    if (repair) {
      readyThumbnails.delete(key);
      request = { final: invoke('invalidate_library_preview', { id: item.id, bound: 384 }).then(final) };
    } else {
      const first = invoke('preview', { id: item.id, large: false, cameraFirst: true });
      request = { first, final: first.then(frame => frame.inline_image ? final() : frame) };
    }
    remember(thumbnailRequests, key, request, 600);
    const finish = (result?: Preview) => {
      if (thumbnailRequests.get(key) !== request) return;
      thumbnailRequests.delete(key);
      if (result) remember(readyThumbnails, key, result, 600);
    };
    request.final.then(finish, () => finish());
  }
  if (showCamera) request.first?.then(frame => {
    if (frame.inline_image && thumbnailRequests.get(key) === request) showCamera(frame);
  }).catch(() => {});
  return request.final;
}
function pumpThumbnails() {
  while (thumbnailWorkers < 8 && thumbnailJobs.size) {
    let job: ThumbnailJob | undefined;
    for (const candidate of thumbnailJobs) {
      if (candidate.visible()) { job = candidate; break; }
      if (!job && thumbnailWorkers < 2) job = candidate;
    }
    if (!job) return;
    thumbnailJobs.delete(job);
    const current = () => job.token === epoch && job.alive() && job.key === itemKey(job.item);
    if (!current()) continue;
    const cached = !job.repair && readyThumbnails.get(job.key);
    if (cached) { job.complete(cached); continue; }
    thumbnailWorkers++;
    const show = (result: Preview) => { if (current()) job.complete(result); };
    thumbnail(job.item, job.repair, show).then(show)
      .catch(error => { if (current()) job.failed(error); })
      .finally(() => { thumbnailWorkers--; pumpThumbnails(); });
  }
}

async function loadFolders() {
  const [catalogRoots, folders] = await Promise.all([invoke('roots'), invoke('folders')]);
  roots = catalogRoots;
  folderTrees = roots.map(root => ({root, node: {path: '', name: folderLabel(root.path), count: 0, children: new Map()}}));
  const byRoot = new Map(folderTrees.map(tree => [tree.root.id, tree]));
  let count = 0;
  for (const folder of folders) {
    if (!folder.path) count += folder.count;
    const tree = byRoot.get(folder.root_id);
    if (!tree) continue;
    let node = tree.node;
    if (folder.path) {
      const separator = tree.root.path.startsWith('/') ? '/' : '\\';
      const segments = folder.path.split(separator);
      for (const [index, name] of segments.entries()) {
        if (!node.children.has(name)) node.children.set(name, { path: segments.slice(0, index + 1).join(separator), name, count: 0, children: new Map() });
        node = node.children.get(name)!;
      }
    }
    node.count = folder.count;
  }
  $('catalog-count').textContent = count.toLocaleString();
  $('no-folders').hidden = roots.length > 0;
  renderFolders();
}
function renderFolders() {
  const filter = $('folder-search').value.toLocaleLowerCase();
  foldersView.render(<FolderTree trees={folderTrees} filter={filter} rootId={rootId} folderPath={folderPath} allSelected={allFoldersSelected} choose={chooseFolder} menu={(selection, event) => {
      event.preventDefault();
      if (document.body.dataset.catalogBusy || confirmingChange || photoExport.busy) return;
      const target = event.currentTarget as HTMLElement;
      const rect = target.getBoundingClientRect();
      photoExport.menu(selection, 'clientX' in event ? event.clientX : rect.left, 'clientY' in event ? event.clientY : rect.bottom, target.querySelector('button.folder-label') ?? target);
  }} />);
  $('all').classList.toggle('active', rootId === null);
}
function chooseFolder(root: Root, node: FolderNode) {
  selectionTarget = 'folders'; allFoldersSelected = false;
  aiIds = []; $('ai-selection').hidden = true;
  rootId = root.id; folderPath = node.path;
  $('title').textContent = t('フォルダー：{0}', node.name);
  renderFolders(); refresh();
}
async function selectAll() {
  if (selectingAll === selectionIntent) return;
  const intent = ++selectionIntent, token = epoch;
  selectingAll = intent;
  try {
    if (selectionTarget === 'folders' && !$('sidebar').hidden) {
      if (!roots.length || !await allowChange() || intent !== selectionIntent || token !== epoch) return;
      allFoldersSelected = true;
      aiIds = []; $('ai-selection').hidden = true;
      rootId = null; folderPath = null;
      $('title').textContent = t('すべてのフォルダー');
      renderFolders();
      await refresh(items[selected]?.id ?? null);
      return;
    }
    if (!items.length) return;
    // An explicit retry must not mistake a failed page for the end of the list.
    if (cursor && !hasMore) hasMore = true;
    workspaceWarning.dismiss();
    // Finish pagination before changing the selection; a failed fetch must not select only part of it.
    while (token === epoch && intent === selectionIntent && (loading || hasMore)) await more(token, true);
    if (token !== epoch || intent !== selectionIntent || cursor) return;
    selectedPhotos.clear();
    for (const item of items) selectedPhotos.add(item.id);
    updateSelectionCount();
    updateRatingStars(); updatePhotoAttributes(); syncReview(); draw();
  } finally { if (selectingAll === intent) selectingAll = null; }
}
async function showImportedRoots(roots: (Root & { folder?: string })[], firstId: number | null = null) {
  allFoldersSelected = false;
  aiIds = []; $('ai-selection').hidden = true;
  const single = roots.length === 1 ? roots[0] : null;
  rootId = single?.id ?? null;
  folderPath = single ? single.folder ?? '' : null;
  libraryFilters.clear();
  $('folder-search').value = '';
  const name = single?.folder
    ? single.folder.split(single.path.startsWith('/') ? '/' : '\\').at(-1)
    : single && folderLabel(single.path);
  $('title').textContent = name ? t("フォルダー：{0}", name) : t("すべての写真");
  await loadFolders();
  await refresh(firstId);
}
function setImportBusy(busy: boolean) {
  scanning = busy;
  for (const id of ['scan', 'add', 'add-small', 'empty-add'] as const) $(id).disabled = busy;
}
async function addPhotos() {
  if (scanning || !await allowChange()) return;
  setImportBusy(true);
  try {
    const result = await invoke('choose_photos');
    if (!result?.roots.length) return;
    await showImportedRoots(result.roots, result.ids[0]);
    $('status').textContent = t("{0}枚を追加・更新／読み込み済み{1}枚をスキップ{2}", result.report.indexed, result.report.unchanged, '');
    void preparePreviews(null, false, result.ids);
  } catch (error) { showError(error); }
  finally { setImportBusy(false); showPreviewProgress(); }
}
async function addFolder() {
  if (scanning || !await allowChange()) return;
  try {
    const roots = await invoke('choose_folder');
    if (!roots.length) return;
    await showImportedRoots(roots);
    await scan(roots);
  } catch (error) { showError(error); }
}
async function scan(targets: { id: number | null; folder?: string }[]) {
  if (!await allowChange() || scanning) return;
  setImportBusy(true);
  scanCancelled = false;
  $('progress').hidden = false;
  $('progress-text').textContent = t("フォルダを読み込み中…");
  try {
    for (const { id, folder } of targets) {
      const result = await invoke('scan', { rootId: id, folder });
      if (!result.cancelled && !scanCancelled) void preparePreviews(id, false, result.ids);
      if (result.indexed || result.missing) {
        libraryImageKey = null; thumbnailRequests.clear(); readyThumbnails.clear(); largePreviews.clear(); photoMetadata.clear();
      }
      await loadFolders();
      await refresh(items[selected]?.id);
      $('status').textContent = result.cancelled ? t("読み込みを中止しました") : t("{0}枚を追加・更新／読み込み済み{1}枚をスキップ{2}", result.indexed, result.unchanged, '');
      if (result.errors.length) showError(t("{0}件を読み込めませんでした。\n{1}", result.errors.length, result.errors.slice(0, 5).join('\n')));
      if (scanCancelled || result.cancelled) break;
    }
  } catch (error) { showError(error); }
  finally {
    setImportBusy(false);
    showPreviewProgress();
  }
}

async function selectPhoto(index: number, event: { reviewFocus?: boolean; metaKey?: boolean; ctrlKey?: boolean; shiftKey?: boolean } = {}, fromFilm = false) {
  const id = items[index]?.id;
  if (id == null) return false;
  if (review.active && event.reviewFocus && index === selected) return true;
  const toggle = event.metaKey || event.ctrlKey;
  if (!review.active && selected >= 0 && (toggle || (index === selected && !event.shiftKey))) {
    if (!await develop.allowChange() || items[index]?.id !== id) return false;
    if (!toggle) {
      if (selectedPhotos.size === 1 && selectedPhotos.has(id)) return true;
      selectedPhotos.clear();
    }
    if (selectedPhotos.has(id) && index !== selected) selectedPhotos.delete(id);
    else selectedPhotos.add(id);
    updateSelectionCount();
    draw();
    return true;
  }
  if (!await allowChange() || items[index]?.id !== id) return false;
  if (review.active && toggle && selectedPhotos.has(id) && index !== selected) {
    selectedPhotos.delete(id);
  } else {
    if (event.shiftKey && selected >= 0) {
      for (let n = Math.min(selected, index); n <= Math.max(selected, index); n++) selectedPhotos.add(items[n].id);
    } else if (!review.active) selectedPhotos.clear();
    selectedPhotos.add(id);
    selected = index;
  }
  ensureFilmVisible();
  updateSelection();
  syncReview(fromFilm);
  draw();
  if (viewMode === 'loupe') displayPhoto();
  return true;
}
function setInfo(detail: Detail) {
  const item = detail.item;
  setProperties($('selection-details'), {
    [t("ファイル名")]: item.name, [t("形式")]: item.extension.toUpperCase(), [t("容量")]: bytes(item.size),
    [t("更新日")]: new Date(item.modified / 1e6).toLocaleString(language), [t("保存場所")]: item.path,
  });
}
function setProperties(target: HTMLElement, fields: PhotoMetadata) {
  let view = detailViews.get(target);
  if (!view) { view = createView(target); detailViews.set(target, view); }
  view.render(<Properties fields={fields} />);
}
function photoJob(item: Photo) {
  const key = sourceKey(item);
  const cached = photoMetadata.get(key);
  if (cached) return cached;
  // A new native metadata request cancels its unfinished predecessor.
  if (pendingPhotoKey !== null) photoMetadata.delete(pendingPhotoKey);
  const request = invoke('photo_metadata', { id: item.id });
  pendingPhotoKey = key;
  remember(photoMetadata, key, request, 100);
  request.then(() => {
    if (photoMetadata.get(key) === request) pendingPhotoKey = null;
  }, () => {
    if (photoMetadata.get(key) === request) {
      photoMetadata.delete(key);
      pendingPhotoKey = null;
    }
  });
  return request;
}
function updateDevelopPrefetch() {
  const photo = items[selected];
  const ids = develop.active && photo && !photo.missing ? [photo.id] : [];
  void invoke('set_develop_prefetch', {ids}).catch(() => {});
  if (develop.active && selected >= 0 && selected + 3 >= items.length && hasMore && !loading) void more();
}
function selectedIds() {
  return selectedPhotos.size ? [...selectedPhotos] : items[selected] ? [items[selected].id] : [];
}
function updateSelectionCount() {
  const source = items[selected];
  const count = selectedPhotos.size || (source ? 1 : 0);
  $('export-selected').disabled = !count;
  $('selection-count').textContent = source ? t("/ {0}枚選択 /", count) : '';
  const targets = source ? selectedPhotos.size - Number(selectedPhotos.has(source.id)) : 0;
  develop.updateSyncSelection(source?.name ?? '', targets);
}
function updateSelection() {
  pendingPhotoAnchor = capturePhotoAnchor();
  const token = ++selectionEpoch;
  const item = items[selected];
  if (item) invoke('set_preview_photo', {id:item.id}).catch(showError);
  if (develop.active) developSelectionTask = develop.select(item || null);
  updateDevelopPrefetch();
  $('selection-empty').hidden = Boolean(item);
  $('selection-content').hidden = !item;
  updateSelectionCount();
  $('view-title').textContent = item?.name || '';
  updatePhotoAttributes();
  $('navigator-image').hidden = true;
  $('navigator-image').removeAttribute('src');
  $('navigator-viewport').hidden = true;
  $('navigator-empty').hidden = Boolean(item);
  setProperties($('selection-details'), {});
  setProperties($('photo-details'), {});
  metadataReady = false;
  setFormDisabled(true);
  updateRatingStars();
  updateNavigation();
  if (!item) {
    $('full-image').hidden = true;
    $('full-image').removeAttribute('src');
    $('view-message').hidden = true;
    syncReview();
    return;
  }
  $('selection-name').textContent = item.name;
  $('annotation-status').textContent = '';
  $('photo-status').textContent = t("撮影情報を読み込み中…");
  invoke('detail', { id: item.id }).then(detail => {
    if (token !== selectionEpoch) return;
    setInfo(detail);
    $('annotation-tags').value = detail.tags.join(', ');
    $('annotation-rating').value = String(detail.item.rating);
    $('annotation-memo').value = detail.memo;
    metadataReady = true;
    setFormDisabled(false);
    updateRatingStars();
  }).catch(error => { if (token === selectionEpoch) showError(error); });
  if (!develop.active) showLibraryNavigator(item);
  if (!$('library-inspector').hidden) loadPhotoInfo(item, token);
}
function showLibraryNavigator(item: Photo) {
  if (!navigatorVisible()) return;
  const token = selectionEpoch, key = itemKey(item);
  const current = () => token === selectionEpoch && !develop.active && navigatorVisible() && key === itemKey(item);
  thumbnail(item).then(preview => {
    if (!current()) return;
    const image = $('navigator-image');
    image.onload = () => { if (current()) image.hidden = false; };
    image.onerror = () => { if (current()) image.hidden = true; };
    const src = convertFileSrc(preview.path);
    if (image.getAttribute('src') !== src || (image.complete && !image.naturalWidth)) image.src = src;
    else if (image.complete) image.hidden = false;
  }).catch(() => {});
}
function showDevelopNavigator() {
  if (!navigatorVisible()) return;
  const image = $('full-image'), navigator = $('navigator-image');
  const src = currentPreview?.navigatorSrc ?? image.getAttribute('src');
  if (image.hidden || !src) return;
  navigator.onload = navigator.onerror = null;
  if (navigator.getAttribute('src') !== src) navigator.src = src;
  navigator.hidden = false;
}
function navigatorVisible() { return !$('sidebar').hidden && $('navigator-panel').open; }
function refreshNavigator() {
  if (develop.active) showDevelopNavigator();
  else if (items[selected]) showLibraryNavigator(items[selected]);
}
$('navigator-panel').addEventListener('toggle', refreshNavigator);
function updatePhotoAttributes() {
  const item = items[selected];
  $('photo-label').value = item?.label || '';
  for (const button of $('photo-flags').querySelectorAll('button')) {
    button.setAttribute('aria-pressed', String(Number(button.dataset.flag) === (item?.flag || 0)));
  }
}
function loadPhotoInfo(item: Photo, token = selectionEpoch) {
  photoJob(item).then(fields => {
    if (token !== selectionEpoch) return;
    setProperties($('photo-details'), fields);
    $('photo-status').textContent = Object.keys(fields).length ? '' : t("撮影情報はありません。");
  }).catch(() => { if (token === selectionEpoch) $('photo-status').textContent = t("撮影情報を取得できませんでした。"); });
}
function setFormDisabled(disabled: boolean) {
  for (const element of $('annotation-form').querySelectorAll<HTMLInputElement | HTMLTextAreaElement | HTMLButtonElement>('input,textarea,button')) element.disabled = disabled;
}
function updateRatingStars() {
  const item = items[selected];
  for (const button of $('rating-stars').querySelectorAll('button')) {
    button.classList.toggle('rated', Boolean(item) && Number(button.dataset.rating) <= item.rating);
    button.disabled = !metadataReady || saving;
    button.setAttribute('aria-pressed', String(Boolean(item) && Number(button.dataset.rating) <= item.rating));
  }
}
async function saveAnnotation(event?: Event) {
  event?.preventDefault();
  const item = items[selected];
  if (!item || !metadataReady || saving) return;
  const annotation = {
    tags: $('annotation-tags').value.split(/[,、]/).map(tag => tag.trim()).filter(Boolean),
    rating: Number($('annotation-rating').value), memo: $('annotation-memo').value,
  };
  saving = true;
  setFormDisabled(true);
  updateRatingStars();
  try {
    await invoke('annotate', { ids: [item.id], annotation });
    item.rating = annotation.rating;
    metadataDirty = false;
    $('annotation-status').textContent = t("保存しました");
    $('status').textContent = t("タグ・評価・メモを保存しました");
    syncReview(); draw();
    if ($('search').value || $('rating-filter').value !== '') {
      saving = false;
      await refresh(item.id);
    }
  } catch (error) {
    showError(error);
    $('annotation-status').textContent = t("保存できませんでした。編集内容を保持しています。");
  } finally { saving = false; setFormDisabled(!metadataReady); updateRatingStars(); }
}
function updateNavigation() {
  const index = review.comparing ? items.findIndex(item => item.id === review.candidateId) : selected;
  const previous = index - (items[index - 1]?.id === review.referenceId && review.comparing ? 2 : 1);
  const next = index + (items[index + 1]?.id === review.referenceId && review.comparing ? 2 : 1);
  $('film-previous').disabled = index < 0 || previous < 0;
  $('film-next').disabled = index < 0 || (next >= items.length && !hasMore);
  if (review.comparing) $('compare-promote').disabled = index < 0 || (index + 1 >= items.length && !hasMore);
}
async function setViewMode(mode: ViewMode, changeAllowed = false, tilePreview: Preview | null = null) {
  if (develop.active && mode !== 'loupe') { await setModule('library'); if (develop.active) return; }
  if (mode === 'compare' && review.comparing) return;
  if (!changeAllowed && !await allowChange()) return;
  if (mode === 'compare' || mode === 'survey') {
    if (selected >= 0) selectedPhotos.add(items[selected].id);
    if (selectedPhotos.size < 2 && items.length) {
      if (selected === items.length - 1 && hasMore) {
        const view = viewEpoch, intent = selectionIntent;
        await more();
        if (view !== viewEpoch || intent !== selectionIntent) return;
      }
      const other = items[selected + 1] || items[selected - 1];
      if (other) selectedPhotos.add(other.id);
    }
  }
  if (viewMode === 'grid' && mode !== 'grid') gridView.render(null);
  if (mode !== 'loupe' && viewMode === 'loupe') {
    libraryZoom.clear();
    zoom = 0;
    $('full-image').onload = $('full-image').onerror = null;
    $('full-image').removeAttribute('src');
    $('full-image').hidden = true;
    libraryImageKey = null;
    currentPreview = null;
  }
  viewMode = mode;
  $('viewport').hidden = mode !== 'grid';
  $('viewer').hidden = mode !== 'loupe';
  $('grid-tools').hidden = mode !== 'grid';
  $('loupe-tools').hidden = mode !== 'loupe' && mode !== 'compare';
  if (mode === 'compare' || mode === 'survey') review.show(mode, items.filter(item => selectedPhotos.has(item.id)), items[selected]?.id);
  else if (review.active) review.show('', [], null);
  updateSelectionCount();
  for (const id of ['grid', 'loupe', 'compare', 'survey']) {
    $(id + '-view').setAttribute('aria-pressed', String(mode === id));
  }
  toggleFilters(mode === 'grid');
  updateNavigation();
  ++viewEpoch;
  if (mode === 'loupe' && !develop.active) displayPhoto(tilePreview);
  else invoke('cancel_preview').catch(showError);
  if (mode === 'grid' && selected >= 0) {
    const columns = Math.max(1, Math.floor(viewport.clientWidth / Number($('tile-size').value)));
    const rowHeight = Math.max(170, Math.round(viewport.clientWidth / columns));
    viewport.scrollTop = Math.floor(selected / columns) * rowHeight;
  }
  draw();
}
async function largeJob(item: Photo, bound: number, retry = false, viewVersion?: number) {
  const token = epoch;
  const key = `${itemKey(item)}:${bound}`;
  if (retry) {
    largePreviews.delete(key);
    await invoke('invalidate_library_preview', { id: item.id, bound });
  }
  const result = { ...await invoke('preview', { id: item.id, large: true, bound, viewVersion }), bound };
  if (token === epoch && !result.inline_image) remember(largePreviews, key, result, 32);
  return result;
}
async function displayPhoto(tilePreview: Preview | null = null) {
  if (develop.active) return;
  const item = items[selected];
  if (!item || viewMode !== 'loupe') return;
  const token = ++viewEpoch;
  const image = $('full-image');
  libraryZoom.clear();
  image.onload = image.onerror = null;
  currentPreview = null;
  const warm = largePreviews.get(`${itemKey(item)}:1600`) ?? readyThumbnails.get(itemKey(item)) ?? tilePreview;
  if(warm) setPreviewImage(warm, itemKey(item));
  else {image.removeAttribute('src');image.hidden=true;}
  image.alt = item.name;
  $('view-message').textContent = t("プレビューを読み込み中…");
  $('view-message').hidden = Boolean(warm);
  if (!warm) {
    const showThumbnail = (preview: Preview) => {
      if (token !== viewEpoch || develop.active || currentPreview) return;
      setPreviewImage(preview, itemKey(item));
      $('view-message').hidden = true;
    };
    thumbnail(item, false, showThumbnail).then(showThumbnail).catch(() => {});
  }
  try {
    const viewVersion = await invoke('cancel_preview');
    if (token !== viewEpoch) return;
    await showLarge(item, 1600, token, viewVersion);
  } catch (error) {
    if (token === viewEpoch) { $('view-message').textContent = String(error); $('view-message').hidden = false; }
  }
}
async function showLarge(item: Photo, bound: number, token: number, viewVersion: number, retried = false) {
  const quality = ++qualityEpoch;
  const result = await largeJob(item, bound, false, viewVersion);
  if (token !== viewEpoch || quality !== qualityEpoch) return;
  currentPreview = result;
  const image = $('full-image');
  image.onload = () => { if (token === viewEpoch) $('view-message').hidden = true; };
  image.onerror = () => {
    if (token !== viewEpoch) return;
    largePreviews.delete(`${itemKey(item)}:${bound}`);
    $('view-message').textContent = t("表示画像を読み込めません。写真を選び直してください。");
    $('view-message').hidden = false;
    if (!retried) invoke('invalidate_library_preview',{id:item.id,bound}).then(() => {
      if (token === viewEpoch) return showLarge(item,bound,token,viewVersion,true);
    }).catch(showError);
  };
  setPreviewImage(result, itemKey(item));
  syncLibraryZoom();
  if (!zoom && viewMode === 'loupe' && !develop.active) libraryZoom.prepare(item, result, image, () => loupePointer);
}
function syncLibraryZoom() {
  const item = items[selected], fit = currentPreview;
  if (develop.active || viewMode !== 'loupe' || !item || !fit) return;
  const token = viewEpoch;
  const {width, height} = loupeViewport();
  const [w, h] = librarySize(fit);
  const enlarged = zoom > 0 && zoom > Math.min(width / w, height / h);
  libraryZoom.update(item, fit, $('full-image'), enlarged, frame => {
    if (token !== viewEpoch) return;
    $('view-message').hidden = true;
    setPreviewImage(frame, itemKey(item));
  }, message => {
    if (token !== viewEpoch) return;
    $('view-message').textContent = message;
    $('view-message').hidden = !message;
  });
}
async function highQuality(whole = false) {
  if (develop.active) develop.highQuality(whole, sharpTile && tileCoversView());
}
function setPreviewImage(preview: Preview, libraryKey: string | null = null) {
  libraryImageKey = libraryKey;
  const image = $('full-image');
  // With unchanged geometry a slider step only has to replace the pixels.
  // Keep the current scroll position, including any pan during decoding.
  const sameBox = develop.active && nativeCrop && !image.hidden && !pendingPhotoAnchor && !zoomAnchor
    && Number(image.getAttribute('width')) === preview.render_width
    && Number(image.getAttribute('height')) === preview.render_height;
  const anchor = sameBox ? null : pendingPhotoAnchor || capturePhotoAnchor(zoomAnchor);
  const pan = photoPan && { left: loupeArea.scrollLeft, top: loupeArea.scrollTop };
  if (!sameBox) {
    pendingPhotoAnchor = null;
    if (develop.active) {
      image.width = preview.render_width;
      image.height = preview.render_height;
    } else {
      [image.width, image.height] = librarySize(preview);
    }
  }
  const src = preview.inline_image ?? convertFileSrc(preview.path);
  if (image.getAttribute('src') !== src || (image.complete && !image.naturalWidth)) image.src = src;
  if (sameBox) return;
  applyZoom();
  image.hidden = false;
  if (zoom && anchor) positionZoomAnchor(anchor);
  // Keep an in-progress drag relative to the new frame's scroll position.
  if (pan && photoPan) {
    photoPan.left += loupeArea.scrollLeft - pan.left;
    photoPan.top += loupeArea.scrollTop - pan.top;
  }
}
function updateNavigatorViewport() {
  const frame = $('navigator-viewport');
  const image = $('full-image');
  const thumbnail = $('navigator-image');
  frame.hidden = true;
  if (!zoom || viewMode !== 'loupe' || !navigatorVisible() || image.hidden || thumbnail.hidden || !thumbnail.complete || !thumbnail.naturalWidth) return;
  const photo = image.getBoundingClientRect();
  const area = $('image-area');
  const viewport = area.getBoundingClientRect();
  const left = Math.max(photo.left, viewport.left + area.clientLeft);
  const top = Math.max(photo.top, viewport.top + area.clientTop);
  const right = Math.min(photo.right, viewport.left + area.clientLeft + area.clientWidth);
  const bottom = Math.min(photo.bottom, viewport.top + area.clientTop + area.clientHeight);
  if (right <= left || bottom <= top || (right - left >= photo.width && bottom - top >= photo.height)) return;
  const style = getComputedStyle(thumbnail);
  const paddingLeft = parseFloat(style.paddingLeft), paddingTop = parseFloat(style.paddingTop);
  const width = thumbnail.clientWidth - paddingLeft - parseFloat(style.paddingRight);
  const height = thumbnail.clientHeight - paddingTop - parseFloat(style.paddingBottom);
  const scale = Math.min(width / thumbnail.naturalWidth, height / thumbnail.naturalHeight);
  if (scale <= 0) return;
  const thumbnailWidth = thumbnail.naturalWidth * scale, thumbnailHeight = thumbnail.naturalHeight * scale;
  const bounds = thumbnail.getBoundingClientRect();
  const container = thumbnail.parentElement!;
  const origin = container.getBoundingClientRect();
  // Map onto the painted photo, excluding its border, padding and object-fit margins.
  const thumbnailLeft = bounds.left + thumbnail.clientLeft + paddingLeft + (width - thumbnailWidth) / 2 - origin.left - container.clientLeft;
  const thumbnailTop = bounds.top + thumbnail.clientTop + paddingTop + (height - thumbnailHeight) / 2 - origin.top - container.clientTop;
  Object.assign(frame.style, {
    left: `${thumbnailLeft + (left - photo.left) / photo.width * thumbnailWidth}px`,
    top: `${thumbnailTop + (top - photo.top) / photo.height * thumbnailHeight}px`,
    width: `${(right - left) / photo.width * thumbnailWidth}px`,
    height: `${(bottom - top) / photo.height * thumbnailHeight}px`,
  });
  frame.hidden = false;
}
function loupeViewport() {
  const area = $('image-area');
  const style = getComputedStyle(area);
  // On the way back from zoom the old image and its centering margins still
  // have scrollbars. They disappear at Fit, so measure the entire inner box.
  const innerWidth = zoom ? area.clientWidth : area.offsetWidth - parseFloat(style.borderLeftWidth) - parseFloat(style.borderRightWidth);
  const innerHeight = zoom ? area.clientHeight : area.offsetHeight - parseFloat(style.borderTopWidth) - parseFloat(style.borderBottomWidth);
  let width = innerWidth - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight);
  const height = innerHeight - parseFloat(style.paddingTop) - parseFloat(style.paddingBottom);
  if (area.dataset.compare === 'side') width = (width - parseFloat(style.columnGap)) / 2;
  return {width, height};
}
function applyZoom() {
  fitLongEdge = 0;
  if (!zoom && visibleTile) {
    // Keep the one decoded sharp tile attached only while the same Fit frame remains.
    if (sharpTile && develop.active) {
      clearTimeout(panTimer);
      panTimer = undefined;
      developEdges?.clear();
      developEdges = undefined;
      parkedTile = visibleTile;
      visibleTile = null;
      sharpTile = false;
      $('develop-region').hidden = true;
    } else clearDevelopRegion();
  }
  zoomAnchor = null;
  const image = $('full-image');
  image.classList.toggle('can-pan', Boolean(zoom) && viewMode === 'loupe');
  const {width, height} = loupeViewport();
  // Leave room to center any photo point even when the stored preview is narrower than the viewport.
  image.style.margin = zoom ? `${height / 2}px ${width / 2}px` : '0';
  for (const target of [image, $('compare-image')]) {
    if (target !== image && target.hidden) continue;
    const sourceWidth = Number(target.getAttribute('width'));
    const sourceHeight = Number(target.getAttribute('height'));
    if (!sourceWidth || !sourceHeight) continue;
    const scale = target === image && zoom ? zoom : Math.max(0, Math.min(width / sourceWidth, height / sourceHeight));
    if (target === image && !zoom) fitLongEdge = Math.max(sourceWidth, sourceHeight) * scale;
    Object.assign(target.style, { width: `${sourceWidth * scale}px`, height: `${sourceHeight * scale}px`, maxWidth: 'none', maxHeight: 'none' });
  }
  if (!zoom) {
    $('navigator-viewport').hidden = true;
  }
  if (visibleTile) { placeTile(visibleTile); checkTileCoverage(); }
  if (!review.comparing) updateZoomControls(zoom);
}
function updateZoomControls(value: number) {
  const label = value ? `${Math.round(value * 100)}%` : t('全体');
  const level = $('zoom-level');
  if (level.textContent !== label) level.textContent = label;
  for (const [button, scale] of navigatorZoom) {
    const pressed = String(value === scale);
    if (button.getAttribute('aria-pressed') !== pressed) button.setAttribute('aria-pressed', pressed);
  }
}
function chooseZoom(value: number) {
  if (review.comparing) review.zoom(value);
  else {
    // The navigator has no pointer on the photo. Center the first zoom and keep
    // the visible subject fixed when switching between magnifications.
    const anchor = value ? capturePhotoAnchor() : null;
    zoom = value;
    applyZoom();
    if (value && !$('full-image').hidden) {
      const area = $('image-area'), rect = area.getBoundingClientRect();
      positionZoomAnchor(anchor ?? {
        x: .5, y: .5,
        clientX: rect.left + area.clientLeft + area.clientWidth / 2,
        clientY: rect.top + area.clientTop + area.clientHeight / 2,
      });
      if (visibleTile) checkTileCoverage();
    }
    if (!zoom) develop.fitToView();
    syncLibraryZoom();
  }
}
function capturePhotoAnchor(at: Anchor | null = null) {
  if (!zoom || viewMode !== 'loupe') return null;
  const image = $('full-image');
  const rect = image.getBoundingClientRect();
  // Rapid navigation can select another photo while the previous one is still loading.
  if (image.hidden || !rect.width || !rect.height) return pendingPhotoAnchor;
  const area = $('image-area');
  const viewport = area.getBoundingClientRect();
  const clientX = at?.clientX ?? (viewport.left + area.clientLeft + area.clientWidth / 2);
  const clientY = at?.clientY ?? (viewport.top + area.clientTop + area.clientHeight / 2);
  const dx = clientX - rect.left, dy = clientY - rect.top;
  // WebKit truncates fractional scroll offsets. Carry the original point through
  // preview swaps and photo changes so the rounding error never accumulates.
  if (zoomAnchor && zoomAnchor.clientX === clientX && zoomAnchor.clientY === clientY
    && Math.abs(zoomAnchor.x * rect.width - dx) < 1 && Math.abs(zoomAnchor.y * rect.height - dy) < 1) {
    return {...zoomAnchor};
  }
  return { x: dx / rect.width, y: dy / rect.height, clientX, clientY };
}
function positionZoomAnchor(anchor: Anchor) {
  const rect = $('full-image').getBoundingClientRect();
  const area = $('image-area');
  area.scrollLeft += rect.left + anchor.x * rect.width - anchor.clientX;
  area.scrollTop += rect.top + anchor.y * rect.height - anchor.clientY;
  // Keep the focal point when an asynchronous high-quality preview replaces this image.
  zoomAnchor = anchor;
}
function pinchZoom(factor: number, clientX: number, clientY: number) {
  const image = $('full-image');
  if (viewMode !== 'loupe' || image.hidden || !Number.isFinite(factor) || factor <= 0) return;
  const before = image.getBoundingClientRect();
  if (!before.width || !before.height) return;
  const originalWidth = develop.active && nativeCrop ? nativeCrop[2] : Number(image.getAttribute('width'));
  const scale = before.width / originalWidth;
  const next = Math.min(4, Math.max(Math.min(.05, scale), scale * factor));
  if (next === scale) return;
  const x = (clientX - before.left) / before.width;
  const y = (clientY - before.top) / before.height;
  zoom = next;
  applyZoom();
  positionZoomAnchor({ x, y, clientX, clientY });
  syncLibraryZoom();
  if (develop.active && nativeCrop && !visibleTile && image.naturalWidth !== nativeCrop[2]) {
    clearTimeout(panTimer);
    panTimer = setTimeout(() => { if (develop.active && zoom && !visibleTile) develop.highQuality(); }, 100);
  }
}
if (/^Win/.test(navigator.platform)) {
  // WebView2 enables browser zoom shortcuts together with touchpad pinches.
  document.addEventListener('wheel', event => {
    if (event.ctrlKey) event.preventDefault();
  }, { passive: false });
  document.addEventListener('keydown', event => {
    if (event.ctrlKey && !event.altKey && ['+', '=', '-', '0'].includes(event.key)) event.preventDefault();
  });
}
bindTouchPinch($('viewer'), pinchZoom, () => {
  zoomAnchor = null;
  // Abandon the first finger's unfinished tool stroke when a second finger joins.
  $('develop-overlay').dispatchEvent(new PointerEvent('pointercancel'));
});
let pinchScale: number | null = null;
// WebKit emits gesture events; other webviews report trackpad pinches as Ctrl+wheel.
$('viewer').addEventListener('wheel', event => {
  if (!event.ctrlKey) zoomAnchor = null;
  if (viewMode !== 'loupe' || $('full-image').hidden) return;
  event.preventDefault();
  const area = $('image-area');
  const unit = event.deltaMode === 1 ? 16 : event.deltaMode === 2 ? area.clientHeight : 1;
  if (!event.ctrlKey) {
    // Apply both axes directly to avoid WebKit's native scroll axis locking.
    area.scrollLeft += event.deltaX * (event.deltaMode === 2 ? area.clientWidth : unit);
    area.scrollTop += event.deltaY * unit;
    return;
  }
  if (pinchScale !== null) return;
  pinchZoom(Math.exp(-event.deltaY * unit * .01), event.clientX, event.clientY);
}, { passive: false });
$('viewer').addEventListener('pointerdown', () => { zoomAnchor = null; });
$('viewer').addEventListener('gesturestart', event => {
  if (viewMode !== 'loupe' || $('full-image').hidden) return;
  event.preventDefault();
  pinchScale = 1;
}, { passive: false });
$('viewer').addEventListener('gesturechange', event => {
  if (pinchScale === null) return;
  event.preventDefault();
  if (!Number.isFinite(event.scale) || event.scale <= 0) return;
  pinchZoom(event.scale / pinchScale, event.clientX, event.clientY);
  pinchScale = event.scale;
}, { passive: false });
document.addEventListener('gestureend', event => {
  if (pinchScale === null) return;
  event.preventDefault();
  pinchScale = null;
}, { passive: false });
async function navigate(delta: number, fromId: number | null = null) {
  const intent = ++selectionIntent;
  let index = selected + delta;
  if (review.comparing) {
    const candidate = items.findIndex(item => item.id === (fromId ?? review.candidateId));
    index = (candidate >= 0 ? candidate : selected) + delta;
    if (items[index]?.id === review.referenceId) index += delta;
  }
  const token = epoch;
  if (index >= items.length && hasMore) await more();
  if (token !== epoch || intent !== selectionIntent) return;
  if (await selectPhoto(index) && viewMode === 'grid') {
    const { columns, rowHeight } = gridLayout();
    const top = Math.floor(selected / columns) * rowHeight;
    const alignBottom = top + rowHeight - viewport.clientHeight;
    const lower = Math.min(top, alignBottom), upper = Math.max(top, alignBottom);
    if (viewport.scrollTop < lower) viewport.scrollTop = lower;
    else if (viewport.scrollTop > upper) viewport.scrollTop = upper;
  }
}
function toggleFilters(show = $('filter-panel').hidden) {
  $('filter-panel').hidden = !show;
  $('toggle-filters').setAttribute('aria-expanded', String(show));
  scheduleDraw();
}
function togglePanel(id: string) {
  $(id).hidden = !$(id).hidden;
  if (id === 'sidebar' && !$(id).hidden) { refreshNavigator(); develop.revealSidebar(); }
  if(id==='library-inspector'&&!$(id).hidden&&items[selected])loadPhotoInfo(items[selected]);
  updatePanelButton(id);
  scheduleDraw();
}
function updatePanelButton(id: string) {
  const button = $(id === 'sidebar' ? 'toggle-sidebar' : 'toggle-inspector');
  button.setAttribute('aria-expanded', String(!$(id).hidden));
  button.setAttribute('aria-controls', id);
}
$('ai-selection-clear').onclick = () => { aiIds = []; $('ai-selection').hidden = true; refresh(); };
$('all').onclick = () => { allFoldersSelected = false; selectionTarget = 'photos'; aiIds = []; $('ai-selection').hidden = true; rootId = null; folderPath = null; $('title').textContent = t("すべての写真"); renderFolders(); refresh(); };
const importDialog = $('import-dialog');
for (const id of ['add', 'empty-add'] as const) $(id).onclick = () => importDialog.showModal();
$('import-photos').onclick = () => { importDialog.close(); void addPhotos(); };
$('import-folders').onclick = () => { importDialog.close(); void addFolder(); };
$('add-small').onclick = addFolder;
$('export-selected').onclick = () => void photoExport.open(selectedIds(), $('export-selected'));
$('folder-search').oninput = renderFolders;
$('toggle-folder-search').onclick = event => {
  event.preventDefault();
  const panel = $('folder-panel'), search = $('folder-search'), toggle = $('toggle-folder-search');
  const open = !panel.open || toggle.getAttribute('aria-expanded') !== 'true';
  panel.open = true;
  toggle.setAttribute('aria-expanded', String(open));
  if (open) search.focus();
  else {
    if (search.value) { search.value = ''; renderFolders(); }
    toggle.focus();
  }
};
$('folder-search').onkeydown = event => {
  if (event.key === 'Escape' && develop.active && !event.isComposing) {
    event.preventDefault();
    $('toggle-folder-search').click();
  }
};
$('scan').onclick = () => scan([{ id: rootId, folder: folderPath ?? undefined }]);
$('cancel').onclick = () => {
  scanCancelled = true;
  previewBatches.length = 0;
  invoke('cancel_scan').catch(showError);
};
$('search').oninput = () => { clearTimeout(searchTimer); searchTimer = setTimeout(refresh, 120); };
$('sort').onchange = () => refresh();
$('rating-filter').onchange = () => {libraryFilters.attribute();refresh();};
$('descending').onclick = () => {
  const descending = $('descending').getAttribute('aria-pressed') !== 'true';
  $('descending').setAttribute('aria-pressed', String(descending));
  $('descending').textContent = descending ? '↓' : '↑';
  refresh();
};
$('tile-size').oninput = () => { viewport.scrollTop = 0; scheduleDraw(); };
$('toggle-sidebar').onclick = () => togglePanel('sidebar');
$('toggle-inspector').onclick = () => togglePanel(develop.active ? 'develop-panel' : 'library-inspector');
$('toggle-modulebar').onclick = () => {
  $('module-bar').hidden = !$('module-bar').hidden;
  $('toggle-modulebar').setAttribute('aria-expanded', String(!$('module-bar').hidden));
  $('toggle-modulebar').textContent = $('module-bar').hidden ? '▾' : '▴';
  scheduleDraw();
};
$('toggle-filters').onclick = () => toggleFilters();
$('toggle-filmstrip').onclick = () => {
  filmstrip.hidden = !filmstrip.hidden;
  $('filmstrip-bar').hidden = filmstrip.hidden;
  if (filmstrip.hidden) filmView.render(null);
  $('toggle-filmstrip').setAttribute('aria-expanded', String(!filmstrip.hidden));
  scheduleDraw();
};
$('annotation-form').oninput = () => { if (metadataReady) metadataDirty = true; };
$('annotation-form').onsubmit = saveAnnotation;
$('rating-stars').onclick = event => {
  const button = (event.target as Element).closest<HTMLButtonElement>('[data-rating]');
  if (!button || !metadataReady || saving) return;
  const rating = Number(button.dataset.rating);
  $('annotation-rating').value = String(items[selected].rating === rating ? 0 : rating);
  metadataDirty = true;
  saveAnnotation();
};
$('selection-reveal').onclick = () => { if (items[selected]) invoke('reveal', { id: items[selected].id }).catch(showError); };
$('grid-view').onclick = () => setViewMode('grid');
$('film-grid').onclick = () => setViewMode('grid');
$('loupe-view').onclick = () => setViewMode('loupe');
$('compare-view').onclick = () => setViewMode('compare');
$('survey-view').onclick = () => setViewMode('survey');
$('film-previous').onclick = () => navigate(-1);
$('film-next').onclick = () => navigate(1);
$('high-quality').onclick = () => highQuality(true);
$('zoom-in').onclick = () => { if (review.comparing) review.zoomBy(1.5); else chooseZoom(Math.min(4, zoom ? zoom * 1.5 : 1)); highQuality(); };
$('zoom-out').onclick = () => { if (review.comparing) review.zoomBy(1 / 1.5); else chooseZoom(zoom > .3 ? zoom / 1.5 : 0); };
for (const [button, scale] of navigatorZoom) button.onclick = () => {
  chooseZoom(scale);
  if (scale) highQuality();
};
for (const button of $('photo-flags').querySelectorAll('button')) button.onclick = () => {
  const flag = Number(button.dataset.flag);
  setPhotoAttributes({flag:items[selected]?.flag === flag ? 0 : flag});
};
$('photo-rotate-left').onclick = () => rotatePhoto(-1);
$('photo-rotate-right').onclick = () => rotatePhoto(1);
$('photo-label').onchange=()=>setPhotoAttributes({label:$('photo-label').value});
const loupeImage = $('full-image'), loupeArea = $('image-area');
let loupePointer: [number,number] | undefined;
loupeImage.addEventListener('pointerleave', () => { loupePointer = undefined; });
// Start rendering on press. Only the click changes zoom, so a cancelled
// press leaves the current view in place. The buttons always center the photo.
function primeOriginal(pointer?: [number,number]) {
  if (zoom || viewMode !== 'loupe' || loupeImage.hidden) return;
  loupePointer = pointer;
  if (develop.active) develop.prepareZoom();
  else if (currentPreview && items[selected]) libraryZoom.prime(items[selected], currentPreview, loupeImage, pointer);
}
for (const button of [$('navigator-100'), $('zoom-in')]) button.onpointerdown = event => {
  if (event.button === 0 && event.isPrimary) primeOriginal();
};
let photoPan: { pointer: number; x: number; y: number; left: number; top: number; view: number } | null = null;
let draggedPhoto = false;
loupeImage.onpointerdown = event => {
  if (event.button !== 0 || !event.isPrimary) return;
  draggedPhoto = false;
  if (develop.grayPicking) return;
  if (event.pointerType === 'touch' || viewMode !== 'loupe') return;
  if (!zoom) {
    primeOriginal([event.clientX, event.clientY]);
    return;
  }
  photoPan = { pointer:event.pointerId, x:event.clientX, y:event.clientY, left:loupeArea.scrollLeft, top:loupeArea.scrollTop, view:viewEpoch };
  loupeImage.setPointerCapture(event.pointerId);
};
loupeImage.onpointermove = event => {
  loupePointer = [event.clientX,event.clientY];
  if (!photoPan || event.pointerId !== photoPan.pointer || photoPan.view !== viewEpoch) return;
  const dx = event.clientX - photoPan.x, dy = event.clientY - photoPan.y;
  if (!draggedPhoto && Math.hypot(dx,dy) < 3) return;
  draggedPhoto = true;
  loupeImage.classList.add('panning');
  loupeArea.scrollLeft = photoPan.left - dx;
  loupeArea.scrollTop = photoPan.top - dy;
  if (develop.active) checkTileCoverage();
  else libraryZoom.pan();
  event.preventDefault();
};
loupeImage.onlostpointercapture = () => {
  if (photoPan && photoPan.view !== viewEpoch) draggedPhoto = true;
  photoPan = null;
  loupeImage.classList.remove('panning');
};
loupeImage.onclick = event => {
  if (draggedPhoto) {
    draggedPhoto = false;
    event.preventDefault();
    return;
  }
  const image = $('full-image').getBoundingClientRect();
  if (develop.grayPicking) {
    if (image.width && image.height) void develop.sampleGray([(event.clientX-image.left)/image.width, (event.clientY-image.top)/image.height]);
    return;
  }
  const area = $('image-area');
  const viewport = area.getBoundingClientRect();
  zoom = zoom ? 0 : 1;
  applyZoom();
  syncLibraryZoom();
  if (!zoom) develop.fitToView();
  if (!zoom || !image.width || !image.height) return;
  positionZoomAnchor({
    x: (event.clientX - image.left) / image.width,
    y: (event.clientY - image.top) / image.height,
    clientX: viewport.left + area.clientLeft + area.clientWidth / 2,
    clientY: viewport.top + area.clientTop + area.clientHeight / 2,
  });
  highQuality();
};
const switchSidebarHeights = initSidebar(() => { scheduleDraw(); updateNavigatorViewport(); });
viewport.onscroll = filmstrip.onscroll = scheduleScrollDraw;
let filmWheelPixels = 0;
let lastFilmWheel = -Infinity;
filmstrip.addEventListener('click', () => {
  if (!filmstrip.matches(':focus-within')) filmstrip.focus({ preventScroll: true });
});
filmstrip.addEventListener('wheel', event => {
  if (event.defaultPrevented || event.ctrlKey || event.metaKey || event.shiftKey || event.altKey ||
      Math.abs(event.deltaX) >= Math.abs(event.deltaY)) return;
  if (filmstrip.matches(':focus-within')) {
    event.preventDefault();
    if (event.timeStamp - lastFilmWheel > 200 || Math.sign(event.deltaY) !== Math.sign(filmWheelPixels)) filmWheelPixels = 0;
    lastFilmWheel = event.timeStamp;
    filmWheelPixels += event.deltaY;
    if (event.deltaMode === WheelEvent.DOM_DELTA_PIXEL && Math.abs(filmWheelPixels) < 32) return;
    filmWheelPixels = 0;
    // A virtualized thumbnail can disappear as selection moves. Keep focus on the strip.
    filmstrip.focus({ preventScroll: true });
    void navigate(Math.sign(event.deltaY)).catch(showError);
    return;
  }
  const unit = event.deltaMode === WheelEvent.DOM_DELTA_LINE ? 16 :
    event.deltaMode === WheelEvent.DOM_DELTA_PAGE ? filmstrip.clientWidth : 1;
  const previous = filmstrip.scrollLeft;
  filmstrip.scrollLeft += event.deltaY * unit;
  if (filmstrip.scrollLeft !== previous) event.preventDefault();
}, { passive: false });
new ResizeObserver(scheduleDraw).observe($('workspace'));
new ResizeObserver(() => {
  applyZoom();
  if (zoom) syncLibraryZoom();
}).observe($('image-area'));
const navigatorObserver = new ResizeObserver(updateNavigatorViewport);
for (const id of ['full-image', 'navigator-image', 'image-area']) navigatorObserver.observe($(id));
$('image-area').addEventListener('scroll', () => { updateNavigatorViewport(); checkTileCoverage(); }, { passive: true });
$('navigator-image').addEventListener('load', () => {
  // Keep the last ratio while the next photo loads so the panels below stay in place.
  const image = $('navigator-image');
  if (image.naturalHeight) $('navigator-panel').style.setProperty('--photo-ratio', String(image.naturalWidth / image.naturalHeight));
  updateNavigatorViewport();
});

async function pastePhotoSettings() {
  const id = items[selected]?.id;
  if (id == null || !await allowChange() || items[selected]?.id !== id) return;
  if (await develop.pasteSettings(id) && !develop.active && items[selected]?.id === id) {
    syncReview();
    await displayPhoto();
  }
}

for (const type of ['pointerdown', 'focusin']) document.addEventListener(type, event => {
  const target = event.target as Element;
  if (target.closest('#roots .folder-row')) { selectionTarget = 'folders'; ++selectionIntent; }
  else if (target.closest('#grid, #filmstrip, #viewer, #review-view')) { selectionTarget = 'photos'; ++selectionIntent; }
}, true);
document.addEventListener('keydown', event => {
  if (document.querySelector('dialog[open]') || photoExport.busy || !$('photo-menu').hidden || document.body.dataset.catalogBusy) return;
  if ((event.metaKey || event.ctrlKey) && event.key === ',') {
    event.preventDefault(); document.dispatchEvent(new Event('open-preferences')); return;
  }
  if ($('app-shell').inert) return;
  if ((event.target as Element).closest('[role=separator]')) return;
  if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === 'a' && !event.altKey && !event.shiftKey
      && !(event.target as Element).closest('input, textarea, select, [contenteditable]:not([contenteditable="false"]), [role="textbox"]')) {
    event.preventDefault();
    if (!event.repeat && !event.isComposing && !$('workspace').inert) void selectAll().catch(showError);
    return;
  }
  if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === 'f') {
    event.preventDefault(); toggleFilters(true); libraryFilters.text(); $('search').focus(); return;
  }
  if (!(event.target as Element).closest('input, textarea, select, [contenteditable]:not([contenteditable="false"]), [role="textbox"]')
      && (event.metaKey || event.ctrlKey) && !event.altKey && !event.shiftKey
      && ['c', 'v'].includes(event.key.toLowerCase()) && items[selected]) {
    if (event.key.toLowerCase() === 'c' && document.getSelection()?.toString()) return;
    event.preventDefault();
    if (!event.repeat && !develop.busy && !$('workspace').inert) {
      if (event.key.toLowerCase() === 'c') void develop.copySettings(items[selected].id);
      else void pastePhotoSettings().catch(showError);
    }
    return;
  }
  if ((event.target as Element).matches('input, textarea, select') || event.metaKey || event.ctrlKey || event.altKey) return;
  const key = event.key.toLowerCase();
  if (key === 'd') { event.preventDefault(); setModule('develop'); }
  else if (key === 'c' || key === 'n') { event.preventDefault(); setViewMode(key === 'c' ? 'compare' : 'survey'); }
  else if (key === 'g' || key === 'e') { event.preventDefault(); setViewMode(key === 'g' ? 'grid' : 'loupe'); }
  else if (key === ' ' && items[selected]) { event.preventDefault(); setViewMode(viewMode === 'grid' ? 'loupe' : 'grid'); }
  else if (key === 'escape') { event.preventDefault(); setViewMode('grid'); }
  else if (key === 'arrowright' || key === 'arrowleft') { event.preventDefault(); navigate(key === 'arrowright' ? 1 : -1); }
  else if (key === '\\') { event.preventDefault(); toggleFilters(); }
  else if (key === 'f5' || key === 'f6') { event.preventDefault(); $(key === 'f5' ? 'toggle-modulebar' : 'toggle-filmstrip').click(); }
  else if (['p','x','u'].includes(key)) {event.preventDefault();setPhotoAttributes({flag:key==='p'?1:key==='x'?-1:0});}
  else if (/^[0-5]$/.test(key) && metadataReady && !saving) {
    $('annotation-rating').value = key;
    metadataDirty = true;
    saveAnnotation();
  }
});
function showPreviewProgress() {
  if (scanning) return;
  $('progress').hidden = !preparingPreviews || !previewProgress;
  $('progress-text').textContent = previewProgress;
}
await listen<PreviewProgress>('preview-progress', event => {
  const report = event.payload;
  previewProgress = !report.total ? '' : t("プレビュー {0}/{1}枚を準備・{2}枚失敗", report.ready.toLocaleString(), report.total.toLocaleString(), report.failed.toLocaleString());
  showPreviewProgress();
});
await listen('library-preview-failed', event => showError(errorText(event.payload)));
await listen<number>('library-preview-updated', event => {
  const id = event.payload;
  invalidatePhotoPreviews(new Set([id]));
  review.refreshPreview(id);
  refreshColorResults();
  if (!develop.active && items[selected]?.id === id) displayPhoto();
});
function checkAvifSupport() {
  return new Promise<boolean>(resolve => {
    const image = new Image();
    image.onload = () => resolve(image.naturalWidth === 2);
    image.onerror = () => resolve(false);
    image.src = 'data:image/avif;base64,AAAAIGZ0eXBhdmlmAAAAAGF2aWZtaWYxbWlhZk1BMUEAAADrbWV0YQAAAAAAAAAhaGRscgAAAAAAAAAAcGljdAAAAAAAAAAAAAAAAAAAAAAOcGl0bQAAAAAAAQAAAB5pbG9jAAAAAEQAAAEAAQAAAAEAAAETAAAAFgAAAChpaW5mAAAAAAABAAAAGmluZmUCAAAAAAEAAGF2MDFDb2xvcgAAAABqaXBycAAAAEtpcGNvAAAAFGlzcGUAAAAAAAAAAgAAAAIAAAAQcGl4aQAAAAADCAgIAAAADGF2MUOBIAAAAAAAE2NvbHJuY2x4AAEADQAGgAAAABdpcG1hAAAAAAAAAAEAAQQBAoMEAAAAHm1kYXQSAAoEOAA2CTIMFwAIIIIEAAVAvMFA';
  });
}

async function preparePreviews(rootId: number | null, pendingOnly: boolean, ids?: number[]) {
  if (ids || !previewBatches.some(batch => !batch.ids && batch.rootId === rootId && batch.pendingOnly === pendingOnly))
    previewBatches.push({ rootId, pendingOnly, ids });
  if (preparingPreviews) return;
  preparingPreviews = true;
  try {
    const avifSupported = await (avifSupport ??= checkAvifSupport());
    while (previewBatches.length) {
      const batch = previewBatches.shift()!;
      previewProgress = batch.pendingOnly ? '' : t("プレビュー {0}/{1}枚を準備・{2}枚失敗", 0, '…', 0);
      showPreviewProgress();
      try {
        const report = await invoke('prepare_library_previews', { ...batch, avifSupported });
        if (report.error && !report.cancelled) showError(report.error);
        if (report.retained && !scanning) $('status').textContent += t("・{0}枚は一覧のみ保持", report.retained);
      } catch (failure) { showError(failure); }
    }
  } finally {
    preparingPreviews = false;
    refreshColorResults();
    showPreviewProgress();
  }
}
document.querySelector('.search kbd')!.textContent = /Mac/.test(navigator.platform) ? '⌘ F' : 'Ctrl F';
let catalogReady = false;
let needsCatalog = false;
let lastPhotoKey = '';
function rememberOpenPhoto() {
  if (!catalogReady) return;
  const item = items[selected];
  try {
    if (item) localStorage.setItem(lastPhotoKey, JSON.stringify({id:item.id, module:develop.active ? 'develop' : 'library'}));
    else localStorage.removeItem(lastPhotoKey);
  } catch { /* Storage may be unavailable. Closing the app must still work. */ }
}
function lastOpenPhoto(): {id:number; module:Module} | null {
  try {
    const saved = JSON.parse(localStorage.getItem(lastPhotoKey) ?? 'null');
    return Number.isSafeInteger(saved?.id) && saved.id > 0 && ['library', 'develop'].includes(saved.module) ? saved : null;
  } catch { return null; }
}
try {
  await listen('close-requested', async () => {
    if (!needsCatalog && ($('app-shell').inert || !await allowChange())) return;
    rememberOpenPhoto();
    await invoke('close_window').catch(showError);
  });
  await invoke('arm_close_guard');
  await listen<ScanProgress>('scan-progress', event => {
    $('progress-text').textContent = t("{0}件を確認・{1}枚を登録", event.payload.visited.toLocaleString(), event.payload.indexed.toLocaleString());
  });
  needsCatalog = await invoke('catalog_needs_creation');
  if (needsCatalog) {
    $('startup-screen').removeAttribute('role');
    $('startup-screen').setAttribute('aria-label', t('カタログを作成'));
    $('startup-loading').hidden = true;
    $('catalog-setup').hidden = false;
  } else {
    const catalogPath = await invoke('catalog_path');
    $('catalog-name').textContent = catalogPath.split(/[\\/]/).at(-1)!.replace(/\.(openroom|db)$/i, '');
    $('catalog-name').title = catalogPath;
    lastPhotoKey = 'openroom.lastPhoto:' + catalogPath;
    const lastPhoto = lastOpenPhoto();
    await loadFolders(); await refresh(lastPhoto?.id, true, {restoreDevelop: lastPhoto?.module === 'develop'});
    catalogReady = true;
    void preparePreviews(null, true);
  }
}
catch (error) { showError(error); $('status').textContent = t("カタログを開けませんでした"); }
finally {
  $('startup-screen').hidden = !needsCatalog;
  $('app-shell').inert = needsCatalog;
}

function mcpUiState(): UiState {
  return {
    selected_ids: [...selectedPhotos], active_id: items[selected]?.id || null,
    view: develop.active ? 'develop' : viewMode, query: query(),
    unsaved: { annotations: metadataDirty, develop: develop.dirty },
    display: {zoom:review.comparing ? review.zoomLevel : zoom, panels:{
      left:!$('sidebar').hidden, right:!$(develop.active ? 'develop-panel' : 'library-inspector').hidden,
      bottom:!filmstrip.hidden, top:!$('module-bar').hidden, filters:!$('filter-panel').hidden,
    }},
  };
}
async function prepareMcpChange() {
  if (metadataDirty) throw Error(t("未保存のタグ・評価・メモがあります。画面で保存してください。"));
  if (photoExport.busy || saving || confirmingChange || importBusy() || document.body.dataset.catalogBusy) throw Error(t("画面が処理中です。完了後に再試行してください。"));
  await developSelectionTask;
  if (!await develop.allowChange()) throw Error(t("現像設定を保存できません。画面の編集内容を保持しています。"));
}
async function refreshMcpPhotos(ids: number[]) {
  const keepId = items[selected]?.id;
  const changed = ids.length ? ids : items.map(item => item.id);
  for (const id of changed) developVersions.set(id, (developVersions.get(id) || 0) + 1);
  libraryImageKey = null; thumbnailRequests.clear(); readyThumbnails.clear(); largePreviews.clear(); photoMetadata.clear();
  await loadFolders();
  await refresh(keepId, true, {retainSelection: true});
  await developSelectionTask;
}
async function mcpWorkspace(request: McpRequest, signal: AbortSignal) {
  const a = request.arguments;
  switch (request.name) {
    case 'select_all_photos': return {run:async () => {
      selectionTarget = 'photos';
      await selectAll();
      return {...mcpUiState()};
    }};
    case 'set_library_filter': return {run:async () => {
      const q = visibleFilter(a.query);
      await invoke('count', {query:q});
      if (q.root_id != null) requireInput(roots.some(root => root.id === q.root_id), 'Unknown root ID');
      clearTimeout(searchTimer);
      const {flags, labels, extensions, metadata, rating_mode, photo_color} = q;
      rootId = q.root_id; folderPath = q.folder; allFoldersSelected = false;
      aiIds = q.ids; $('ai-selection').hidden = !aiIds.length;
      $('search').value = q.text; $('rating-filter').value = q.rating == null ? '' : String(q.rating);
      $('sort').value = q.sort; $('descending').setAttribute('aria-pressed', String(q.descending));
      $('descending').textContent = q.descending ? '↓' : '↑';
      $('title').textContent = aiIds.length ? t('AI選択：{0}枚', aiIds.length) : rootId != null ?
        t('フォルダー：{0}', folderPath || roots.find(root => root.id === rootId)!.path) : t('すべての写真');
      const mode = photo_color ? 'color' : Object.keys(metadata).length || extensions?.length ? 'metadata' :
        flags.length || labels.length || q.rating != null ? 'attribute' : q.text ? 'text' : 'none';
      libraryFilters.restore({columns:libraryFilters.snapshot().columns, mode, filters:{flags, labels, extensions:extensions || [], metadata, rating_mode, photo_color}});
      renderFolders(); await refresh(null, true); await developSelectionTask;
      return {...mcpUiState()};
    }};
    case 'workspace_display': return {run:async () => {
      const {panel, visible, center} = a;
      const controls = {left:'toggle-sidebar', right:'toggle-inspector', top:'toggle-modulebar', bottom:'toggle-filmstrip', filters:'toggle-filters'} as const;
      requireInput(panel != null || a.zoom != null || center != null, 'Choose a panel or zoom');
      requireInput(panel == null ? visible == null : Object.hasOwn(controls, panel) && typeof visible === 'boolean', 'Invalid panel or visibility');
      if (a.zoom != null || center != null) requireInput(viewMode === 'loupe' || review.comparing, 'Open the loupe, Compare or Develop first');
      if (a.zoom != null) requireInput(Number.isFinite(a.zoom) && a.zoom >= 0 && a.zoom <= 4, 'Invalid zoom');
      if (center != null) requireInput(isPoint(center) && (review.comparing || viewMode === 'loupe' && !$('full-image').hidden)
        && (a.zoom ?? (review.comparing ? review.zoomLevel : zoom)) > 0, 'Center requires a visible, zoomed photo');
      if (panel != null) {
        const button = $(controls[panel as keyof typeof controls]);
        if ((button.getAttribute('aria-expanded') === 'true') !== visible) button.click();
      }
      if (review.comparing && (center || a.zoom != null)) review.zoom(a.zoom ?? review.zoomLevel, center && {x:center[0], y:center[1]});
      else if (a.zoom != null) chooseZoom(a.zoom);
      if (center && !review.comparing) {
        const area = $('image-area'), rect = area.getBoundingClientRect();
        positionZoomAnchor({x:center[0], y:center[1], clientX:rect.left + area.clientLeft + area.clientWidth / 2, clientY:rect.top + area.clientTop + area.clientHeight / 2});
      }
      if (develop.active && zoom && (a.zoom != null || center)) highQuality();
      return {...mcpUiState().display, center};
    }};
    case 'compare_action': return {run:async () => {
      requireInput(review.comparing, 'Open Compare first');
      if (a.action === 'link') {
        requireInput(typeof a.enabled === 'boolean', 'Expected enabled');
        $('compare-linked').checked = a.enabled;
        $('compare-linked').dispatchEvent(new Event('change'));
      } else {
        requireInput(review.candidateId != null, 'Choose a candidate first');
        if (a.action === 'swap') $('compare-swap').click();
        else if (a.action === 'promote') await review.promote();
        else throw Error('Unknown Compare action');
      }
      return {reference_id:review.referenceId, candidate_id:review.candidateId, linked:$('compare-linked').checked};
    }};
    case 'develop_action': return {run:async () => {
      requireInput(develop.ready && a.id === items[selected]?.id, 'Select this photo and open Develop first');
      if (a.action === 'builtin') develop.applyBuiltin(a.preset || '');
      else if (a.action === 'compare_snapshot') {
        const rows = await workflow({action:'list', item_id:a.id}, invoke);
        const row = rows.find(row => row.id === a.snapshot_id);
        requireInput(row, 'Snapshot does not belong to the active photo');
        const {defaults} = await invoke('get_develop', {id:a.id});
        develop.compareSettings({...defaults, ...JSON.parse(row.recipe)});
      } else if (a.action === 'compare_history') {
        requireInput(Number.isSafeInteger(a.history_id) && a.history_id! > 0, 'Invalid history ID');
        develop.compareSettings(await invoke('history_settings', {id:a.id, historyId:a.history_id!}));
      } else if (a.action === 'end_compare') $('snapshot-end').click();
      else if (a.action === 'auto_sync') {
        requireInput(typeof a.enabled === 'boolean' && !$('auto-sync').disabled, 'Select photos for automatic sync first');
        $('auto-sync').checked = a.enabled;
      } else {
        requireInput(a.action === 'undo' || a.action === 'redo' || a.action === 'before', 'Unknown Develop action');
        requireInput(a.enabled == null || typeof a.enabled === 'boolean', 'Invalid enabled option');
        const button = $('develop-' + a.action) as HTMLButtonElement;
        requireInput(!button.disabled, 'Action unavailable for this photo');
        if (a.action !== 'before' || a.enabled == null || a.enabled !== (button.getAttribute('aria-pressed') === 'true')) button.click();
      }
      requireInput(await develop.allowChange(), 'Could not save Develop settings');
      return {...mcpUiState()};
    }};
    case 'relink_folder': return {run:async () => {
      const report = await relinkFolder(requestedFolder(a));
      requireInput(report, t('キャンセル')); return {...report};
    }};
    default: {
      const deadline = performance.now() + request.remaining_ms;
      return prepareWorkspaceAction(request, invoke, (message, action) => confirmDiscard(message,
        t('MCPからの操作リクエスト'), action, Math.max(1, deadline - performance.now()), signal), rememberOpenPhoto, executeLibraryRemoval);
    }
  }
}
const preferences = createPreferences({
  error: showError,
  saveCatalogCopy: catalogReady ? saveCatalogCopy : undefined,
  canAutoUpdate: () => (needsCatalog || !$('app-shell').inert) && !importBusy() && !saving && !rotating && !confirmingChange && !photoExport.busy
    && !metadataDirty && !develop.dirty && !develop.busy && !document.body.dataset.catalogBusy,
  async prepareUpdate() {
    if (importBusy() || saving || rotating || confirmingChange || photoExport.busy || document.body.dataset.catalogBusy) throw Error(t("処理が終わってから更新してください。"));
    await developSelectionTask;
    if (metadataDirty) await saveAnnotation();
    if (metadataDirty) throw Error(t("保存できませんでした。編集内容を保持しています。"));
    if (!await develop.allowChange()) throw Error(t("現像設定を保存できません。画面の編集内容を保持しています。"));
    rememberOpenPhoto();
  },
  async changeLanguage(value) {
    if (importBusy() || saving || rotating || confirmingChange || photoExport.busy || document.body.dataset.catalogBusy) throw Error(t("処理が終わってから言語を変更してください。"));
    await developSelectionTask;
    if (metadataDirty) await saveAnnotation();
    if (metadataDirty) throw Error(t("保存できませんでした。編集内容を保持しています。"));
    if (!await develop.allowChange()) throw Error(t("現像設定を保存できません。画面の編集内容を保持しています。"));
    await invoke('set_language', {language:value});
    rememberOpenPhoto();
    location.reload();
  },
});
try {
  if (!needsCatalog) await startMcp({ invoke, listen, preferences, ready: catalogReady, state: mcpUiState, prepare: prepareMcpChange, workspace:mcpWorkspace,
    busy: () => $('app-shell').inert || selectingAll !== null || photoExport.busy || metadataDirty || saving || confirmingChange || importBusy() || develop.busy || Boolean(document.body.dataset.catalogBusy),
    async select(ids) {
      allFoldersSelected = false; selectionTarget = 'photos';
      aiIds = [...ids]; rootId = null; folderPath = null;
      libraryFilters.clear(); $('search').value = ''; $('rating-filter').value = '';
      $('ai-selection').hidden = false; $('title').textContent = t("AI選択：{0}枚", ids.length);
      renderFolders(); await refresh(ids[0], true);
      if (items[selected]?.id !== ids[0]) throw Error(t("指定した写真を選択できませんでした"));
      while (hasMore || loading) await more(epoch, true);
      requireInput(items.length === ids.length, 'Some requested photos are unavailable');
      selectedPhotos.clear(); for (const id of ids) selectedPhotos.add(id);
      updateSelectionCount(); syncReview(); draw();
      await developSelectionTask;
    },
    async view(name) {
      if (!['grid', 'loupe', 'compare', 'survey', 'develop'].includes(name)) throw Error(t("表示モードが不正です"));
      await setModule(name === 'develop' ? 'develop' : 'library', true);
      if (name !== 'develop' && !develop.active) await setViewMode(name);
      await developSelectionTask;
      if ((develop.active ? 'develop' : viewMode) !== name) throw Error(t("指定した表示モードに切り替えられませんでした。"));
    },
    refresh: refreshMcpPhotos, imported:ids => { void preparePreviews(null, false, ids); }, colorsUpdated:refreshColorResults, error: showError,
  });
} catch (failure) { showError(t("AI連携を初期化できません：{0}", failure)); }
