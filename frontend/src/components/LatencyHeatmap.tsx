import { Card, Typography } from 'antd';
import type { GroupLatencyCell, GroupLatencyNode, LatencyTarget } from '../api/types';
import { useI18n } from '../i18n/context';
import { formatMs } from '../utils/latencyChart';

const { Text } = Typography;
const keyOf = (nodeId: string, targetId: number) => `${nodeId}\u0000${targetId}`;

function latencyColor(avg: number | null, loss: number, sent: number): string {
  if (sent <= 0 || (avg == null && loss <= 0)) return '#f4f4f5';
  if (avg == null || loss >= 50) return 'hsl(0 75% 86%)';
  const ratio = Math.min(1, Math.max(0, avg / 300));
  const hue = 140 - ratio * 140;
  const light = 93 - ratio * 20;
  const sat = loss >= 10 ? 85 : 68;
  return `hsl(${hue} ${sat}% ${light}%)`;
}

interface Props {
  nodes: GroupLatencyNode[];
  targets: LatencyTarget[];
  matrix: GroupLatencyCell[];
}

export default function LatencyHeatmap({ nodes, targets, matrix }: Props) {
  const { t } = useI18n();
  if (nodes.length === 0 || targets.length === 0) return null;
  const cellMap = new Map<string, GroupLatencyCell>();
  for (const c of matrix) cellMap.set(keyOf(c.node_id, c.target_id), c);

  return (
    <Card size="small" title={t('latencyHeatmapTitle')} style={{ marginBottom: 16 }}>
      <Text type="secondary" style={{ display: 'block', fontSize: 12, marginBottom: 10 }}>
        {t('latencyHeatmapHint')}
      </Text>
      <div style={{ overflowX: 'auto' }}>
        <div
          style={{
            minWidth: Math.max(420, 150 + targets.length * 86),
            display: 'grid',
            gridTemplateColumns: `150px repeat(${targets.length}, minmax(78px, 1fr))`,
            gap: 3,
            alignItems: 'center',
          }}
        >
          <span />
          {targets.map((target) => (
            <Text key={target.id} strong style={{ fontSize: 11, textAlign: 'center', overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }} title={`${target.name} · ${target.host}`}>
              {target.name}
            </Text>
          ))}
          {nodes.map((node) => (
            <div key={node.node_id} style={{ display: 'contents' }}>
              <Text style={{ fontSize: 12, paddingRight: 6, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }} title={node.node_id}>
                {node.label || node.node_id}
              </Text>
              {targets.map((target) => {
                const c = cellMap.get(keyOf(node.node_id, target.id));
                const unsupported = !node.supported || node.unsupported_targets.includes(target.id);
                const avg = c?.avg ?? null;
                const loss = c?.loss ?? 0;
                const sent = c?.sent ?? 0;
                const title = unsupported
                  ? `${node.label || node.node_id} · ${target.name} · ${t('latencyHeatmapUnsupported')}`
                  : `${node.label || node.node_id} · ${target.name} · ${avg != null ? formatMs(avg) : '-'} · ${t('latencyHeatmapLoss')} ${loss.toFixed(1)}%`;
                return (
                  <div
                    key={`${node.node_id}:${target.id}`}
                    title={title}
                    aria-label={title}
                    style={{
                      height: 30,
                      borderRadius: 4,
                      display: 'flex',
                      alignItems: 'center',
                      justifyContent: 'center',
                      background: unsupported ? '#fafafa' : latencyColor(avg, loss, sent),
                      color: unsupported ? 'var(--rp-text-tertiary)' : '#3f3f46',
                      fontFamily: 'var(--rp-font-mono)',
                      fontSize: 11,
                      border: unsupported ? '1px dashed #e4e4e7' : undefined,
                    }}
                  >
                    {unsupported ? '-' : avg != null ? formatMs(avg) : (sent > 0 ? t('latencyHeatmapLost') : '-')}
                  </div>
                );
              })}
            </div>
          ))}
        </div>
      </div>
      <Text type="secondary" style={{ display: 'block', fontSize: 11, marginTop: 8 }}>
        {t('latencyHeatmapLegend')}
      </Text>
    </Card>
  );
}