import { openPanelTab } from '../components/BottomPanel';

export interface KtailWorkload {
  name: string;
  namespace: string;
  selector_labels?: Record<string, string>;
  labels?: Record<string, string>;
}

const KTAIL_BASE = 'ktail --color always --color-scheme modern';
const FALLBACK_LABEL_KEYS = ['app.kubernetes.io/instance', 'app.kubernetes.io/name', 'app', 'k8s-app'];

const toSelector = (entries: Array<[string, unknown]>): string =>
  entries
    .filter(([key, value]) => key.trim().length > 0 && String(value ?? '').trim().length > 0)
    .map(([key, value]) => `${key}=${String(value)}`)
    .join(',');

const escapeRegex = (value: string) => value.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');

/**
 * Builds a ktail command for a workload's pods. Prefers the workload's pod
 * selector, then well-known app labels, then a pod-name prefix pattern.
 */
export const buildWorkloadKtailCommand = (workload: KtailWorkload): string => {
  const base = `${KTAIL_BASE} -n ${workload.namespace}`;

  const selector = toSelector(
    Object.entries(workload.selector_labels ?? {}).sort(([left], [right]) => left.localeCompare(right))
  );
  if (selector) return `${base} -l ${selector}`;

  const labels = workload.labels ?? {};
  const fallback = toSelector(FALLBACK_LABEL_KEYS.map((key) => [key, labels[key]]));
  if (fallback) return `${base} -l ${fallback}`;

  return `${base} '^${escapeRegex(workload.name)}-'`;
};

export const openWorkloadKtail = (workload: KtailWorkload) => {
  openPanelTab({
    type: 'host-shell',
    title: `ktail ${workload.name}`,
    initialCommand: buildWorkloadKtailCommand(workload),
  });
};
