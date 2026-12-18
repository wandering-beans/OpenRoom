import { convertFileSrc, invoke } from './backend';
import { rawExtensions, type Photo, type Preview, type PreviewRegion } from './models';
import { ViewportEdges, decodeRegion } from './viewport-edges';
import { t } from './i18n';
import { covers, paddedRect, placeRegion, visibleRect, zoomTarget } from './viewport';

// Large previews are resized before cropping. Only thumbnails use the cropped long edge.
export function librarySize(frame: Preview) {
  const { render_width: w, render_height: h } = frame;
  const bound = frame.bound ?? Math.max(w, h);
  const scale = bound ? Math.max(1, Math.max(frame.width, frame.height) / bound) : 1;
  return [Math.round(w * scale), Math.round(h * scale)] as const;
}

async function fetchTile(id: number, fit: Preview, region: PreviewRegion, idle = false) {
  const frame = await invoke('library_region', {id, sourceSize:[fit.width,fit.height], region, idle});
  if (!frame.crop_size) throw Error('Invalid viewport');
  return {...await decodeRegion(frame, 'library-region'), fit, size:frame.crop_size, version:frame.source_version};
}

type Tile = Awaited<ReturnType<typeof fetchTile>>;

// Linked Compare panes share one renderer. Recompute the visible rectangle when
// a request reaches the front, so queued pans never render obsolete positions.
let queue = Promise.resolve();
export class LibraryZoom {
  private request?: AbortController;
  private refresh?: (layout?: boolean) => void;
  private tile?: Tile;
  private edges?: ViewportEdges;
  private previous?: Tile;
  private timer?: ReturnType<typeof setTimeout>;
  private warming?: {rect: PreviewRegion; result: Promise<Tile | undefined>};

  get active() { return !!this.request; }
  pan() { this.refresh?.(); }

  prepare(photo: Photo, fit: Preview, image: HTMLImageElement, pointer: () => [number,number] | undefined) {
    if (!rawExtensions.has(photo.extension.toLowerCase()) || photo.missing) return;
    clearTimeout(this.timer);
    this.timer = setTimeout(() => this.prime(photo, fit, image, pointer(), true), 250);
  }

  prime(photo: Photo, fit: Preview, image: HTMLImageElement, pointer?: [number,number], idle = false) {
    clearTimeout(this.timer);
    if (this.request || photo.missing || document.hidden || image.hidden || !rawExtensions.has(photo.extension.toLowerCase())) return;
    const rect = zoomTarget(image, [0,0,...librarySize(fit)], pointer, this.warming?.rect ?? this.tile?.rect, idle ? 'idle' : 'zoom');
    if (!rect) return;
    this.dropWarm();
    this.warming = {rect, result: fetchTile(photo.id, fit, rect, true).catch(() => undefined)};
  }

  private dropWarm() {
    if (!this.warming) return;
    void this.warming.result.then(tile => tile?.source.clear());
    this.warming = undefined;
  }

  private dropTile() {
    this.dropEdges();
    this.tile?.layer.remove();
    this.tile?.source.clear();
    this.tile = undefined;
    this.dropPrevious();
  }

  private dropEdges() {
    this.edges?.clear();
    this.edges = undefined;
  }

  private dropPrevious() {
    this.previous?.source.clear();
    this.previous = undefined;
  }

  clear() {
    clearTimeout(this.timer);
    this.dropWarm();
    this.request?.abort();
    this.request = undefined;
    this.refresh = undefined;
    this.dropTile();
  }

  update(photo: Photo, fit: Preview, image: HTMLImageElement, enlarged: boolean, show: (frame: Preview) => void, status: (text: string) => void) {
    if (!enlarged) {
      if (this.request) {
        this.request.abort();
        this.request = undefined;
        this.refresh = undefined;
        this.dropPrevious();
        this.dropEdges();
        if (this.tile) this.tile.layer.hidden = true;
        show(fit);
      }
      return;
    }
    if (this.request) { this.refresh?.(true); return; }
    this.request = new AbortController();
    const {signal} = this.request, {id} = photo;
    const area = image.parentElement!;
    if (this.tile && this.tile.fit !== fit) this.dropTile();
    const [width, height] = librarySize(fit);
    let crop: PreviewRegion = [0,0,width,height];
    const setSize = ([w,h]: [number,number]) => {
      if (crop[2] === w && crop[3] === h) return;
      crop = [0,0,w,h];
      show({...fit, bound:0, render_width:w, render_height:h});
    };
    if (this.tile) setSize(this.tile.size);
    let queued = false, complete = false;
    const notice = setTimeout(() => status(t('原寸画像を読み込み中…')), 350);
    const covered = (view = this.tile && visibleRect(image, crop)) => this.tile && view &&
      (this.edges ? this.edges.covers(view) : covers(this.tile.rect, view));
    const attachEdges = (tile: Tile) => {
      if (!rawExtensions.has(photo.extension.toLowerCase())) return;
      this.edges = new ViewportEdges(image, tile.layer, tile.rect, crop, tile.version, async (region, idle) => {
        const frame = await invoke('library_region', {id, sourceSize:[fit.width,fit.height], region, idle});
        if (frame.crop_size?.[0] !== crop[2] || frame.crop_size[1] !== crop[3]) throw Error('Invalid viewport');
        return frame;
      });
      if (!this.previous) this.edges.prepare();
    };
    if (this.tile) attachEdges(this.tile);
    const display = (tile: Tile) => {
      // A short reversal should need neither a worker round trip nor a
      // second decode. Keep only one detached layer while zoomed in.
      const old = this.tile;
      this.dropEdges();
      if (tile !== this.previous) this.previous?.source.clear();
      this.previous = undefined;
      if (old) {
        old.layer.remove();
        const pixels = old.rect[2]*old.rect[3] + tile.rect[2]*tile.rect[3];
        // Two decoded 4K views fit in 64 MiB. Never keep a third view.
        if (pixels <= 16_000_000 && old.version === tile.version &&
            old.size[0] === tile.size[0] && old.size[1] === tile.size[1]) this.previous = old;
        else old.source.clear();
      }
      this.tile = tile;
      image.after(tile.layer);
      attachEdges(tile);
      status('');
    };
    const original = async () => {
      const result = await invoke('preview', {id, large:true, bound:0});
      if (signal.aborted) return;
      const decoded = new Image();
      decoded.crossOrigin = 'anonymous';
      decoded.src = result.inline_image ?? convertFileSrc(result.path);
      await decoded.decode();
      if (signal.aborted) return;
      this.dropTile();
      complete = true;
      show({...result, bound:0});
    };
    const load = async () => {
      const view = visibleRect(image, crop);
      if (!view) return original();
      if (covered(view)) return;
      if (this.edges) {
        this.dropPrevious();
        if (await this.edges.extend(view) || signal.aborted || covered()) return;
      }
      // Keep the first foreground render smaller than the idle prefetch.
      const region = paddedRect(view, crop, this.tile?.rect, this.tile ? undefined : 'zoom');
      try {
        if (this.warming && !covers(this.warming.rect, view)) this.dropWarm();
        const warm = this.warming;
        this.warming = undefined;
        let tile = await warm?.result;
        if (tile && (tile.fit !== fit || !covers(tile.rect, view))) {
          tile.source.clear();
          tile = undefined;
        }
        if (!tile && !signal.aborted) tile = await fetchTile(id, fit, region);
        if (!tile || signal.aborted) { tile?.source.clear(); return; }
        // A drag can turn back before the worker finishes. Keep the sharp
        // pixels already covering that view and discard the obsolete strip.
        if (covered()) {
          tile.source.clear();
          return;
        }
        setSize(tile.size);
        display(tile);
      } catch {
        if (!signal.aborted && !covered()) await original();
      }
    };
    const refresh = (layout = false) => {
      if (complete || signal.aborted) return;
      const view = this.tile && visibleRect(image, crop);
      if (view && this.previous && !covered(view) && covers(this.previous.rect, view)) {
        display(this.previous);
        layout = true;
      }
      // Both images scroll together. Writing the same styles on every
      // pointer move would force layout before the next coverage check.
      if (layout && this.tile) {
        placeRegion(image, this.tile.layer, crop, this.tile.rect);
        this.tile.layer.hidden = false;
        this.edges?.place();
      }
      if (queued) return;
      if (covered(view)) {
        if (this.warming) this.dropWarm();
        clearTimeout(notice);
        if (view && !layout) this.edges?.follow(view);
        return;
      }
      queued = true;
      queue = queue.then(async () => {
        if (signal.aborted) return;
        const cancel = () => { void invoke('cancel_preview').catch(() => {}); };
        signal.addEventListener('abort', cancel, {once:true});
        try { await load(); }
        finally { signal.removeEventListener('abort', cancel); }
      }).catch(() => {
        complete = true;
        if (!signal.aborted) status(t('原寸画像を読み込めないため、プレビューを表示しています。'));
      }).finally(() => {
        clearTimeout(notice);
        queued = false;
        refresh(true);
      });
    };
    this.refresh = refresh;
    area.addEventListener('scroll', () => refresh(), {passive:true,signal});
    // The caller finishes positioning the zoom anchor in this event.
    queueMicrotask(() => refresh(true));
    signal.addEventListener('abort', () => clearTimeout(notice), {once:true});
  }
}
