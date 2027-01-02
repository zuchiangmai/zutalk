import {
  useEffect,
  useId,
  useRef,
  useState,
  type ButtonHTMLAttributes,
  type KeyboardEvent,
  type ReactNode,
} from 'react';
import { t } from '../bus/words';

/** Armed inline confirmation resets to idle after 4 s to prevent accidental destructive taps (P3.md §3.4). */
export const CONFIRM_ARM_TIMEOUT_MS = 4_000;

export type ConfirmState = { is: 'idle' } | { is: 'armed'; since: number };

export type ConfirmEvent = { is: 'Press' } | { is: 'Timeout' } | { is: 'Cancel' };

export type ConfirmTransition = {
  next: ConfirmState;
  confirmed: boolean;
};

/** Pure state-machine transition for press-again-in-place confirmation (States.dc.html). */
export function confirmStep(state: ConfirmState, event: ConfirmEvent, now: number): ConfirmTransition {
  if (event.is === 'Timeout' || event.is === 'Cancel') {
    return { next: { is: 'idle' }, confirmed: false };
  }
  if (state.is === 'idle') {
    return { next: { is: 'armed', since: now }, confirmed: false };
  }
  if (now - state.since >= CONFIRM_ARM_TIMEOUT_MS) {
    return { next: { is: 'armed', since: now }, confirmed: false };
  }
  return { next: { is: 'idle' }, confirmed: true };
}

export type ButtonProps = ButtonHTMLAttributes<HTMLButtonElement> & {
  variant?: 'primary' | 'ghost';
  size?: 'sm' | 'md' | 'lg';
};

export function Button({ variant = 'primary', size = 'md', className = '', type = 'button', ...rest }: ButtonProps) {
  const cls = [
    'btn',
    variant === 'ghost' ? 'ghost' : '',
    size === 'sm' ? 'sm' : size === 'lg' ? 'lg' : '',
    className,
  ]
    .filter(Boolean)
    .join(' ');
  return <button type={type} className={cls} {...rest} />;
}

export type PillProps = ButtonHTMLAttributes<HTMLButtonElement> & {
  active?: boolean;
  quiet?: boolean;
  danger?: boolean;
  add?: boolean;
  size?: 'md' | 'lg';
};

export function Pill({
  active = false,
  quiet = false,
  danger = false,
  add = false,
  size = 'md',
  className = '',
  type = 'button',
  ...rest
}: PillProps) {
  const cls = [
    'pill',
    active ? 'on' : '',
    quiet ? 'quiet' : '',
    danger ? 'danger' : '',
    add ? 'add' : '',
    size === 'lg' ? 'lg' : '',
    className,
  ]
    .filter(Boolean)
    .join(' ');
  return <button type={type} className={cls} {...rest} />;
}

export type SegOption<T extends string> = { value: T; label: string };

export type SegProps<T extends string> = {
  options: readonly SegOption<T>[];
  disabled?: boolean;
  value: T | null;
  onChange: (value: T) => void;
  ariaLabel?: string;
};

export function Seg<T extends string>({ options, value, onChange, ariaLabel, disabled }: SegProps<T>) {
  return (
    <span className="seg" role="group" aria-label={ariaLabel}>
      {options.map((opt) => (
        <button
          key={opt.value}
          disabled={disabled}
          type="button"
          className={`seg-i${opt.value === value ? ' on' : ''}`}
          aria-pressed={opt.value === value}
          onClick={() => onChange(opt.value)}
        >
          {opt.label}
        </button>
      ))}
    </span>
  );
}

export type TagTone = 'neutral' | 'out' | 'warn' | 'danger' | 'ok';

export type TagProps = {
  tone?: TagTone;
  children: ReactNode;
  className?: string;
  title?: string;
};

export function Tag({ tone = 'neutral', children, className = '', title }: TagProps) {
  const cls = ['tag', tone === 'neutral' ? '' : tone, className].filter(Boolean).join(' ');
  return (
    <span className={cls} title={title}>
      {children}
    </span>
  );
}

export type CardProps = {
  children: ReactNode;
  className?: string;
};

export function Card({ children, className = '' }: CardProps) {
  return <div className={['card', className].filter(Boolean).join(' ')}>{children}</div>;
}

export type InlineConfirmProps = {
  label: string;
  confirmLabel: string;
  onConfirm: () => void;
  disabled?: boolean;
  now?: () => number;
};

/** Press-again-in-place irreversible action button (States.dc.html "销毁音频 · 原处再按一次"). */
export function InlineConfirm({
  label,
  confirmLabel,
  onConfirm,
  disabled = false,
  now = Date.now,
}: InlineConfirmProps) {
  const [state, setState] = useState<ConfirmState>({ is: 'idle' });

  useEffect(() => {
    if (state.is !== 'armed') return;
    const id = setTimeout(() => {
      setState((prev) => confirmStep(prev, { is: 'Timeout' }, now()).next);
    }, CONFIRM_ARM_TIMEOUT_MS);
    return () => clearTimeout(id);
  }, [state, now]);

  const handlePress = () => {
    const { next, confirmed } = confirmStep(state, { is: 'Press' }, now());
    setState(next);
    if (confirmed) onConfirm();
  };

  const handleBlur = () => {
    if (state.is === 'armed') {
      setState((prev) => confirmStep(prev, { is: 'Cancel' }, now()).next);
    }
  };

  const armed = state.is === 'armed';
  return (
    <button
      type="button"
      className={`pill ${armed ? 'danger-armed' : 'danger'}`}
      disabled={disabled}
      onClick={handlePress}
      onBlur={handleBlur}
    >
      {armed ? confirmLabel : label}
    </button>
  );
}

type LanguagePickerItem = {
  code: string;
  nativeName: string;
  localizedName: string;
};

type LanguagePickerMenuProps = {
  items: readonly LanguagePickerItem[];
  searchLabel: string;
  onSelect: (code: string) => void;
  onClose?: () => void;
};

/** Searchable popup menu for choosing from 60+ speech and translation languages. */
export function LanguagePickerMenu({ items, searchLabel, onSelect, onClose }: LanguagePickerMenuProps) {
  const listId = useId();
  const searchable = items.length > 5;
  const trigger = useRef<HTMLElement | null>(null);
  const select = (code: string) => {
    trigger.current?.focus();
    onSelect(code);
  };
  const [query, setQuery] = useState('');
  const [activeIdx, setActiveIdx] = useState(0);
  const menuRef = useRef<HTMLDivElement>(null);
  const inputRef = useRef<HTMLInputElement>(null);
  const itemRefs = useRef<(HTMLButtonElement | null)[]>([]);
  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;

  const needle = query.trim().toLowerCase();
  const filtered = needle
    ? items.filter(
        (item) =>
          item.code.toLowerCase().includes(needle) ||
          item.nativeName.toLowerCase().includes(needle) ||
          item.localizedName.toLowerCase().includes(needle),
      )
    : items;

  const safeIdx = filtered.length > 0 ? Math.min(activeIdx, filtered.length - 1) : -1;

  useEffect(() => {
    setActiveIdx(0);
  }, [needle, items.length]);

  useEffect(() => {
    trigger.current = menuRef.current?.parentElement?.querySelector<HTMLButtonElement>('button.add')
      ?? (document.activeElement instanceof HTMLElement ? document.activeElement : null);
    if (inputRef.current) {
      inputRef.current.focus();
    } else {
      itemRefs.current[0]?.focus();
    }
  }, []);

  useEffect(() => {
    const onPointerDown = (e: Event) => {
      const target = e.target;
      if (menuRef.current && target instanceof Node && !menuRef.current.contains(target) && !trigger.current?.contains(target)) {
        onCloseRef.current?.();
      }
    };
    const onDocKeyDown = (e: globalThis.KeyboardEvent) => {
      if (e.key === 'Escape' && !e.isComposing && e.keyCode !== 229) {
        e.preventDefault();
        e.stopPropagation();
        trigger.current?.focus();
        onCloseRef.current?.();
      }
    };
    document.addEventListener('pointerdown', onPointerDown);
    document.addEventListener('mousedown', onPointerDown);
    document.addEventListener('keydown', onDocKeyDown, true);
    return () => {
      document.removeEventListener('pointerdown', onPointerDown);
      document.removeEventListener('mousedown', onPointerDown);
      document.removeEventListener('keydown', onDocKeyDown, true);
    };
  }, []);

  const handleKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    if (e.nativeEvent.isComposing || e.keyCode === 229) return;
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault();
      if (!filtered.length) return;
      const next = (safeIdx + (e.key === 'ArrowDown' ? 1 : -1) + filtered.length) % filtered.length;
      setActiveIdx(next);
      if (!searchable) itemRefs.current[next]?.focus();
      itemRefs.current[next]?.scrollIntoView?.({ block: 'nearest' });
    } else if (e.key === 'Enter' && searchable && filtered[safeIdx]) {
      e.preventDefault();
      select(filtered[safeIdx].code);
    }
  };

  return (
    <div ref={menuRef} className="pop menu lang-menu" onKeyDown={handleKeyDown}
      onBlur={e => {
        if (e.relatedTarget instanceof Node && !e.currentTarget.contains(e.relatedTarget)
          && !trigger.current?.contains(e.relatedTarget)) onCloseRef.current?.();
      }}>
      {searchable && (
        <div className="lang-menu-search">
          <input
            ref={inputRef}
            type="search"
            role="combobox"
            aria-expanded="true"
            aria-autocomplete="list"
            aria-controls={listId}
            aria-activedescendant={safeIdx < 0 ? undefined : listId + '-' + safeIdx}
            className="field"
            aria-label={searchLabel}
            placeholder={searchLabel}
            value={query}
            onChange={(e) => setQuery(e.target.value)}
          />
        </div>
      )}
      {!filtered.length && <div className="lang-menu-empty" role="status">{t('lang.no_results')}</div>}
      <div id={listId} className="lang-menu-list" role={searchable ? 'listbox' : 'menu'} aria-label={searchLabel}>
        {filtered.map((item, idx) => (
          <button
            key={item.code}
            ref={(el) => {
              itemRefs.current[idx] = el;
            }}
            type="button"
            id={listId + '-' + idx}
            role={searchable ? 'option' : 'menuitem'}
            aria-selected={searchable ? idx === safeIdx : undefined}
            tabIndex={!searchable && idx === safeIdx ? 0 : -1}
            className={`menu-i${idx === safeIdx ? ' on' : ''}`}
            lang={item.code}
            dir="auto"
            onMouseEnter={() => searchable && setActiveIdx(idx)}
            onClick={() => select(item.code)}
          >
            <span>{item.nativeName}</span>
            {item.localizedName !== item.nativeName && (
              <span className="k" aria-hidden="true">
                {item.localizedName}
              </span>
            )}
          </button>
        ))}
      </div>
    </div>
  );
}
