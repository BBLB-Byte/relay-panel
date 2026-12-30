import { Alert, Button, Card, Divider, Input, message, Modal, Space, Table, Tag, Typography } from 'antd';
import { CopyOutlined, PlusOutlined, ReloadOutlined, SafetyOutlined } from '@ant-design/icons';
import { useCallback, useEffect, useState } from 'react';
import { useNavigate } from 'react-router-dom';
import api from '../api/client';
import type {
  ApiEnvelope,
  ApiTokenPublic,
  CreateApiTokenResponse,
  SecurityOverview,
  SessionRecord,
  TotpSetupResponse,
} from '../api/types';
import { useAuth } from '../auth/useAuth';
import { useI18n } from '../i18n/context';
import type { Dict } from '../i18n/zh-CN';

const { Text, Paragraph } = Typography;

function ok(res: ApiEnvelope<unknown>, t: (key: keyof Dict) => string) {
  if (res.code !== 0) {
    message.error(res.message || t('securitySaveFailed'));
    return false;
  }
  return true;
}

export default function SecuritySettings() {
  const { t } = useI18n();
  const { logout } = useAuth();
  const navigate = useNavigate();
  const [data, setData] = useState<SecurityOverview | null>(null);
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState<string | null>(null);
  const [totpSetup, setTotpSetup] = useState<TotpSetupResponse | null>(null);
  const [totpCode, setTotpCode] = useState('');
  const [allowlistText, setAllowlistText] = useState('');
  const [tokenName, setTokenName] = useState('');
  const [createdToken, setCreatedToken] = useState<string | null>(null);

  const load = useCallback(async () => {
    setLoading(true);
    try {
      const res = await api.get<unknown, ApiEnvelope<SecurityOverview>>('/admin/security');
      if (res.code !== 0 || !res.data) {
        message.error(res.message || t('securityLoadFailed'));
        return;
      }
      setData(res.data);
      setAllowlistText(res.data.ip_allowlist.join('\n'));
    } catch {
      message.error(t('securityLoadFailed'));
    } finally {
      setLoading(false);
    }
  }, [t]);

  useEffect(() => { void load(); }, [load]);

  const setupTotp = async () => {
    setSaving('totp-setup');
    try {
      const res = await api.post<unknown, ApiEnvelope<TotpSetupResponse>>('/admin/security/totp/setup');
      if (!ok(res, t) || !res.data) return;
      setTotpSetup(res.data);
      message.success(t('totpSetupReady'));
    } catch {
      message.error(t('securitySaveFailed'));
    } finally {
      setSaving(null);
    }
  };

  const enableTotp = async () => {
    if (!totpCode.trim()) {
      message.warning(t('totpRequired'));
      return;
    }
    setSaving('totp-enable');
    try {
      const res = await api.post<unknown, ApiEnvelope<null>>('/admin/security/totp/enable', { code: totpCode.trim() });
      if (!ok(res, t)) return;
      message.success(t('totpEnabled'));
      setTotpCode('');
      setTotpSetup(null);
      await load();
    } catch {
      message.error(t('securitySaveFailed'));
    } finally {
      setSaving(null);
    }
  };

  const disableTotp = () => {
    Modal.confirm({
      title: t('totpDisableConfirmTitle'),
      content: t('totpDisableConfirmDesc'),
      okText: t('confirm'),
      cancelText: t('cancel'),
      okButtonProps: { danger: true },
      onOk: async () => {
        if (!totpCode.trim()) {
          message.warning(t('totpRequired'));
          return Promise.reject(new Error('verification code required'));
        }
        const res = await api.post<unknown, ApiEnvelope<null>>('/admin/security/totp/disable', { code: totpCode.trim() });
        if (!ok(res, t)) return;
        message.success(t('totpDisabled'));
        setTotpCode('');
        await load();
      },
    });
  };

  const saveAllowlist = () => {
    Modal.confirm({
      title: t('ipAllowlistConfirmTitle'),
      content: t('ipAllowlistConfirmDesc'),
      okText: t('save'),
      cancelText: t('cancel'),
      onOk: async () => {
        setSaving('allowlist');
        try {
          const cidrs = allowlistText.split(/\r?\n/).map((s) => s.trim()).filter(Boolean);
          const res = await api.put<unknown, ApiEnvelope<string[]>>('/admin/security/ip-allowlist', { cidrs });
          if (!ok(res, t)) return;
          message.success(t('ipAllowlistSaved'));
          await load();
        } finally {
          setSaving(null);
        }
      },
    });
  };

  const addCurrentIp = () => {
    const ip = data?.current_ip?.trim();
    if (!ip) {
      message.info(t('currentIpUnknown'));
      return;
    }
    const lines = allowlistText.split(/\r?\n/).map((s) => s.trim()).filter(Boolean);
    if (!lines.includes(ip)) lines.push(ip);
    setAllowlistText(lines.join('\n'));
  };

  const createToken = async () => {
    const name = tokenName.trim();
    if (!name) {
      message.warning(t('apiTokenNameRequired'));
      return;
    }
    setSaving('token');
    try {
      const res = await api.post<unknown, ApiEnvelope<CreateApiTokenResponse>>('/admin/security/api-tokens', { name });
      if (!ok(res, t) || !res.data) return;
      setCreatedToken(res.data.token);
      setTokenName('');
      await load();
    } catch {
      message.error(t('securitySaveFailed'));
    } finally {
      setSaving(null);
    }
  };

  const revokeToken = (token: ApiTokenPublic) => {
    Modal.confirm({
      title: t('apiTokenRevokeConfirmTitle'),
      content: t('apiTokenRevokeConfirmDesc').replace('{name}', token.name),
      okText: t('revoke'),
      cancelText: t('cancel'),
      okButtonProps: { danger: true },
      onOk: async () => {
        const res = await api.delete<unknown, ApiEnvelope<null>>(`/admin/security/api-tokens/${token.id}`);
        if (!ok(res, t)) return;
        message.success(t('apiTokenRevoked'));
        await load();
      },
    });
  };

  const revokeSession = (session: SessionRecord) => {
    Modal.confirm({
      title: t('sessionRevokeConfirmTitle'),
      content: t('sessionRevokeConfirmDesc').replace('{ip}', session.ip || '-'),
      okText: t('revoke'),
      cancelText: t('cancel'),
      okButtonProps: { danger: true },
      onOk: async () => {
        const res = await api.delete<unknown, ApiEnvelope<null>>(`/admin/security/sessions/${session.id}`);
        if (!ok(res, t)) return;
        message.success(t('sessionRevoked'));
        await load();
      },
    });
  };

  const revokeAllSessions = () => {
    Modal.confirm({
      title: t('sessionsRevokeAllConfirmTitle'),
      content: t('sessionsRevokeAllConfirmDesc'),
      okText: t('sessionsRevokeAll'),
      cancelText: t('cancel'),
      okButtonProps: { danger: true },
      onOk: async () => {
        const res = await api.post<unknown, ApiEnvelope<null>>('/admin/security/sessions/revoke-all');
        if (!ok(res, t)) return;
        message.success(t('sessionsRevokeAllDone'));
        logout();
        navigate('/login', { replace: true });
      },
    });
  };

  const sessionColumns = [
    {
      title: t('sessionIp'),
      dataIndex: 'ip',
      key: 'ip',
      width: 150,
      render: (v: string | null) => v || '-',
    },
    {
      title: t('sessionAgent'),
      dataIndex: 'user_agent',
      key: 'user_agent',
      ellipsis: true,
      render: (v: string) => v || '-',
    },
    {
      title: t('sessionCreatedAt'),
      dataIndex: 'created_at',
      key: 'created_at',
      width: 190,
    },
    {
      title: t('sessionStatus'),
      dataIndex: 'revoked',
      key: 'revoked',
      width: 90,
      render: (v: boolean) => <Tag color={v ? 'default' : 'green'}>{v ? t('sessionRevokedTag') : t('sessionActive')}</Tag>,
    },
    {
      title: t('action'),
      key: 'action',
      width: 100,
      render: (_: unknown, row: SessionRecord) => (
        <Button
          size="small"
          danger
          disabled={row.revoked}
          onClick={() => revokeSession(row)}
        >
          {t('revoke')}
        </Button>
      ),
    },
  ];

  const tokenColumns = [
    { title: t('apiTokenName'), dataIndex: 'name', key: 'name' },
    {
      title: t('apiTokenPrefix'),
      dataIndex: 'prefix',
      key: 'prefix',
      render: (v: string) => <Text code>{v}…</Text>,
    },
    { title: t('createdAt'), dataIndex: 'created_at', key: 'created_at', width: 190 },
    {
      title: t('apiTokenLastUsed'),
      dataIndex: 'last_used_at',
      key: 'last_used_at',
      width: 190,
      render: (v: string | null) => v || t('neverUsed'),
    },
    {
      title: t('action'),
      key: 'action',
      width: 100,
      render: (_: unknown, row: ApiTokenPublic) => (
        <Button size="small" danger onClick={() => revokeToken(row)}>{t('revoke')}</Button>
      ),
    },
  ];

  return (
    <Space direction="vertical" size={16} style={{ width: '100%' }}>
      <Card
        loading={loading}
        title={<Space><SafetyOutlined />{t('securitySettings')}</Space>}
        extra={<Button icon={<ReloadOutlined />} onClick={() => void load()}>{t('refresh')}</Button>}
      >
        <Alert type="info" showIcon message={t('securityIntro')} style={{ marginBottom: 16 }} />
        <Space direction="vertical" size={16} style={{ width: '100%' }}>
          <Card size="small" title={t('totpTitle')}>
            <Space direction="vertical" size={12} style={{ width: '100%' }}>
              <Space>
                <Tag color={data?.totp_enabled ? 'green' : 'default'}>
                  {data?.totp_enabled ? t('totpStatusEnabled') : t('totpStatusDisabled')}
                </Tag>
                {data?.totp_pending && !data.totp_enabled && <Tag color="orange">{t('totpPending')}</Tag>}
              </Space>
              <Text type="secondary">{t('totpHint')}</Text>
              {!data?.totp_enabled && !totpSetup && (
                <Button type="primary" loading={saving === 'totp-setup'} onClick={() => void setupTotp()}>
                  {t('totpSetup')}
                </Button>
              )}
              {!data?.totp_enabled && totpSetup && (
                <>
                  <Alert
                    type="warning"
                    showIcon
                    message={t('totpSetupWarning')}
                    description={(
                      <Space direction="vertical" size={8} style={{ width: '100%' }}>
                        <Text>{t('totpSecret')}</Text>
                        <Paragraph copyable={{ text: totpSetup.secret }} code style={{ margin: 0 }}>{totpSetup.secret}</Paragraph>
                        <Text>{t('totpUri')}</Text>
                        <Paragraph copyable={{ text: totpSetup.otpauth_uri }} style={{ margin: 0, wordBreak: 'break-all' }}>
                          {totpSetup.otpauth_uri}
                        </Paragraph>
                      </Space>
                    )}
                  />
                  <Space>
                    <Input
                      value={totpCode}
                      onChange={(e) => setTotpCode(e.target.value.replace(/\D/g, '').slice(0, 6))}
                      placeholder={t('totpCode')}
                      maxLength={6}
                      inputMode="numeric"
                      style={{ width: 180 }}
                    />
                    <Button type="primary" loading={saving === 'totp-enable'} onClick={() => void enableTotp()}>
                      {t('totpEnable')}
                    </Button>
                    <Button onClick={() => { setTotpSetup(null); setTotpCode(''); }}>{t('cancel')}</Button>
                  </Space>
                </>
              )}
              {data?.totp_enabled && (
                <Space wrap>
                  <Input
                    value={totpCode}
                    onChange={(e) => setTotpCode(e.target.value.replace(/\D/g, '').slice(0, 6))}
                    placeholder={t('totpCode')}
                    maxLength={6}
                    inputMode="numeric"
                    style={{ width: 180 }}
                  />
                  <Button danger onClick={disableTotp}>{t('totpDisable')}</Button>
                </Space>
              )}
            </Space>
          </Card>

          <Card size="small" title={t('ipAllowlistTitle')}>
            <Space direction="vertical" size={10} style={{ width: '100%' }}>
              <Text type="secondary">{t('ipAllowlistHint')}</Text>
              <Space wrap>
                <Text>{t('currentIp')}: <Text code>{data?.current_ip || t('unknown')}</Text></Text>
                <Button size="small" icon={<PlusOutlined />} onClick={addCurrentIp}>{t('addCurrentIp')}</Button>
              </Space>
              <Input.TextArea
                rows={4}
                value={allowlistText}
                onChange={(e) => setAllowlistText(e.target.value)}
                placeholder={'192.168.1.0/24\n2001:db8::/32'}
              />
              <Alert type="warning" showIcon message={t('ipAllowlistWarning')} />
              <Button type="primary" loading={saving === 'allowlist'} onClick={saveAllowlist}>{t('save')}</Button>
            </Space>
          </Card>

          <Card
            size="small"
            title={t('sessionsTitle')}
            extra={<Button danger onClick={revokeAllSessions}>{t('sessionsRevokeAll')}</Button>}
          >
            <Table<SessionRecord>
              rowKey="id"
              size="small"
              columns={sessionColumns}
              dataSource={data?.sessions ?? []}
              pagination={{ pageSize: 8, hideOnSinglePage: true }}
              scroll={{ x: 800 }}
            />
          </Card>

          <Card size="small" title={t('apiTokensTitle')}>
            <Space direction="vertical" size={12} style={{ width: '100%' }}>
              <Text type="secondary">{t('apiTokensHint')}</Text>
              <Space wrap>
                <Input
                  value={tokenName}
                  onChange={(e) => setTokenName(e.target.value)}
                  placeholder={t('apiTokenNamePlaceholder')}
                  maxLength={64}
                  style={{ width: 260 }}
                />
                <Button type="primary" icon={<PlusOutlined />} loading={saving === 'token'} onClick={() => void createToken()}>
                  {t('apiTokenCreate')}
                </Button>
              </Space>
              {createdToken && (
                <Alert
                  type="success"
                  showIcon
                  message={t('apiTokenCreatedOnce')}
                  description={(
                    <Space direction="vertical" style={{ width: '100%' }}>
                      <Paragraph copyable={{ text: createdToken, icon: <CopyOutlined /> }} code style={{ margin: 0, wordBreak: 'break-all' }}>
                        {createdToken}
                      </Paragraph>
                      <Button size="small" onClick={() => setCreatedToken(null)}>{t('apiTokenHide')}</Button>
                    </Space>
                  )}
                />
              )}
              <Divider style={{ margin: '4px 0' }} />
              <Table<ApiTokenPublic>
                rowKey="id"
                size="small"
                columns={tokenColumns}
                dataSource={data?.api_tokens ?? []}
                pagination={{ pageSize: 8, hideOnSinglePage: true }}
                scroll={{ x: 760 }}
              />
            </Space>
          </Card>
        </Space>
      </Card>
    </Space>
  );
}