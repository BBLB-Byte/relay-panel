import { Alert, Button, Card, Form, Input, InputNumber, message, Modal, Popconfirm, Select, Space, Switch, Table, Tag, Tooltip, Typography } from 'antd';
import { DeleteOutlined, EditOutlined, HeartOutlined, PlayCircleOutlined, PlusOutlined, ReloadOutlined } from '@ant-design/icons';
import { useCallback, useEffect, useMemo, useState } from 'react';
import api from '../api/client';
import type {
  ApiEnvelope,
  ForwardRule,
  HealthCheckOverview,
  HealthCheckResult,
  HealthCheckTarget,
  NodeHealthDiagnostic,
} from '../api/types';
import { useI18n } from '../i18n/context';

const { Text } = Typography;

interface TargetForm {
  name: string;
  kind: HealthCheckTarget['kind'];
  target: string;
  port?: number | null;
  interval_secs: number;
  timeout_secs: number;
  failure_threshold: number;
  auto_restart_rule_id?: number | null;
  enabled: boolean;
}

export default function HealthChecks() {
  const { t } = useI18n();
  const [form] = Form.useForm<TargetForm>();
  const kind = Form.useWatch('kind', form);
  const [overview, setOverview] = useState<HealthCheckOverview>({ targets: [], results: [], nodes: [] });
  const [rules, setRules] = useState<ForwardRule[]>([]);
  const [loading, setLoading] = useState(false);
  const [saving, setSaving] = useState(false);
  const [runningId, setRunningId] = useState<string | null>(null);
  const [modalOpen, setModalOpen] = useState(false);
  const [editing, setEditing] = useState<HealthCheckTarget | null>(null);

  const load = useCallback(async () => {
    setLoading(true);
    try {
      const [healthRes, rulesRes] = await Promise.allSettled([
        api.get<unknown, ApiEnvelope<HealthCheckOverview>>('/admin/health-checks'),
        api.get<unknown, ApiEnvelope<ForwardRule[]>>('/rules'),
      ]);
      if (healthRes.status === 'fulfilled' && healthRes.value.code === 0 && healthRes.value.data) {
        setOverview(healthRes.value.data);
      } else {
        message.error(t('healthLoadFailed'));
      }
      if (rulesRes.status === 'fulfilled' && rulesRes.value.code === 0) {
        setRules(rulesRes.value.data ?? []);
      }
    } catch {
      message.error(t('healthLoadFailed'));
    } finally {
      setLoading(false);
    }
  }, [t]);

  useEffect(() => {
    void load();
    const timer = window.setInterval(() => void load(), 15000);
    return () => window.clearInterval(timer);
  }, [load]);

  const resultMap = useMemo(() => {
    const map = new Map<string, HealthCheckResult>();
    for (const r of overview.results) map.set(r.target_id, r);
    return map;
  }, [overview.results]);

  const ruleName = (id: number | null) => {
    if (id == null) return '-';
    const rule = rules.find((r) => r.id === id);
    return rule ? `${rule.name} (#${id})` : `#${id}`;
  };

  const saveTargets = async (targets: HealthCheckTarget[], successText: string) => {
    setSaving(true);
    try {
      const res = await api.put<unknown, ApiEnvelope<HealthCheckTarget[]>>('/admin/health-checks', { targets });
      if (res.code !== 0) {
        message.error(res.message || t('healthSaveFailed'));
        return false;
      }
      message.success(successText);
      await load();
      return true;
    } catch {
      message.error(t('healthSaveFailed'));
      return false;
    } finally {
      setSaving(false);
    }
  };

  const openAdd = () => {
    setEditing(null);
    form.setFieldsValue({
      name: '',
      kind: 'https',
      target: 'https://',
      port: null,
      interval_secs: 30,
      timeout_secs: 5,
      failure_threshold: 3,
      auto_restart_rule_id: null,
      enabled: true,
    });
    setModalOpen(true);
  };

  const openEdit = (target: HealthCheckTarget) => {
    setEditing(target);
    form.setFieldsValue({
      name: target.name,
      kind: target.kind,
      target: target.target,
      port: target.port,
      interval_secs: target.interval_secs,
      timeout_secs: target.timeout_secs,
      failure_threshold: target.failure_threshold,
      auto_restart_rule_id: target.auto_restart_rule_id,
      enabled: target.enabled,
    });
    setModalOpen(true);
  };

  const submitTarget = async () => {
    try {
      const values = await form.validateFields();
      const next: HealthCheckTarget = {
        id: editing?.id ?? '',
        name: values.name.trim(),
        kind: values.kind,
        target: values.target.trim(),
        port: values.kind === 'tcp' || values.kind === 'udp' ? (values.port ?? null) : null,
        interval_secs: values.interval_secs,
        timeout_secs: values.timeout_secs,
        failure_threshold: values.failure_threshold,
        auto_restart_rule_id: values.auto_restart_rule_id ?? null,
        enabled: values.enabled,
      };
      const targets = editing
        ? overview.targets.map((x) => (x.id === editing.id ? next : x))
        : [...overview.targets, next];
      const ok = await saveTargets(targets, editing ? t('healthUpdated') : t('healthAdded'));
      if (ok) {
        setModalOpen(false);
        setEditing(null);
      }
    } catch (e) {
      if (e && typeof e === 'object' && 'errorFields' in e) return;
      message.error(t('healthSaveFailed'));
    }
  };

  const deleteTarget = async (target: HealthCheckTarget) => {
    await saveTargets(
      overview.targets.filter((x) => x.id !== target.id),
      t('healthDeleted'),
    );
  };

  const runTarget = async (target: HealthCheckTarget) => {
    setRunningId(target.id);
    try {
      const res = await api.post<unknown, ApiEnvelope<HealthCheckResult>>(
        `/admin/health-checks/${encodeURIComponent(target.id)}/run`,
      );
      if (res.code !== 0 || !res.data) {
        message.error(res.message || t('healthRunFailed'));
        return;
      }
      if (res.data.success) {
        message.success(t('healthRunSuccess').replace('{ms}', res.data.latency_ms?.toFixed(1) ?? '-'));
      } else {
        message.warning(res.data.error || t('healthRunFailed'));
      }
      await load();
    } catch {
      message.error(t('healthRunFailed'));
    } finally {
      setRunningId(null);
    }
  };

  const nodeColumns = [
    {
      title: t('healthNode'),
      key: 'node',
      render: (_: unknown, row: NodeHealthDiagnostic) => (
        <Space direction="vertical" size={0}>
          <Text strong>{row.node_id}</Text>
          <Text type="secondary" style={{ fontSize: 12 }}>{row.group_name} (#{row.group_id})</Text>
        </Space>
      ),
    },
    {
      title: t('healthStatus'),
      key: 'status',
      width: 110,
      render: (_: unknown, row: NodeHealthDiagnostic) => (
        <Tag color={row.online ? 'green' : 'red'}>{row.online ? t('healthOnline') : t('healthOffline')}</Tag>
      ),
    },
    {
      title: t('healthLastSeen'),
      dataIndex: 'last_seen',
      key: 'last_seen',
      width: 190,
      render: (v: string | null) => v || '-',
    },
    {
      title: t('healthAvailability'),
      key: 'availability',
      width: 140,
      render: (_: unknown, row: NodeHealthDiagnostic) => row.availability_7d_percent == null
        ? <Text type="secondary">{t('healthNoSamples')}</Text>
        : <Tooltip title={t('healthSamples').replace('{n}', String(row.availability_7d_samples))}>
            <span>{row.availability_7d_percent.toFixed(1)}%（7d）</span>
          </Tooltip>,
    },
    {
      title: t('healthVersion'),
      key: 'version',
      width: 130,
      render: (_: unknown, row: NodeHealthDiagnostic) => (
        <Space direction="vertical" size={0}>
          <Text>{row.node_version || '-'}</Text>
          <Tag color={row.protocol_ok ? 'green' : 'red'}>{row.protocol_ok ? t('healthProtocolOk') : t('healthProtocolBad')}</Tag>
        </Space>
      ),
    },
    {
      title: t('healthDiagnosis'),
      dataIndex: 'offline_reason',
      key: 'offline_reason',
      render: (v: string) => v,
    },
  ];

  const targetColumns = [
    {
      title: t('healthTarget'),
      key: 'target',
      render: (_: unknown, row: HealthCheckTarget) => (
        <Space direction="vertical" size={0}>
          <Text strong>{row.name}</Text>
          <span><Tag>{row.kind.toUpperCase()}</Tag><Text code>{row.target}{((row.kind === 'tcp' || row.kind === 'udp') && row.port) ? `:${row.port}` : ''}</Text></span>
        </Space>
      ),
    },
    {
      title: t('healthStatus'),
      key: 'enabled',
      width: 90,
      render: (_: unknown, row: HealthCheckTarget) => (
        <Tag color={row.enabled ? 'blue' : 'default'}>{row.enabled ? t('healthEnabled') : t('healthDisabled')}</Tag>
      ),
    },
    {
      title: t('healthSchedule'),
      key: 'schedule',
      width: 170,
      render: (_: unknown, row: HealthCheckTarget) => (
        <Text style={{ fontSize: 12 }}>
          {t('healthScheduleLine')
            .replace('{interval}', String(row.interval_secs))
            .replace('{timeout}', String(row.timeout_secs))
            .replace('{threshold}', String(row.failure_threshold))}
        </Text>
      ),
    },
    {
      title: t('healthAutoRestart'),
      key: 'auto_restart',
      width: 150,
      render: (_: unknown, row: HealthCheckTarget) => ruleName(row.auto_restart_rule_id),
    },
    {
      title: t('healthResult'),
      key: 'result',
      width: 260,
      render: (_: unknown, row: HealthCheckTarget) => {
        const r = resultMap.get(row.id);
        if (!r) return <Text type="secondary">{t('healthNeverChecked')}</Text>;
        return (
          <Space direction="vertical" size={1}>
            <Space size={6} wrap>
              <Tag color={r.success ? 'green' : 'red'}>{r.success ? t('healthCheckOk') : t('healthCheckFail')}</Tag>
              {r.latency_ms != null && <Text>{r.latency_ms.toFixed(1)} ms</Text>}
              {r.status_code != null && <Text type="secondary">HTTP {r.status_code}</Text>}
              {r.consecutive_failures > 0 && <Tag color="orange">{t('healthFailCount').replace('{n}', String(r.consecutive_failures))}</Tag>}
              {r.auto_restarted && <Tag color="purple">{t('healthAutoRestarted')}</Tag>}
            </Space>
            <Text type="secondary" style={{ fontSize: 11 }}>{r.checked_at}</Text>
            {r.error && <Tooltip title={r.error}><Text type="danger" ellipsis style={{ maxWidth: 240 }}>{r.error}</Text></Tooltip>}
          </Space>
        );
      },
    },
    {
      title: t('action'),
      key: 'ops',
      width: 190,
      render: (_: unknown, row: HealthCheckTarget) => (
        <Space size={4}>
          <Button
            size="small"
            icon={<PlayCircleOutlined />}
            loading={runningId === row.id}
            onClick={() => void runTarget(row)}
          >
            {t('healthRun')}
          </Button>
          <Button size="small" icon={<EditOutlined />} onClick={() => openEdit(row)} />
          <Popconfirm title={t('healthDeleteConfirm')} okText={t('confirm')} cancelText={t('cancel')} onConfirm={() => void deleteTarget(row)}>
            <Button size="small" danger icon={<DeleteOutlined />} />
          </Popconfirm>
        </Space>
      ),
    },
  ];

  return (
    <Space direction="vertical" size={16} style={{ width: '100%' }}>
      <Card
        title={<Space><HeartOutlined />{t('healthChecks')}</Space>}
        extra={(
          <Space>
            <Button icon={<ReloadOutlined />} loading={loading} onClick={() => void load()}>{t('refresh')}</Button>
            <Button type="primary" icon={<PlusOutlined />} onClick={openAdd}>{t('healthAddTarget')}</Button>
          </Space>
        )}
      >
        <Alert type="info" showIcon message={t('healthIntro')} style={{ marginBottom: 16 }} />
        <Card size="small" title={t('healthNodeDiagnostics')} style={{ marginBottom: 16 }}>
          <Table<NodeHealthDiagnostic>
            rowKey={(r) => `${r.group_id}:${r.node_id}`}
            size="small"
            loading={loading}
            columns={nodeColumns}
            dataSource={overview.nodes}
            pagination={false}
            scroll={{ x: 920 }}
            locale={{ emptyText: t('healthNoNodes') }}
          />
        </Card>
        <Card size="small" title={t('healthTargets')}>
          <Table<HealthCheckTarget>
            rowKey="id"
            size="small"
            loading={loading}
            columns={targetColumns}
            dataSource={overview.targets}
            pagination={false}
            scroll={{ x: 1150 }}
            locale={{ emptyText: t('healthNoTargets') }}
          />
        </Card>
      </Card>

      <Modal
        title={editing ? t('healthEditTarget') : t('healthAddTarget')}
        open={modalOpen}
        onCancel={() => { setModalOpen(false); setEditing(null); }}
        onOk={() => void submitTarget()}
        okText={t('save')}
        cancelText={t('cancel')}
        confirmLoading={saving}
      >
        <Form form={form} layout="vertical">
          <Form.Item name="name" label={t('healthName')} rules={[{ required: true, message: t('healthNameRequired') }]}>
            <Input maxLength={64} />
          </Form.Item>
          <Form.Item name="kind" label={t('healthKind')} rules={[{ required: true }]}>
            <Select options={[
              { value: 'https', label: 'HTTPS' },
              { value: 'http', label: 'HTTP' },
              { value: 'tcp', label: 'TCP' },
              { value: 'udp', label: 'UDP' },
            ]} />
          </Form.Item>
          <Form.Item
            name="target"
            label={kind === 'http' || kind === 'https' ? t('healthUrl') : t('healthHost')}
            extra={kind === 'http' || kind === 'https'
              ? t('healthUrlHint')
              : t('healthHostHint')}
            rules={[{ required: true, message: t('healthTargetRequired') }]}
          >
            <Input placeholder={kind === 'http' || kind === 'https' ? 'https://example.com/health' : 'example.com'} />
          </Form.Item>
          {(kind === 'tcp' || kind === 'udp') && (
            <Form.Item name="port" label={t('port')} rules={[{ required: true, message: t('healthPortRequired') }]}>
              <InputNumber min={1} max={65535} style={{ width: 220 }} />
            </Form.Item>
          )}
          <Space wrap size={16}>
            <Form.Item name="interval_secs" label={t('healthInterval')} rules={[{ required: true }]}>
              <InputNumber min={10} max={3600} addonAfter={t('seconds')} style={{ width: 170 }} />
            </Form.Item>
            <Form.Item name="timeout_secs" label={t('healthTimeout')} rules={[{ required: true }]}>
              <InputNumber min={1} max={60} addonAfter={t('seconds')} style={{ width: 160 }} />
            </Form.Item>
            <Form.Item name="failure_threshold" label={t('healthThreshold')} rules={[{ required: true }]}>
              <InputNumber min={1} max={20} style={{ width: 130 }} />
            </Form.Item>
          </Space>
          <Form.Item name="auto_restart_rule_id" label={t('healthAutoRestart')} extra={t('healthAutoRestartHint')}>
            <Select
              allowClear
              showSearch
              optionFilterProp="label"
              placeholder={t('healthNoAutoRestart')}
              options={rules.map((r) => ({ value: r.id, label: `${r.name} (#${r.id})` }))}
            />
          </Form.Item>
          <Form.Item name="enabled" label={t('healthEnable')} valuePropName="checked">
            <Switch />
          </Form.Item>
        </Form>
      </Modal>
    </Space>
  );
}