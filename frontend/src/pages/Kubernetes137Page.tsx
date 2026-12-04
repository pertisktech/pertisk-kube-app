import { useEffect, useMemo, useState, type ReactElement } from 'react';
import { FileText, Trash2 } from '../components/Icons';
import { ConfirmDialog, DataTable } from '../components';
import { ResourceDetailPanelLayout, PanelActionButton } from '../components/ResourceDetailPanelLayout';
import { DrawerItem, DrawerTitle } from '../components/drawer';
import { openPanelTab } from '../components/BottomPanel';
import {
  useRealtimeDeviceClasses,
  useRealtimeDeviceTaintRules,
  useRealtimePodGroups,
  useRealtimeResourceClaimTemplates,
  useRealtimeResourceClaims,
  useRealtimeSchedulingWorkloads,
  useRealtimeStorageVersionMigrations,
} from '../hooks/useRealtimeResources';
import type { K8s137Resource } from '../types';
import { getAuthToken } from '../utils/auth';
import { timeAgo } from '../utils';

type FeatureKind =
  | 'resourceclaims'
  | 'resourceclaimtemplates'
  | 'deviceclasses'
  | 'devicetaintrules'
  | 'podgroups'
  | 'schedulingworkloads'
  | 'storageversionmigrations';

const TABS: Array<{ id: FeatureKind; label: string; blurb: string }> = [
  { id: 'resourceclaims', label: 'Resource claims', blurb: 'DRA devices allocated to workloads, including network interface status.' },
  { id: 'resourceclaimtemplates', label: 'Claim templates', blurb: 'Templates that create ResourceClaims for pods and pod groups.' },
  { id: 'deviceclasses', label: 'Device classes', blurb: 'Device classes, including extended resources fulfilled by DRA.' },
  { id: 'devicetaintrules', label: 'Device taints', blurb: 'Taints that keep workloads off selected devices.' },
  { id: 'podgroups', label: 'Pod groups', blurb: 'Gang scheduling groups. A group runs only when every member can be placed.' },
  { id: 'schedulingworkloads', label: 'Scheduling workloads', blurb: 'Workload API objects that own pod groups and shared claims.' },
  { id: 'storageversionmigrations', label: 'Storage migrations', blurb: 'Rewrite stored objects onto the current storage version.' },
];

interface FeatureState {
  data: K8s137Resource[];
  isLoading: boolean;
  error: string | null;
}

function FeatureTable({ kind, state }: { kind: FeatureKind; state: FeatureState }) {
  const [available, setAvailable] = useState<boolean | null>(null);
  const [apiVersion, setApiVersion] = useState<string | null>(null);
  const [selected, setSelected] = useState<K8s137Resource | null>(null);
  const [confirmDelete, setConfirmDelete] = useState<K8s137Resource | null>(null);
  const [isDeleting, setIsDeleting] = useState(false);

  useEffect(() => {
    let cancelled = false;
    const token = getAuthToken();
    fetch(`/api/k8s137/${kind}`, { headers: token ? { Authorization: token } : {} })
      .then(async (response) => {
        if (!response.ok) return { available: false, api_version: null };
        return response.json() as Promise<{ available?: boolean; api_version?: string | null }>;
      })
      .then((payload) => {
        if (cancelled) return;
        setAvailable(payload.available !== false);
        setApiVersion(payload.api_version || null);
      })
      .catch(() => {
        if (!cancelled) setAvailable(null);
      });
    return () => {
      cancelled = true;
    };
  }, [kind]);

  const rows = useMemo(
    () => (state.data || []).map((item) => ({ ...item, id: `${item.namespace}/${item.name}` })),
    [state.data],
  );

  const openYaml = async (item: K8s137Resource) => {
    const token = getAuthToken();
    const response = await fetch(
      `/api/k8s137/${kind}/${encodeURIComponent(item.namespace || '-')}/${encodeURIComponent(item.name)}/yaml`,
      { headers: token ? { Authorization: token } : {} },
    );
    if (!response.ok) throw new Error(response.statusText);
    openPanelTab({ type: 'yaml-editor', yamlContent: await response.text(), title: item.name });
  };

  const remove = async (item: K8s137Resource) => {
    const token = getAuthToken();
    const response = await fetch(
      `/api/k8s137/${kind}/${encodeURIComponent(item.namespace || '-')}/${encodeURIComponent(item.name)}`,
      { method: 'DELETE', headers: token ? { Authorization: token } : {} },
    );
    if (!response.ok && response.status !== 204) throw new Error(response.statusText);
  };

  return (
    <div className="space-y-3">
      {available === false && (
        <p className="rounded-lg border border-border bg-surface px-3 py-2 text-xs text-text-secondary">
          This API is not served by the current cluster. It shows up on Kubernetes 1.37 when the feature is enabled.
        </p>
      )}
      {apiVersion && <p className="text-xs text-text-secondary">API {apiVersion}</p>}
      <DataTable
        columns={[
          { header: 'Name', accessor: 'name' as const, width: '24%' },
          { header: 'Namespace', accessor: (item: K8s137Resource) => item.namespace || '-', width: '16%' },
          { header: 'Status', accessor: (item: K8s137Resource) => item.status || '-', width: '18%' },
          { header: 'Summary', accessor: (item: K8s137Resource) => item.summary || '-', width: '28%' },
          { header: 'Age', accessor: (item: K8s137Resource) => timeAgo(item.age), width: '14%' },
        ]}
        data={rows}
        isLoading={state.isLoading}
        error={state.error}
        rowKey="id"
        onRowClick={(row) => setSelected(row)}
        selectedRowKey={selected ? `${selected.namespace}/${selected.name}` : undefined}
      />
      {selected && (
        <>
          <div className="fixed inset-0 z-[95] bg-black/20" onClick={() => setSelected(null)} />
          <ResourceDetailPanelLayout
            title={selected.name}
            keyInfo={[
              { label: 'Namespace', value: selected.namespace || '-' },
              { label: 'Status', value: selected.status || '-' },
              { label: 'Age', value: timeAgo(selected.age) },
            ]}
            actions={
              <>
                <PanelActionButton icon={FileText} label="YAML" onClick={() => { void openYaml(selected).catch(() => undefined); }} />
                <PanelActionButton icon={Trash2} label="Delete" danger onClick={() => setConfirmDelete(selected)} />
              </>
            }
            onClose={() => setSelected(null)}
          >
            <DrawerTitle>Property</DrawerTitle>
            <DrawerItem name="Kind">{selected.kind || kind}</DrawerItem>
            <DrawerItem name="API">{selected.api_version || apiVersion || '-'}</DrawerItem>
            <DrawerItem name="Summary">{selected.summary || '-'}</DrawerItem>
          </ResourceDetailPanelLayout>
        </>
      )}
      <ConfirmDialog
        open={Boolean(confirmDelete)}
        title="Delete resource"
        description={confirmDelete ? `Delete ${confirmDelete.namespace}/${confirmDelete.name}?` : ''}
        confirmLabel="Delete"
        destructive
        isLoading={isDeleting}
        onCancel={() => setConfirmDelete(null)}
        onConfirm={() => {
          if (!confirmDelete) return;
          setIsDeleting(true);
          void remove(confirmDelete)
            .then(() => {
              setSelected(null);
              setConfirmDelete(null);
            })
            .finally(() => setIsDeleting(false));
        }}
      />
    </div>
  );
}

function ResourceClaimsTab() {
  const state = useRealtimeResourceClaims();
  return <FeatureTable kind="resourceclaims" state={state} />;
}
function ResourceClaimTemplatesTab() {
  const state = useRealtimeResourceClaimTemplates();
  return <FeatureTable kind="resourceclaimtemplates" state={state} />;
}
function DeviceClassesTab() {
  const state = useRealtimeDeviceClasses();
  return <FeatureTable kind="deviceclasses" state={state} />;
}
function DeviceTaintRulesTab() {
  const state = useRealtimeDeviceTaintRules();
  return <FeatureTable kind="devicetaintrules" state={state} />;
}
function PodGroupsTab() {
  const state = useRealtimePodGroups();
  return <FeatureTable kind="podgroups" state={state} />;
}
function SchedulingWorkloadsTab() {
  const state = useRealtimeSchedulingWorkloads();
  return <FeatureTable kind="schedulingworkloads" state={state} />;
}
function StorageMigrationsTab() {
  const state = useRealtimeStorageVersionMigrations();
  return <FeatureTable kind="storageversionmigrations" state={state} />;
}

const TAB_PANELS: Record<FeatureKind, () => ReactElement> = {
  resourceclaims: ResourceClaimsTab,
  resourceclaimtemplates: ResourceClaimTemplatesTab,
  deviceclasses: DeviceClassesTab,
  devicetaintrules: DeviceTaintRulesTab,
  podgroups: PodGroupsTab,
  schedulingworkloads: SchedulingWorkloadsTab,
  storageversionmigrations: StorageMigrationsTab,
};

export const Kubernetes137Page = ({ kind }: { kind: FeatureKind }) => {
  const current = TABS.find((item) => item.id === kind) ?? TABS[0];
  const Panel = TAB_PANELS[kind];

  return (
    <div className="space-y-4">
      <div>
        <h1 className="text-xl font-semibold text-text">{current.label}</h1>
        <p className="mt-1 text-xs text-text-secondary">{current.blurb}</p>
      </div>
      <Panel />
    </div>
  );
};
