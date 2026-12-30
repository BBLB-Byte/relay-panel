import { Alert, Button, Card, Form, InputNumber, message, Modal, Popconfirm, Progress, Select, Space, Switch, Table, Tag, Typography } from 'antd';
import { DownloadOutlined, EditOutlined, ReloadOutlined, ThunderboltOutlined } from '@ant-design/icons';
import { useCallback, useEffect, useState } from 'react';
import api from '../api/client';
import type { ApiEnvelope, NodeTrafficPolicy, NodeTrafficView, TrafficControlOverview } from '../api/types';
import { useI18n } from '../i18n/context';
import { formatBytes } from '../utils/format';

const { Text } = Typography;
const GB = 1024 ** 3;

interface PolicyForm {
  enabled: boolean;
  period: 'daily' | 'monthly';
  count_mode: 'both' | 'upload' | 'download';
  limit_gb: number;
  action: 'pause' | 'throttle' | 'notify';
  throttle_upload_mbps: number;
  throttle_download_mbps: number;
}

export default function TrafficControl() {
  const { t } = useI18n();
  const [form] = Form.useForm<PolicyForm>();
  const action = Form.useWatch('action', form);
  const [nodes, setNodes] = useState<NodeTrafficView[]>([]);
  const [loading, setLoading] = useState(false);
  const [saving, setSaving] = useState(false);
  const [modalOpen, setModalOpen] = useState(false);
  const [editing, setEditing] = useState<NodeTrafficView | null>(null);
  const [exporting, setExporting] = useState(false);

  const load = useCallback(async () => {
    setLoading(true);
    try {
      const res = await api.get<unknown, ApiEnvelope<TrafficControlOverview>>('/admin/traffic-control');
      if (res.code !== 0 || !res.data) {
        message.error(res.message || t('trafficControlLoadFailed'));
        return;
      }
      setNodes(res.data.nodes ?? []);
    } catch {
      message.error(t('trafficControlLoadFailed'));
    } finally {
      setLoading(false);
    }
  }, [t]);

  useEffect(() => {
    void load();
    const timer = window.setInterval(() => void load(), 15000);
    return () => window.clearInterval(timer);
  }, [load]);

  const periodLabel = (period: string) => (
    period === 'daily' ? t('trafficPeriodDaily') : t('trafficPeriodMonthly')
  );

  const countLabel = (mode: string) => {
    if (mode === 'upload') return t('trafficCountUpload');
    if (mode === 'download') return t('trafficCountDownload');
    return t('trafficCountBoth');
  };

  const actionLabel = (value: string) => {
    if (value === 'pause') return t('trafficActionPauseNode');
    if (value === 'throttle') return t('trafficActionThrottleNode');
    return t('trafficActionNotifyNode');
  };

  const openEdit = (node: NodeTrafficView) => {
    const p = node.policy;
    setEditing(node);
    form.setFieldsValue({
      enabled: p.enabled,
      period: p.period || 'monthly',
      count_mode: p.count_mode || 'both',
      limit_gb: p.limit_bytes > 0 ? Number((p.limit_bytes / GB).toFixed(4)) : 10,
      action: p.action || 'pause',
      throttle_upload_mbps: p.throttle_upload_mbps ?? 0,
      throttle_download_mbps: p.throttle_download_mbps ?? 0,
    });
    setModalOpen(true);
  };

  const savePolicy = async () => {
    if (!editing || !editing.node_id) return;
    try {
      const values = await form.validateFields();
      setSaving(true);
      const policy: NodeTrafficPolicy = {
        enabled: values.enabled,
        // v1.6.1: period is fixed (auto monthly roll-over), no manual setting.
        period: 'monthly',
        count_mode: values.count_mode,
        limit_bytes: Math.max(0, Math.round((values.limit_gb ?? 0) * GB)),
        action: values.action,
        throttle_upload_mbps: Math.max(0, Math.round(values.throttle_upload_mbps ?? 0)),
        throttle_download_mbps: Math.max(0, Math.round(values.throttle_download_mbps ?? 0)),
        reset_nonce: editing.policy.reset_nonce ?? '',
      };
      const path = `/admin/traffic-control/${editing.group_id}/${encodeURIComponent(editing.node_id)}`;
      const res = await api.put<unknown, ApiEnvelope<NodeTrafficPolicy>>(path, policy);
      if (res.code !== 0) {
        message.error(res.message || t('trafficControlSaveFailed'));
        return;
      }
      message.success(t('trafficControlSaved'));
      setModalOpen(false);
      await load();
    } catch (e) {
      if (e && typeof e === 'object' && 'errorFields' in e) return;
      message.error(t('trafficControlSaveFailed'));
    } finally {
      setSaving(false);
    }
  };

  // v1.6.1: download the last 7 days of hourly traffic as CSV (UTF-8 BOM).
  const exportCsv = async () => {
    setExporting(true);
    try {
      const blob = await api.get<unknown, Blob>('/admin/traffic/export?range=7d', { responseType: 'blob' });
      const url = URL.createObjectURL(blob);
      const a = document.createElement('a');
      a.href = url;
      a.download = 'relay-panel-traffic-7d.csv';
      document.body.appendChild(a);
      a.click();
      a.remove();
      URL.revokeObjectURL(url);
      message.success(t('trafficExportDone'));
    } catch {
      message.error(t('trafficExportFailed'));
    } finally {
      setExporting(false);
    }
  };

  const resetUsage = async (node: NodeTrafficView) => {
    try {
      const path = `/admin/traffic-control/${node.group_id}/${encodeURIComponent(node.node_id)}/reset`;
      const res = await api.post<unknown, ApiEnvelope<NodeTrafficPolicy>>(path);
      if (res.code !== 0) {
        message.error(res.message || t('trafficControlResetFailed'));
        return;
      }
      message.success(t('trafficControlResetDone'));
      await load();
    } catch {
      message.error(t('trafficControlResetFailed'));
    }
  };

  const percent = (n: NodeTrafficView) => {
    const limit = n.policy.enabled ? n.policy.limit_bytes : 0;
    if (limit <= 0) return 0;
    return Math.min(100, Math.round((n.usage.used_bytes / limit) * 1000) / 10);
  };

  const columns = [
    {
      title: t('trafficNode'),
      key: 'node',
      render: (_: unknown, n: NodeTrafficView) => (
        <Space direction="vertical" size={0}>
          <Space size={6}>
            <Text strong>{n.node_label || n.group_name}</Text>
            <Tag color={n.online ? 'green' : 'default'}>
              {n.online ? t('trafficNodeOnline') : t('trafficNodeOffline')}
            </Tag>
          </Space>
          <Text type="secondary" style={{ fontSize: 12 }}>
            {n.group_name} · {n.node_id || '-'}
          </Text>
        </Space>
      ),
    },
    {
      title: t('trafficPolicySet'),
      key: 'policy',
      render: (_: unknown, n: NodeTrafficView) => {
        if (!n.policy.enabled) return <Tag>{t('trafficPolicyUnset')}</Tag>;
        return (
          <Space size={[4, 4]} wrap>
            <Tag color="blue">{periodLabel(n.policy.period)}</Tag>
            <Tag>{countLabel(n.policy.count_mode)}</Tag>
            <Tag color="orange">{formatBytes(n.policy.limit_bytes)}</Tag>
            <Tag color={n.policy.action === 'notify' ? 'default' : 'red'}>{actionLabel(n.policy.action)}</Tag>
            {n.usage.over_limit && <Tag color="red">{t('trafficOverLimit')}</Tag>}
          </Space>
        );
      },
    },
    {
      title: t('trafficUsed'),
      key: 'usage',
      render: (_: unknown, n: NodeTrafficView) => {
        const limit = n.policy.enabled ? n.policy.limit_bytes : 0;
        return (
          <Space direction="vertical" size={2} style={{ minWidth: 180 }}>
            <Text type="secondary" style={{ fontSize: 12 }}>
              {t('trafficCumulative')
                .replace('{up}', formatBytes(n.usage.upload_bytes))
                .replace('{down}', formatBytes(n.usage.download_bytes))}
            </Text>
            <Text>
              {limit > 0
                ? t('trafficUsedOf').replace('{used}', formatBytes(n.usage.used_bytes)).replace('{limit}', formatBytes(limit))
                : formatBytes(n.usage.used_bytes)}
            </Text>
            {limit > 0 && (
              <Progress
                percent={percent(n)}
                size="small"
                status={n.usage.over_limit ? 'exception' : 'normal'}
                showInfo={false}
              />
            )}
            {n.usage.period_key && <Text type="secondary" style={{ fontSize: 12 }}>{n.usage.period_key}</Text>}
          </Space>
        );
      },
    },
    {
      title: '',
      key: 'actions',
      width: 190,
      render: (_: unknown, n: NodeTrafficView) => (
        <Space>
          <Button size="small" icon={<EditOutlined />} disabled={!n.node_id} onClick={() => openEdit(n)}>
            {t('trafficControlEdit')}
          </Button>
          <Popconfirm
            title={t('trafficResetConfirm2')}
            onConfirm={() => void resetUsage(n)}
            disabled={!n.node_id}
          >
            <Button size="small" disabled={!n.node_id}>{t('trafficReset')}</Button>
          </Popconfirm>
        </Space>
      ),
    },
  ];

  return (
    <Card
      title={<Space><ThunderboltOutlined />{t('trafficControl')}</Space>}
      loading={loading && nodes.length === 0}
      extra={(
        <Space>
          <Button icon={<DownloadOutlined />} loading={exporting} onClick={() => void exportCsv()}>{t('trafficExportCsv')}</Button>
          <Button icon={<ReloadOutlined />} loading={loading} onClick={() => void load()}>{t('refresh')}</Button>
        </Space>
      )}
    >
      <Alert type="info" showIcon message={t('trafficControlIntro2')} style={{ marginBottom: 16 }} />
      <Table<NodeTrafficView>
        rowKey={(n) => `${n.group_id}:${n.node_id}`}
        dataSource={nodes}
        columns={columns}
        pagination={false}
        locale={{ emptyText: t('trafficNodesEmpty') }}
      />
      <Modal
        title={editing ? `${t('trafficControlEdit')} · ${editing.node_label || editing.group_name}` : t('trafficControlEdit')}
        open={modalOpen}
        onCancel={() => setModalOpen(false)}
        onOk={() => void savePolicy()}
        confirmLoading={saving}
        okText={t('save')}
        cancelText={t('cancel')}
        destroyOnClose
      >
        <Form form={form} layout="vertical" style={{ marginTop: 12 }}>
          <Form.Item name="enabled" label={t('trafficEnable')} valuePropName="checked">
            <Switch />
          </Form.Item>
          <div style={{ marginBottom: 12, color: 'var(--rp-text-tertiary)', fontSize: 12 }}>{t('trafficPeriodAuto')}</div>
          <Form.Item name="count_mode" label={t('trafficCountMode')}>
            <Select
              options={[
                { value: 'both', label: t('trafficCountBoth') },
                { value: 'download', label: t('trafficCountDownload') },
                { value: 'upload', label: t('trafficCountUpload') },
              ]}
            />
          </Form.Item>
          <Form.Item
            name="limit_gb"
            label={t('trafficLimit')}
            extra={t('trafficLimitHint2')}
            rules={[{ required: true, message: t('trafficLimitRequired') }]}
          >
            <InputNumber min={0} step={1} precision={4} style={{ width: '100%' }} />
          </Form.Item>
          <Form.Item name="action" label={t('trafficAction')}>
            <Select
              options={[
                { value: 'pause', label: t('trafficActionPauseNode') },
                { value: 'throttle', label: t('trafficActionThrottleNode') },
                { value: 'notify', label: t('trafficActionNotifyNode') },
              ]}
            />
          </Form.Item>
          {action === 'throttle' && (
            <>
              <Space size={12} style={{ width: '100%' }}>
                <Form.Item name="throttle_upload_mbps" label={t('trafficThrottleUpload')}>
                  <InputNumber min={0} step={1} style={{ width: 180 }} addonAfter="Mbps" />
                </Form.Item>
                <Form.Item name="throttle_download_mbps" label={t('trafficThrottleDownload')}>
                  <InputNumber min={0} step={1} style={{ width: 180 }} addonAfter="Mbps" />
                </Form.Item>
              </Space>
              <Text type="secondary" style={{ fontSize: 12 }}>{t('trafficThrottleHint2')}</Text>
            </>
          )}
        </Form>
      </Modal>
    </Card>
  );
}
