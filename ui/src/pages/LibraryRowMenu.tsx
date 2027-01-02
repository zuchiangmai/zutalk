import { useEffect, useRef, useState, type KeyboardEvent } from 'react';
import { createPortal } from 'react-dom';
import type { LibraryRow } from '$proto/LibraryRow';
import { t, useQuery, word } from '../bus';
import { Icon } from '../ds/icons';
import { moveMenuFocus, useAnchoredMenu } from '../ds/useAnchoredMenu';
import { exportLabel, exportersFor } from './exports';
import { exportRecording } from './recordingActions';

type LibraryRowMenuProps = {
  row: LibraryRow;
  exporters: readonly string[];
  onRename: () => void;
  onRemove: () => void;
};

/**
 * One library row's actions: rename, export, delete. What an export needs beyond the row (the
 * audio's file ending, the languages shown) is asked only for the row whose menu is open.
 */
export function LibraryRowMenu({ row, exporters, onRename, onRemove }: LibraryRowMenuProps) {
  const [open, setOpen] = useState(false);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const root = useAnchoredMenu(open, () => setOpen(false), menuRef);
  const detail = useQuery(open ? { view: 'Recording', id: row.id } : null);
  const recording = detail.data;

  useEffect(() => {
    if (open) menuRef.current?.querySelector<HTMLButtonElement>('[role=menuitem]')?.focus();
  }, [open]);

  const leave = (then: () => void) => {
    setOpen(false);
    then();
  };

  const onKeys = (e: KeyboardEvent<HTMLElement>) => {
    if (!open || e.nativeEvent.isComposing) return;
    if (e.key === 'Escape') {
      e.preventDefault();
      e.stopPropagation();
      setOpen(false);
      triggerRef.current?.focus();
    } else {
      moveMenuFocus(e);
    }
  };

  return (
    <div ref={root} className="row-menu-wrap" onKeyDown={onKeys}>
      <button
        ref={triggerRef}
        type="button"
        className="icon-btn row-more"
        aria-label={t('reader.more')}
        title={t('reader.more')}
        aria-haspopup="menu"
        aria-expanded={open}
        onClick={() => setOpen((prev) => !prev)}
      >
        <Icon name="more" size="s" />
      </button>
      {open && createPortal(
        <div ref={menuRef} className="pop menu anchored-menu row-menu" role="menu" aria-label={t('reader.more')} onKeyDown={onKeys}>
          <button type="button" role="menuitem" className="menu-i" onClick={() => leave(onRename)}>
            {t('library.rename')}
          </button>
          <hr />
          <div className="row-menu-label k" role="presentation">
            {t('act.export')}
          </div>
          {recording ? (
            exportersFor(exporters, recording.audio_ext).map((exporter) => (
              <button
                key={exporter}
                type="button"
                role="menuitem"
                className="menu-i"
                onClick={() =>
                  leave(() => {
                    void exportRecording(
                      { id: row.id, title: recording.row.title, audio_ext: recording.audio_ext },
                      exporter,
                      recording.shown,
                    );
                  })
                }
              >
                {exportLabel(exporter, recording.audio_ext)}
              </button>
            ))
          ) : (
            <div className="row-menu-label k" role="status">
              {detail.status === 'error'
                ? word('code', detail.error ?? 'busy')
                : detail.status === 'ready'
                  ? t('code.recording.gone')
                  : t('reader.loading')}
            </div>
          )}
          <hr />
          <button type="button" role="menuitem" className="menu-i danger" onClick={() => leave(onRemove)}>
            <Icon name="trash" size="s" />
            {t('act.remove')}
          </button>
        </div>,
        triggerRef.current?.closest('.zt') ?? document.body,
      )}
    </div>
  );
}
