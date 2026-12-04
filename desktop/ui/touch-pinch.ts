// Touchscreens report two contacts; precision touchpads use wheel or WebKit gesture events.
export function bindTouchPinch(area: Element, zoom: (factor: number, x: number, y: number) => void, begin: () => void) {
  if ('ongesturestart' in window) return;
  let distance = 0;
  function update(event: TouchEvent) {
    const [a, b] = Array.from(event.touches);
    if (event.touches.length !== 2 || !area.contains(a.target as Node) || !area.contains(b.target as Node)) {
      distance = 0;
      return;
    }
    event.preventDefault();
    const next = Math.hypot(a.clientX - b.clientX, a.clientY - b.clientY);
    if (next > 0 && distance > 0) {
      zoom(next / distance, (a.clientX + b.clientX) / 2, (a.clientY + b.clientY) / 2);
    } else if (!distance) {
      begin();
    }
    distance = next;
  }
  for (const name of ['touchstart', 'touchmove', 'touchend', 'touchcancel'] as const) {
    area.addEventListener(name, update as EventListener, { passive: false });
  }
}
