import { bindTouchPinch } from './touch-pinch';
import { LibraryZoom, librarySize } from './library-zoom';
import { createView } from './components/view';
import type { Photo, Preview, Focus } from './models';
interface Card { photo: Photo; element: HTMLElement; area: HTMLDivElement; image: HTMLImageElement; message: HTMLParagraphElement; zoom: number; focus: Focus; request: number; fit?: Preview; original: LibraryZoom; key: string; syncedScroll?: [number, number] }
import { element as $ } from './dom';
import { t } from './i18n';
// Library comparison selects photos; development comparison selects recipe states.

export function createReview({ preview, src, activate, remove, menu, next, zoomed, navigation, key }: { preview(photo: Photo, bound: number, retry: boolean): Promise<Preview>; src(path: string): string; activate(id: number): Promise<boolean>; remove(id: number): Promise<void>; menu(id: number, event: MouseEvent | KeyboardEvent): void; next(id: number): Promise<void>; zoomed(value: number): void; navigation(): void; key(photo: Photo): string }) {
  const stage = $('review-photos');
  const view = createView(stage);
  const cards = new Map<number | null | undefined, Card>();
  let mode = '', photos: Photo[] = [], activeId: number | null | undefined = null, referenceId: number | null = null, candidateId: number | null = null;
  const queued = new Set<Card>();
  let generation = 0, workers = 0;
  const observer = new IntersectionObserver(entries => {
    for (const entry of entries) {
      const card = cards.get(Number((entry.target as HTMLElement).dataset.id));
      if (card?.element !== entry.target) continue;
      if (entry.isIntersecting) queued.add(card);
      else queued.delete(card);
    }
    pump();
  }, { root: stage, rootMargin: '150px' });
  function pump() {
    for (const card of queued) {
      if (workers >= 2) break;
      workers++;
      load(card).finally(() => { workers--; pump(); });
    }
  }
  function center(card: Card) {
    const area = card.area, image = card.image;
    if (!image.hasAttribute('width')) return card.focus;
    return {
      x: image.offsetWidth ? (area.scrollLeft + area.clientWidth / 2 - image.offsetLeft) / image.offsetWidth : .5,
      y: image.offsetHeight ? (area.scrollTop + area.clientHeight / 2 - image.offsetTop) / image.offsetHeight : .5,
    };
  }
  function position(card: Card, point: Focus) {
    card.area.scrollLeft = card.image.offsetLeft + point.x * card.image.offsetWidth - card.area.clientWidth / 2;
    card.area.scrollTop = card.image.offsetTop + point.y * card.image.offsetHeight - card.area.clientHeight / 2;
    card.syncedScroll = [card.area.scrollLeft, card.area.scrollTop];
    card.focus = point;
  }
  function size(card: Card, point = { x: .5, y: .5 }) {
    const width = Number(card.image.getAttribute('width')), height = Number(card.image.getAttribute('height'));
    if (!width || !height) return;
    const fit = Math.min(card.area.clientWidth / width, card.area.clientHeight / height);
    const scale = card.zoom || fit;
    card.image.style.width = `${width * scale}px`;
    card.image.style.height = `${height * scale}px`;
    position(card, point);
  }
  function display(card: Card, frame: Preview) {
    const point = center(card);
    [card.image.width, card.image.height] = librarySize(frame);
    card.image.src = frame.inline_image ?? src(frame.path);
    size(card, point);
  }
  function syncOriginal(card: Card) {
    if (mode !== 'compare' || !card.fit) return;
    const [w, h] = librarySize(card.fit);
    const enlarged = card.zoom > Math.min(card.area.clientWidth / w, card.area.clientHeight / h);
    card.original.update(card.photo, card.fit, card.image, enlarged, frame => {
      card.message.hidden = true;
      display(card, frame);
    }, message => {
      card.message.textContent = message;
      card.message.hidden = !message;
    });
  }
  async function load(card: Card, retry = false) {
    // Until a worker is free, scrolling away can still cancel this request.
    queued.delete(card);
    observer.unobserve(card.element);
    card.original.clear();
    card.fit = undefined;
    const token = ++card.request;
    const current = generation;
    card.message.textContent = t("読み込み中…"); card.message.hidden = false;
    try {
      const result = await preview(card.photo, 1600, retry);
      if (current !== generation || cards.get(card.photo.id) !== card || token !== card.request) return;
      card.fit = result;
      card.image.onload = () => {
        if (cards.get(card.photo.id) !== card || token !== card.request) return;
        card.message.hidden = true; size(card, card.focus);
      };
      card.image.onerror = () => { card.message.textContent = t("画像を読み込めません。「再読み込み」で再試行してください。"); card.message.hidden = false; };
      display(card, result);
      syncOriginal(card);
    } catch (failure) {
      if (current === generation && token === card.request) { card.message.textContent = String(failure); card.message.hidden = false; }
    }
  }
  function targets(card: Card) { return $('compare-linked').checked ? [...cards.values()] : [card]; }
  function zoom(value: number, point?: Focus) {
    const card = cards.get(activeId) || cards.get(candidateId) || cards.values().next().value;
    if (!card || mode !== 'compare') return;
    if (!Number.isFinite(value) || value < 0 || value > 4) return;
    const focus = point || center(card);
    for (const target of targets(card)) {
      target.zoom = value;
      target.focus = focus;
      size(target, focus);
      syncOriginal(target);
    }
    zoomed(value);
  }
  function zoomBy(factor: number) {
    const card = cards.get(activeId) || cards.get(candidateId);
    if (!card || !Number.isFinite(factor) || factor <= 0) return;
    const scale = card.zoom || card.image.offsetWidth / Number(card.image.getAttribute('width'));
    if (Number.isFinite(scale) && scale > 0) zoom(Math.max(.05, Math.min(4, scale * factor)));
  }
  // Changing focus updates these cards through the library selection callback.
  function choose(id: number) {
    return activeId === id ? Promise.resolve(true) : activate(id);
  }
  function makeCard(photo: Photo, element: HTMLElement, previous?: Card) {
    const heading = element.querySelector<HTMLButtonElement>('.review-heading')!;
    const area = element.querySelector<HTMLDivElement>('.review-image-area')!;
    const image = area.querySelector('img')!;
    const message = element.querySelector('p')!;
    const exclude = element.querySelector<HTMLButtonElement>('.review-exclude')!;
    exclude.onclick = () => remove(photo.id);
    element.querySelector<HTMLButtonElement>('.review-retry')!.onclick = () => {
      if (card.original.active) {
        card.original.clear();
        card.message.hidden = true;
        syncOriginal(card);
      } else void load(card, true);
    };
    const linked = mode === 'compare' && $('compare-linked').checked ? cards.get(referenceId) || cards.values().next().value : null;
    const card: Card = { photo, element, area, image, message,
      zoom: linked?.zoom ?? previous?.zoom ?? 0, focus: linked ? center(linked) : previous?.focus ?? {x:.5,y:.5}, request: 0, original: new LibraryZoom(), key: key(photo) };
    heading.onclick = () => choose(photo.id);
    area.onfocus = () => { if (activeId !== photo.id) choose(photo.id); };
    area.onclick = () => choose(photo.id);
    element.oncontextmenu = event => { event.preventDefault(); menu(photo.id, event); };
    area.onkeydown = event => {
      if (event.key === 'ContextMenu' || (event.shiftKey && event.key === 'F10')) {
        event.preventDefault();
        menu(photo.id, event);
      }
    };
    if (mode !== 'compare') return card;
    area.ondblclick = async () => { if (await choose(photo.id)) zoom(card.zoom ? 0 : 1); };
    let pan: {x:number;y:number;left:number;top:number} | null = null, gestureScale: number | null = null;
    bindTouchPinch(area, factor => {
      choose(photo.id).then(ok => { if (ok) zoomBy(factor); });
    }, () => { pan = null; });
    area.onpointerdown = async event => {
      if (event.button !== 0 || !event.isPrimary) return;
      if (!await choose(photo.id)) return;
      if (!card.zoom || !event.buttons) return;
      area.setPointerCapture(event.pointerId);
      pan = { x: event.clientX, y: event.clientY, left: area.scrollLeft, top: area.scrollTop };
    };
    area.onpointermove = event => {
      if (!pan) return;
      area.scrollLeft = pan.left + pan.x - event.clientX;
      area.scrollTop = pan.top + pan.y - event.clientY;
      syncPan(card);
    };
    area.onpointerup = area.onpointercancel = () => { pan = null; };
    area.onscroll = () => {
      const [left, top] = card.syncedScroll || [];
      if (left !== area.scrollLeft || top !== area.scrollTop) syncPan(card);
    };
    area.addEventListener('wheel', event => {
      event.preventDefault();
      const unit = event.deltaMode === 1 ? 16 : event.deltaMode === 2 ? area.clientHeight : 1;
      if (event.ctrlKey) {
        if (gestureScale !== null) return;
        choose(photo.id).then(ok => { if (ok) zoomBy(Math.exp(-event.deltaY * unit * .01)); });
      } else {
        area.scrollLeft += event.deltaX * unit; area.scrollTop += event.deltaY * unit;
        syncPan(card);
      }
    }, { passive: false });
    area.addEventListener('gesturestart', event => { event.preventDefault(); gestureScale = 1; }, { passive: false });
    area.addEventListener('gesturechange', event => {
      if (gestureScale === null || !Number.isFinite(event.scale) || event.scale <= 0) return;
      event.preventDefault(); const factor = event.scale / gestureScale; gestureScale = event.scale;
      choose(photo.id).then(ok => { if (ok) zoomBy(factor); });
    }, { passive: false });
    area.addEventListener('gestureend', () => { gestureScale = null; });
    return card;
  }
  function syncPan(card: Card) {
    const point = center(card);
    card.focus = point;
    if (!$('compare-linked').checked || !card.zoom) return;
    for (const other of cards.values()) if (other !== card) position(other, point);
  }
  function layout() {
    if (!mode) return;
    const count = mode === 'compare' ? 2 : Math.max(1, cards.size);
    const ratio = stage.clientWidth / Math.max(1, stage.clientHeight);
    const columns = mode === 'compare' ? 2 : Math.min(count, Math.max(1, Math.min(Math.floor(stage.clientWidth / 180), Math.round(Math.sqrt(count * ratio)))));
    stage.style.gridTemplateColumns = `repeat(${columns}, minmax(0, 1fr))`;
    const rows = Math.ceil(count / columns);
    stage.style.gridAutoRows = `${Math.max(150, (stage.clientHeight - 20 - 10 * (rows - 1)) / rows)}px`;
    for (const card of cards.values()) {
      size(card, center(card));
      if (card.zoom) syncOriginal(card);
    }
  }
  new ResizeObserver(layout).observe(stage);
  function refreshPreview(id: number) {
    const card = cards.get(id);
    if (!card || card.key === key(card.photo)) return;
    card.original.clear();
    card.fit = undefined;
    card.request++;
    card.key = key(card.photo);
    observer.observe(card.element);
  }
  function update(selection: Photo[], focused: number | null | undefined, replaceActive = false) {
    const previousCount = cards.size;
    const left = cards.get(referenceId), right = cards.get(candidateId);
    const replace = replaceActive && left && right && activeId !== focused;
    const replaceLeft = replace && activeId === referenceId;
    photos = selection; activeId = focused;
    if (!mode) return;
    const ids = photos.map(photo => photo.id);
    if (ids.length && !(referenceId !== null && ids.includes(referenceId))) referenceId = ids[0] ?? null;
    if (ids.length && (!(candidateId !== null && ids.includes(candidateId)) || candidateId === referenceId)) candidateId = ids.find(id => id !== referenceId) ?? null;
    if (mode === 'compare' && focused != null && ids.includes(focused)) {
      if (focused !== referenceId && focused !== candidateId) {
        if (replaceLeft) referenceId = focused;
        else candidateId = focused;
      } else if (replace) {
        // Selecting the opposite photo in the filmstrip keeps both panes distinct.
        [referenceId, candidateId] = [candidateId, referenceId];
      }
    }
    const visible = mode === 'compare' ? photos.filter(photo => photo.id === referenceId || photo.id === candidateId).sort((a,b) => Number(b.id === referenceId) - Number(a.id === referenceId)) : photos;
    const visibleIds = new Set(visible.map(photo => photo.id));
    for (const [id, card] of cards) if (id == null || !visibleIds.has(id)) {
      card.original.clear();
      queued.delete(card);
      observer.unobserve(card.element);
      cards.delete(id);
    }
    view.render(visible.map(photo => <article key={photo.id} className={`review-card${photo.id === activeId ? ' active' : ''}`} tabIndex={-1} data-id={photo.id}
      style={{order: mode === 'compare' && photo.id === referenceId ? -1 : 0}} ref={element => {
        if (element && !cards.has(photo.id)) {
          const previous = mode === 'compare' ? (photo.id === referenceId ? left : right) : undefined;
          const card = makeCard(photo, element, previous); cards.set(photo.id, card); observer.observe(element);
        }
      }}>
      <button className="review-heading" aria-pressed={photo.id === activeId}>{`${mode === 'compare' ? photo.id === referenceId ? t('基準：') : t('候補：') : ''}${photo.name}`}</button>
      <div className="review-image-area" tabIndex={0} aria-label={photo.name}><img alt={photo.name} crossOrigin="anonymous" draggable={false} decoding="async" /></div>
      <p className="review-load" role="status" />
      <div className="review-footer"><span className="review-attributes">{`${'★'.repeat(photo.rating) || t('未評価')}${photo.flag === 1 ? t(' · 採用') : photo.flag === -1 ? t(' · 除外') : ''}${photo.label ? ` · ${photo.label}` : ''}`}</span>
        <button className="review-retry">{t('再読み込み')}</button><button className="review-exclude" disabled={photos.length <= 1} title={t('選択と表示から外します。原本は削除しません。')}>{t('候補から外す')}</button>
      </div>
    </article>));
    for (const photo of visible) {
      const card = cards.get(photo.id)!;
      card.photo = photo;
      refreshPreview(photo.id);
    }
    $('review-message').textContent = mode === 'compare' ? candidateId ? t("下の列で選ぶと白枠の写真が変わります。← → で右の写真を切り替えます。") : t("比較相手をフィルムストリップから選択してください。") : t("{0}枚の候補 · 写真をクリックして評価。「候補から外す」は原本を削除しません。", photos.length);
    $('compare-swap').disabled = !candidateId;
    navigation();
    if (mode === 'compare') zoomed((cards.get(activeId) || cards.get(candidateId))?.zoom || 0);
    if (cards.size !== previousCount) layout();
  }
  function swap() {
    [referenceId, candidateId] = [candidateId, referenceId];
    update(photos, activeId);
  }
  $('compare-swap').onclick = swap;
  async function promote() {
    const id = candidateId;
    if (!id || $('compare-promote').disabled || !await choose(id) || id !== candidateId) return;
    swap();
    await next(id);
  }
  $('compare-promote').onclick = promote;
  $('compare-linked').onchange = () => { if ($('compare-linked').checked) zoom((cards.get(activeId) || cards.get(candidateId))?.zoom || 0); };
  return {
    get active() { return Boolean(mode); },
    get comparing() { return mode === 'compare'; },
    get zoomLevel() { return (cards.get(activeId) || cards.get(candidateId))?.zoom || 0; },
    get referenceId() { return referenceId; },
    get candidateId() { return candidateId; },
    show(value: string, selection: Photo[], focused: number | null | undefined) {
      if (value !== mode) {
        generation++; observer.disconnect(); queued.clear();
        for (const card of cards.values()) card.original.clear();
        cards.clear(); view.render(null); referenceId = focused ?? null; candidateId = null;
      }
      mode = value; $('review-view').hidden = !mode; $('compare-controls').hidden = mode !== 'compare';
      update(selection, focused);
    },
    update, refreshPreview, zoom, zoomBy, promote,
  };
}
