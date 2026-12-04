import { useMemo } from 'react';
import { Terminal, Trash2, Loader, Pencil, Lock, Unlock, Droplet } from './Icons';
import { StatusBadge } from './StatusBadge';
import { useRealtimePods } from '../hooks/useRealtimePods';
import { useRealtimeNodes } from '../hooks/useRealtimeResources';
import { ResizablePanel } from './ResizablePanel';
import { PanelActionButton, PanelCloseButton } from './ResourceDetailPanelLayout';
import { DrawerItem, DrawerTitle, DrawerLabelsAnnotations } from './drawer';
import { NodeMetricGraphs } from './NodeMetricGraphs';
import { formatMemoryUsedAlloc, formatCpuRange, formatCpuCores, parseCpuToCores, formatK8sQuantity, formatK8sQuantityUsedAlloc } from '../utils';
import { sortNodeRoles } from '../utils/nodeRoles';
import type { K8sNode, Pod } from '../types';

function getRoleBadgeStyle(role: string): { bg: string; color: string; border: string } {
  const r = role.toLowerCase();
  if (r === 'control-plane') {
    return {
      bg: 'var(--color-dashboard-metric-secondary-bg)',
      color: 'var(--color-dashboard-metric-secondary)',
      border: 'color-mix(in srgb, var(--color-dashboard-metric-secondary) 40%, transparent)',
    };
  }
  if (r === 'master') {
    return {
      bg: 'var(--color-dashboard-warning-bg)',
      color: 'var(--color-dashboard-warning)',
      border: 'color-mix(in srgb, var(--color-dashboard-warning) 40%, transparent)',
    };
  }
  if (r === 'worker') {
    return {
      bg: 'var(--color-dashboard-metric-quaternary-bg)',
      color: 'var(--color-dashboard-metric-quaternary)',
      border: 'color-mix(in srgb, var(--color-dashboard-metric-quaternary) 40%, transparent)',
    };
  }

  return {
    bg: 'var(--color-hover)',
    color: 'var(--color-text-secondary)',
    border: 'var(--color-border)',
  };
}

interface NodeDetailPanelProps {
  node: K8sNode;
  events?: Array<{
    summary: string;
    message?: string;
    count: number;
    age: string;
  }>;
  onClose: () => void;
  onOpenYamlEditor?: (node: K8sNode) => void;
  onOpenShell?: (node: K8sNode) => void;
  onCordonToggle?: (node: K8sNode) => void;
  onDrain?: (node: K8sNode) => void;
  onDelete?: (node: K8sNode) => void;
  cordonLoading?: boolean;
}

/** Freelens-style resource rows for Capacity / Allocatable */
const NodeDetailsResources = ({
  type,
  node,
}: {
  type: 'capacity' | 'allocatable';
  node: K8sNode;
}) => {
  const items: Array<{ key: string; label: string; value: string }> = [];
  if (type === 'capacity') {
    if (node.cpu != null) items.push({ key: 'cpu', label: 'CPU', value: `${formatCpuCores(parseCpuToCores(node.cpu))} cores` });
    if (node.memory != null) items.push({ key: 'memory', label: 'Memory', value: formatK8sQuantity(node.memory) });
    if (node.ephemeral_storage) items.push({ key: 'ephemeral-storage', label: 'Ephemeral Storage', value: formatK8sQuantity(node.ephemeral_storage) });
    if (node.pods) items.push({ key: 'pods', label: 'Pods', value: node.pods });
  } else {
    const cpuVal = node.cpu != null
      ? (node.cpu_used != null ? formatCpuRange(node.cpu_used, node.cpu) : `${formatCpuCores(parseCpuToCores(node.cpu))} cores`)
      : undefined;
    const memVal = node.memory != null ? formatMemoryUsedAlloc(node.memory_used, node.memory) : undefined;
    const diskVal = node.ephemeral_storage != null
      ? formatK8sQuantityUsedAlloc(node.ephemeral_storage_used, node.ephemeral_storage)
      : undefined;
    if (cpuVal) items.push({ key: 'cpu', label: 'CPU', value: cpuVal });
    if (memVal) items.push({ key: 'memory', label: 'Memory', value: memVal });
    if (diskVal) items.push({ key: 'ephemeral-storage', label: 'Ephemeral Storage', value: diskVal });
    if (node.pods) items.push({ key: 'pods', label: 'Pods', value: node.pods });
  }
  if (items.length === 0) return null;
  return (
    <>
      {items.map(({ key, label, value }) => (
        <DrawerItem key={key} name={label}>
          {value}
        </DrawerItem>
      ))}
    </>
  );
};

export const NodeDetailPanel = ({ node, events = [], onClose, onOpenYamlEditor, onOpenShell, onCordonToggle, onDrain, onDelete, cordonLoading }: NodeDetailPanelProps) => {
  const { data: allPods = [] } = useRealtimePods<Pod>();
  const { data: allNodes = [] } = useRealtimeNodes();

  // Use real-time node data to ensure panel updates when node state changes (scale, cordon, drain, etc.)
  const currentNode = useMemo(() => {
    const realtimeNode = allNodes.find((n) => n.name === node.name);
    return realtimeNode || node;
  }, [allNodes, node.name, node]);

  const status = String(currentNode.ready).toLowerCase() === 'true' ? 'Ready' : 'NotReady';

  const nodePods = allPods.filter((pod) => pod.node === currentNode.name);

  const labelCount = currentNode.labels ? Object.keys(currentNode.labels).length : 0;
  const annotationCount = currentNode.annotations ? Object.keys(currentNode.annotations).length : 0;

  const hasAddresses = currentNode.internal_ip || currentNode.external_ip || currentNode.ipv4 || currentNode.ipv6 || currentNode.ip;
  const orderedRoles = sortNodeRoles(currentNode.roles);

  return (
    <ResizablePanel>
      <div className="h-full flex flex-col NodeDetailPanel">
        {/* Header: old background (gradient surface), title, toolbar, close */}
        <div className="bg-gradient-to-r from-surface to-surface-elevated border-b border-border px-5 py-4 flex-shrink-0">
          <div className="flex items-start justify-between gap-3">
            <div className="flex-1 min-w-0">
              <h2 className="text-lg font-bold truncate" style={{ color: 'var(--color-text)' }}>{currentNode.name}</h2>
              <div className="mt-2">
                <StatusBadge status={status} />
              </div>
            </div>
            <div
              className="flex items-center flex-shrink-0 rounded-lg border"
              style={{ borderColor: 'var(--color-border)', backgroundColor: 'var(--color-bg)' }}
            >
              {onOpenYamlEditor && <PanelActionButton icon={Pencil} label="Edit YAML" onClick={() => onOpenYamlEditor(currentNode)} />}
              {onOpenShell && <PanelActionButton icon={Terminal} label="Node Shell" onClick={() => onOpenShell(currentNode)} />}
              {onCordonToggle && (
                <div className="group relative">
                  <button
                    type="button"
                    onClick={() => onCordonToggle(currentNode)}
                    disabled={cordonLoading}
                    className="p-2 rounded-md text-amber-400 hover:bg-amber-500/20 hover:text-amber-300 disabled:opacity-50 transition-colors"
                    aria-label={currentNode.unschedulable ? 'Uncordon' : 'Cordon'}
                  >
                    {cordonLoading ? <Loader size={16} className="animate-spin" /> : currentNode.unschedulable ? <Unlock size={16} /> : <Lock size={16} />}
                  </button>
                  <div className="absolute bottom-full left-1/2 -translate-x-1/2 mb-2 px-2 py-1 text-xs rounded-md whitespace-nowrap opacity-0 group-hover:opacity-100 transition-opacity pointer-events-none z-50 shadow-sm" style={{ backgroundColor: 'var(--color-surface-elevated)', color: 'var(--color-text)', border: '1px solid var(--color-border)' }}>
                    {currentNode.unschedulable ? 'Uncordon' : 'Cordon'}
                  </div>
                </div>
              )}
              {onDrain && (
                <PanelActionButton
                  icon={Droplet}
                  label="Drain"
                  onClick={() => onDrain(currentNode)}
                  colorClass="text-amber-400 hover:bg-amber-500/20 hover:text-amber-300"
                />
              )}
              {onDelete && <PanelActionButton icon={Trash2} label="Delete node" danger onClick={() => onDelete(currentNode)} />}
              <PanelCloseButton
                onClick={onClose}
                borderLeft={onOpenYamlEditor || onOpenShell || onCordonToggle || onDrain || onDelete ? '1px solid var(--color-border)' : 'none'}
                label="Close node panel"
              />
            </div>
          </div>

          {/* Key Info Bar */}
          <div className="flex items-center gap-3 text-xs mt-3 pt-3 border-t border-border">
            <div className="flex-1">
              <p className="mb-1" style={{ color: 'var(--color-text-secondary)' }}>Roles</p>
              {orderedRoles.length ? (
                <div className="flex flex-wrap gap-1.5">
                  {orderedRoles.map((role) => {
                    const roleStyle = getRoleBadgeStyle(role);
                    return (
                      <span
                        key={role}
                        className="inline-flex px-2 py-0.5 rounded text-xs font-medium border"
                        style={{
                          backgroundColor: roleStyle.bg,
                          color: roleStyle.color,
                          borderColor: roleStyle.border,
                        }}
                      >
                        {role}
                      </span>
                    );
                  })}
                </div>
              ) : (
                <p className="font-medium" style={{ color: 'var(--color-text)' }}>-</p>
              )}
            </div>
            <div className="flex-1">
              <p className="mb-1" style={{ color: 'var(--color-text-secondary)' }}>Status</p>
              <p className={`font-medium ${currentNode.unschedulable ? 'text-[var(--color-icon-warning)]' : 'text-[var(--color-icon-success)]'}`}>
                {currentNode.unschedulable ? 'Cordoned' : 'Schedulable'}
              </p>
              {currentNode.lifecycle && currentNode.lifecycle.length > 0 && (
                <div className="mt-2 flex flex-wrap gap-1">
                  {currentNode.lifecycle.map((state) => (
                    <span key={state} className="inline-flex px-2 py-0.5 rounded text-[10px] font-medium bg-[var(--color-icon-warning)]/10 text-[var(--color-icon-warning)]">
                      {state}
                    </span>
                  ))}
                </div>
              )}
            </div>
          </div>
        </div>

        {/* Scrollable content: DrawerItem / DrawerTitle layout like freelens */}
        <div className="flex-1 overflow-auto overflow-x-hidden text-xs drawer-content" style={{ padding: 'var(--drawer-content-spacing, 1.5rem)' }}>
          <DrawerTitle>Metrics</DrawerTitle>
          <div className="mb-4">
            <NodeMetricGraphs nodes={[currentNode]} pods={nodePods} />
          </div>

          <DrawerTitle>Property</DrawerTitle>
          {hasAddresses && (
            <DrawerItem name="Addresses">
              <div className="space-y-1">
                {currentNode.internal_ip && <p>{`InternalIP: ${currentNode.internal_ip}`}</p>}
                {currentNode.external_ip && <p>{`ExternalIP: ${currentNode.external_ip}`}</p>}
                {currentNode.ipv4 && <p>{`IPv4: ${currentNode.ipv4}`}</p>}
                {currentNode.ipv6 && <p>{`IPv6: ${currentNode.ipv6}`}</p>}
                {currentNode.ip && !currentNode.internal_ip && !currentNode.external_ip && <p>{currentNode.ip}</p>}
              </div>
            </DrawerItem>
          )}

          <DrawerItem name="OS">
            {currentNode.operating_system ?? '-'} ({currentNode.architecture ?? '-'})
          </DrawerItem>
          <DrawerItem name="OS Image">{currentNode.os_image ?? '-'}</DrawerItem>
          <DrawerItem name="Kernel version">{currentNode.kernel_version ?? '-'}</DrawerItem>
          <DrawerItem name="Container runtime">{currentNode.runtime ?? '-'}</DrawerItem>
          <DrawerItem name="Kubelet version">{currentNode.kubelet_version ?? '-'}</DrawerItem>
          <DrawerItem name="Declared features">
            {currentNode.declared_features && currentNode.declared_features.length > 0
              ? currentNode.declared_features.join(', ')
              : '-'}
          </DrawerItem>

          {currentNode.conditions && currentNode.conditions.length > 0 && (
            <>
              <DrawerTitle>Conditions</DrawerTitle>
              {currentNode.conditions.map((cond, idx) => (
                <div key={idx} className="mb-3 pb-3 border-b border-border last:border-b-0">
                  <div className="flex items-center justify-between mb-1">
                    <p className="font-medium" style={{ color: 'var(--color-text)' }}>{cond.type}</p>
                    <span
                      className={`px-2 py-0.5 rounded text-xs font-medium ${
                        cond.status === 'True'
                          ? 'bg-[var(--color-icon-success)]/10 text-[var(--color-icon-success)]'
                          : cond.status === 'False'
                            ? 'bg-[var(--color-icon-danger)]/10 text-[var(--color-icon-danger)]'
                            : 'bg-[var(--color-icon-warning)]/10 text-[var(--color-icon-warning)]'
                      }`}
                    >
                      {cond.status}
                    </span>
                  </div>
                  {cond.reason && <p className="text-xs mb-1" style={{ color: 'var(--color-text-secondary)' }}>Reason: {cond.reason}</p>}
                  {cond.message && <p className="text-xs break-words" style={{ color: 'var(--color-text-secondary)' }}>Message: {cond.message}</p>}
                </div>
              ))}
            </>
          )}

          {currentNode.taints && currentNode.taints.length > 0 && (
            <DrawerItem name="Taints" labelsOnly>
              <div className="flex flex-wrap gap-1.5">
                {currentNode.taints.map((t) => (
                  <span
                    key={t}
                    className="inline-flex px-2 py-0.5 rounded text-xs border border-border"
                    style={{ backgroundColor: 'var(--color-hover)', color: 'var(--color-text)' }}
                  >
                    {t}
                  </span>
                ))}
              </div>
            </DrawerItem>
          )}

          <DrawerTitle>Capacity</DrawerTitle>
          <NodeDetailsResources type="capacity" node={currentNode} />

          <DrawerTitle>Allocatable</DrawerTitle>
          <NodeDetailsResources type="allocatable" node={currentNode} />

          {(labelCount > 0 || annotationCount > 0) && (
            <div className="mt-4">
              <DrawerLabelsAnnotations labels={currentNode.labels} annotations={currentNode.annotations} />
            </div>
          )}

          {/* Pods */}
          <DrawerTitle>Pods ({nodePods.length})</DrawerTitle>
          {nodePods.length > 0 ? (
            <div className="overflow-x-auto -mx-4 px-4">
              <table className="w-full text-xs">
                <thead>
                  <tr className="border-b border-border" style={{ backgroundColor: 'var(--color-bg)' }}>
                    <th className="text-left py-1.5 px-2 font-medium" style={{ color: 'var(--color-muted)' }}>Pod</th>
                    <th className="text-left py-1.5 px-2 font-medium" style={{ color: 'var(--color-muted)' }}>Namespace</th>
                    <th className="text-left py-1.5 px-2 font-medium" style={{ color: 'var(--color-muted)' }}>Status</th>
                  </tr>
                </thead>
                <tbody>
                  {nodePods.map((pod) => (
                    <tr key={`${pod.namespace}/${pod.name}`} className="border-b border-border last:border-b-0 hover:opacity-90">
                      <td className="py-2 px-2 font-medium truncate" style={{ color: 'var(--color-text)' }}>{pod.name}</td>
                      <td className="py-2 px-2 truncate" style={{ color: 'var(--color-text-secondary)' }}>{pod.namespace}</td>
                      <td className="py-2 px-2">
                        <span
                          className={`inline-flex px-2 py-0.5 rounded-full text-xs font-medium ${
                            pod.phase === 'Running'
                              ? 'bg-[var(--color-icon-success)]/10 text-[var(--color-icon-success)]'
                              : pod.phase === 'Pending'
                                ? 'bg-[var(--color-icon-warning)]/10 text-[var(--color-icon-warning)]'
                                : 'bg-[var(--color-icon-danger)]/10 text-[var(--color-icon-danger)]'
                          }`}
                        >
                          {pod.phase || pod.status || 'Unknown'}
                        </span>
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          ) : (
            <p className="text-xs py-2" style={{ color: 'var(--color-muted)' }}>No pods on this node</p>
          )}

          {/* Events */}
          <DrawerTitle>Events ({events.length})</DrawerTitle>
          {events.length > 0 ? (
            <div className="overflow-x-auto -mx-4 px-4 border border-border rounded-md">
              <table className="w-full text-xs">
                <thead>
                  <tr className="border-b border-border" style={{ backgroundColor: 'var(--color-bg)' }}>
                    <th className="text-left py-2 px-2 font-medium" style={{ color: 'var(--color-muted)' }}>Summary</th>
                    <th className="text-left py-2 px-2 font-medium w-16" style={{ color: 'var(--color-muted)' }}>Count</th>
                    <th className="text-left py-2 px-2 font-medium w-20" style={{ color: 'var(--color-muted)' }}>Age</th>
                  </tr>
                </thead>
                <tbody>
                  {events.slice(0, 20).map((event, idx) => (
                    <tr key={`${event.summary}-${idx}`} className="border-b border-border last:border-b-0 hover:opacity-90">
                      <td className="py-2 px-2 align-top">
                        <p className="font-medium" style={{ color: 'var(--color-text)' }}>{event.summary}</p>
                        {event.message && <p className="mt-1 break-all" style={{ color: 'var(--color-text-secondary)' }}>{event.message}</p>}
                      </td>
                      <td className="py-2 px-2 align-top" style={{ color: 'var(--color-text)' }}>{event.count}</td>
                      <td className="py-2 px-2 align-top" style={{ color: 'var(--color-text-secondary)' }}>{event.age}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          ) : (
            <p className="text-xs py-2" style={{ color: 'var(--color-muted)' }}>No recent events</p>
          )}
        </div>
      </div>
    </ResizablePanel>
  );
};
