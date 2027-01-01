import { Switch } from '@base-ui/react/switch';
import type { Key } from '../bus/words';

export function ErrorReporting({
  enabled,
  change,
  t,
}: {
  enabled: boolean;
  change: (enabled: boolean) => void;
  t: (key: Key) => string;
}) {
  return (
    <div className="error-reporting">
      <div>
        <strong>{t('reports.title')}</strong>
        <p id="report-hint">{t('reports.hint')}</p>
      </div>
      <Switch.Root
        className="report-switch"
        checked={enabled}
        onCheckedChange={change}
        aria-label={t('reports.title')}
        aria-describedby="report-hint"
      >
        <Switch.Thumb />
      </Switch.Root>
    </div>
  );
}
