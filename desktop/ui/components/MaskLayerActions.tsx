import { useEffect, useRef, useState } from 'react';
import { t } from '../i18n';
import type { Mask } from '../models';

export const maskTools = {brush:'ブラシ', linear:'線形グラデーション', radial:'円形グラデーション'} as const;
export type MaskOperation = 'add' | 'subtract' | 'intersect';
export const operationLabels = {add:'追加', subtract:'減算', intersect:'共通範囲'} as const;

export function MaskToolIcon({kind}: {kind:string}) {
  return <svg viewBox="0 0 20 20" className="mask-tool-icon" aria-hidden="true">
    {kind === 'brush' ? <><path d="m8 11 6.7-7.6c1.1-1.2 2.6.2 1.7 1.4L10 13z"/><path d="M9.8 13c0 3-2.3 4.5-6.8 4 1.5-.9 1.5-1.9 1.8-3.1.5-2.2 2.8-3.2 5-.9Z"/></> :
      kind === 'linear' ? <><path d="M3 5h14M3 10h14M3 15h14"/><path d="m6 17 8-14" strokeDasharray="1 2"/></> :
      kind === 'radial' ? <><ellipse cx="10" cy="10" rx="7.8" ry="5.8"/><ellipse cx="10" cy="10" rx="4.4" ry="3" strokeDasharray="1 2"/></> :
      <><rect x="3" y="3" width="10" height="10" rx="1.5"/><path d="M7 15v2h10V7h-2"/></>}
  </svg>;
}

interface Props {
  masks: Mask[]; index: number;
  choose(operation: MaskOperation, kind: string): void;
  combine(operation: MaskOperation, source: number): void;
  reorder(direction: number): void; duplicate(): void; remove(): void;
}

export function MaskLayerActions({masks, index, choose, combine, reorder, duplicate, remove}: Props) {
  const [menu, setMenu] = useState<MaskOperation | 'more' | null>(null);
  const root = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement | null>(null);
  function toggle(value: typeof menu, button: HTMLButtonElement) {
    trigger.current = button;
    setMenu(menu === value ? null : value);
  }
  useEffect(() => {
    if (!menu) return;
    root.current?.querySelector<HTMLButtonElement>('.mask-action-menu button:not(:disabled)')?.focus({preventScroll:true});
    const outside = (event: PointerEvent) => { if (!root.current?.contains(event.target as Node)) setMenu(null); };
    const escape = (event: KeyboardEvent) => {
      if (event.key !== 'Escape') return;
      event.preventDefault(); event.stopPropagation();
      setMenu(null); trigger.current?.focus();
    };
    document.addEventListener('pointerdown', outside);
    document.addEventListener('keydown', escape, true);
    return () => { document.removeEventListener('pointerdown', outside); document.removeEventListener('keydown', escape, true); };
  }, [menu]);
  function run(action: () => void) {
    setMenu(null);
    trigger.current?.focus({preventScroll:true});
    action();
  }
  return <div className="mask-actions" ref={root} onBlur={e => {
    if (e.relatedTarget && !e.currentTarget.contains(e.relatedTarget as Node)) setMenu(null);
  }}>
    <div className="mask-action-bar">
      {(['add','subtract'] as const).map(op => <button key={op} data-mask-action={op} aria-expanded={menu === op}
        onClick={e => toggle(op, e.currentTarget)}><b aria-hidden="true">{op === 'add' ? '＋' : '−'}</b>{t(operationLabels[op])}</button>)}
      <button className="mask-more" aria-label={t('マスクのその他の操作')} title={t('マスクのその他の操作')} data-mask-action="more"
        aria-expanded={menu === 'more' || menu === 'intersect'} onClick={e => toggle('more', e.currentTarget)}>•••</button>
    </div>
    {menu && <div className="mask-action-menu" role="group" aria-label={t(menu === 'more' ? 'マスクのその他の操作' : operationLabels[menu])}>
      {menu === 'more' ? <>
        <button data-mask-action="intersect" onClick={() => setMenu('intersect')}>{t('マスクとの共通範囲')} <span aria-hidden="true">›</span></button>
        <button id="mask-copy" onClick={() => run(duplicate)}>{t('複製')}</button>
        <button id="mask-up" disabled={index === masks.length - 1} onClick={() => run(() => reorder(1))}>{t('上のレイヤーへ')}</button>
        <button id="mask-down" disabled={!index} onClick={() => run(() => reorder(-1))}>{t('下のレイヤーへ')}</button>
        <button id="mask-delete" onClick={() => run(remove)}>{t('マスク全体を削除')}</button>
      </> : <>
        {Object.entries(maskTools).map(([kind,label]) => <button key={kind} data-mask-draw={kind}
          onClick={() => run(() => choose(menu, kind))}><MaskToolIcon kind={kind}/>{t(label)}</button>)}
        {masks.length > 1 && <><div className="mask-source-heading">{t('既存のマスク')}</div>
          {masks.map((mask, i) => i !== index && <button key={i} data-mask-source={i}
            onClick={() => run(() => combine(menu, i))}><MaskToolIcon kind="group"/>{mask.name}</button>)}</>}
      </>}
    </div>}
  </div>;
}
