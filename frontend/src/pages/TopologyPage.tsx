import { memo, useMemo, useState } from 'react';
import {
  Background,
  BackgroundVariant,
  Controls,
  Handle,
  MarkerType,
  MiniMap,
  Position,
  ReactFlow,
  type Edge,
  type Node,
  type NodeProps,
} from '@xyflow/react';
import '@xyflow/react/dist/style.css';
import { Link, useNavigate } from 'react-router-dom';
import { Cpu, Database, Globe, HardDrive, Network, Server, Waypoints, type IconComponent } from '../components/Icons';
import { LoadingState } from '../components/LoadingState';
import { useRealtimePods } from '../hooks/useRealtimePods';
import {
  useRealtimeDaemonSets,
  useRealtimeIngressClasses,
  useRealtimeIngresses,
  useRealtimeNetworkPolicies,
  useRealtimeNodes,
  useRealtimePersistentVolumeClaims,
  useRealtimePersistentVolumes,
  useRealtimeServices,
  useRealtimeStorageClasses,
} from '../hooks/useRealtimeResources';
import type { K8sNode, Pod } from '../types';

type LayerId = 'ingress' | 'network' | 'cni' | 'control' | 'node' | 'storage';

interface TopologyNodeData extends Record<string, unknown> {
  layer: LayerId;
  title: string;
  subtitle?: string;
  meta?: string;
  badge?: string;
  healthy?: boolean;
  muted?: boolean;
  href: string;
}

const LAYER_META: Record<
  LayerId,
  {
    label: string;
    icon: IconComponent;
    color: string;
    border: string;
    bg: string;
    edge: string;
    minimap: string;
    href: string;
  }
> = {
  ingress: {
    label: 'Ingress',
    icon: Globe,
    color: 'text-orange-400',
    border: 'border-orange-500/40',
    bg: 'bg-orange-500/10',
    edge: '#fb923c',
    minimap: '#fb923c',
    href: '/network/ingresses',
  },
  network: {
    label: 'Network',
    icon: Network,
    color: 'text-emerald-400',
    border: 'border-emerald-500/40',
    bg: 'bg-emerald-500/10',
    edge: '#34d399',
    minimap: '#34d399',
    href: '/network/services',
  },
  cni: {
    label: 'CNI',
    icon: Waypoints,
    color: 'text-cyan-400',
    border: 'border-cyan-500/40',
    bg: 'bg-cyan-500/10',
    edge: '#22d3ee',
    minimap: '#22d3ee',
    href: '/daemonsets',
  },
  control: {
    label: 'Control',
    icon: Cpu,
    color: 'text-rose-400',
    border: 'border-rose-500/40',
    bg: 'bg-rose-500/10',
    edge: '#fb7185',
    minimap: '#fb7185',
    href: '/pods',
  },
  node: {
    label: 'Nodes',
    icon: Server,
    color: 'text-blue-400',
    border: 'border-blue-500/40',
    bg: 'bg-blue-500/10',
    edge: '#60a5fa',
    minimap: '#60a5fa',
    href: '/nodes',
  },
  storage: {
    label: 'Storage',
    icon: Database,
    color: 'text-violet-400',
    border: 'border-violet-500/40',
    bg: 'bg-violet-500/10',
    edge: '#a78bfa',
    minimap: '#a78bfa',
    href: '/storage/storageclasses',
  },
};

const CNI_NAME =
  /(^|\/)(pertisk-kcni|kcni|cilium|calico-node|calico|kube-flannel-ds|kube-flannel|flannel|weave-net|antrea-agent|aws-node|kindnet|azure-cni|azure-npm|kube-ovn|multus|canal|kube-router)(-|:|@|$)/i;

const isCniName = (name: string) => CNI_NAME.test(name) && !/operator|envoy/i.test(name);
const isNodeReady = (node: K8sNode) => node.ready === true || String(node.ready).toLowerCase() === 'true';

const isPodReady = (pod: Pod) => {
  const ready = String(pod.ready || '');
  const [readyCount, totalCount] = ready.split('/').map((part) => Number(part));
  if (Number.isFinite(readyCount) && Number.isFinite(totalCount) && totalCount > 0) {
    return readyCount >= totalCount;
  }
  const status = (pod.display_status || pod.status || pod.phase || '').toLowerCase();
  return status === 'running';
};

/** Detect control-plane etcd pods (static pods, labels, OpenShift/RKE2 namespaces). */
const isEtcdPod = (pod: Pod) => {
  const name = (pod.name || '').toLowerCase();
  const ns = (pod.namespace || '').toLowerCase();
  const labels = pod.labels || {};
  const component = String(labels.component || '').toLowerCase();
  const k8sApp = String(labels['k8s-app'] || labels.app || '').toLowerCase();

  if (/operator|backup|defrag|exporter|client|ctl/.test(name)) return false;
  if (component === 'etcd' || k8sApp === 'etcd') return true;
  if (/^etcd(-|$)/.test(name)) return true;
  if ((ns === 'kube-system' || ns.includes('etcd')) && /(^|-)etcd(-|$)/.test(name)) return true;
  return false;
};

const ownerName = (controlledBy?: string) => {
  const parts = (controlledBy || '').split('/');
  return parts.length > 1 ? parts.slice(1).join('/') : '';
};

const TopologyCardNode = memo(({ data }: NodeProps<Node<TopologyNodeData>>) => {
  const meta = LAYER_META[data.layer];
  const Icon = data.layer === 'storage' && data.badge === 'Class' ? HardDrive : meta.icon;

  return (
    <div
      className={`w-[220px] rounded-lg border bg-surface px-3 py-2.5 shadow-sm transition-colors hover:bg-hover ${
        data.muted ? 'border-dashed border-border opacity-70' : meta.border
      }`}
    >
      <Handle type="target" position={Position.Top} className="!h-2 !w-2 !border-0 !bg-border" />
      <div className="flex items-start justify-between gap-2">
        <div className="flex min-w-0 items-center gap-1.5">
          <span className={`flex h-6 w-6 shrink-0 items-center justify-center rounded ${meta.bg} ${meta.color}`}>
            <Icon size={14} />
          </span>
          <div className="min-w-0">
            <div className="truncate text-xs font-semibold text-text">{data.title}</div>
            {data.subtitle ? <div className="truncate text-[11px] text-text-secondary">{data.subtitle}</div> : null}
          </div>
        </div>
        {typeof data.healthy === 'boolean' ? (
          <span
            className={`mt-1 h-2 w-2 shrink-0 rounded-full ${data.healthy ? 'bg-emerald-400' : 'bg-amber-400'}`}
            title={data.healthy ? 'Ready' : 'Not ready'}
          />
        ) : data.badge ? (
          <span className={`shrink-0 rounded px-1.5 py-0.5 text-[10px] font-medium ${meta.bg} ${meta.color}`}>
            {data.badge}
          </span>
        ) : null}
      </div>
      {data.meta ? <div className="mt-2 truncate text-[11px] text-text-secondary">{data.meta}</div> : null}
      <Handle type="source" position={Position.Bottom} className="!h-2 !w-2 !border-0 !bg-border" />
    </div>
  );
});
TopologyCardNode.displayName = 'TopologyCardNode';

const nodeTypes = { topologyNode: TopologyCardNode };

const LAYER_ORDER: LayerId[] = ['ingress', 'network', 'cni', 'control', 'node', 'storage'];
const NODE_WIDTH = 220;
const NODE_GAP_X = 36;
const ROW_GAP_Y = 148;

function layoutRow(items: Array<{ id: string; data: TopologyNodeData }>, rowIndex: number): Node<TopologyNodeData>[] {
  const totalWidth = items.length * NODE_WIDTH + Math.max(0, items.length - 1) * NODE_GAP_X;
  const startX = -totalWidth / 2;
  const y = rowIndex * ROW_GAP_Y;
  return items.map((item, index) => ({
    id: item.id,
    type: 'topologyNode',
    position: { x: startX + index * (NODE_WIDTH + NODE_GAP_X), y },
    data: item.data,
  }));
}

export const TopologyPage = () => {
  const navigate = useNavigate();
  const [activeLayers, setActiveLayers] = useState<Record<LayerId, boolean>>({
    ingress: true,
    network: true,
    cni: true,
    control: true,
    node: true,
    storage: true,
  });

  const nodesQuery = useRealtimeNodes();
  const podsQuery = useRealtimePods<Pod>({ enabled: true });
  const daemonSetsQuery = useRealtimeDaemonSets();
  const servicesQuery = useRealtimeServices();
  const ingressesQuery = useRealtimeIngresses();
  const ingressClassesQuery = useRealtimeIngressClasses();
  const policiesQuery = useRealtimeNetworkPolicies();
  const volumesQuery = useRealtimePersistentVolumes();
  const claimsQuery = useRealtimePersistentVolumeClaims();
  const classesQuery = useRealtimeStorageClasses();

  const k8sNodes = nodesQuery.data ?? [];
  const pods = podsQuery.data ?? [];
  const daemonSets = daemonSetsQuery.data ?? [];
  const services = servicesQuery.data ?? [];
  const ingresses = ingressesQuery.data ?? [];
  const ingressClasses = ingressClassesQuery.data ?? [];
  const policies = policiesQuery.data ?? [];
  const volumes = volumesQuery.data ?? [];
  const claims = claimsQuery.data ?? [];
  const storageClasses = classesQuery.data ?? [];

  const { flowNodes, flowEdges, counts } = useMemo(() => {
    const cniDaemonSets = daemonSets.filter(
      (item) => isCniName(item.name) || (item.images || []).some((image) => isCniName(image.split('/').pop() || image))
    );
    const cniNames = new Set(cniDaemonSets.map((item) => item.name));
    const proxy = daemonSets.find((item) => item.name === 'kube-proxy');

    const podCountByNode = new Map<string, number>();
    const cniNodesByDs = new Map<string, Set<string>>();
    for (const pod of pods) {
      if (pod.node) {
        podCountByNode.set(pod.node, (podCountByNode.get(pod.node) || 0) + 1);
      }
      const owner = ownerName(pod.controlled_by);
      if (pod.node && (cniNames.has(owner) || isCniName(pod.name))) {
        const key = cniNames.has(owner) ? owner : cniDaemonSets[0]?.name || 'cni';
        const set = cniNodesByDs.get(key) || new Set<string>();
        set.add(pod.node);
        cniNodesByDs.set(key, set);
      }
    }

    const orderedNodes = [...k8sNodes].sort((left, right) => {
      const leftRank = (left.roles || []).some((role) => /control-plane|master/.test(role)) ? 0 : 1;
      const rightRank = (right.roles || []).some((role) => /control-plane|master/.test(role)) ? 0 : 1;
      return leftRank - rightRank || left.name.localeCompare(right.name);
    });

    // 1. Ingress layer
    const ingressRow: Array<{ id: string; data: TopologyNodeData }> = [];
    if (ingresses.length > 0) {
      for (const item of ingresses.slice(0, 5)) {
        ingressRow.push({
          id: `ingress:${item.namespace}/${item.name}`,
          data: {
            layer: 'ingress',
            title: item.name,
            subtitle: item.namespace,
            meta: item.hosts || item.address || item.ingress_class || 'Ingress',
            badge: 'Ingress',
            href: '/network/ingresses',
          },
        });
      }
      if (ingresses.length > 5) {
        ingressRow.push({
          id: 'ingress:more',
          data: {
            layer: 'ingress',
            title: `+${ingresses.length - 5} more ingresses`,
            subtitle: `${ingressClasses.length} classes`,
            badge: 'Ingress',
            href: '/network/ingresses',
          },
        });
      }
    } else if (ingressClasses.length > 0) {
      for (const item of ingressClasses.slice(0, 4)) {
        ingressRow.push({
          id: `ingressclass:${item.name}`,
          data: {
            layer: 'ingress',
            title: item.name,
            subtitle: item.controller || 'IngressClass',
            badge: item.is_default ? 'Default' : 'Class',
            href: '/network/ingressclasses',
          },
        });
      }
    } else {
      ingressRow.push({
        id: 'ingress:empty',
        data: {
          layer: 'ingress',
          title: 'No Ingress',
          subtitle: '0 ingresses · 0 classes',
          muted: true,
          href: '/network/ingresses',
        },
      });
    }

    // 2. Network layer
    const networkRow: Array<{ id: string; data: TopologyNodeData }> = [];
    const edgeServices = services.filter(
      (service) => service.service_type === 'LoadBalancer' || service.service_type === 'NodePort'
    );
    const clusterIpCount = services.filter((service) => (service.service_type || 'ClusterIP') === 'ClusterIP').length;

    for (const service of edgeServices.slice(0, 4)) {
      networkRow.push({
        id: `svc:${service.namespace}/${service.name}`,
        data: {
          layer: 'network',
          title: service.name,
          subtitle: `${service.namespace} · ${service.service_type}`,
          meta: service.external_ip || service.cluster_ip || '-',
          badge: service.service_type === 'LoadBalancer' ? 'LB' : 'NodePort',
          href: '/network/services',
        },
      });
    }
    networkRow.push({
      id: 'net:services',
      data: {
        layer: 'network',
        title: `${services.length} Services`,
        subtitle: `${clusterIpCount} ClusterIP · ${policies.length} Policies`,
        badge: 'Network',
        href: '/network/services',
      },
    });
    if (proxy) {
      networkRow.push({
        id: 'net:kube-proxy',
        data: {
          layer: 'network',
          title: 'kube-proxy',
          subtitle: proxy.namespace,
          meta: `${proxy.ready}/${proxy.desired} ready`,
          healthy: proxy.ready >= proxy.desired && proxy.desired > 0,
          href: '/daemonsets',
        },
      });
    }

    // 3. CNI layer
    const cniRow: Array<{ id: string; data: TopologyNodeData }> =
      cniDaemonSets.length > 0
        ? cniDaemonSets.slice(0, 4).map((item) => ({
            id: `cni:${item.namespace}/${item.name}`,
            data: {
              layer: 'cni',
              title: item.name,
              subtitle: item.namespace,
              meta: `${item.ready}/${item.desired} ready`,
              healthy: item.ready >= item.desired && item.desired > 0,
              href: '/daemonsets',
            },
          }))
        : [
            {
              id: 'cni:empty',
              data: {
                layer: 'cni',
                title: 'CNI Plugin',
                subtitle: 'No CNI DaemonSet detected',
                muted: true,
                href: '/daemonsets',
              },
            },
          ];

    // 4. Control plane layer (etcd)
    const etcdPods = pods.filter(isEtcdPod);
    const etcdReadyCount = etcdPods.filter(isPodReady).length;
    const controlRow: Array<{ id: string; data: TopologyNodeData }> = [];
    if (etcdPods.length > 0) {
      controlRow.push({
        id: 'control:etcd',
        data: {
          layer: 'control',
          title: 'etcd',
          subtitle: etcdPods.length === 1 ? etcdPods[0].namespace : `${etcdPods.length} members`,
          meta:
            etcdPods.length === 1
              ? `${etcdPods[0].ready || '-'} · ${etcdPods[0].node || etcdPods[0].name}`
              : `${etcdReadyCount}/${etcdPods.length} ready`,
          healthy: etcdReadyCount === etcdPods.length,
          href: '/pods',
        },
      });
      for (const pod of etcdPods.slice(0, 4)) {
        if (etcdPods.length === 1) break;
        controlRow.push({
          id: `control:etcd:${pod.namespace}/${pod.name}`,
          data: {
            layer: 'control',
            title: pod.name,
            subtitle: pod.namespace,
            meta: `${pod.ready || '-'} · ${pod.node || '-'}`,
            healthy: isPodReady(pod),
            href: '/pods',
          },
        });
      }
      if (etcdPods.length > 5) {
        controlRow.push({
          id: 'control:etcd:more',
          data: {
            layer: 'control',
            title: `+${etcdPods.length - 4} more etcd`,
            subtitle: 'Additional members',
            badge: 'etcd',
            href: '/pods',
          },
        });
      }
    } else {
      controlRow.push({
        id: 'control:etcd:empty',
        data: {
          layer: 'control',
          title: 'etcd',
          subtitle: 'No etcd pods visible',
          meta: 'Managed control plane or restricted access',
          muted: true,
          href: '/pods',
        },
      });
    }

    // 5. Nodes layer
    const nodeRow: Array<{ id: string; data: TopologyNodeData }> =
      orderedNodes.length > 0
        ? orderedNodes.slice(0, 8).map((node) => ({
            id: `node:${node.name}`,
            data: {
              layer: 'node',
              title: node.name,
              subtitle: (node.roles || []).filter(Boolean).join(', ') || 'worker',
              meta: `${node.ipv4 || node.ip || node.internal_ip || '-'} · ${podCountByNode.get(node.name) || 0} pods`,
              healthy: isNodeReady(node),
              href: '/nodes',
            },
          }))
        : [
            {
              id: 'node:empty',
              data: {
                layer: 'node',
                title: 'No Nodes',
                subtitle: 'Cluster has no nodes',
                muted: true,
                href: '/nodes',
              },
            },
          ];

    // 6. Storage layer
    const storageRow: Array<{ id: string; data: TopologyNodeData }> = [];
    for (const sc of storageClasses.slice(0, 4)) {
      storageRow.push({
        id: `sc:${sc.name}`,
        data: {
          layer: 'storage',
          title: sc.name,
          subtitle: sc.provisioner,
          meta: sc.is_default ? 'Default StorageClass' : sc.volume_binding_mode || 'StorageClass',
          badge: 'Class',
          href: '/storage/storageclasses',
        },
      });
    }
    const boundVolumes = volumes.filter((volume) => volume.status === 'Bound').length;
    storageRow.push({
      id: 'storage:volumes',
      data: {
        layer: 'storage',
        title: `${volumes.length} PVs · ${claims.length} PVCs`,
        subtitle: `${boundVolumes} bound volumes`,
        badge: 'Storage',
        muted: volumes.length === 0 && claims.length === 0,
        href: '/storage/pv',
      },
    });

    const rowsByLayer: Record<LayerId, Array<{ id: string; data: TopologyNodeData }>> = {
      ingress: ingressRow,
      network: networkRow,
      cni: cniRow,
      control: controlRow,
      node: nodeRow,
      storage: storageRow,
    };

    const visibleLayers = LAYER_ORDER.filter((layer) => activeLayers[layer]);
    const builtNodes: Node<TopologyNodeData>[] = [];
    visibleLayers.forEach((layer, rowIndex) => {
      builtNodes.push(...layoutRow(rowsByLayer[layer], rowIndex));
    });

    const builtEdges: Edge[] = [];
    const connectLayers = (fromLayer: LayerId, toLayer: LayerId) => {
      const fromItems = rowsByLayer[fromLayer];
      const toItems = rowsByLayer[toLayer];
      const stroke = LAYER_META[fromLayer].edge;

      for (const from of fromItems) {
        for (const to of toItems) {
          // When CNI daemonsets have per-node pods, only connect to those nodes
          if (fromLayer === 'cni' && toLayer === 'node' && cniDaemonSets.length > 0 && orderedNodes.length > 0) {
            const dsName = from.data.title;
            const nodeName = to.data.title;
            const nodeSet = cniNodesByDs.get(dsName);
            if (nodeSet && nodeSet.size > 0 && !nodeSet.has(nodeName)) {
              continue;
            }
          }
          builtEdges.push({
            id: `${from.id}->${to.id}`,
            source: from.id,
            target: to.id,
            type: 'smoothstep',
            animated: !from.data.muted && !to.data.muted && (fromLayer === 'ingress' || fromLayer === 'network'),
            style: {
              stroke,
              strokeWidth: 1.5,
              opacity: from.data.muted || to.data.muted ? 0.25 : 0.65,
            },
            markerEnd: {
              type: MarkerType.ArrowClosed,
              color: stroke,
              width: 14,
              height: 14,
            },
          });
        }
      }
    };

    for (let i = 0; i < visibleLayers.length - 1; i++) {
      connectLayers(visibleLayers[i], visibleLayers[i + 1]);
    }

    return {
      flowNodes: builtNodes,
      flowEdges: builtEdges,
      counts: {
        ingress: ingresses.length,
        network: services.length,
        cni: cniDaemonSets.length,
        control: etcdPods.length,
        node: k8sNodes.length,
        storage: storageClasses.length,
      },
    };
  }, [
    activeLayers,
    claims.length,
    daemonSets,
    ingressClasses,
    ingresses,
    k8sNodes,
    pods,
    policies.length,
    services,
    storageClasses,
    volumes,
  ]);

  if (nodesQuery.isLoading && k8sNodes.length === 0) {
    return <LoadingState />;
  }

  const toggleLayer = (layer: LayerId) => {
    setActiveLayers((prev) => {
      const next = { ...prev, [layer]: !prev[layer] };
      if (!Object.values(next).some(Boolean)) return prev;
      return next;
    });
  };

  return (
    <div className="flex h-[calc(100vh-8.5rem)] min-h-[540px] flex-col gap-3">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h1 className="flex items-center gap-2 text-xl font-semibold text-text">
            <Waypoints size={20} />
            Topology
            <span className="text-base font-normal text-text-secondary">(Nodes, network, storage, CNI, etcd, and ingress)</span>
          </h1>
        </div>

        <div className="flex flex-wrap items-center gap-1.5">
          {LAYER_ORDER.map((layer) => {
            const meta = LAYER_META[layer];
            const Icon = meta.icon;
            const active = activeLayers[layer];
            return (
              <button
                key={layer}
                type="button"
                onClick={() => toggleLayer(layer)}
                className={`inline-flex items-center gap-1.5 rounded-md border px-2.5 py-1 text-xs font-medium transition-colors ${
                  active
                    ? `${meta.border} ${meta.bg} ${meta.color}`
                    : 'border-border bg-surface text-text-secondary opacity-60 hover:opacity-100'
                }`}
              >
                <Icon size={13} />
                <span>{meta.label}</span>
                <span className="tabular-nums opacity-80">{counts[layer]}</span>
              </button>
            );
          })}
        </div>
      </div>

      {nodesQuery.error && (
        <div className="rounded-lg border border-red-500/30 bg-red-500/10 px-4 py-2 text-sm text-red-300">
          {nodesQuery.error}
        </div>
      )}

      <div className="relative flex-1 overflow-hidden rounded-lg border border-border bg-surface">
        <ReactFlow
          nodes={flowNodes}
          edges={flowEdges}
          nodeTypes={nodeTypes}
          onNodeClick={(_, node) => {
            if (node.data?.href) navigate(node.data.href);
          }}
          fitView
          fitViewOptions={{ padding: 0.18 }}
          minZoom={0.35}
          maxZoom={1.6}
          proOptions={{ hideAttribution: true }}
        >
          <Background variant={BackgroundVariant.Dots} gap={18} size={1} color="rgba(148, 163, 184, 0.25)" />
          <Controls
            showInteractive={false}
            className="!border-border !bg-surface !text-text [&>button]:!border-border [&>button]:!bg-surface [&>button]:!text-text [&>button:hover]:!bg-hover"
          />
          <MiniMap
            pannable
            zoomable
            className="!border !border-border !bg-surface"
            maskColor="rgba(15, 23, 42, 0.45)"
            nodeColor={(node) => {
              const layer = (node.data as TopologyNodeData | undefined)?.layer;
              return layer ? LAYER_META[layer].minimap : '#64748b';
            }}
          />
        </ReactFlow>

        <div className="pointer-events-none absolute bottom-3 left-14 hidden items-center gap-3 rounded-md border border-border bg-surface/90 px-3 py-1.5 text-[11px] text-text-secondary backdrop-blur-sm md:flex">
          <span>Click any node to open its resource view</span>
          <span>·</span>
          <Link to="/resource-map" className="pointer-events-auto text-text hover:text-[var(--color-primary)]">
            Open Resource Map
          </Link>
        </div>
      </div>
    </div>
  );
};
