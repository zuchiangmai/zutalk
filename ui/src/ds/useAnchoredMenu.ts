import { useLayoutEffect, useRef, type KeyboardEvent, type RefObject } from 'react';

const EDGE = 12;
const GAP = 6;
const MIN_BELOW = 148;

export function menuPlacement(anchor: Pick<DOMRect, 'top' | 'bottom' | 'right'>, width: number, viewport: { width: number; height: number }) {
  const below = viewport.height - anchor.bottom - EDGE - GAP;
  const above = anchor.top - EDGE - GAP;
  const up = below < MIN_BELOW && above > below;
  return {
    up,
    inset: (up ? viewport.height - anchor.top : anchor.bottom) + GAP,
    height: Math.max(0, up ? above : below),
    left: Math.max(EDGE, Math.min(anchor.right - width, viewport.width - width - EDGE)),
  };
}

export function moveMenuFocus(event: KeyboardEvent<HTMLElement>) {
  if (event.nativeEvent.isComposing || !['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(event.key)) return;
  const options = Array.from(event.currentTarget.querySelectorAll<HTMLButtonElement>('[role^="menuitem"]:not(:disabled)'));
  if (!options.length) return;
  event.preventDefault();
  const index = options.findIndex(item => item === document.activeElement);
  const next = event.key === 'Home' ? 0 : event.key === 'End' ? options.length - 1 :
    (index + (event.key === 'ArrowDown' ? 1 : -1) + options.length) % options.length;
  options[next].focus();
}

export function useAnchoredMenu(open: boolean, onDismiss: () => void, floating?: RefObject<HTMLElement | null>) {
  const root = useRef<HTMLDivElement>(null);
  const dismiss = useRef(onDismiss);
  dismiss.current = onDismiss;
  useLayoutEffect(() => {
    const wrap = root.current;
    const trigger = wrap?.querySelector('button');
    const menu = floating ? floating.current : wrap?.querySelector<HTMLElement>(':scope > .anchored-menu');
    if (!open || !wrap || !trigger || !menu) return;
    const place = () => {
      const box = trigger.getBoundingClientRect();
      menu.style.setProperty('--anchor-width', box.width + 'px');
      const p = menuPlacement(box, menu.offsetWidth, { width: window.innerWidth, height: window.innerHeight });
      menu.dataset.side = p.up ? 'top' : 'bottom';
      menu.style.left = p.left + 'px';
      menu.style.top = p.up ? 'auto' : p.inset + 'px';
      menu.style.bottom = p.up ? p.inset + 'px' : 'auto';
      menu.style.setProperty('--room', p.height + 'px');
    };
    const outside = (event: Event) => {
      if (event.target instanceof Node && !wrap.contains(event.target) && !menu.contains(event.target)) dismiss.current();
    };
    const scroll = (event: Event) => {
      if (event.target instanceof Node && menu.contains(event.target)) return;
      place();
    };
    place();
    const observer = new ResizeObserver(place);
    observer.observe(trigger);
    observer.observe(menu);
    window.addEventListener('resize', place);
    window.addEventListener('scroll', scroll, true);
    document.addEventListener('pointerdown', outside);
    document.addEventListener('focusin', outside);
    return () => {
      observer.disconnect();
      window.removeEventListener('resize', place);
      window.removeEventListener('scroll', scroll, true);
      document.removeEventListener('pointerdown', outside);
      document.removeEventListener('focusin', outside);
    };
  }, [open, floating]);
  return root;
}
