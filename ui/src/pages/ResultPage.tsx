import { useEffect, useRef, useState, type KeyboardEvent, type ReactNode } from 'react';
import type { HostEvent } from '$proto/HostEvent';
import type { OverviewAnchor } from '$proto/OverviewAnchor';
import type { RecordingView } from '$proto/RecordingView';
import type { Said } from '$proto/Said';
import type { Writing } from '$proto/Writing';
import {
  clock,
  go,
  langName,
  langSource,
  overviewSource,
  pick,
  progressSource,
  send,
  stateSource,
  t,
  useQuery,
  useSource,
  when,
  word,
} from '../bus';
import { Icon } from '../ds/icons';
import { Button, Pill, Tag } from '../ds/primitives';
import { findWriting, refineStatusView } from '../ds/stateView';
import { FileArchiveCard } from './FileArchiveCard';
import { TranscriptList } from './TranscriptList';
import { RecordingOverview } from './RecordingOverview';
import type { Overview } from '../bus/monitor';
import { exportExtension, exportLabel, exportersFor } from './exports';

/** Ordered pipeline stages of post-recording refinement (`core/src/record/`). */
export const REFINE_STEPS = ['closing', 'uploading', 'transcribing', 'translating', 'signing'] as const;

/** Maps a refine step code to 0..4, or -1 for transient retry codes like `offline`. */
export function refineStepIndex(step: string): number {
  return (REFINE_STEPS as readonly string[]).indexOf(step);
}

function isKeyError(code?: string): boolean {
  if (!code) return false;
  return code.startsWith('keys.') || code.startsWith('quota') || code === 'key';
}

export type ResultViewProps = {
  recording: RecordingView;
  overview?: Overview | null;
  progressRefine?: Writing | null;
  progressRefines?: readonly Writing[];
  progressImports?: readonly Writing[];
  progressTitle?: Writing | null;
  exporters: readonly string[];
  onChangeTitle: (text: string) => void;
  onRefine: () => void;
  onOpenSettings: () => void;
  onOpenReader: () => void;
  onCopy: () => void;
  onExport: (exporter: string, languages: string[]) => void;
  onEditLine: (key: string, language: string, text: string) => void;
  onEditSpeaker: (label: string, name: string) => void;
  onAddNote: (
    at_ms: number,
    text: string,
    anchor: string | null,
    quote?: string,
    anchors?: string[],
  ) => void;
  onEditNote?: (key: string, text: string) => void;
  onRemoveNote?: (key: string) => void;
  onLoadedLinesChange?: (lines: [string, Said][]) => void;
  archiveSlot?: ReactNode;
};

/** Pure presentational post-recording Result & Refine page (Result.dc.html + Refine.dc.html). */
export function ResultView({
  recording,
  overview,
  progressRefine = null,
  progressRefines = [],
  progressImports = [],
  progressTitle = null,
  exporters,
  onChangeTitle,
  onRefine,
  onOpenSettings,
  onOpenReader,
  onCopy,
  onExport,
  onEditLine,
  onEditSpeaker,
  onAddNote,
  onEditNote,
  onRemoveNote,
  onLoadedLinesChange,
  archiveSlot,
}: ResultViewProps) {
  const [jump, setJump] = useState<{ target: OverviewAnchor; revision: number; take: number } | null>(null);
  const target = jump?.take === recording.take ? jump.target : null;
  const { row } = recording;
  const [titleDraft, setTitleDraft] = useState(row.title);
  const [exportOpen, setExportOpen] = useState(false);
  const exportMenuRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    setTitleDraft(row.title);
  }, [row.id, row.title]);

  useEffect(() => {
    if (!exportOpen) return;
    const onPointerDown = (e: Event) => {
      const target = e.target;
      if (exportMenuRef.current && target instanceof Node && !exportMenuRef.current.contains(target)) {
        setExportOpen(false);
      }
    };
    const onDocKeyDown = (e: globalThis.KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        setExportOpen(false);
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
  }, [exportOpen]);

  const activeImport = findWriting(progressImports, null, row.id);
  const activeRefine = findWriting(progressRefines, progressRefine, row.id);
  const activeWork = activeImport ?? activeRefine;
  const refineView = activeWork
    ? {
        kind: 'refining' as const,
        labelKey: 'refine.refining' as const,
        stepCode: activeWork.step,
        done: activeWork.done,
        of: activeWork.of,
        canRefine: false,
      }
    : refineStatusView(recording.refine, row.audio);

  const lastStepRef = useRef<{ id: string; idx: number }>({ id: row.id, idx: 0 });
  if (lastStepRef.current.id !== row.id) {
    lastStepRef.current = { id: row.id, idx: 0 };
  }
  const stepIdx = refineView.stepCode ? refineStepIndex(refineView.stepCode) : -1;
  if (stepIdx >= 0) {
    lastStepRef.current.idx = stepIdx;
  } else if (refineView.kind !== 'refining') {
    lastStepRef.current.idx = 0;
  }
  const fallbackStepIdx = typeof refineView.of === 'number' && refineView.of > 0 ? 3 : 0;
  const displayStepIdx =
    stepIdx >= 0 ? stepIdx : Math.max(lastStepRef.current.idx, fallbackStepIdx);
  const langsLabel = row.spoken.map((l) => langName(l, l)).join(' · ');

  const commitTitle = () => {
    const trimmed = titleDraft.trim();
    if (trimmed !== row.title) onChangeTitle(trimmed);
  };

  const onTitleKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.nativeEvent.isComposing || e.keyCode === 229) return;
    if (e.key === 'Enter') {
      e.preventDefault();
      e.currentTarget.blur();
    } else if (e.key === 'Escape') {
      setTitleDraft(row.title);
      e.currentTarget.blur();
    }
  };

  const isTitling = progressTitle?.id === row.id;

  return (
    <article className="doc">
      <div className="title-row">
        <input
          className={row.title_by === 'Hand' ? 'title' : 'title auto'}
          type="text"
          aria-label={t('title')}
          placeholder={row.preview || t('untitled')}
          value={titleDraft}
          onChange={(e) => setTitleDraft(e.target.value)}
          onBlur={commitTitle}
          onKeyDown={onTitleKeyDown}
        />
        {isTitling && <Tag>{t('step.titling')}</Tag>}
      </div>

      <div className="meta">
        <span className="result-saved" role="status" aria-label={t('result.done')} title={t('result.done')}>
          <Icon name="check" size="s" />
        </span>
        <span>{when(row.started)}</span>
        <span className="num recording-duration" title={row.audio ? t('audio.tip') : undefined}>
          {row.audio && <Icon name="waveform" size="s" label={t('audio')} />}
          {clock(row.length_ms)}
        </span>
        {langsLabel && <span>{langsLabel}</span>}
        {row.draft && <Tag title={t('draft.tip')}>{t('draft')}</Tag>}
      </div>

      {overview?.id === row.id && (
        <RecordingOverview key={recording.take} data={overview}
          onJump={line => setJump(prev => ({ target: line, revision: (prev?.revision ?? 0) + 1, take: recording.take }))} />
      )}

      {row.tags.length > 0 && (
        <div className="topics" aria-label={t('tags.label')}>
          {row.tags.map((tag, idx) => (
            <span key={`${tag.label}:${tag.at_ms}:${idx}`} className="topic" style={{ cursor: 'default' }}>
              <span>{tag.label}</span>
              <span className="num">{clock(tag.at_ms)}</span>
            </span>
          ))}
        </div>
      )}

      <div className="acts result-actions">
        {refineView.kind === 'refined' && (
          <Button onClick={onOpenReader}><Icon name="book" size="s" />{t('result.open_reader')}</Button>
        )}
        <span className="spacer" />
        {refineView.kind === 'refined' && row.audio && (
          <button type="button" className="icon-btn" aria-label={t('refine.regenerate')}
            title={t('refine.regenerate')} onClick={onRefine}><Icon name="sparkles" /></button>
        )}
        <button type="button" className="icon-btn" aria-label={t('act.copy')} title={t('act.copy')} onClick={onCopy}>
          <Icon name="copy" />
        </button>
        <div ref={exportMenuRef} style={{ position: 'relative' }}>
          <button type="button" className="icon-btn" aria-label={t('act.export')} title={t('act.export')}
            aria-expanded={exportOpen} onClick={() => setExportOpen(v => !v)}>
            <Icon name="download" />
          </button>
          {exportOpen && (
            <div className="pop pop-right menu" role="menu">
              {exportersFor(exporters, recording.audio_ext).map((exp) => (
                <button
                  key={exp}
                  type="button"
                  role="menuitem"
                  className="menu-i"
                  onClick={() => {
                    setExportOpen(false);
                    onExport(exp, recording.shown);
                  }}
                >
                  {exportLabel(exp, recording.audio_ext)}
                </button>
              ))}
            </div>
          )}
        </div>
        {archiveSlot}
        <div className="result-status" role="status">
          {refineView.kind === 'refining' && (
            <>
              <span className="steps" aria-hidden="true">
                {REFINE_STEPS.map((s, i) => (
                  <i
                    key={s}
                    className={
                      i < displayStepIdx ? 'done' : i === displayStepIdx ? 'now' : ''
                    }
                  />
                ))}
              </span>
              <span className="shimmer" style={{ fontSize: 12.5 }}>
                {activeImport
                  ? `${t('import.active')} · ${word('step code', activeImport.step)}`
                  : stepIdx >= 0
                    ? t('result.refining', word('step code', refineView.stepCode ?? 'closing'))
                    : word('step code', refineView.stepCode ?? 'closing')}
              </span>
              {typeof refineView.of === 'number' && refineView.of > 0 && (
                <span className="num k">
                  {refineView.done ?? 0} / {refineView.of}
                </span>
              )}
              {refineView.stepCode === 'quota.held' && (
                <Pill quiet onClick={onOpenSettings}>
                  {t('refine.open_settings')}
                </Pill>
              )}
            </>
          )}

          {refineView.kind === 'draft' &&
            (row.audio ? (
              <>
                <Pill active onClick={onRefine}>
                  {t('refine.action')}
                </Pill>
                {refineView.detailCode && (
                  <span className="k">{word('code', refineView.detailCode)}</span>
                )}
                {isKeyError(refineView.detailCode) && (
                  <Pill quiet onClick={onOpenSettings}>
                    {t('refine.open_settings')}
                  </Pill>
                )}
              </>
            ) : (
              <span className="k">{t('refine.no_audio_detail')}</span>
            ))}

          {refineView.kind === 'failed' && (
            <>
              <Tag tone="warn">{t('refine.failed')}</Tag>
              {refineView.detailCode && (
                <span className="k">{word('code', refineView.detailCode)}</span>
              )}
              {row.audio && <Pill onClick={onRefine}>{t('refine.retry')}</Pill>}
              {isKeyError(refineView.detailCode) && (
                <Pill quiet onClick={onOpenSettings}>
                  {t('refine.open_settings')}
                </Pill>
              )}
            </>
          )}
        </div>
      </div>

      <TranscriptList
        id={row.id}
        take={recording.take}
        scrollToIndex={target?.seq}
        highlightLineKey={target?.key}
        scrollRevision={jump?.revision}
        speakers={recording.speakers}
        notes={recording.notes}
        activeLangs={recording.shown}
        onEditLine={onEditLine}
        onEditSpeaker={onEditSpeaker}
        onAddNote={onAddNote}
        onEditNote={onEditNote}
        onRemoveNote={onRemoveNote}
        onLoadedLinesChange={onLoadedLinesChange}
      />
    </article>
  );
}

/** Bus-connected post-recording Result page. */
export function ResultPage({ id, hostEvent }: { id: string; hostEvent?: HostEvent }) {
  const state = useSource(stateSource);
  const progress = useSource(progressSource);
  const overview = useSource(overviewSource);
  useSource(langSource);
  const recQuery = useQuery({ view: 'Recording', id });

  const recording = recQuery.data;
  const saved = useQuery(recording?.row?.length_ms ? { view: 'Overview', id, take: recording.take } : null);
  if (!recording || !recording.row) {
    if (recQuery.status === 'error') {
      return (
        <section className="doc">
          <p className="k" role="status">
            {word('code', recQuery.error ?? 'busy')}
          </p>
        </section>
      );
    }
    if (recQuery.status === 'idle' || recQuery.status === 'loading') {
      return (
        <section className="doc">
          <p className="k">{t('reader.loading')}</p>
        </section>
      );
    }
    return (
      <section className="doc">
        <p className="k">{t('code.recording.gone')}</p>
      </section>
    );
  }

  const handleCopy = () => {
    void send({ do: 'CopyTranscript', id, take: recording.take, languages: recording.shown });
  };

  const handleExport = (exporter: string, languages: string[]) => {
    const base = (recording.row.title || recording.row.id).replace(/[\\/:*?"<>|]/g, '_');
    void pick(`${base}.${exportExtension(exporter, recording.audio_ext)}`).then((to) => {
      if (to) {
        void send({ do: 'Export', id: recording.row.id, exporter, languages, to });
      }
    });
  };

  return (
    <ResultView
      overview={saved.status === 'error' && recording.take === 0 ? overview : saved.data}
      key={recording.row.id}
      recording={recording}
      progressRefine={progress.refine}
      progressRefines={progress.refines}
      progressImports={progress.imports}
      progressTitle={progress.title}
      exporters={state?.exporters ?? ['markdown', 'srt', 'vtt', 'audio']}
      onChangeTitle={(text) => void send({ do: 'Change', id, change: { what: 'Title', text } })}
      onRefine={() => void send({ do: 'Refine', id })}
      onOpenSettings={() => go({ page: 'settings', section: 'quota' })}
      onOpenReader={() => go({ page: 'reader', id })}
      onCopy={handleCopy}
      onExport={handleExport}
      onEditLine={(key, language, text) =>
        void send({ do: 'Change', id, change: { what: 'Line', key, language, text } })
      }
      onEditSpeaker={(label, name) =>
        void send({ do: 'Change', id, change: { what: 'Speaker', label, name } })
      }
      onAddNote={(at_ms, text, anchor, quote, anchors) =>
        void send({ do: 'Note', id, op: { op: 'Add', at_ms, text, anchor, quote, anchors } })
      }
      onEditNote={(key, text) => void send({ do: 'Note', id, op: { op: 'Edit', key, text } })}
      onRemoveNote={(key) => void send({ do: 'Note', id, op: { op: 'Remove', key } })}
      archiveSlot={
        <FileArchiveCard
          key={recording.row.id}
          recording={recording}
          hostEvent={hostEvent ?? null}
          defaultOpen={Boolean(hostEvent)}
        />
      }
    />
  );
}
