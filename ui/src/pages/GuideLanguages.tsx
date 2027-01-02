import { Combobox } from '@base-ui/react/combobox';
import { IconCheck, IconChevronDown, IconSearch } from '@tabler/icons-react';
import { useId, useMemo, useState } from 'react';
import { MAX_CAPTION_COLUMNS } from '../bus/captionSetup';
import { resolvedThemeSource, useSource } from '../bus';
import { langName, wordsIn } from '../bus/words';

const auto = 'auto';

type Props = {
  language: string;
  codes: string[];
  kind: 'spoken' | 'shown';
  value: string[];
  onChange: (codes: string[]) => void;
};

export function GuideLanguages({ language, codes, kind, value, onChange }: Props) {
  const theme = useSource(resolvedThemeSource);
  const summaryId = useId();
  const captions = kind === 'shown';
  const label = wordsIn(language, captions ? 'guide.captions' : 'setup.spoken');
  const search = wordsIn(language, 'guide.search');
  const [pinned, setPinned] = useState(value);
  const names = useMemo(() => {
    const names = new Map(codes.map(code => [code, langName(code, language)]));
    names.set(auto, wordsIn(language, 'setup.spoken_auto'));
    return names;
  }, [codes, language]);
  const name = (code: string) => names.get(code) ?? langName(code, language);
  const items = useMemo(
    () => [...new Set([...(captions ? [] : [auto]), ...pinned, ...codes])],
    [captions, pinned, codes],
  );
  const selected = !captions && !value.length ? [auto] : value;
  const summary = selected.map(name).join(language.startsWith('zh') || language === 'ja' ? '、' : ', ');
  return (
    <div className="guide-language">
      <span>{label}</span>
      <Combobox.Root
        multiple
        modal={false}
        items={items}
        value={selected}
        itemToStringLabel={name}
        filter={(code, query) => {
          const needle = query.trim().toLowerCase();
          return !needle || [code, name(code), langName(code, code)].some(s => s.toLowerCase().includes(needle));
        }}
        onOpenChange={open => { if (open) setPinned(value); }}
        onValueChange={next => {
          if (captions && (!next.length || next.length > MAX_CAPTION_COLUMNS)) return;
          onChange(next.includes(auto) && value.length ? [] : next.filter(code => code !== auto));
        }}
      >
        <Combobox.Trigger className="field choice-trigger" aria-label={label} aria-describedby={summaryId} title={summary}>
          <span id={summaryId}>{summary}</span>
          {captions ? <small className="num">{value.length}/{MAX_CAPTION_COLUMNS}</small> : value.length > 1 && <small className="num">{value.length}</small>}
          <IconChevronDown size={16} aria-hidden />
        </Combobox.Trigger>
        <Combobox.Portal className="zt" data-theme={theme}>
          <Combobox.Positioner className="choice-position" sideOffset={6} align="end">
            <Combobox.Popup className="choice-menu guide-language-menu" lang={language}>
              <div className="guide-language-search">
                <IconSearch size={16} aria-hidden />
                <Combobox.Input aria-label={search} placeholder={search} />
              </div>
              <Combobox.Empty>{wordsIn(language, 'lang.no_results')}</Combobox.Empty>
              <Combobox.List aria-label={label}>
                {(code: string) => (
                  <Combobox.Item
                    key={code}
                    value={code}
                    className="choice-item"
                    disabled={captions && (value.includes(code) ? value.length === 1 : value.length >= MAX_CAPTION_COLUMNS)}
                  >
                    <span>{name(code)}</span>
                    <Combobox.ItemIndicator><IconCheck size={16} aria-hidden /></Combobox.ItemIndicator>
                  </Combobox.Item>
                )}
              </Combobox.List>
            </Combobox.Popup>
          </Combobox.Positioner>
        </Combobox.Portal>
      </Combobox.Root>
    </div>
  );
}
