import { Select } from '@base-ui/react/select';
import { IconCheck, IconChevronDown } from '@tabler/icons-react';
import { resolvedThemeSource, useSource } from '../bus';

type ChoiceItem = { value: string; label: string; lang?: string };
type Props = {
  label: string;
  value: string;
  items: ChoiceItem[];
  placeholder?: string;
  disabled?: boolean;
  onChange: (value: string) => void;
};

export function Choice({ label, value, items, placeholder, disabled, onChange }: Props) {
  const theme = useSource(resolvedThemeSource);
  const selected = items.find((item) => item.value === value);
  return (
    <Select.Root
      items={items}
      value={selected?.value ?? null}
      modal={false}
      disabled={disabled || !items.length}
      onValueChange={(next) => {
        if (next != null) onChange(next);
      }}
    >
      <Select.Trigger aria-label={label} className="field choice-trigger">
        <span lang={selected?.lang}>{selected?.label ?? placeholder ?? label}</span>
        <Select.Icon>
          <IconChevronDown size={16} aria-hidden />
        </Select.Icon>
      </Select.Trigger>
      <Select.Portal className="zt" data-theme={theme}>
        <Select.Positioner
          className="choice-position"
          sideOffset={6}
          align="end"
          alignItemWithTrigger={false}
        >
          <Select.Popup className="choice-menu" aria-label={label}>
            <Select.List>
              {items.map((item) => (
                <Select.Item
                  className="choice-item"
                  value={item.value}
                  key={item.value}
                  lang={item.lang}
                >
                  <Select.ItemText>{item.label}</Select.ItemText>
                  <Select.ItemIndicator>
                    <IconCheck size={16} aria-hidden />
                  </Select.ItemIndicator>
                </Select.Item>
              ))}
            </Select.List>
          </Select.Popup>
        </Select.Positioner>
      </Select.Portal>
    </Select.Root>
  );
}
