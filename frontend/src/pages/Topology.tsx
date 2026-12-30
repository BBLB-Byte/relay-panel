import { Button, Card, Empty, Segmented, Space, Tag, Tooltip, Typography, message } from 'antd';
import { ApartmentOutlined, ReloadOutlined } from '@ant-design/icons';
import { useCallback, useEffect, useMemo, useState } from 'react';
import type { CSSProperties } from 'react';
import api from '../api/client';
import type { ApiEnvelope, DeviceGroup, ForwardRule, NodeStatus } from '../api/types';
import { useI18n } from '../i18n/context';
import NodeChainView from '../components/NodeChainView';
import {
  TOPOLOGY_GEOMETRY,
  buildTopology,
  type TopologyGroupBox,
  type TopologyRuleBox,
} from '../utils/topology';

const { Text } = Typography;

/** Node status is reported every ~10 s; 15 s keeps the diagram fresh without
 *  hammering the three list endpoints. */
const REFRESH_MS = 15000;

const dotStyle = (online: boolean): CSSProperties => ({
  display: 'inline-block',
  width: 8,
  height: 8,
  borderRadius: '50%',
  flex: 'none',
  background: online ? '#52c41a' : '#bfbfbf',
});

const boxBaseStyle: CSSProperties = {
  position: 'absolute',
  boxSizing: 'border-box',
  padding: '8px 10px',
  borderRadius: 8,
  border: '1px solid var(--rp-border, #d9d9d9)',
  background: 'var(--rp-surface, #fff)',
  boxShadow: '0 1px 2px rgba(0, 0, 0, 0.04)',
  overflow: 'hidden',
};

/**
 * v1.3.x: node topology diagram.
 *
 * A three-column flow chart built from the existing list endpoints:
 * 入口分组（含节点） → 转发规则 → 出口分组（含节点）. Direct rules show their
 * target on the rule card instead of an outbound group box. Geometry comes from
 * `utils/topology.ts`; this file only draws it.
 */
export default function Topology() {
  const { t } = useI18n();
  const [groups, setGroups] = useState<DeviceGroup[]>([]);
  const [nodes, setNodes] = useState<NodeStatus[]>([]);
  const [rules, setRules] = useState<ForwardRule[]>([]);
  const [loaded, setLoaded] = useState(false);
  const [loading, setLoading] = useState(false);
  // v1.6.1: 配置拓扑（所有规则/节点） vs 实时拓扑（只显示在线且有连接的链路）
  const [view, setView] = useState<'config' | 'live' | 'nodes'>('config');

  const load = useCallback(
    async (silent: boolean) => {
      if (!silent) setLoading(true);
      try {
        const [groupsRes, nodesRes, rulesRes] = await Promise.all([
          api.get<unknown, ApiEnvelope<DeviceGroup[]>>('/groups'),
          api.get<unknown, ApiEnvelope<NodeStatus[]>>('/nodes'),
          api.get<unknown, ApiEnvelope<ForwardRule[]>>('/rules'),
        ]);
        if (groupsRes.code !== 0 || nodesRes.code !== 0 || rulesRes.code !== 0) {
          if (!silent) message.error(t('topologyLoadFailed'));
          return;
        }
        setGroups(groupsRes.data ?? []);
        setNodes(nodesRes.data ?? []);
        setRules(rulesRes.data ?? []);
        setLoaded(true);
      } catch {
        if (!silent) message.error(t('topologyLoadFailed'));
      } finally {
        if (!silent) setLoading(false);
      }
    },
    [t],
  );

  useEffect(() => {
    void load(false);
    const timer = window.setInterval(() => void load(true), REFRESH_MS);
    return () => window.clearInterval(timer);
  }, [load]);

  // v1.6.1 realtime view: only online nodes, only unpaused rules whose inbound
  // group has at least one online node with active connections, and only the
  // groups referenced by those rules (monitor groups never appear here).
  const liveNodes = useMemo(() => nodes.filter((n) => n.online), [nodes]);
  const liveRules = useMemo(
    () =>
      rules.filter(
        (r) =>
          !r.paused &&
          liveNodes.some((n) => n.group_id === r.device_group_in && (n.connections ?? 0) > 0),
      ),
    [rules, liveNodes],
  );
  const liveGroups = useMemo(() => {
    const ids = new Set<number>();
    for (const r of liveRules) {
      ids.add(r.device_group_in);
      if (r.device_group_out != null) ids.add(r.device_group_out);
    }
    return groups.filter((g) => ids.has(g.id));
  }, [groups, liveRules]);
  const layout = useMemo(
    () =>
      view === 'live'
        ? buildTopology(liveGroups, liveNodes, liveRules)
        : buildTopology(groups, nodes, rules),
    [view, groups, nodes, rules, liveGroups, liveNodes, liveRules],
  );

  const kindLabel = (kind: string) => {
    if (kind === 'in') return t('topologyKindIn');
    if (kind === 'out') return t('topologyKindOut');
    if (kind === 'monitor') return t('topologyKindMonitor');
    return t('topologyKindOther');
  };

  const kindColor = (kind: string) => {
    if (kind === 'in') return 'blue';
    if (kind === 'out') return 'green';
    if (kind === 'monitor') return 'purple';
    return undefined;
  };

  const renderGroupBox = (box: TopologyGroupBox, column: 'left' | 'right') => (
    <div
      key={`${column}-${box.id}`}
      data-testid={`topology-${column}-group-${box.id}`}
      style={{ ...boxBaseStyle, left: box.x, top: box.y, width: box.w, height: box.h }}
    >
      <div style={{ display: 'flex', alignItems: 'center', gap: 6, height: 26, marginBottom: 4 }}>
        <strong
          style={{ flex: 1, minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}
          title={box.name}
        >
          {box.name}
        </strong>
        <Tag color={kindColor(box.kind)} style={{ marginInlineEnd: 0 }}>
          {kindLabel(box.kind)}
        </Tag>
        <span style={{ fontSize: 12, whiteSpace: 'nowrap', color: box.online > 0 ? '#389e0d' : '#8c8c8c' }}>
          {box.online}/{box.total}
        </span>
      </div>
      {box.nodes.length === 0 && (
        <div style={{ fontSize: 12, color: '#8c8c8c', height: 24, lineHeight: '24px' }}>
          {t('topologyNoNodes')}
        </div>
      )}
      {box.nodes.map((n) => (
        <div key={n.key} style={{ display: 'flex', alignItems: 'center', gap: 6, height: 24, fontSize: 12 }}>
          <span style={dotStyle(n.online)} />
          <span
            style={{ flex: 1, minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}
            title={n.label}
          >
            {n.label}
          </span>
          {n.connections !== null && (
            <Tooltip title={t('topologyConnections').replace('{count}', String(n.connections))}>
              <span style={{ color: '#8c8c8c' }}>{n.connections}</span>
            </Tooltip>
          )}
          {n.ip && (
            <span
              className="rp-mono"
              style={{
                color: '#8c8c8c',
                fontSize: 11,
                maxWidth: 104,
                overflow: 'hidden',
                textOverflow: 'ellipsis',
                whiteSpace: 'nowrap',
              }}
              title={n.ip}
            >
              {n.ip}
            </span>
          )}
        </div>
      ))}
    </div>
  );

  const renderRuleBox = (box: TopologyRuleBox) => (
    <div
      key={`rule-${box.id}`}
      data-testid={`topology-rule-${box.id}`}
      style={{
        ...boxBaseStyle,
        left: box.x,
        top: box.y,
        width: box.w,
        height: box.h,
        opacity: box.paused ? 0.65 : 1,
      }}
    >
      <div style={{ display: 'flex', alignItems: 'center', gap: 6, height: 24 }}>
        <strong
          style={{ flex: 1, minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}
          title={box.name}
        >
          {box.name}
        </strong>
        {box.paused && <Tag style={{ marginInlineEnd: 0 }}>{t('topologyPaused')}</Tag>}
      </div>
      <div style={{ display: 'flex', alignItems: 'center', gap: 6, marginTop: 4, fontSize: 12, color: '#595959' }}>
        <Tag color="geekblue" style={{ marginInlineEnd: 0 }}>
          {box.protocol}:{box.listenPort}
        </Tag>
        <span
          style={{ flex: 1, minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}
          title={box.target}
        >
          → {box.target || '-'}
        </span>
      </div>
    </div>
  );

  const columnTitle = (text: string, x: number, width: number) => (
    <div
      key={text}
      style={{
        position: 'absolute',
        left: x,
        top: 6,
        width,
        fontSize: 12,
        fontWeight: 600,
        color: '#8c8c8c',
        textAlign: 'center',
      }}
    >
      {text}
    </div>
  );

  return (
    <Card
      title={
        <Space>
          <ApartmentOutlined />
          {t('topology')}
        </Space>
      }
      loading={loading && !loaded}
      extra={
        <Space>
          <Segmented
            value={view}
            onChange={(v) => setView(v as 'config' | 'live' | 'nodes')}
            options={[
              { value: 'config', label: t('topologyViewConfig') },
              { value: 'live', label: t('topologyViewLive') },
              { value: 'nodes', label: t('topologyViewNodes') },
            ]}
          />
          <Button icon={<ReloadOutlined />} loading={loading} onClick={() => void load(false)}>
            {t('refresh')}
          </Button>
        </Space>
      }
    >
      <Text type="secondary" style={{ display: 'block', marginBottom: 12 }}>
        {view === 'nodes' ? t('topologyNodesHint') : view === 'live' ? t('topologyLiveHint') : t('topologyHint')}
      </Text>
      <Space wrap size={16} style={{ marginBottom: 12 }}>
        <Space size={6}>
          <span style={dotStyle(true)} />
          <Text type="secondary">{t('topologyLegendOnline')}</Text>
        </Space>
        <Space size={6}>
          <span style={dotStyle(false)} />
          <Text type="secondary">{t('topologyLegendOffline')}</Text>
        </Space>
        <Space size={6}>
          <svg width="30" height="8" aria-hidden="true">
            <line x1="0" y1="4" x2="30" y2="4" stroke="#bfbfbf" strokeWidth="2" strokeDasharray="6 4" />
          </svg>
          <Text type="secondary">{t('topologyLegendPaused')}</Text>
        </Space>
      </Space>

      {view === 'nodes' ? (
        <NodeChainView groups={groups} nodes={nodes} rules={rules} />
      ) : layout.rules.length === 0 ? (
        <Empty description={view === 'live' ? t('topologyLiveEmpty') : t('topologyEmpty')} style={{ padding: '32px 0' }} />
      ) : (
        <div
          style={{
            overflowX: 'auto',
            border: '1px solid var(--rp-border, #f0f0f0)',
            borderRadius: 8,
            background: 'var(--rp-surface-subtle, #fafafa)',
          }}
        >
          <div style={{ position: 'relative', width: layout.width, height: layout.height }}>
            <svg
              width={layout.width}
              height={layout.height}
              style={{ position: 'absolute', left: 0, top: 0, pointerEvents: 'none' }}
              aria-hidden="true"
            >
              <defs>
                {[
                  ['topo-arrow-in', '#1677ff'],
                  ['topo-arrow-out', '#52c41a'],
                  ['topo-arrow-paused', '#bfbfbf'],
                ].map(([id, fill]) => (
                  <marker
                    key={id}
                    id={id}
                    viewBox="0 0 10 10"
                    refX="9"
                    refY="5"
                    markerWidth="6"
                    markerHeight="6"
                    orient="auto-start-reverse"
                  >
                    <path d="M 0 0 L 10 5 L 0 10 z" fill={fill} />
                  </marker>
                ))}
              </defs>
              {layout.edges.map((e) => (
                <path
                  key={e.key}
                  d={e.path}
                  fill="none"
                  stroke={e.paused ? '#bfbfbf' : e.kind === 'in' ? '#1677ff' : '#52c41a'}
                  strokeWidth={2}
                  strokeDasharray={e.paused ? '6 4' : undefined}
                  markerEnd={`url(#${e.paused ? 'topo-arrow-paused' : e.kind === 'in' ? 'topo-arrow-in' : 'topo-arrow-out'})`}
                />
              ))}
            </svg>
            {columnTitle(t('topologyColIn'), TOPOLOGY_GEOMETRY.leftX, TOPOLOGY_GEOMETRY.groupWidth)}
            {columnTitle(t('topologyColRules'), TOPOLOGY_GEOMETRY.ruleX, TOPOLOGY_GEOMETRY.ruleWidth)}
            {columnTitle(t('topologyColOut'), TOPOLOGY_GEOMETRY.rightX, TOPOLOGY_GEOMETRY.groupWidth)}
            {layout.left.map((box) => renderGroupBox(box, 'left'))}
            {layout.rules.map((box) => renderRuleBox(box))}
            {layout.right.map((box) => renderGroupBox(box, 'right'))}
          </div>
        </div>
      )}

      {view !== 'nodes' && layout.unused.length > 0 && (
        <div style={{ marginTop: 16 }}>
          <Text type="secondary">{t('topologyUnused')}：</Text>
          <Space wrap size={6} style={{ marginTop: 6 }}>
            {layout.unused.map((g) => (
              <Tag key={g.id} color={kindColor(g.kind)}>
                {g.name} · {g.online}/{g.total}
              </Tag>
            ))}
          </Space>
        </div>
      )}
    </Card>
  );
}