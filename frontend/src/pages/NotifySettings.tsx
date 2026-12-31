import { Alert, Button, Card, Col, Empty, Form, Input, InputNumber, message, Row, Select, Space, Spin, Switch, Table, Tag, Typography } from 'antd';
import { SendOutlined } from '@ant-design/icons';
import { useCallback, useEffect, useState } from 'react';
import api from '../api/client';
import type { ApiEnvelope, NotifyConfigPublic, NotifyHistoryEntry, TestNotifyResult } from '../api/types';
import { MIN_OFFLINE_ALERT_SECS } from '../api/types';
import { useI18n } from '../i18n/context';
import type { I18nContextValue } from '../i18n/context';

const { Text } = Typography;

function SwitchRow({ name, label, hint }: { name: string; label: string; hint?: string }) {
  return (
    <div style={{ display: 'flex', alignItems: 'center', gap: 16, padding: '8px 0' }}>
      <div style={{ flex: 1, minWidth: 0 }}>
        <div>{label}</div>
        {hint && <div style={{ color: 'var(--rp-text-tertiary)', fontSize: 12, marginTop: 2 }}>{hint}</div>}
      </div>
      <Form.Item name={name} valuePropName="checked" noStyle>
        <Switch aria-label={label} />
      </Form.Item>
    </div>
  );
}

function ChannelStatus({ enabled, configured, t }: { enabled: boolean; configured: boolean; t: I18nContextValue['t'] }) {
  if (!configured) return <Tag>{t('channelNotConfigured')}</Tag>;
  if (enabled) return <Tag color="success">{t('channelConfiguredEnabled')}</Tag>;
  return <Tag color="default">{t('channelConfiguredDisabled')}</Tag>;
}

const eventKey = {
  offline: 'notifyEventOffline',
  offline_reminder: 'notifyEventOfflineReminder',
  recovery: 'notifyEventRecovery',
  version_outdated: 'notifyEventVersionOutdated',
  daily_traffic: 'notifyEventDailyTraffic',
  health_failure: 'notifyEventHealthFailure',
  traffic_limit: 'notifyEventTrafficLimit',
  resource_warning: 'notifyEventResourceWarning',
  login_failed: 'notifyEventLoginFailed',
  login_new_ip: 'notifyEventLoginNewIp',
  test: 'notifyEventTest',
} as const;

export default function NotifySettings() {
  const { t } = useI18n();
  const [form] = Form.useForm();
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [testing, setTesting] = useState<string | null>(null);
  const [cfg, setCfg] = useState<NotifyConfigPublic | null>(null);
  const [clearTgToken, setClearTgToken] = useState(false);
  const [history, setHistory] = useState<NotifyHistoryEntry[]>([]);
  const [historyLoading, setHistoryLoading] = useState(true);

  const telegramEnabled = Form.useWatch('telegram_enabled', form) ?? false;
  const globallyEnabled = Form.useWatch('enabled', form) ?? false;

  const loadHistory = useCallback(async () => {
    setHistoryLoading(true);
    try {
      const res = await api.get<unknown, ApiEnvelope<NotifyHistoryEntry[]>>('/admin/settings/notify/history');
      if (res.code !== 0 || !res.data) {
        message.error(res.message || t('notifyHistoryLoadFailed'));
        return;
      }
      setHistory(res.data);
    } catch {
      message.error(t('notifyHistoryLoadFailed'));
    } finally {
      setHistoryLoading(false);
    }
  }, [t]);

  const load = useCallback(async () => {
    setLoading(true);
    try {
      const res = await api.get<unknown, ApiEnvelope<NotifyConfigPublic>>('/admin/settings/notify');
      if (res.code !== 0 || !res.data) {
        message.error(res.message || t('settingsLoadFailed'));
        return;
      }
      setCfg(res.data);
      setClearTgToken(false);
      form.setFieldsValue({ ...res.data, telegram_bot_token: '' });
    } catch {
      message.error(t('settingsLoadFailed'));
    } finally {
      setLoading(false);
    }
  }, [form, t]);

  useEffect(() => { void load(); void loadHistory(); }, [load, loadHistory]);

  const save = async (silent = false): Promise<boolean> => {
    let values;
    try {
      values = await form.validateFields();
    } catch {
      return false;
    }
    setSaving(true);
    try {
      const res = await api.put<unknown, ApiEnvelope<NotifyConfigPublic>>('/admin/settings/notify', {
        ...values,
        telegram_bot_token: values.telegram_bot_token || '',
        clear_telegram_bot_token: clearTgToken && !values.telegram_bot_token,
      });
      if (res.code !== 0) { message.error(res.message); return false; }
      setCfg(res.data ?? null);
      setClearTgToken(false);
      form.setFieldsValue({ telegram_bot_token: '' });
      if (!silent) message.success(t('settingsSaved'));
      return true;
    } catch {
      message.error(t('settingsSaveFailed'));
      return false;
    } finally {
      setSaving(false);
    }
  };

  const onTest = async () => {
    if (!(await save(true))) return;
    setTesting('telegram');
    try {
      const res = await api.post<unknown, ApiEnvelope<TestNotifyResult>>('/admin/settings/notify/test', { channel: 'telegram' });
      if (res.code !== 0) { message.error(res.message); return; }
      if (res.data?.ok) message.success(t('notifyTestSent'));
      else message.error(`${t('notifyTestFailed')}: ${res.data?.detail ?? ''}`, 8);
      await loadHistory();
    } catch {
      message.error(t('notifyTestFailed'));
    } finally {
      setTesting(null);
    }
  };

  const telegramConfigured = Boolean(cfg?.telegram_bot_token_set && cfg.telegram_chat_id);

  const columns = [
    { title: t('notifyHistoryTime'), dataIndex: 'created_at', key: 'created_at', width: 180, render: (v: string) => new Date(v).toLocaleString() },
    { title: t('notifyHistoryEvent'), dataIndex: 'event', key: 'event', width: 140, render: (v: string) => {
      const key = eventKey[v as keyof typeof eventKey];
      return key ? t(key) : v;
    } },
    { title: t('notifyHistoryNode'), dataIndex: 'node_key', key: 'node_key', width: 150, render: (v: string | null | undefined, r: { node_label?: string | null }) =>
      v ? (r.node_label ? <span title={v}>{r.node_label}</span> : v) : '-' },
    { title: t('notifyHistoryChannel'), dataIndex: 'channel', key: 'channel', width: 110 },
    { title: t('notifyHistoryResult'), dataIndex: 'status', key: 'status', width: 110, render: (v: string) => <Tag color={v === 'sent' ? 'success' : 'error'}>{v === 'sent' ? t('notifyHistorySent') : t('notifyHistoryFailed')}</Tag> },
    { title: t('notifyHistoryDetail'), dataIndex: 'detail', key: 'detail', render: (v: string) => v || '-' },
  ];

  return (
    <Card title={t('notifySettings')} style={{ marginTop: 16 }} extra={<Button type="primary" loading={saving} disabled={loading} onClick={() => void save()}>{t('save')}</Button>}>
      <Alert type="info" showIcon style={{ marginBottom: 16 }} title={t('notifyIntro')} description={t('notifyIntroDesc')} />
      <Spin spinning={loading}>
        <Form form={form} layout="vertical">
          <Card size="small" title={t('notifyRules')} style={{ marginBottom: 16 }}>
            <Row gutter={24}>
              <Col xs={24} lg={12}>
                <SwitchRow name="enabled" label={t('notifyEnabled')} />
                <SwitchRow name="notify_offline" label={t('notifyOffline')} hint={t('notifyOfflineHint')} />
                <SwitchRow name="notify_recovery" label={t('notifyRecovery')} hint={t('notifyRecoveryHint')} />
                <SwitchRow name="notify_daily_traffic" label={t('notifyDailyTraffic')} hint={t('notifyDailyTrafficHint')} />
              </Col>
              <Col xs={24} lg={12}>
                <Form.Item name="offline_alert_secs" label={t('offlineAlertSecs')} extra={t('offlineAlertSecsHint').replace('{min}', String(MIN_OFFLINE_ALERT_SECS))} rules={[{ validator: (_, v) => Number(v) >= MIN_OFFLINE_ALERT_SECS ? Promise.resolve() : Promise.reject(new Error(t('offlineAlertSecsTooSmall').replace('{min}', String(MIN_OFFLINE_ALERT_SECS)))) }]}>
                  <InputNumber min={MIN_OFFLINE_ALERT_SECS} style={{ width: 180 }} addonAfter={t('seconds')} />
                </Form.Item>
                <Form.Item name="repeat_alert_minutes" label={t('repeatAlertMinutes')} extra={t('repeatAlertMinutesHint')}>
                  <InputNumber min={0} style={{ width: 180 }} addonAfter={t('minutes')} />
                </Form.Item>
                <SwitchRow name="notify_version_outdated" label={t('notifyVersionOutdated')} hint={t('notifyVersionOutdatedHint')} />
                <Form.Item name="daily_traffic_utc_offset" label={t('dailyTrafficUtcOffset')} extra={t('dailyTrafficUtcOffsetHint')}>
                  <InputNumber min={-12} max={14} style={{ width: 180 }} addonAfter={t('hours')} />
                </Form.Item>
              </Col>
            </Row>
            {globallyEnabled && !telegramEnabled && <Alert type="warning" showIcon message={t('notifyNoChannelsHint')} style={{ marginTop: 8 }} />}
          </Card>

          <Card size="small" title={t('alertPolicy')} style={{ marginBottom: 16 }}>
            <Alert type="info" showIcon style={{ marginBottom: 12 }} message={t('alertPolicyIntro')} />
            <Row gutter={24}>
              <Col xs={24} lg={12}>
                <SwitchRow name="notify_health_failure" label={t('notifyHealthFailure')} hint={t('notifyHealthFailureHint')} />
                <SwitchRow name="notify_traffic_limit" label={t('notifyTrafficLimit')} hint={t('notifyTrafficLimitHint')} />
                <SwitchRow name="notify_resource" label={t('notifyResource')} hint={t('notifyResourceHint')} />
                <Form.Item name="min_alert_level" label={t('alertMinLevel')} extra={t('alertMinLevelHint')}>
                  <Select
                    style={{ width: 180 }}
                    options={[
                      { value: 'info', label: t('alertLevelInfo') },
                      { value: 'warning', label: t('alertLevelWarning') },
                      { value: 'critical', label: t('alertLevelCritical') },
                    ]}
                  />
                </Form.Item>
              </Col>
              <Col xs={24} lg={12}>
                <Form.Item name="resource_cpu_percent" label={t('resourceCpuPercent')} extra={t('resourceThresholdHint')}>
                  <InputNumber min={0} max={100} style={{ width: 180 }} addonAfter="%" />
                </Form.Item>
                <Form.Item name="resource_mem_percent" label={t('resourceMemPercent')} extra={t('resourceThresholdHint')}>
                  <InputNumber min={0} max={100} style={{ width: 180 }} addonAfter="%" />
                </Form.Item>
                <Form.Item name="resource_connections" label={t('resourceConnections')} extra={t('resourceConnectionsHint')}>
                  <InputNumber min={0} style={{ width: 180 }} />
                </Form.Item>
                <Form.Item name="alert_silence_minutes" label={t('alertSilence')} extra={t('alertSilenceHint')}>
                  <InputNumber min={0} style={{ width: 180 }} addonAfter={t('minutes')} />
                </Form.Item>
                <Form.Item name="alert_maintenance_until" label={t('alertMaintenance')} extra={t('alertMaintenanceHint')}>
                  <Input placeholder="2026-12-31T23:00:00+08:00" allowClear />
                </Form.Item>
              </Col>
            </Row>
          </Card>

          <Card size="small" title={t('notificationChannels')} style={{ marginBottom: 16 }}>
            <Card size="small" title={<Space>Telegram <ChannelStatus enabled={telegramEnabled} configured={telegramConfigured} t={t} /></Space>}>
              <SwitchRow name="telegram_enabled" label={t('channelEnableLabel')} />
              <Form.Item
                name="telegram_bot_token"
                label="Bot Token"
                extra={
                  cfg?.telegram_bot_token_set ? (
                    <Space size={8} wrap>
                      <span>{clearTgToken ? t('credentialWillBeCleared') : t('credentialKeepHint')}</span>
                      <Button type="link" size="small" danger={!clearTgToken} style={{ padding: 0 }} onClick={() => setClearTgToken((v) => !v)}>
                        {clearTgToken ? t('cancel') : t('clearSavedCredential')}
                      </Button>
                    </Space>
                  ) : t('credentialKeepHint')
                }
              >
                <Input.Password autoComplete="off" onChange={() => setClearTgToken(false)} placeholder={cfg?.telegram_bot_token_set ? t('credentialConfigured') : t('credentialEmpty')} />
              </Form.Item>
              <Form.Item name="telegram_chat_id" label="Chat ID" extra={t('telegramChatIdHint')}>
                <Input autoComplete="off" placeholder="-1001234567890" />
              </Form.Item>
              <Button icon={<SendOutlined />} loading={testing === 'telegram'} onClick={() => void onTest()}>{t('saveAndTest')}</Button>
            </Card>
          </Card>

          <Card size="small" title={t('deliveryHistory')}>
            <Spin spinning={historyLoading}>
              {history.length === 0 ? <Empty image={Empty.PRESENTED_IMAGE_SIMPLE} description={t('notifyHistoryEmpty')} /> : <Table<NotifyHistoryEntry> dataSource={history} columns={columns} rowKey="id" pagination={false} scroll={{ x: 860 }} size="small" />}
            </Spin>
          </Card>

          <Text type="secondary" style={{ display: 'block', fontSize: 12, marginTop: 12 }}>{t('notifyCredentialNote')}</Text>
        </Form>
      </Spin>
    </Card>
  );
}
