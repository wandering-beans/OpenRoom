import { useEffect, useRef } from 'react';
import { PreviewSource } from '../backend';
import type { DevelopedPreview } from '../models';

// Only render visible rows, one at a time, after the main photo has settled.
let thumbnails = Promise.resolve();
export function RecipeThumbnail({load, waiting, version}: {
  load(): Promise<DevelopedPreview>; waiting(): boolean; version: string;
}) {
  const image = useRef<HTMLImageElement>(null);
  const latest = useRef({load, waiting});
  latest.current = {load, waiting};
  useEffect(() => {
    const node = image.current!;
    node.removeAttribute('src');
    let visible = false, queued = false, disposed = false;
    let timer: ReturnType<typeof setTimeout>;
    function enqueue() {
      thumbnails = thumbnails.then(async () => {
        while (visible && !disposed && latest.current.waiting()) await new Promise(resolve => setTimeout(resolve, 150));
        if (!visible || disposed) return;
        const source = new PreviewSource();
        try {
          const frame = await latest.current.load();
          if (disposed) return;
          const decoded = new Image();
          decoded.crossOrigin = 'anonymous';
          decoded.src = source.get(frame);
          await decoded.decode();
          if (disposed) return;
          const canvas = document.createElement('canvas');
          const scale = 96 / Math.max(decoded.width, decoded.height);
          canvas.width = Math.max(1, Math.round(decoded.width * scale));
          canvas.height = Math.max(1, Math.round(decoded.height * scale));
          canvas.getContext('2d')!.drawImage(decoded, 0, 0, canvas.width, canvas.height);
          node.src = canvas.toDataURL('image/jpeg', .85);
        } finally { source.clear(); }
      }).catch(() => { /* A missing original or a superseded draft still has a usable named row. */ })
        .finally(() => { queued = false; });
    }
    const observer = new IntersectionObserver(([entry]) => {
      visible = entry.isIntersecting;
      if (!visible || queued || node.hasAttribute('src')) return;
      queued = true;
      timer = setTimeout(enqueue, 100);
    });
    observer.observe(node);
    return () => { disposed = true; clearTimeout(timer); observer.disconnect(); };
  }, [version]);
  return <img className="recipe-thumb" ref={image} alt="" />;
}
