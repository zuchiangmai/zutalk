import type { HostEvent } from '$proto/HostEvent';
import { ReaderPage } from './ReaderPage';

/** Keep the saved session's event context while opening its full reader. */
export function ResultPage({ id, hostEvent }: { id: string; hostEvent?: HostEvent }) {
  return <ReaderPage id={id} justSaved hostEvent={hostEvent} />;
}
