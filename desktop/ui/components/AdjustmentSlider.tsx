import { useEffect, useImperativeHandle, useRef, useState, type CSSProperties, type Ref } from 'react';
import { t } from '../i18n';

export interface SliderState { value: number; disabled: boolean; hidden: boolean; track?: string }
export interface SliderHandle { sync(): void }
const adjustmentKeys = ['ArrowLeft', 'ArrowRight', 'ArrowUp', 'ArrowDown', 'Home', 'End', 'PageUp', 'PageDown'];
interface Props {
  id: string; label: string; title: string; min: number; max: number; step: number; kelvin: boolean; local: boolean; angle: boolean;
  state(): SliderState; prepare(input: HTMLInputElement): void; input(value: number, element: HTMLInputElement, number: boolean): void;
  finish(input: HTMLInputElement): void; reset(): void; sync(): void; levelGrid(show: boolean): void; ref: Ref<SliderHandle>;
}
export function AdjustmentSlider(props: Props) {
  const range = useRef<HTMLInputElement>(null), number = useRef<HTMLInputElement>(null);
  const rangePointer = useRef<number | null>(null);
  const rangeKeys = useRef(new Set<string>());
  const release = useRef<AbortController | null>(null);
  const [state, setState] = useState(props.state);
  const shown = useRef(state);
  const [text, setText] = useState(String(state.value));
  useImperativeHandle(props.ref, () => ({ sync() {
    const next = props.state(), last = shown.current;
    if (next.value !== last.value || next.disabled !== last.disabled || next.hidden !== last.hidden || next.track !== last.track) {
      shown.current = next;
      setState(next);
    }
    if (document.activeElement !== number.current) setText(props.angle ? next.value.toFixed(2) : String(next.value));
  } }), []);
  useEffect(() => {
    const inputs = [range.current!, number.current!];
    const finishChange = (event: Event) => {
      // Chromium fires change on each keyboard step, before the held key is released.
      if (event.currentTarget === range.current && rangeKeys.current.size) return;
      finish(event.currentTarget as HTMLInputElement);
    };
    for (const input of inputs) input.addEventListener('change', finishChange);
    return () => {
      for (const input of inputs) input.removeEventListener('change', finishChange);
      release.current?.abort();
    };
  }, []);
  // Only the active slider needs to catch a release outside its bounds.
  function watchRelease() {
    if (release.current) return;
    release.current = new AbortController();
    const {signal} = release.current;
    window.addEventListener('blur', () => finish(range.current!), {signal});
    for (const event of ['pointerup', 'pointercancel'] as const) {
      window.addEventListener(event, e => {
        if (e.pointerId === rangePointer.current) finish(range.current!);
      }, {signal});
    }
  }
  const rangeValue = props.kelvin ? Math.log(state.value / props.min) / Math.log(props.max / props.min) * 1000 : state.value;
  function change(element: HTMLInputElement, numeric: boolean) {
    if (numeric) setText(element.value);
    const value = !numeric && props.kelvin ? Math.round(props.min * (props.max / props.min) ** (Number(element.value) / 1000)) : Number(element.value);
    if (element.value !== '' && Number.isFinite(value) && value >= props.min && value <= props.max) props.input(value, element, numeric);
  }
  function finish(element: HTMLInputElement) {
    if (element === range.current) {
      release.current?.abort();
      release.current = null;
      rangePointer.current = null;
      rangeKeys.current.clear();
    }
    props.finish(element); if (props.angle) props.levelGrid(false);
  }
  function reset(event: React.MouseEvent<HTMLInputElement>) {
    event.preventDefault();
    props.reset();
    const value = props.state().value;
    setText(props.angle ? value.toFixed(2) : String(value));
  }
  // Reserve the white-balance rows while the image's color data is loading.
  return <label className="develop-slider" title={props.title} data-tip={t('クリックして数値を入力')}
    style={state.hidden ? {visibility: 'hidden'} : undefined}>
    <span>{props.label}</span>
    <input ref={range} id={props.id} type="range" min={props.kelvin ? 0 : props.min} max={props.kelvin ? 1000 : props.max} step={props.kelvin ? 1 : props.step}
      value={Number.isFinite(rangeValue) ? rangeValue : 0} disabled={state.disabled} style={{ '--range-track': state.track } as CSSProperties}
      aria-label={(props.local ? t('マスクの') : '') + props.label} aria-valuetext={props.kelvin ? `${state.value} K` : undefined}
      onFocus={event => props.prepare(event.currentTarget)} onPointerDown={event => {
        if (event.button !== 0) return;
        rangePointer.current = event.pointerId;
        watchRelease();
        props.prepare(event.currentTarget); if (props.angle) props.levelGrid(true);
      }}
      onInput={event => change(event.currentTarget, false)} onChange={() => {}}
      onPointerUp={event => finish(event.currentTarget)} onPointerCancel={event => finish(event.currentTarget)}
      onBlur={event => {
        const input = event.currentTarget;
        if (rangePointer.current === null) { finish(input); props.sync(); return; }
        // WebKit blurs the thumb on mouse-down. Let native dragging start, then
        // restore keyboard control unless the user actually moved focus.
        if (!event.relatedTarget) queueMicrotask(() => {
          if (rangePointer.current !== null && document.hasFocus() && document.activeElement === document.body) {
            input.focus({preventScroll: true});
          }
        });
      }}
      onKeyDown={event => {
        if (!adjustmentKeys.includes(event.key)) return;
        rangeKeys.current.add(event.key);
        watchRelease();
        if (props.angle) props.levelGrid(true);
      }}
      onKeyUp={event => {
        if (rangeKeys.current.delete(event.key) && !rangeKeys.current.size) finish(event.currentTarget);
      }} onDoubleClick={reset} />
    <input ref={number} id={`${props.id}-value`} type="number" title="" min={props.min} max={props.max} step={props.step} value={text} disabled={state.disabled}
      aria-label={(props.local ? t('マスクの') : '') + props.label + t('の数値')}
      onFocus={event => props.prepare(event.currentTarget)} onPointerDown={event => props.prepare(event.currentTarget)}
      onInput={event => change(event.currentTarget, true)} onChange={() => {}}
      onPointerUp={event => finish(event.currentTarget)} onPointerCancel={event => finish(event.currentTarget)}
      onBlur={event => { finish(event.currentTarget); props.sync(); }} onDoubleClick={reset} />
  </label>;
}
