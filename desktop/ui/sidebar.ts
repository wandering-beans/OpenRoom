import { element as $ } from './dom';

const storageKey = (id: string) => `openroom.sidebar.${id}`;
function read(id: string) {
  try { return localStorage.getItem(storageKey(id)); } catch { return null; }
}
function write(id: string, value: unknown) {
  try { localStorage.setItem(storageKey(id), String(value)); } catch { /* Layout still works when storage is unavailable. */ }
}

export function initSidebar(resized: () => void) {
  for (const id of ['navigator-panel', 'folder-panel']) {
    const panel = $<HTMLDetailsElement>(id);
    panel.open = read(id) !== 'false';
    panel.addEventListener('toggle', () => { write(id, panel.open); resized(); });
  }
  const switchHeights: ((develop: boolean) => void)[] = [];
  for (const [handleId, targetId, dimension, defaultMin, limit] of [
    ['sidebar-resize', 'sidebar', 'width', 190, () => Math.min(420, innerWidth * .35)],
    ['navigator-resize', 'navigator-preview', 'height', 80, () => innerHeight * .5],
    ['folder-resize', 'folder-content', 'height', 100, () => innerHeight * .6],
  ] as [string, string, 'width' | 'height', number, () => number][]) {
    const handle = $(handleId), target = $(targetId);
    const horizontal = dimension === 'width';
    let key = handleId, minimum = defaultMin;
    let preferred = Number(read(key)) || null;
    let drag: { coordinate: number; size: number } | null = null;
    function apply(value: number | null) {
      const maximum = Math.max(minimum, limit());
      const property = horizontal ? 'width' : '--panel-height';
      const size = value === null ? null : Math.max(minimum, Math.min(maximum, value));
      if (size === null) target.style.removeProperty(property);
      else target.style.setProperty(property, `${size}px`);
      handle.setAttribute('aria-valuemin', String(minimum));
      handle.setAttribute('aria-valuemax', String(Math.round(maximum)));
      if (size !== null || horizontal) handle.setAttribute('aria-valuenow', String(Math.round(size ?? target.offsetWidth)));
    }
    handle.onpointerdown = event => {
      if (event.button !== 0) return;
      event.preventDefault();
      handle.setPointerCapture(event.pointerId);
      handle.focus();
      drag = { coordinate: horizontal ? event.clientX : event.clientY, size: target.getBoundingClientRect()[dimension] };
    };
    handle.onpointermove = event => {
      if (!drag) return;
      preferred = drag.size + (horizontal ? event.clientX : event.clientY) - drag.coordinate;
      apply(preferred);
      resized();
    };
    handle.onpointerup = handle.onpointercancel = event => {
      if (!drag) return;
      drag = null;
      if (handle.hasPointerCapture(event.pointerId)) handle.releasePointerCapture(event.pointerId);
      if (preferred === null) return;
      preferred = target.getBoundingClientRect()[dimension];
      write(key, preferred);
    };
    function resetHeight() {
      preferred = null;
      write(key, '');
      apply(null);
      resized();
    }
    if (!horizontal) {
      // A fixed Library height must not override automatic sizing in Develop.
      switchHeights.push(develop => {
        key = develop ? `develop.${handleId}` : handleId;
        minimum = develop && targetId === 'folder-content' ? 30 : defaultMin;
        preferred = Number(read(key)) || null;
        apply(preferred);
      });
      handle.ondblclick = resetHeight;
      new ResizeObserver(() => {
        if (target.offsetHeight) handle.setAttribute('aria-valuenow', String(target.offsetHeight));
      }).observe(target);
    }
    handle.onkeydown = event => {
      if (!horizontal && event.key === 'Enter') {
        event.preventDefault(); event.stopPropagation();
        resetHeight();
        return;
      }
      const decrease = horizontal ? 'ArrowLeft' : 'ArrowUp';
      const increase = horizontal ? 'ArrowRight' : 'ArrowDown';
      if (![decrease, increase, 'Home', 'End'].includes(event.key)) return;
      event.preventDefault(); event.stopPropagation();
      preferred = event.key === 'Home' ? minimum : event.key === 'End' ? limit()
        : target.getBoundingClientRect()[dimension] + (event.key === increase ? 10 : -10);
      apply(preferred);
      write(key, target.getBoundingClientRect()[dimension]);
      resized();
    };
    apply(preferred);
    window.addEventListener('resize', () => { if (preferred) { apply(preferred); resized(); } });
  }
  return (develop: boolean) => { for (const restore of switchHeights) restore(develop); };
}
