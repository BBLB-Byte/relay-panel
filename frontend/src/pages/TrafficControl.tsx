import { Alert, Button, Card, Descriptions, Form, InputNumber, message, Modal, Popconfirm, Progress, Select, Space, Switch, Tag, Typography } from 'antd';
import { EditOutlined, ReloadOutlined, ThunderboltOutlined } from '@ant-design/icons';
import { useCallback, useEffect, useState } from 'react';
import api from '../api/client';
import type { ApiEnvelope, TrafficControlView, TrafficPolicy } from '../api/types';
import { useI18n } from '../i18n/context';
import { formatBytes } from '../utils/format';

const { Text } = Typography;
const GB = 1024 ** 3;

interface PolicyForm {
  enabled: boolean;
  period: 'daily' | 'monthly';
  limit_gb: number;
  action: 'pause' | 'throttle' | 'notify';
  throttle_upload_mbps: number;
  throttle_download_mbps: number;
}

export default function TrafficControl() {
  const { t } = useI18n();
  const [form] = Form.useForm<PolicyForm>();
  const action = Form.useWatch('action', form);
  const [view, setView] = useState<TrafficControlView | null>(null);
  const [loading, setLoading] = useState(false);
  const [saving, setSaving] = useState(false);
  const [modalOpen, setModalOpen] = useState(false);
  const [resetting, setResetting] = useState(false);

  const load = useCallback(async () => {
    setLoading(true);
    try {
      const res = await api.get<unknown, ApiEnvelope<TrafficControlView>>('/admin/traffic-control');
      if (res.code !== 0 || !res.data) {
        message.error(res.message || t('trafficControlLoadFailed'));
        return;
      }
      setView(res.data);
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

  const actionLabel = (value: string) => {
    if (value === 'pause') return t('trafficActionPause');
    if (value === 'throttle') return t('trafficActionThrottle');
    return t('trafficActionNotify');
  };

  const openEdit = () => {
    const policy = view?.policy;
    form.setFieldsValue({
      enabled: policy?.enabled ?? false,
      period: policy?.period ?? 'monthly',
      limit_gb: policy && policy.limit_bytes > 0
        ? Number((policy.limit_bytes / GB).toFixed(4))
        : 10,
      action: policy?.action ?? 'pause',
      throttle_upload_mbps: policy?.throttle_upload_mbps ?? 0,
      throttle_download_mbps: policy?.throttle_download_mbps ?? 0,
    });
    setModalOpen(true);
  };

  const savePolicy = async () => {
    try {
      const values = await form.validateFields();
      setSaving(true);
      const policy: TrafficPolicy = {
        enabled: values.enabled,
        period: values.period,
        limit_bytes: Math.max(0, Math.round((values.limit_gb ?? 0) * GB)),
        action: values.action,
        throttle_upload_mbps: Math.max(0, Math.round(values.throttle_upload_mbps ?? 0)),
        throttle_download_mbps: Math.max(0, Math.round(values.throttle_download_mbps ?? 0)),
      };
      const res = await api.put<unknown, ApiEnvelope<TrafficPolicy>>('/admin/traffic-control', policy);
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

  const resetUsage = async () => {
    setResetting(true);
    try {
      const res = await api.post<unknown, ApiEnvelope<null>>('/admin/traffic-control/reset');
      if (res.code !== 0) {
        message.error(res.message || t('trafficControlResetFailed'));
        return;
      }
      message.success(t('trafficControlResetDone'));
      await load();
    } catch {
      message.error(t('trafficControlResetFailed'));
    } finally {
      setResetting(false);
    }
  };

  const policy = view?.policy;
  const usage = view?.usage;
  const pct = policy && usage && policy.limit_bytes > 0
    ? Math.min(100, Math.round((usage.used_bytes / policy.limit_bytes) * 1000) / 10)
    : 0;

  return (
    <Card
      title={<Space><ThunderboltOutlined />{t('trafficControl')}</Space>}
      loading={loading && !view}
      extra={(
        <Space>
          <Button icon={<ReloadOutlined />} loading={loading} onClick={() => void load()}>{t('refresh')}</Button>
          <Button type="primary" icon={<EditOutlined />} onClick={openEdit}>{t('trafficControlEdit')}</Button>
        </Space>
      )}
    >
      <Alert type="info" showIcon message={t('trafficControlIntro')} style={{ marginBottom: 16 }} />

      {view && policy && usage && (
        <Space direction="vertical" size={16} style={{ width: '100%' }}>
          <Space wrap size={8}>
            <Tag color={policy.enabled ? 'blue' : 'default'}>
              {policy.enabled ? t('trafficEnabled') : t('trafficDisabled')}
            </Tag>
            {usage.over_limit && <Tag color="orange">{t('trafficOverLimit')}</Tag>}
            {view.rules_paused > 0 && <Tag color="red">{t('trafficPausedCount').replace('{count}', String(view.rules_paused))}</Tag>}
          </Space>

          <Descriptions bordered size="small" column={{ xs: 1, sm: 2, lg: 3 }}>
            <Descriptions.Item label={t('trafficStatus')}>
              {policy.enabled ? t('trafficEnabled') : t('trafficDisabled')}
            </Descriptions.Item>
            <Descriptions.Item label={t('trafficPeriod')}>
              {periodLabel(policy.period)}
            </Descriptions.Item>
            <Descriptions.Item label={t('trafficAction')}>
              {actionLabel(policy.action)}
            </Descriptions.Item>
            <Descriptions.Item label={t('trafficUsed')}>
              {formatBytes(usage.used_bytes)}
            </Descriptions.Item>
            <Descriptions.Item label={t('trafficLimit')}>
              {policy.limit_bytes > 0 ? formatBytes(policy.limit_bytes) : t('trafficUnlimited')}
            </Descriptions.Item>
            <Descriptions.Item label={t('trafficPeriodKey')}>
              {usage.period_key}
            </Descriptions.Item>
            <Descriptions.Item label={t('trafficRulesCount')}>
              {view.rules_total} / {t('trafficRulesPaused')} {view.rules_paused}
            </Descriptions.Item>
            <Descriptions.Item label={t('trafficLastExceeded')} span={2}>
              {usage.last_exceeded_at || t('never')}
            </Descriptions.Item>
          </Descriptions>

          {policy.limit_bytes > 0 && (
            <div>
              <Progress
                percent={pct}
                status={usage.over_limit ? 'exception' : 'normal'}
                format={(p) => `${p ?? 0}%`}
              />
              <Text type="secondary" style={{ fontSize: 12 }}>
                {formatBytes(usage.used_bytes)} / {formatBytes(policy.limit_bytes)}
              </Text>
            </div>
          )}

          {policy.enabled && policy.action === 'throttle' && (
            <Text type="secondary">
              {t('trafficThrottleSummary')
                .replace('{up}', String(policy.throttle_upload_mbps))
                .replace('{down}', String(policy.throttle_download_mbps))}
            </Text>
          )}

          <Space>
            <Popconfirm
              title={t('trafficResetConfirm')}
              okText={t('confirm')}
              cancelText={t('cancel')}
              onConfirm={resetUsage}
            >
              <Button loading={resetting}>{t('trafficReset')}</Button>
            </Popconfirm>
          </Space>
        </Space>
      )}

      <Modal
        title={t('trafficControlEdit')}
        open={modalOpen}
        onCancel={() => setModalOpen(false)}
        onOk={() => void savePolicy()}
        okText={t('save')}
        cancelText={t('cancel')}
        confirmLoading={saving}
      >
        <Form form={form} layout="vertical">
          <Form.Item name="enabled" label={t('trafficEnable')} valuePropName="checked">
            <Switch />
          </Form.Item>
          <Form.Item name="period" label={t('trafficPeriod')} rules={[{ required: true }]}>
            <Select options={[
              { value: 'daily', label: t('trafficPeriodDaily') },
              { value: 'monthly', label: t('trafficPeriodMonthly') },
            ]} />
          </Form.Item>
          <Form.Item
            name="limit_gb"
            label={t('trafficLimit')}
            extra={t('trafficLimitHint')}
            rules={[{ required: true, message: t('trafficLimitRequired') }]}
          >
            <InputNumber min={0} step={0.1} precision={4} addonAfter="GB" style={{ width: 220 }} />
          </Form.Item>
          <Form.Item name="action" label={t('trafficAction')} rules={[{ required: true }]}>
            <Select options={[
              { value: 'pause', label: t('trafficActionPause') },
              { value: 'throttle', label: t('trafficActionThrottle') },
              { value: 'notify', label: t('trafficActionNotify') },
            ]} />
          </Form.Item>
          {action === 'throttle' && (
            <>
              <Form.Item name="throttle_upload_mbps" label={t('trafficThrottleUpload')} rules={[{ required: true }]}>
                <InputNumber min={0} addonAfter="Mbps" style={{ width: 220 }} />
              </Form.Item>
              <Form.Item name="throttle_download_mbps" label={t('trafficThrottleDownload')} rules={[{ required: true }]}>
                <InputNumber min={0} addonAfter="Mbps" style={{ width: 220 }} />
              </Form.Item>
              <Text type="secondary" style={{ fontSize: 12 }}>{t('trafficThrottleHint')}</Text>
            </>
          )}
        </Form>
      </Modal>
    </Card>
  );
}