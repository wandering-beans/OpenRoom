import { convertFileSrc, invoke } from './backend';
import type { Preview } from './models';
import { t } from './i18n';

// Use the source scale while the smaller preview is on screen. The full render
// supplies the exact post-crop dimensions once it arrives.
export function librarySize(frame: Preview) {
  const { render_width: w, render_height: h } = frame;
  const scale = frame.bound === 0 ? 1 : Math.max(1, Math.max(frame.width, frame.height) / Math.max(w, h));
  return [Math.round(w * scale), Math.round(h * scale)] as const;
}

// Full frames share one native renderer. Skip queued photos that have left the
// screen, and cancel only the pane that currently owns it.
let queue = Promise.resolve();
export class LibraryZoom {
  private request?: AbortController;

  get active() { return !!this.request; }

  clear() {
    this.request?.abort();
    this.request = undefined;
  }

  update(id: number, fit: Preview, enlarged: boolean, show: (frame: Preview) => void, status: (text: string) => void) {
    if (!enlarged) {
      if (this.request) { this.clear(); show(fit); }
      return;
    }
    if (this.request) return;
    this.request = new AbortController();
    const {signal} = this.request;
    const notice = setTimeout(() => status(t('原寸画像を読み込み中…')), 350);
    const timer = setTimeout(() => {
      queue = queue.then(async () => {
        if (signal.aborted) return;
        const cancel = () => { void invoke('cancel_preview').catch(() => {}); };
        signal.addEventListener('abort', cancel, {once:true});
        const result = await invoke('preview', {id, large:true, bound:0})
          .finally(() => signal.removeEventListener('abort', cancel));
        if (signal.aborted) return;
        const decoded = new Image();
        decoded.crossOrigin = 'anonymous';
        decoded.src = result.inline_image ?? convertFileSrc(result.path);
        await decoded.decode();
        if (!signal.aborted) show({...result, bound:0});
      }).catch(() => {
        if (!signal.aborted) status(t('原寸画像を読み込めないため、プレビューを表示しています。'));
      }).finally(() => clearTimeout(notice));
    }, 70);
    signal.addEventListener('abort', () => { clearTimeout(timer); clearTimeout(notice); }, {once:true});
  }
}
