import { Card, Empty, Space, Tag, Typography } from 'antd';
import { ArrowRightOutlined } from '@ant-design/icons';
import type { DeviceGroup, ForwardRule, NodeStatus } from '../api/types';
import { useI18n } from '../i18n/context';
import { ruleProtocolLabel } from '../utils/topology';
import { formatBps, formatPercent } from '../utils/format';

const { Text } = Typography;

interface Props {
  groups: DeviceGroup[];
  nodes: NodeStatus[];
  rules: ForwardRule[];
}

function nodeDisplay(n: NodeStatus): string {
  return n.label || n.node_id || n.group_name || '-';
}

function NodeCard({ n }: { n: NodeStatus }) {
  const { t } = useI18n();
  return (
    <div
      style={{
        border: `1px solid ${n.online ? '#52c41a' : '#bfbfbf'}`,
        borderRadius: 6,
        padding: '6px 10px',
        background: 'var(--rp-surface, #fff)',
        minWidth: 170,
        maxWidth: 230,
      }}
    >
      <Space size={6} wrap>
        <span style={{ width: 8, height: 8, borderRadius: '50%', background: n.online ? '#52c41a' : '#bfbfbf', display: 'inline-block' }} />
        <Text strong>{nodeDisplay(n)}</Text>
        <Text type="secondary" style={{ fontSize: 11 }}>{n.online ? t('online') : t('offline')}</Text>
      </Space>
      <div style={{ fontSize: 11, color: 'var(--rp-text-tertiary)', marginTop: 2 }}>
        {n.public_ipv4 || n.public_ip || '-'}
        {typeof n.connections === 'number' ? ` · ${n.connections} ${t('connections')}` : ''}
      </div>
      <div style={{ fontSize: 11, color: 'var(--rp-text-tertiary)' }}>
        CPU {formatPercent(n.cpu)} · {t('mem')} {formatPercent(n.mem)}
        {n.node_version ? ` · v${n.node_version}` : ''}
      </div>
      {(n.upload_bps != null || n.download_bps != null) && (
        <div style={{ fontSize: 11, color: 'var(--rp-text-tertiary)' }}>
          ↑ {formatBps(n.upload_bps)} ↓ {formatBps(n.download_bps)}
        </div>
      )}
    </div>
  );
}

/** v1.6.1: 节点级链路视图 —— 每条规则一行：入口节点 → 转发规则 → 出口节点 / 目标池。 */
export default function NodeChainView({ groups, nodes, rules }: Props) {
  const { t } = useI18n();
  const groupName = (id: number | null | undefined) =>
    id == null ? '-' : groups.find((g) => g.id === id)?.name || `#${id}`;
  const nodesOf = (gid: number | null | undefined) =>
    gid == null ? [] : nodes.filter((n) => n.group_id === gid);

  const strategyLabel = (s?: string) => {
    if (s === 'round_robin') return t('lbRoundRobin');
    if (s === 'failover') return t('lbFailover');
    return t('lbFirst');
  };

  if (rules.length === 0) {
    return <Empty description={t('topologyEmpty')} style={{ padding: '32px 0' }} />;
  }

  return (
    <Space direction="vertical" size={12} style={{ width: '100%' }}>
      {rules.map((r) => {
        const inNodes = nodesOf(r.device_group_in);
        const outNodes = r.device_group_out != null ? nodesOf(r.device_group_out) : [];
        const enabledTargets = (r.targets ?? []).filter((x) => x.enabled);
        const targets = enabledTargets.length > 0
          ? enabledTargets.map((x) => `${x.host}:${x.port}`)
          : r.target_addr ? [`${r.target_addr}:${r.target_port}`] : [];
        return (
          <Card
            key={r.id}
            size="small"
            data-testid={`node-chain-${r.id}`}
            style={{ opacity: r.paused ? 0.65 : 1 }}
          >
            <div style={{ display: 'flex', flexWrap: 'wrap', gap: 10, alignItems: 'center' }}>
              <div style={{ minWidth: 180 }}>
                <Text type="secondary" style={{ fontSize: 12 }}>{t('topologyKindIn')} · {groupName(r.device_group_in)}</Text>
                <div style={{ display: 'flex', flexWrap: 'wrap', gap: 6, marginTop: 4 }}>
                  {inNodes.length === 0 ? (
                    <Text type="secondary">{t('topologyNoNodes')}</Text>
                  ) : (
                    inNodes.map((n) => <NodeCard key={n.node_id} n={n} />)
                  )}
                </div>
              </div>

              <ArrowRightOutlined style={{ color: '#1677ff' }} />

              <div
                style={{
                  border: '1px solid #1677ff',
                  borderRadius: 6,
                  padding: '6px 10px',
                  minWidth: 200,
                  maxWidth: 260,
                  background: 'var(--rp-surface, #fff)',
                }}
              >
                <Space size={6} wrap>
                  <Text strong>{r.name}</Text>
                  <Tag color="blue">{ruleProtocolLabel(r)}</Tag>
                  <Tag>{r.protocol?.toUpperCase()}</Tag>
                  {r.paused && <Tag color="default">{t('paused')}</Tag>}
                </Space>
                <div style={{ fontSize: 11, color: 'var(--rp-text-tertiary)', marginTop: 2 }}>
                  :{r.listen_port} · {t('lbStrategy')}: {strategyLabel(r.load_balance_strategy)} · {t('targetCount')}: {targets.length}
                </div>
              </div>

              <ArrowRightOutlined style={{ color: '#52c41a' }} />

              {r.device_group_out != null ? (
                <div style={{ minWidth: 180 }}>
                  <Text type="secondary" style={{ fontSize: 12 }}>{t('topologyKindOut')} · {groupName(r.device_group_out)}</Text>
                  <div style={{ display: 'flex', flexWrap: 'wrap', gap: 6, marginTop: 4 }}>
                    {outNodes.length === 0 ? (
                      <Text type="secondary">{t('topologyNoNodes')}</Text>
                    ) : (
                      outNodes.map((n) => <NodeCard key={n.node_id} n={n} />)
                    )}
                  </div>
                </div>
              ) : (
                <div style={{ minWidth: 200 }}>
                  <Text type="secondary" style={{ fontSize: 12 }}>{t('topologyTargetPool')}（{targets.length}）</Text>
                  <div
                    style={{
                      border: '1px dashed #bfbfbf',
                      borderRadius: 6,
                      padding: '6px 10px',
                      marginTop: 4,
                      fontSize: 12,
                      background: 'var(--rp-surface, #fff)',
                    }}
                  >
                    {targets.length === 0 ? (
                      <Text type="secondary">-</Text>
                    ) : (
                      targets.slice(0, 6).map((tg, i) => (
                        <div key={`${tg}-${i}`} className="rp-mono">{tg}</div>
                      ))
                    )}
                    {targets.length > 6 && <Text type="secondary">… +{targets.length - 6}</Text>}
                  </div>
                </div>
              )}
            </div>
          </Card>
        );
      })}
    </Space>
  );
}
