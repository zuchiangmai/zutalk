import { useEffect, useId, useRef, useState, type PointerEvent } from 'react';
import type { Diagnostics } from '$proto/Diagnostics';
import type { DiagnosticFile } from '$proto/DiagnosticFile';
import type { DiagnosticPreview } from '$proto/DiagnosticPreview';
import { t, ui, when, word, type Key } from '../bus';
import { handoff, type FileAction } from '../bus/diagnostics';
import { Icon } from '../ds/icons';
import { Button, Pill } from '../ds/primitives';
import './diagnostics.css';

const DRAG_THRESHOLD_PX = 5;
const CONFIRMATION_MS = 2500;
const BYTES_PER_KB = 1024;
const BYTES_PER_MB = BYTES_PER_KB * BYTES_PER_KB;

type Props = { state: Diagnostics; onExport: () => void };

function size(bytes: number) {
  const mb = bytes >= BYTES_PER_MB;
  return new Intl.NumberFormat(ui.lang, {
    style: 'unit',
    unit: mb ? 'megabyte' : 'kilobyte',
    maximumFractionDigits: 1,
  }).format(bytes / (mb ? BYTES_PER_MB : BYTES_PER_KB));
}

/** Both entry points use the same in-flight state, including across navigation. */
export function DiagnosticButton({ state, onExport }: Props) {
  const preparing = state.is === 'Preparing';
  return (
    <Pill disabled={preparing} aria-busy={preparing} onClick={onExport}>
      <Icon name={preparing ? 'refresh' : 'download'} />
      {t(preparing ? 'diagnostics.preparing' : state.is === 'Failed' ? 'refine.retry' : 'diagnose')}
    </Pill>
  );
}

function Timeline({ preview }: { preview: DiagnosticPreview }) {
  const date = new Intl.DateTimeFormat(ui.lang, { dateStyle: 'short' });
  const time = new Intl.DateTimeFormat(ui.lang, { timeStyle: 'medium', hourCycle: 'h23' });
  const seconds = new Intl.NumberFormat(ui.lang, { style: 'unit', unit: 'second', maximumFractionDigits: 3 });
  const title = t('diagnostics.timeline.recent');
  const first = preview.recent[0];
  const spansDates = first && preview.recent.some((event) => date.format(event.t_ms) !== date.format(first.t_ms));
  return (
    <div className="diagnostic-timeline">
      {first && (
        <>
          <strong>{title}</strong>
          <ol aria-label={title}>
            {preview.recent.map(({ t_ms, kind, why, lane, gap_ms }, index) => {
              const reason = why && word('code', why);
              const resolved = kind === 'Restored' || kind === 'Refined';
              const iso = new Date(t_ms).toISOString();
              return (
                <li key={index} data-resolved={resolved}>
                  <time dateTime={iso} title={iso}>{spansDates && date.format(t_ms) + ' '}{time.format(t_ms)}</time>
                  <div>
                    <b>{t(`diagnostics.timeline.${kind}`)}</b>
                    {gap_ms !== null && <span> · {seconds.format(gap_ms / 1000)}</span>}
                    {lane !== null && <span> · {t('diagnostics.timeline.channel', lane + 1)}</span>}
                    {why && reason && (
                      <div>{reason}{reason.toLowerCase() !== why.toLowerCase() && <> <code>{why}</code></>}</div>
                    )}
                  </div>
                </li>
              );
            })}
          </ol>
        </>
      )}
      <div className="k">{t('diagnostics.timeline.included', preview.included)}</div>
      {preview.omitted > 0 && (
        <div className="diagnostic-warning">{t('diagnostics.timeline.omitted', preview.omitted)}</div>
      )}
    </div>
  );
}

function Archive({ file }: { file: DiagnosticFile }) {
  const [feedback, setFeedback] = useState<Key | null>(null);
  const [busy, setBusy] = useState(false);
  const [expanded, setExpanded] = useState(false);
  const contentId = useId();
  const down = useRef<{ x: number; y: number; id: number } | null>(null);
  const report = file.report;
  const missing = feedback === 'code.diagnose.missing';
  useEffect(() => {
    if (feedback !== 'code.copied' && feedback !== 'diagnostics.saved') return;
    const timer = window.setTimeout(() => setFeedback(null), CONFIRMATION_MS);
    return () => window.clearTimeout(timer);
  }, [feedback]);

  const act = async (action: FileAction) => {
    if (busy || missing) return;
    setBusy(true);
    setFeedback(null);
    setFeedback(await handoff(file, action));
    setBusy(false);
  };

  function arm(event: PointerEvent<HTMLDivElement>) {
    if (busy || missing || event.button !== 0 || !event.isPrimary) return;
    event.preventDefault();
    event.currentTarget.setPointerCapture(event.pointerId);
    down.current = { x: event.clientX, y: event.clientY, id: event.pointerId };
  }

  function move(event: PointerEvent<HTMLDivElement>) {
    const start = down.current;
    if (!start || start.id !== event.pointerId || !(event.buttons & 1)) return;
    if (Math.hypot(event.clientX - start.x, event.clientY - start.y) < DRAG_THRESHOLD_PX) return;
    down.current = null;
    event.currentTarget.releasePointerCapture(event.pointerId);
    void act('drag');
  }

  function clear() {
    down.current = null;
  }

  if (missing) return <div className="diagnostic-warning" role="alert">{t('code.diagnose.missing')}</div>;

  return (
    <div className="diagnostic-file">
      <div className="diagnostic-drag" onPointerDown={arm} onPointerMove={move}
        onPointerUp={clear} onPointerCancel={clear} onLostPointerCapture={clear}>
        <div className="diagnostic-zip" aria-hidden="true"><Icon name="archive" size="lg" />ZIP</div>
        <div>
          <div className="diagnostic-ready" role="status"><Icon name="check" />{t('code.diagnose.done')}</div>
          <strong>{file.name}</strong>
          <div className="k">{when(report.created_ms)} · {size(file.bytes)}</div>
          <div className="diagnostic-hint"><Icon name="grip" />{t('diagnostics.drag')}</div>
        </div>
      </div>
      {report.events === 0 ? (
        <div className="diagnostic-warning">{t('diagnostics.empty')}</div>
      ) : report.incomplete ? (
        <div className="diagnostic-warning">{t('diagnostics.partial')}</div>
      ) : null}
      <div className="diagnostic-actions">
        <button className="diagnostic-toggle" type="button" aria-expanded={expanded}
          aria-controls={contentId} onClick={() => setExpanded(!expanded)}>
          <Icon name={expanded ? 'chevron-down' : 'chevron-right'} size="s" />
          {t('diagnostics.contents')}
        </button>
        <div className="diagnostic-buttons">
          <Pill onClick={() => void act('save')} disabled={busy}>{t('diagnostics.save')}</Pill>
          <Button size="sm" onClick={() => void act('copy')} disabled={busy}>
            <Icon name="copy" />{t(feedback === 'code.copied' ? 'code.copied' : 'diagnostics.copy')}
          </Button>
        </div>
      </div>
      <div role="status" className="diagnostic-feedback">
        {feedback && feedback !== 'code.copied' ? t(feedback) : null}
      </div>
      <div id={contentId} className="diagnostic-contents" hidden={!expanded}>
        <div className="k">{t('diagnostics.includes')}</div>
        {report.first_ms !== null && report.last_ms !== null && (
          <>
            <div>{t('diagnostics.range', when(report.first_ms), when(report.last_ms))}</div>
            <div>{t('diagnostics.counts', report.link_changes, report.caption_gaps, report.refine_failures)}</div>
          </>
        )}
        {expanded && report.timeline && <Timeline preview={report.timeline} />}
      </div>
    </div>
  );
}

/** The same durable receipt remains accessible when a short-lived notice disappears. */
export function DiagnosticResult({ state }: Pick<Props, 'state'>) {
  if (state.is === 'Failed') return <div role="alert" className="diagnostic-warning">{t('code.diagnose')}</div>;
  if (state.is !== 'Ready') return null;
  return <Archive key={state.file.report.created_ms} file={state.file} />;
}
