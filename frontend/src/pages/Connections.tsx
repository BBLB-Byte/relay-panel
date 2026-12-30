import { Button, Select, Space, Table, Tag, Typography, message } from 'antd';
import { ReloadOutlined } from '@ant-design/icons';
import { useCallback, useEffect, useMemo, useState } from 'react';
import api from '../api/client';
import type {
  ApiEnvelope,
  DeviceGroup,
  ForwardRule,
  LiveConnectionRow,
  LiveConnectionsResponse,
  NodeStatus,
} from '../api/types';
import { useI18n } from '../i18n/context';
import { formatDateTime, formatUptime } from '../utils/format';

const { Text } = Typography;

/** Refresh cadence: nodes rewrite their connection snapshot with every status
 *  report (10 s by default), so polling faster than that only adds load. */
const REFRESH_MS = 5000;

const PROTOCOL_COLORS: Record<string, string> = {
  tcp: 'blue',
  tls: 'green',
  ws: 'purple',
  udp: 'orange',
};

/**
 * v1.3.x: live connection list.
 *
 * Every node attaches a bounded snapshot of its open forwarded connections
 * (TCP/TLS/WS) and active UDP sessions to its periodic status report. This page
 * aggregates them across all online nodes and lets the operator filter by
 * rule, device group, node and protocol.
 */
export default function Connections() {
  const { t } = useI18n();
  const [data, setData] = useState<LiveConnectionsResponse | null>(null);
  const [loading, setLoading] = useState(false);
  const [rules, setRules] = useState<ForwardRule[]>([]);
  const [groups, setGroups] = useState<DeviceGroup[]>([]);
  const [nodes, setNodes] = useState<NodeStatus[]>([]);
  const [ruleId, setRuleId] = useState<number | undefined>(undefined);
  const [groupId, setGroupId] = useState<number | undefined>(undefined);
  const [nodeId, setNodeId] = useState<string | undefined>(undefined);
  const [protocol, setProtocol] = useState<string | undefined>(undefined);

  const load = useCallback(
    async (silent: boolean) => {
      if (!silent) setLoading(true);
      try {
        const qs = new URLSearchParams();
        if (ruleId !== undefined) qs.set('rule_id', String(ruleId));
        if (groupId !== undefined) qs.set('group_id', String(groupId));
        if (nodeId) qs.set('node_id', nodeId);
        if (protocol) qs.set('protocol', protocol);
        const suffix = qs.toString() ? `?${qs.toString()}` : '';
        const res = await api.get<unknown, ApiEnvelope<LiveConnectionsResponse>>(
          `/admin/connections${suffix}`,
        );
        if (res.code !== 0 || !res.data) {
          if (!silent) message.error(res.message || t('connectionsLoadFailed'));
          return;
        }
        setData(res.data);
      } catch {
        if (!silent) message.error(t('connectionsLoadFailed'));
      } finally {
        if (!silent) setLoading(false);
      }
    },
    [ruleId, groupId, nodeId, protocol, t],
  );

  // Filter option sources: rules, groups and the admin node board. Loaded once;
  // nodes/rules changing is a rare event and not worth re-polling every 5 s.
  useEffect(() => {
    let cancelled = false;
    void (async () => {
      const [rulesRes, groupsRes, nodesRes] = await Promise.allSettled([
        api.get<unknown, ApiEnvelope<ForwardRule[]>>('/rules'),
        api.get<unknown, ApiEnvelope<DeviceGroup[]>>('/groups'),
        api.get<unknown, ApiEnvelope<NodeStatus[]>>('/nodes'),
      ]);
      if (cancelled) return;
      if (rulesRes.status === 'fulfilled' && rulesRes.value.code === 0) {
        setRules(rulesRes.value.data ?? []);
      }
      if (groupsRes.status === 'fulfilled' && groupsRes.value.code === 0) {
        setGroups(groupsRes.value.data ?? []);
      }
      if (nodesRes.status === 'fulfilled' && nodesRes.value.code === 0) {
        setNodes(nodesRes.value.data ?? []);
      }
    })();
    return () => {
      cancelled = true;
    };
  }, []);

  useEffect(() => {
    void load(false);
    const timer = window.setInterval(() => void load(true), REFRESH_MS);
    return () => window.clearInterval(timer);
  }, [load]);

  const ruleOptions = useMemo(
    () => rules.map((r) => ({ value: r.id, label: r.name || `#${r.id}` })),
    [rules],
  );
  const groupOptions = useMemo(
    () => groups.map((g) => ({ value: g.id, label: g.name || `#${g.id}` })),
    [groups],
  );
  // Only nodes the caller can see in /nodes (admins see every node). Rows
  // without a node id (legacy single-node status) cannot be filtered by node.
  const nodeOptions = useMemo(() => {
    const seen = new Set<string>();
    const opts: { value: string; label: string }[] = [];
    for (const n of nodes) {
      if (groupId !== undefined && n.group_id !== groupId) continue;
      const id = n.node_id ?? '';
      if (!id || seen.has(id)) continue;
      seen.add(id);
      const name = n.label || id;
      opts.push({ value: id, label: `${n.group_name ?? `#${n.group_id}`} · ${name}` });
    }
    return opts;
  }, [nodes, groupId]);

  const uptimeLabels = {
    d: t('uptimeDay'),
    h: t('uptimeHour'),
    m: t('uptimeMinute'),
    s: t('uptimeSecond'),
  };

  const columns = [
    {
      title: t('connectionsGroup'),
      key: 'group',
      width: 150,
      render: (_: unknown, row: LiveConnectionRow) => row.group_name || `#${row.group_id}`,
    },
    {
      title: t('connectionsNode'),
      key: 'node',
      width: 180,
      render: (_: unknown, row: LiveConnectionRow) => (
        <Space direction="vertical" size={0}>
          <span>{row.node_label || row.node_id || '-'}</span>
          {row.node_label && row.node_id && (
            <Text type="secondary" style={{ fontSize: 12 }}>{row.node_id}</Text>
          )}
        </Space>
      ),
    },
    {
      title: t('connectionsRule'),
      key: 'rule',
      width: 200,
      render: (_: unknown, row: LiveConnectionRow) =>
        row.rule_name ? `${row.rule_name} (#${row.rule_id})` : `#${row.rule_id}`,
    },
    {
      title: t('connectionsProtocol'),
      dataIndex: 'protocol',
      key: 'protocol',
      width: 100,
      render: (p: string) => (
        <Tag color={PROTOCOL_COLORS[p.toLowerCase()] ?? 'default'}>{p.toUpperCase()}</Tag>
      ),
    },
    {
      title: t('connectionsClient'),
      dataIndex: 'client',
      key: 'client',
      render: (v: string) => <span className="rp-mono">{v}</span>,
    },
    {
      title: t('connectionsTarget'),
      dataIndex: 'target',
      key: 'target',
      render: (v: string | null | undefined) => <span className="rp-mono">{v || '-'}</span>,
    },
    {
      title: t('connectionsDuration'),
      dataIndex: 'connected_secs',
      key: 'connected_secs',
      width: 120,
      render: (s: number) => <span className="rp-mono">{formatUptime(s, uptimeLabels)}</span>,
    },
  ];

  return (
    <div>
      <Space style={{ marginBottom: 16 }} wrap>
        <Select<number | undefined>
          allowClear
          showSearch
          optionFilterProp="label"
          placeholder={t('connectionsFilterRule')}
          aria-label={t('connectionsFilterRule')}
          style={{ width: 200 }}
          value={ruleId}
          onChange={(v) => setRuleId(v ?? undefined)}
          options={ruleOptions}
        />
        <Select<number | undefined>
          allowClear
          placeholder={t('connectionsFilterGroup')}
          aria-label={t('connectionsFilterGroup')}
          style={{ width: 160 }}
          value={groupId}
          onChange={(v) => {
            setGroupId(v ?? undefined);
            setNodeId(undefined);
          }}
          options={groupOptions}
        />
        <Select<string | undefined>
          allowClear
          showSearch
          optionFilterProp="label"
          placeholder={t('connectionsFilterNode')}
          aria-label={t('connectionsFilterNode')}
          style={{ width: 220 }}
          value={nodeId}
          onChange={(v) => setNodeId(v ?? undefined)}
          options={nodeOptions}
        />
        <Select<string | undefined>
          allowClear
          placeholder={t('connectionsFilterProtocol')}
          aria-label={t('connectionsFilterProtocol')}
          style={{ width: 130 }}
          value={protocol}
          onChange={(v) => setProtocol(v ?? undefined)}
          options={[
            { value: 'tcp', label: 'TCP' },
            { value: 'tls', label: 'TLS' },
            { value: 'ws', label: 'WS' },
            { value: 'udp', label: 'UDP' },
          ]}
        />
        <Button icon={<ReloadOutlined />} loading={loading} onClick={() => void load(false)}>
          {t('refresh')}
        </Button>
      </Space>
      <div style={{ marginBottom: 12 }}>
        <Text type="secondary">
          {t('connectionsSummary')
            .replace('{total}', String(data?.total ?? 0))
            .replace('{nodes}', String(data?.online_nodes ?? 0))
            .replace('{time}', data ? formatDateTime(data.generated_at) : '-')}
        </Text>
      </div>
      <Table
        rowKey={(row) => `${row.group_id}:${row.node_id}:${row.id}`}
        loading={loading && !data}
        columns={columns}
        dataSource={data?.connections ?? []}
        scroll={{ x: 'max-content' }}
        pagination={{ pageSize: 20, showSizeChanger: false, hideOnSinglePage: true }}
        locale={{ emptyText: t('connectionsEmpty') }}
      />
    </div>
  );
}