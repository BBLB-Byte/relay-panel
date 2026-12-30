import { Form, Input, Button, Card, message, Typography, Alert } from 'antd';
import { UserOutlined, LockOutlined, InfoCircleOutlined } from '@ant-design/icons';
import { useNavigate } from 'react-router-dom';
import { useEffect, useState } from 'react';
import api from '../api/client';
import type { ApiEnvelope, AuthStatus, LoginRequest, LoginResponse } from '../api/types';
import { useI18n } from '../i18n/context';
import { useAuth } from '../auth/useAuth';
import { useSite } from '../hooks/useSite';

const { Title, Text } = Typography;

export default function Login() {
  const navigate = useNavigate();
  const { t } = useI18n();
  const { login } = useAuth();
  const site = useSite();
  // v0.4.22: whether to show the "change default password" security banner.
  // Driven by the server's must_change_password flag on the admin account.
  const [showPwdWarning, setShowPwdWarning] = useState(false);
  const [totpEnabled, setTotpEnabled] = useState(false);
  const [needTotp, setNeedTotp] = useState(false);
  const [submitting, setSubmitting] = useState(false);
  const [form] = Form.useForm<LoginRequest>();

  useEffect(() => {
    api
      .get<unknown, ApiEnvelope<AuthStatus>>('/auth/status')
      .then((res) => {
        setShowPwdWarning(res.data?.default_password_change_required === true);
        setTotpEnabled(res.data?.totp_enabled === true);
      })
      .catch(() => { /* the login form still works if the status probe fails */ });
  }, []);

  const onFinish = async (values: LoginRequest) => {
    setSubmitting(true);
    try {
      const payload: LoginRequest = {
        username: values.username,
        password: values.password,
      };
      if (values.totp_code?.trim()) payload.totp_code = values.totp_code.trim();
      const res = await api.post<unknown, ApiEnvelope<LoginResponse>>('/auth/login', payload);
      if (res.code === 428) {
        setNeedTotp(true);
        message.warning(res.message || t('totpRequired'));
        return;
      }
      if (res.code !== 0 || !res.data) {
        message.error(res.message || t('loginFailedMsg'));
        return;
      }
      setNeedTotp(false);
      form.resetFields();
      // v0.4.10: login() persists the token then fetches /user/me so the role
      // comes from the server (not the login response, which could diverge).
      await login(res.data.token);
      message.success(t('loginSuccess'));
      // Both roles land on / — RoleHome renders Dashboard (admin) or
      // redirects regular users to /account (the regular dashboard was removed).
      navigate('/');
    } catch {
      message.error(t('loginFailed'));
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <div className="rp-auth-shell">
      <Card className="rp-auth-card">
        <div style={{ textAlign: 'center', marginBottom: 28 }}>
          <div style={{ margin: '0 auto 14px', width: 44, height: 44, display: 'flex', alignItems: 'center', justifyContent: 'center' }}>
            <svg aria-hidden="true" width="44" height="44" viewBox="0 0 64 64" fill="none" style={{ filter: 'drop-shadow(0 6px 14px rgba(79, 70, 229, 0.22))' }}>
              <defs>
                <linearGradient id="rp-login-logo" x1="8" y1="5" x2="57" y2="61" gradientUnits="userSpaceOnUse">
                  <stop stopColor="#818CF8" />
                  <stop offset="1" stopColor="#4F46E5" />
                </linearGradient>
              </defs>
              <rect x="3" y="3" width="58" height="58" rx="16" fill="url(#rp-login-logo)" />
              <path d="M15 23h27m0 0-7-7m7 7-7 7M49 41H22m0 0 7 7m-7-7 7-7" stroke="#FFFFFF" strokeWidth="6" strokeLinecap="round" strokeLinejoin="round" />
            </svg>
          </div>
          <Title level={3} style={{ margin: '0 0 4px', fontWeight: 600, letterSpacing: -0.3 }}>{site.site_name || t('brand')}</Title>
          <Text type="secondary" style={{ fontSize: 13 }}>{site.subtitle || t('subtitle')}</Text>
        </div>

        {/* v0.3.6 / v0.4.22: first-login security reminder. Only shown when
            the admin account still has must_change_password set (driven by
            the /auth/status response). */}
        {showPwdWarning && (
          <Alert
            icon={<InfoCircleOutlined />}
            type="warning"
            showIcon
            style={{ marginBottom: 16, fontSize: 12 }}
            title={t('changeDefaultPasswordWarning')}
          />
        )}

        <Form form={form} onFinish={onFinish} size="large">
          <Form.Item name="username" rules={[{ required: true, message: t('usernameRequired') }]}>
            <Input
              prefix={<UserOutlined style={{ color: 'var(--rp-text-tertiary)' }} />}
              placeholder={t('username')}
              aria-label={t('username')}
              autoComplete="username"
              spellCheck={false}
            />
          </Form.Item>
          <Form.Item name="password" rules={[{ required: true, message: t('passwordRequired') }]}>
            <Input.Password
              prefix={<LockOutlined style={{ color: 'var(--rp-text-tertiary)' }} />}
              placeholder={t('password')}
              aria-label={t('password')}
              autoComplete="current-password"
            />
          </Form.Item>
          {(totpEnabled || needTotp) && (
            <Form.Item
              name="totp_code"
              rules={needTotp ? [{ required: true, message: t('totpRequired') }] : []}
            >
              <Input
                prefix={<LockOutlined style={{ color: 'var(--rp-text-tertiary)' }} />}
                placeholder={t('totpCode')}
                aria-label={t('totpCode')}
                autoComplete="one-time-code"
                inputMode="numeric"
                maxLength={6}
              />
            </Form.Item>
          )}
          <Form.Item style={{ marginBottom: 12 }}>
            <Button type="primary" htmlType="submit" block loading={submitting}>{t('login')}</Button>
          </Form.Item>
        </Form>
        <div style={{ marginTop: 16, textAlign: 'center' }}>
          <a
            href="https://github.com/BBLB-Byte/relay-panel"
            target="_blank"
            rel="noopener noreferrer"
            style={{ fontSize: 12, color: 'var(--rp-text-tertiary)' }}
          >
            {t('sourceCode')}
          </a>
        </div>
      </Card>
    </div>
  );
}
