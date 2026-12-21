import { Pencil, ScrollText, Trash2 } from './Icons';
import type { Job, Pod } from '../types';
import { getStatusColor, timeAgo } from '../utils';
import { ResourceDetailPanelLayout, PanelActionButton } from './ResourceDetailPanelLayout';
import { PodMetricGraphs } from './PodMetricGraphs';
import { DrawerItem, DrawerTitle, DrawerLabelsAnnotations } from './drawer';

interface JobDetailPanelProps {
  job: Job;
  podForMetrics?: Pod | null;
  onClose: () => void;
  onOpenYamlEditor?: (job: Job) => void;
  onTailLogs?: (job: Job) => void;
  onDelete?: (namespace: string, name: string) => Promise<void>;
}

const getStatusTextClass = (status: string) => {
  const color = getStatusColor(status);
  if (color === 'green') return 'text-[var(--color-icon-success)]';
  if (color === 'yellow') return 'text-[var(--color-icon-warning)]';
  if (color === 'red') return 'text-[var(--color-icon-danger)]';
  return 'text-text-secondary';
};

export const JobDetailPanel = ({ job, podForMetrics, onClose, onOpenYamlEditor, onTailLogs, onDelete }: JobDetailPanelProps) => (
  <ResourceDetailPanelLayout
    title={job.name}
    status={job.status ?? undefined}
    keyInfo={[
      { label: 'Namespace', value: job.namespace },
      { label: 'Completions', value: job.completions ?? '-' },
      { label: 'Age', value: timeAgo(job.age) },
    ]}
    actions={
      <>
        {onTailLogs && <PanelActionButton icon={ScrollText} label="Tail Logs" onClick={() => onTailLogs(job)} />}
        <PanelActionButton icon={Pencil} label="Edit YAML" onClick={() => onOpenYamlEditor?.(job)} />
        <PanelActionButton icon={Trash2} label="Delete" danger onClick={() => onDelete?.(job.namespace, job.name)} />
      </>
    }
    onClose={onClose}
  >
    <DrawerTitle>Metrics</DrawerTitle>
    <div className="mb-4">
      {podForMetrics ? (
        <PodMetricGraphs pod={podForMetrics} />
      ) : (
        <div className="text-sm text-text-secondary">No pod metrics available for this Job yet.</div>
      )}
    </div>

    <DrawerTitle>Property</DrawerTitle>
    <DrawerItem name="Name">{job.name}</DrawerItem>
    <DrawerItem name="Namespace">{job.namespace}</DrawerItem>
    <DrawerItem name="Status"><span className={getStatusTextClass(job.status || 'Pending')}>{job.status || 'Pending'}</span></DrawerItem>
    <DrawerItem name="Completions">{job.completions ?? '-'}</DrawerItem>
    <DrawerItem name="Duration">{job.duration ?? '-'}</DrawerItem>
    <DrawerItem name="Scheduling">{job.scheduling || 'Basic'}</DrawerItem>
    <DrawerItem name="Age">{timeAgo(job.age)}</DrawerItem>

    <DrawerLabelsAnnotations labels={job.labels} annotations={job.annotations} />
  </ResourceDetailPanelLayout>
);
