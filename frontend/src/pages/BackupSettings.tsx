import { Alert, Button, Card, Descriptions, message, Modal, Radio, Space, Spin, Switch, Typography } from 'antd';
import { CloudDownloadOutlined, CloudUploadOutlined, SafetyOutlined } from '@ant-design/icons';
import { useRef, useState } from 'react';
import api from '../api/client';
import type {
  ApiEnvelope,
  ConfigBackup,
  ConfigImportMode,
  ConfigImportSummary,
} from '../api/types';
import { useI18n } from '../i18n/context';

const { Text } = Typography;

export default function BackupSettings() {
  const { t } = useI18n();
  const fileRef = useRef<HTMLInputElement>(null);
  const [includeSecrets, setIncludeSecrets] = useState(false);
  const [mode, setMode] = useState<ConfigImportMode>('merge');
  const [exporting, setExporting] = useState(false);
  const [importing, setImporting] = useState(false);
  const [summary, setSummary] = useState<ConfigImportSummary | null>(null);
  const [pendingBackup, setPendingBackup] = useState<ConfigBackup | null>(null);
  const [pendingName, setPendingName] = useState('');

  const downloadExport = async () => {
    setExporting(true);
    try {
      const res = await api.get<unknown, ApiEnvelope<ConfigBackup>>('/admin/config/export', {
        params: { include_secrets: includeSecrets },
      });
      if (res.code !== 0 || !res.data) {
        message.error(res.message || t('backupExportFailed'));
        return;
      }
      const stamp = new Date().toISOString().replace(/[:.]/g, '-');
      const blob = new Blob([JSON.stringify(res.data, null, 2)], { type: 'application/json' });
      const url = URL.createObjectURL(blob);
      const a = document.createElement('a');
      a.href = url;
      a.download = `relay-panel-config-${stamp}.json`;
      document.body.appendChild(a);
      a.click();
      a.remove();
      URL.revokeObjectURL(url);
      message.success(t('backupExportSuccess'));
    } catch {
      message.error(t('backupExportFailed'));
    } finally {
      setExporting(false);
    }
  };

  const onFileSelected = async (file: File | undefined) => {
    if (!file) return;
    try {
      const text = await file.text();
      const parsed: unknown = JSON.parse(text);
      if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
        throw new Error('invalid backup');
      }
      setPendingBackup(parsed as ConfigBackup);
      setPendingName(file.name);
      message.success(t('backupFileLoaded').replace('{name}', file.name));
    } catch {
      setPendingBackup(null);
      setPendingName('');
      message.error(t('backupFileInvalid'));
    } finally {
      if (fileRef.current) fileRef.current.value = '';
    }
  };

  const importBackup = () => {
    if (!pendingBackup) {
      message.warning(t('backupSelectFileFirst'));
      return;
    }
    const isReplace = mode === 'replace';
    Modal.confirm({
      title: isReplace ? t('backupReplaceConfirmTitle') : t('backupMergeConfirmTitle'),
      content: isReplace ? t('backupReplaceConfirmDesc') : t('backupMergeConfirmDesc'),
      okText: t('backupRestore'),
      cancelText: t('cancel'),
      okButtonProps: { danger: isReplace },
      onOk: async () => {
        setImporting(true);
        try {
          const res = await api.post<unknown, ApiEnvelope<ConfigImportSummary>>('/admin/config/import', {
            mode,
            confirm: isReplace,
            backup: pendingBackup,
          });
          if (res.code !== 0 || !res.data) {
            message.error(res.message || t('backupImportFailed'));
            return;
          }
          setSummary(res.data);
          setPendingBackup(null);
          setPendingName('');
          message.success(t('backupImportSuccess'));
        } catch {
          message.error(t('backupImportFailed'));
        } finally {
          setImporting(false);
        }
      },
    });
  };

  return (
    <Space direction="vertical" size={16} style={{ width: '100%' }}>
      <Card title={<Space><CloudDownloadOutlined />{t('backupSettings')}</Space>}>
        <Alert
          type="info"
          showIcon
          message={t('backupScope')}
          description={t('backupScopeDesc')}
          style={{ marginBottom: 16 }}
        />
        <Space direction="vertical" size={14} style={{ width: '100%' }}>
          <Space align="center" wrap>
            <Switch checked={includeSecrets} onChange={setIncludeSecrets} />
            <Text strong>{t('backupIncludeSecrets')}</Text>
          </Space>
          <Text type="secondary">{t('backupSecretsHint')}</Text>
          {includeSecrets && (
            <Alert
              type="warning"
              showIcon
              message={t('backupSecretsWarning')}
            />
          )}
          <div>
            <Button
              type="primary"
              icon={<CloudDownloadOutlined />}
              loading={exporting}
              onClick={() => void downloadExport()}
            >
              {t('backupExport')}
            </Button>
          </div>
        </Space>
      </Card>

      <Card title={<Space><CloudUploadOutlined />{t('backupRestore')}</Space>}>
        <Space direction="vertical" size={14} style={{ width: '100%' }}>
          <Text>{t('backupRestoreHint')}</Text>
          <Space direction="vertical">
            <Radio.Group value={mode} onChange={(e) => setMode(e.target.value as ConfigImportMode)}>
              <Space direction="vertical">
                <Radio value="merge">{t('backupModeMerge')}</Radio>
                <Radio value="replace">{t('backupModeReplace')}</Radio>
              </Space>
            </Radio.Group>
            <Text type="secondary" style={{ fontSize: 12 }}>{t('backupModeReplaceHint')}</Text>
          </Space>

          <input
            ref={fileRef}
            type="file"
            accept="application/json,.json"
            style={{ display: 'none' }}
            onChange={(e) => void onFileSelected(e.target.files?.[0])}
          />
          <Space wrap>
            <Button onClick={() => fileRef.current?.click()}>{t('backupChooseFile')}</Button>
            {pendingName && <Text code>{pendingName}</Text>}
            <Button
              type="primary"
              danger={mode === 'replace'}
              icon={<CloudUploadOutlined />}
              loading={importing}
              disabled={!pendingBackup}
              onClick={importBackup}
            >
              {t('backupRestore')}
            </Button>
          </Space>
          <Text type="secondary" style={{ fontSize: 12 }}>{t('backupSafetySnapshot')}</Text>
        </Space>
      </Card>

      {summary && (
        <Card title={<Space><SafetyOutlined />{t('backupResult')}</Space>}>
          <Descriptions bordered size="small" column={2}>
            <Descriptions.Item label={t('backupResultMode')}>
              {summary.mode === 'replace' ? t('backupModeReplace') : t('backupModeMerge')}
            </Descriptions.Item>
            <Descriptions.Item label={t('backupResultSettings')}>
              {summary.settings_restored ? t('backupRestoredYes') : t('backupRestoredNo')}
            </Descriptions.Item>
            <Descriptions.Item label={t('backupResultGroups')}>
              {summary.groups_created} / {summary.groups_updated}
            </Descriptions.Item>
            <Descriptions.Item label={t('backupResultProfiles')}>
              {summary.profiles_created} / {summary.profiles_updated}
            </Descriptions.Item>
            <Descriptions.Item label={t('backupResultRules')}>
              {summary.rules_created} / {summary.rules_updated}
            </Descriptions.Item>
            <Descriptions.Item label={t('backupResultLatency')}>
              {summary.latency_groups_restored}
            </Descriptions.Item>
          </Descriptions>
        </Card>
      )}

      {importing && <div style={{ textAlign: 'center' }}><Spin /></div>}
    </Space>
  );
}