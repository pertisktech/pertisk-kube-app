import { ScrollText } from './Icons';
import { openWorkloadKtail, type KtailWorkload } from '../utils/ktail';

export const ktailLogsColumn = <T extends KtailWorkload>() => ({
  header: 'Logs',
  accessor: (row: T) => (
    <div className="inline-flex items-center justify-center">
      <button
        type="button"
        onClick={(event) => {
          event.stopPropagation();
          openWorkloadKtail(row);
        }}
        title="Tail Logs"
        aria-label="Tail logs"
        className="inline-flex items-center justify-center h-6 w-6 rounded-md border transition-colors hover:opacity-90"
        style={{ borderColor: 'var(--color-border)', color: 'var(--color-primary)', backgroundColor: 'var(--color-surface-elevated)' }}
      >
        <ScrollText size={13} />
      </button>
    </div>
  ),
  width: '42px',
  headerClassName: 'px-0.5 py-2 text-center',
  cellClassName: 'px-0.5 py-1.5 text-center',
});
