import { useEffect, useMemo, useState } from 'react';
import YAML from 'yaml';
import { HelpCircle, Trash2 } from '../components/Icons';
import { useRealtimePods } from '../hooks/useRealtimePods';
import { useRealtimeEvents } from '../hooks/useRealtimeResources';
import { useNamespace } from '../context/NamespaceContext';
import { DataTable } from '../components/DataTable';
import { AddressList, collectAddresses } from '../components/AddressList';
import { PodDetailPanel } from '../components/PodDetailPanel';
import { ConfirmDialog } from '../components/ConfirmDialog';
import { StatusBadge } from '../components/StatusBadge';
import type { Pod } from '../types';
import {
  timeAgo,
  matchesResourceNameFilter,
  formatCpuCores,
  parseCpuToCores,
  parseK8sMemoryToGB,
  parseK8sQuantityToBytes,
} from '../utils';
import { getAuthToken } from '../utils/auth';
import { deletePod, fetchSecretData } from '../hooks/useKubernetes';
import { openPanelTab } from '../components/BottomPanel';

type PodSortKey =
  | 'name'
  | 'namespace'
  | 'node'
  | 'pod_ip'
  | 'status'
  | 'ready'
  | 'restarts'
  | 'cpu'
  | 'memory'
  | 'controlled_by'
  | 'qos'
  | 'age';

const sanitizePodYamlForEdit = (yamlText: string) => {
  try {
    const parsed = YAML.parse(yamlText) as Record<string, unknown> | null;
    if (!parsed || typeof parsed !== 'object') return yamlText;

    const metadata = (parsed.metadata as Record<string, unknown> | undefined) ?? undefined;
    if (metadata && typeof metadata === 'object') {
      delete metadata.managedFields;
      delete metadata.resourceVersion;
      delete metadata.uid;
      delete metadata.generation;
      delete metadata.creationTimestamp;
      delete metadata.selfLink;

      const annotations = metadata.annotations as Record<string, unknown> | undefined;
      if (annotations && typeof annotations === 'object') {
        delete annotations['kubectl.kubernetes.io/last-applied-configuration'];
        if (Object.keys(annotations).length === 0) delete metadata.annotations;
      }
    }

    delete parsed.status;

    return YAML.stringify(parsed, { lineWidth: 0 });
  } catch {
    return yamlText;
  }
};

const formatPodMemoryGb = (value?: string | null): string => {
  if (!value || value === '-') return '-';
  const gb = parseK8sMemoryToGB(value);
  if (!Number.isFinite(gb) || gb <= 0) return '-';
  return `${gb >= 10 ? gb.toFixed(1) : gb.toFixed(2)} GB`;
};

const toPercent = (value?: number) => {
  if (value == null || Number.isNaN(value)) return 0;
  return Math.max(0, Math.min(100, value));
};

const usageBarWidth = (percent: number) => {
  if (percent <= 0) return 0;
  return Math.max(percent, 6);
};

const cpuCoresOf = (pod: Pod): number => {
  if (pod.cpu == null || pod.cpu === '' || pod.cpu === '-') return 0;
  const cores = parseCpuToCores(String(pod.cpu));
  return Number.isFinite(cores) && cores > 0 ? cores : 0;
};

const memoryGbOf = (pod: Pod): number => {
  if (!pod.memory || pod.memory === '-') return 0;
  const gb = parseK8sMemoryToGB(pod.memory);
  return Number.isFinite(gb) && gb > 0 ? gb : 0;
};

const PodResourceCell = ({
  label,
  percent,
  relative,
  barClass,
}: {
  label: string;
  percent?: number;
  relative?: number;
  barClass: string;
}) => {
  const hasLimit = percent != null && !Number.isNaN(percent);
  const usage = hasLimit ? toPercent(percent) : toPercent(relative);
  const showBar = label !== '-' && usage > 0;
  const title = hasLimit
    ? `${label} · ${Math.round(usage)}% of request or limit`
    : label;
  return (
    <div className="flex flex-col gap-1 min-w-[4.5rem] w-full">
      <span className="text-xs text-text-secondary whitespace-nowrap" title={title}>
        {label}
        {hasLimit ? <span className="ml-1 font-medium text-text">{Math.round(usage)}%</span> : null}
      </span>
      {showBar ? (
        <div
          className="h-1.5 w-full max-w-24 rounded-full bg-hover overflow-hidden"
          title={hasLimit ? `${Math.round(usage)}% of request or limit` : 'Relative to the busiest pod in this list'}
        >
          <div
            className={`h-full rounded-full ${barClass}`}
            style={{ width: `${usageBarWidth(usage)}%` }}
          />
        </div>
      ) : null}
    </div>
  );
};

const getPodEventSortTimestamp = (event: { last_timestamp?: string; first_timestamp?: string }): number => {
  const ts = Date.parse(event.last_timestamp || event.first_timestamp || '');
  return Number.isNaN(ts) ? 0 : ts;
};

const normalizePodErrorMessage = (input: string): string => {
  const text = input.trim();
  if (!text) return '';
  const failedSchedulingPrefix = /^failedscheduling\s*:\s*/i;
  return text.replace(failedSchedulingPrefix, '').trim();
};

export const PodsPage = () => {
  const [, forceUpdate] = useState({});
  
  // WebSocket realtime data (always enabled)
  const { data, isLoading, error } = useRealtimePods<Pod>({
    enabled: true,
  });
  const { data: eventsData } = useRealtimeEvents();
  
  const { selectedNamespaces, resourceNameFilter } = useNamespace();
  const [selectedPod, setSelectedPod] = useState<Pod | null>(null);
  const [panelOpen, setPanelOpen] = useState(false);
  const [selectedRows, setSelectedRows] = useState<string[]>([]);
  const [confirmDelete, setConfirmDelete] = useState<{ keys: string[]; label: string } | null>(null);
  const [isDeleting, setIsDeleting] = useState(false);
  const [decodedSecrets, setDecodedSecrets] = useState<Record<string, Record<string, string>>>({});
  const [sortState, setSortState] = useState<{ key: PodSortKey; direction: 'asc' | 'desc' }>({
    key: 'age',
    direction: 'desc',
  });

  const podStatusTooltipByKey = useMemo(() => {
    const selectedByPod = new Map<string, {
      text: string;
      type: string;
      ts: number;
    }>();
    const events = eventsData || [];

    for (const event of events) {
      const eventAny = event as any;
      const involvedRaw = typeof eventAny?.involved_object === 'string' ? eventAny.involved_object : '';
      const legacyKind = typeof eventAny?.kind === 'string' ? eventAny.kind : '';
      const legacyEventName = typeof eventAny?.name === 'string' ? eventAny.name : '';

      const involved = involvedRaw
        || (legacyKind.toLowerCase() === 'pod' && legacyEventName
          ? `Pod/${legacyEventName.split('.')[0] || ''}`
          : '');

      if (!involved || !involved.toLowerCase().startsWith('pod/')) continue;

      const podName = involved.split('/')[1] || '';
      const namespace = (eventAny.namespace as string) || 'default';
      if (!podName) continue;

      const key = `${namespace}/${podName}`;
      const message = String(eventAny.message || eventAny.note || '').trim();
      const reason = String(eventAny.reason || '').trim();
      if (!message && !reason) continue;

      const candidateType = String(eventAny.type || eventAny.type_ || '').toLowerCase();
      const candidateTs = getPodEventSortTimestamp(eventAny);
      const existing = selectedByPod.get(key);
      const shouldReplace = !existing
        || (candidateType === 'warning' && existing.type !== 'warning')
        || (candidateType === existing.type && candidateTs >= existing.ts);

      if (!shouldReplace) continue;

      const age = timeAgo(eventAny.last_timestamp || eventAny.first_timestamp || '');
      const eventText = reason.toLowerCase() === 'failedscheduling'
        ? (message || reason)
        : (reason && message ? `${reason}: ${message}` : (message || reason));
      selectedByPod.set(key, {
        text: age ? `${eventText} (${age})` : eventText,
        type: candidateType,
        ts: candidateTs,
      });
    }

    const byPod = new Map<string, string>();
    selectedByPod.forEach((value, key) => {
      byPod.set(key, value.text);
    });
    return byPod;
  }, [eventsData]);

  const handleOpenYamlTab = async (pod: Pod) => {
    setPanelOpen(false);
    try {
      const token = getAuthToken();
      const response = await fetch(`/api/pods/${pod.namespace}/${pod.name}/yaml`, {
        headers: token ? { Authorization: token } : {},
      });
      if (!response.ok) throw new Error(`Failed to load YAML: ${response.statusText}`);
      const yaml = await response.text();
      openPanelTab({ type: 'yaml-editor', yamlContent: sanitizePodYamlForEdit(yaml), title: pod.name });
    } catch {
      // silently ignore — the YAML editor will start empty
      openPanelTab({ type: 'yaml-editor' });
    }
  };

  const handleOpenShellTab = (pod: Pod) => {
    setPanelOpen(false);
    openPanelTab({ type: 'pod-exec', podName: pod.name, namespace: pod.namespace });
  };

  const handleOpenFilesTab = (pod: Pod) => {
    setPanelOpen(false);
    openPanelTab({ type: 'pod-files', podName: pod.name, namespace: pod.namespace });
  };

  const handleOpenLogsTab = (pod: Pod) => {
    setPanelOpen(false);
    openPanelTab({ type: 'logs', podName: pod.name, namespace: pod.namespace });
  };

  const handleDeleteSingle = async (namespace: string, name: string) => {
    setConfirmDelete({ keys: [`${namespace}/${name}`], label: name });
    setPanelOpen(false);
  };

  const handleDeleteSelected = () => {
    if (selectedRows.length === 0) return;
    setConfirmDelete({
      keys: selectedRows,
      label: selectedRows.length === 1 ? selectedRows[0].split('/')[1] : `${selectedRows.length} pods`,
    });
  };

  const handleConfirmDelete = async () => {
    if (!confirmDelete) return;
    setIsDeleting(true);
    try {
      await Promise.all(
        confirmDelete.keys.map((key) => {
          const [ns, name] = key.split('/');
          return deletePod(ns, name);
        })
      );
      setSelectedRows([]);
      setConfirmDelete(null);
    } finally {
      setIsDeleting(false);
    }
  };

  // Fetch and decode secret data for selected pod
  useEffect(() => {
    if (!selectedPod || !selectedPod.containers) {
      setDecodedSecrets({});
      return;
    }

    const fetchSecrets = async () => {
      const secretNames = new Set<string>();

      selectedPod.containers?.forEach((container) => {
        container.environment_variables?.forEach((env) => {
          if (env.source === 'secret' && env.value) {
            const idx = env.value.lastIndexOf('/');
            if (idx > 0) {
              const secretName = env.value.substring(0, idx);
              if (secretName) secretNames.add(secretName);
            }
          }
        });
      });

      if (secretNames.size === 0) {
        setDecodedSecrets({});
        return;
      }

      const resolved: Record<string, Record<string, string>> = {};
      await Promise.allSettled(
        Array.from(secretNames).map(async (secretName) => {
          const data = await fetchSecretData(selectedPod.namespace, secretName);
          if (data && Object.keys(data).length > 0) {
            resolved[`${selectedPod.namespace}/${secretName}`] = data;
          }
        })
      );

      setDecodedSecrets(resolved);
    };

    fetchSecrets();
  }, [selectedPod]);

  // Force re-render every 10 seconds to update ages
  useEffect(() => {
    const interval = setInterval(() => {
      forceUpdate({});
    }, 10000); // Update every 10 seconds

    return () => clearInterval(interval);
  }, []);

  // Clean up selected rows when pods are removed from data
  useEffect(() => {
    if (!data || data.length === 0) {
      setSelectedRows([]);
      return;
    }

    const currentKeys = new Set(data.map(pod => `${pod.namespace}/${pod.name}`));
    setSelectedRows(prev => prev.filter(key => currentKeys.has(key)));
  }, [data]);

  useEffect(() => {
    if (!data || data.length === 0) {
      setSelectedPod(null);
      return;
    }

    if (!selectedPod) {
      return; // Don't auto-select first pod
    }

    const updatedSelected = data.find((item) => item.name === selectedPod.name && item.namespace === selectedPod.namespace);
    if (!updatedSelected) {
      setSelectedPod(null); // Clear selection if pod was deleted
    } else {
      setSelectedPod(updatedSelected); // Update with fresh data
    }
  }, [data, selectedPod]);

  const resourcePeaks = useMemo(() => {
    let maxCpu = 0;
    let maxMemory = 0;
    for (const pod of data || []) {
      maxCpu = Math.max(maxCpu, cpuCoresOf(pod));
      maxMemory = Math.max(maxMemory, memoryGbOf(pod));
    }
    return { maxCpu, maxMemory };
  }, [data]);

  const columns = [
    {
      header: 'Name',
      accessor: (row: Pod) => (
        <span className="font-medium text-text">{row.name}</span>
      ),
      width: '16%',
      sortable: true,
      sortKey: 'name',
    },
    {
      header: 'Namespace',
      accessor: 'namespace' as const,
      width: '11%',
      sortable: true,
      sortKey: 'namespace',
    },
    {
      header: 'Status',
      accessor: (row: Pod) => {
        const podStatus = row.display_status || row.status || row.phase || 'Unknown';
        const normalized = podStatus.toLowerCase();
        const hasErrorDetails = Boolean((row.last_error || '').trim());
        const podKey = `${row.namespace}/${row.name}`;
        const eventDetails = podStatusTooltipByKey.get(podKey);
        const showWarning = hasErrorDetails || (normalized !== 'running' && normalized !== 'completed' && normalized !== 'succeeded');
        const tooltip = eventDetails
          || normalizePodErrorMessage((row.last_error || '').trim())
          || (showWarning ? `Status: ${podStatus}` : podStatus);

        return (
          <span className="whitespace-nowrap inline-flex items-center gap-1.5">
            <StatusBadge status={podStatus} />
            {showWarning && (
              <span className="relative inline-flex group">
                <button
                  type="button"
                  aria-label={tooltip}
                  className="inline-flex text-[var(--color-dashboard-warning)]"
                  onMouseDown={(event) => event.stopPropagation()}
                  onClick={(event) => event.stopPropagation()}
                >
                  <HelpCircle size={14} />
                </button>
                <span
                  className="pointer-events-none absolute bottom-full left-1/2 z-[130] mb-2 hidden w-[min(90vw,40rem)] max-h-56 -translate-x-1/2 overflow-y-auto rounded-md border border-border bg-surface px-3 py-2 text-left text-xs leading-relaxed text-text shadow-lg whitespace-normal break-words group-hover:block group-focus-within:block"
                  role="tooltip"
                >
                  {tooltip}
                </span>
              </span>
            )}
          </span>
        );
      },
      width: '8%',
      sortable: true,
      sortKey: 'status',
    },
    {
      header: 'Ready',
      accessor: (row: Pod) => <span className="whitespace-nowrap">{row.ready || '-'}</span>,
      width: '7%',
      sortable: true,
      sortKey: 'ready',
    },
    {
      header: 'Restarts',
      accessor: (row: Pod) => <span className="whitespace-nowrap">{row.restarts ?? 0}</span>,
      width: '7%',
      sortable: true,
      sortKey: 'restarts',
    },
    {
      header: 'CPU (cores)',
      accessor: (row: Pod) => {
        const cores = cpuCoresOf(row);
        const label = cores > 0 ? formatCpuCores(cores) : '-';
        const relative = resourcePeaks.maxCpu > 0 ? (cores / resourcePeaks.maxCpu) * 100 : 0;
        return (
          <PodResourceCell
            label={label}
            percent={row.cpu_usage_percent}
            relative={relative}
            barClass="bg-blue-500"
          />
        );
      },
      width: '16%',
      sortable: true,
      sortKey: 'cpu',
    },
    {
      header: 'MEMORY(GB)',
      accessor: (row: Pod) => {
        const gb = memoryGbOf(row);
        const relative = resourcePeaks.maxMemory > 0 ? (gb / resourcePeaks.maxMemory) * 100 : 0;
        return (
          <PodResourceCell
            label={formatPodMemoryGb(row.memory)}
            percent={row.memory_usage_percent}
            relative={relative}
            barClass="bg-purple-500"
          />
        );
      },
      width: '16%',
      sortable: true,
      sortKey: 'memory',
    },
    {
      header: 'Node',
      accessor: (row: Pod) => <span className="whitespace-nowrap">{row.node || '-'}</span>,
      width: '11%',
      sortable: true,
      sortKey: 'node',
    },
    {
      header: 'Pod IP',
      accessor: (row: Pod) => (
        <AddressList ipv4Only addresses={collectAddresses(row.pod_ips, row.pod_ip)} />
      ),
      width: '12%',
      sortable: true,
      sortKey: 'pod_ip',
    },
    {
      header: 'Controlled By',
      accessor: (row: Pod) => (
        <span className="whitespace-nowrap">{row.controlled_by || '-'}</span>
      ),
      width: '18%',
      sortable: true,
      sortKey: 'controlled_by',
    },
    {
      header: 'QoS',
      accessor: (row: Pod) => row.qos || '-',
      width: '14%',
      sortable: true,
      sortKey: 'qos',
    },
    {
      header: 'Age',
      accessor: (row: Pod) => timeAgo(row.age),
      width: '15%',
      sortable: true,
      sortKey: 'age',
    },
  ];

  const sortedPods = useMemo((): (Pod & { id: string })[] => {
    let source = [...(data || [])];
    
    // Filter by selected namespaces (if any are selected)
    if (selectedNamespaces.length > 0) {
      source = source.filter((pod) => selectedNamespaces.includes(pod.namespace));
    }
    if (resourceNameFilter.trim()) {
      source = source.filter((pod) => matchesResourceNameFilter(pod.name, resourceNameFilter));
    }
    
    // Add unique id for row selection
    source = source.map((pod) => ({
      ...pod,
      id: `${pod.namespace}/${pod.name}`,
    })) as (Pod & { id: string })[];
    
    const factor = sortState.direction === 'asc' ? 1 : -1;

    return source.sort((first, second) => {
      const firstStatus = first.display_status || first.status || first.phase || '';
      const secondStatus = second.display_status || second.status || second.phase || '';

      if (sortState.key === 'name') return first.name.localeCompare(second.name) * factor;
      if (sortState.key === 'namespace') return first.namespace.localeCompare(second.namespace) * factor;
      if (sortState.key === 'node') return (first.node || '').localeCompare(second.node || '') * factor;
      if (sortState.key === 'pod_ip') return (first.pod_ip || '').localeCompare(second.pod_ip || '') * factor;
      if (sortState.key === 'status') return firstStatus.localeCompare(secondStatus) * factor;
      if (sortState.key === 'ready') return (first.ready || '').localeCompare(second.ready || '') * factor;
      if (sortState.key === 'restarts') return ((first.restarts ?? 0) - (second.restarts ?? 0)) * factor;
      if (sortState.key === 'cpu') {
        return (first.cpu || '').localeCompare(second.cpu || '', undefined, { numeric: true, sensitivity: 'base' }) * factor;
      }
      if (sortState.key === 'memory') {
        return (parseK8sQuantityToBytes(first.memory) - parseK8sQuantityToBytes(second.memory)) * factor;
      }
      if (sortState.key === 'controlled_by') return (first.controlled_by || '').localeCompare(second.controlled_by || '') * factor;
      if (sortState.key === 'qos') return (first.qos || '').localeCompare(second.qos || '') * factor;
      
      if (sortState.key === 'age') {
        const firstAge = Date.parse(first.age || '');
        const secondAge = Date.parse(second.age || '');
        return ((Number.isNaN(firstAge) ? 0 : firstAge) - (Number.isNaN(secondAge) ? 0 : secondAge)) * factor;
      }

      return 0;
    }) as (Pod & { id: string })[];
  }, [data, sortState, selectedNamespaces, resourceNameFilter]);

  const selectedPodWithEvents = useMemo(() => {
    if (!selectedPod) return null;

    const podEvents = (eventsData || [])
      .filter((event) => event.namespace === selectedPod.namespace && event.involved_object === `Pod/${selectedPod.name}`)
      .sort((a, b) => {
        const aTs = Date.parse(a.last_timestamp || a.first_timestamp || '');
        const bTs = Date.parse(b.last_timestamp || b.first_timestamp || '');
        return (Number.isNaN(bTs) ? 0 : bTs) - (Number.isNaN(aTs) ? 0 : aTs);
      })
      .map((event) => ({
        type: event.type,
        reason: event.reason,
        message: event.message,
        count: event.count,
        age: timeAgo(event.last_timestamp || event.first_timestamp || ''),
      }));

    const containersWithDecodedSecrets = selectedPod.containers?.map((container) => ({
      ...container,
      environment_variables: container.environment_variables?.map((env) => {
        if (env.source === 'secret' && env.value) {
          const idx = env.value.lastIndexOf('/');
          if (idx > 0) {
            const secretName = env.value.substring(0, idx);
            const keyName = env.value.substring(idx + 1);
            const key = `${selectedPod.namespace}/${secretName}`;
            const secretData = decodedSecrets[key];
            if (secretData && keyName && secretData[keyName] != null) {
              return { ...env, decoded_value: secretData[keyName] };
            }
          }
        }
        return env;
      }),
    })) || [];

    return {
      ...selectedPod,
      containers: containersWithDecodedSecrets,
      events: podEvents,
    };
  }, [selectedPod, eventsData, decodedSecrets]);

  return (
    <div className="space-y-4">
      <div>
        <h1 className="text-xl font-semibold text-text">Pods <span className="text-base font-normal text-text-secondary">(Real-time pod monitoring)</span></h1>
      </div>

      <div className="space-y-2">
        <DataTable
          columns={columns}
          data={sortedPods}
          isLoading={isLoading}
          error={sortedPods.length === 0 ? (error || undefined) : undefined}
          rowKey="id"
          onRowClick={(row) => {
            setSelectedPod(row);
            setPanelOpen(true);
          }}
          selectedRowKey={panelOpen && selectedPod ? `${selectedPod.namespace}/${selectedPod.name}` : undefined}
          sortState={sortState}
          onSortChange={(nextSort) => setSortState(nextSort as { key: PodSortKey; direction: 'asc' | 'desc' })}
          enableRowSelection={true}
          selectedRows={selectedRows}
          onRowSelectionChange={(rows) => setSelectedRows(rows)}
        />
      </div>

      {panelOpen && selectedPodWithEvents && (
        <>
          <div
            className="fixed inset-0 z-[95] bg-black/20"
            onClick={() => setPanelOpen(false)}
          />
          <PodDetailPanel
            pod={selectedPodWithEvents}
            onClose={() => setPanelOpen(false)}
            onOpenYamlEditor={handleOpenYamlTab}
            onOpenShell={handleOpenShellTab}
            onOpenFiles={handleOpenFilesTab}
            onOpenLogs={handleOpenLogsTab}
            onDelete={handleDeleteSingle}
          />
        </>
      )}

      {selectedRows.length > 0 && (
        <div className="fixed bottom-6 left-1/2 -translate-x-1/2 z-[110] flex items-center gap-3 px-4 py-3 bg-surface border-2 border-orange-500 rounded-xl shadow-2xl animate-in fade-in slide-in-from-bottom-4 duration-200">
          <span className="text-sm text-text-secondary font-medium">
            {selectedRows.length} selected
          </span>
          <div className="w-px h-4 bg-border" />
          <button
            type="button"
            onClick={handleDeleteSelected}
            className="inline-flex items-center gap-2 px-3 py-1.5 text-sm rounded-lg bg-[var(--color-icon-danger)]/10 text-[var(--color-icon-danger)] hover:bg-[var(--color-icon-danger)]/20 font-medium transition-colors"
          >
            <Trash2 size={14} />
            Delete
          </button>
          <button
            type="button"
            onClick={() => setSelectedRows([])}
            className="text-xs text-text-secondary hover:text-text transition-colors"
          >
            Clear
          </button>
        </div>
      )}

      <ConfirmDialog
        open={confirmDelete !== null}
        title={`Delete ${confirmDelete?.label ?? ''}`}
        description={
          confirmDelete && confirmDelete.keys.length === 1
            ? `Are you sure you want to delete "${confirmDelete.label}"? This action cannot be undone.`
            : `Are you sure you want to delete ${confirmDelete?.keys.length} pods? This action cannot be undone.`
        }
        confirmLabel="Delete"
        destructive
        isLoading={isDeleting}
        onConfirm={handleConfirmDelete}
        onCancel={() => setConfirmDelete(null)}
      />
    </div>
  );
};
