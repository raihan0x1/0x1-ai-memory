import { useEffect, useRef, useState } from 'react';

interface TooltipState {
  text: string;
  top: number;
  left: number;
  instant: boolean;
}

/**
 * Global instant tooltip layer for `[data-tooltip]` controls.
 * Replaces sluggish native `title=` tooltips on icon buttons while meeting WCAG 1.4.13
 * (hoverable, Esc-dismissible, and 0ms transition across sibling toolbar icons).
 */
export function GlobalTooltip() {
  const [state, setState] = useState<TooltipState | null>(null);
  const tipRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    let showTimer = 0;
    let hideTimer = 0;
    let activeEl: Element | null = null;
    let groupWarmUntil = 0;

    const place = (el: Element, text: string, instant: boolean) => {
      const r = el.getBoundingClientRect();
      const estW = Math.min(280, Math.max(84, text.length * 6.8 + 20));
      const estH = 28;
      const top =
        r.bottom + 8 + estH > window.innerHeight ? Math.max(8, r.top - estH - 8) : r.bottom + 8;
      const left = Math.max(
        8,
        Math.min(r.left + r.width / 2 - estW / 2, window.innerWidth - estW - 8),
      );
      setState({ text, top: Math.round(top), left: Math.round(left), instant });
    };

    const openFor = (el: Element) => {
      const text = el.getAttribute('data-tooltip');
      if (!text) return;
      window.clearTimeout(hideTimer);
      window.clearTimeout(showTimer);
      const instant = Date.now() < groupWarmUntil;
      const show = () => {
        activeEl = el;
        place(el, text, instant);
        groupWarmUntil = Date.now() + 900;
      };
      if (instant) show();
      else showTimer = window.setTimeout(show, 320);
    };

    const scheduleClose = () => {
      window.clearTimeout(showTimer);
      window.clearTimeout(hideTimer);
      hideTimer = window.setTimeout(() => {
        activeEl = null;
        setState(null);
      }, 110);
    };

    const onPointerEnter = (e: Event) => {
      const target = e.target instanceof Element ? e.target.closest('[data-tooltip]') : null;
      if (target) openFor(target);
    };
    const onPointerLeave = (e: Event) => {
      const target = e.target instanceof Element ? e.target.closest('[data-tooltip]') : null;
      if (target && target === activeEl) scheduleClose();
    };
    const onFocusIn = (e: FocusEvent) => {
      const target = e.target instanceof Element ? e.target.closest('[data-tooltip]') : null;
      if (target) openFor(target);
    };
    const onFocusOut = (e: FocusEvent) => {
      const target = e.target instanceof Element ? e.target.closest('[data-tooltip]') : null;
      if (target && target === activeEl) scheduleClose();
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape' && activeEl) {
        window.clearTimeout(showTimer);
        window.clearTimeout(hideTimer);
        activeEl = null;
        setState(null);
      }
    };

    document.addEventListener('pointerenter', onPointerEnter, true);
    document.addEventListener('pointerleave', onPointerLeave, true);
    document.addEventListener('focusin', onFocusIn);
    document.addEventListener('focusout', onFocusOut);
    document.addEventListener('keydown', onKeyDown);

    return () => {
      window.clearTimeout(showTimer);
      window.clearTimeout(hideTimer);
      document.removeEventListener('pointerenter', onPointerEnter, true);
      document.removeEventListener('pointerleave', onPointerLeave, true);
      document.removeEventListener('focusin', onFocusIn);
      document.removeEventListener('focusout', onFocusOut);
      document.removeEventListener('keydown', onKeyDown);
    };
  }, []);

  if (!state) return null;

  return (
    <div
      ref={tipRef}
      role="tooltip"
      className="rim-tooltip"
      data-open="true"
      data-instant={state.instant ? 'true' : 'false'}
      style={{ top: `${state.top}px`, left: `${state.left}px` }}
    >
      {state.text}
    </div>
  );
}
