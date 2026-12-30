 
import { Drawer, Descriptions, Tag, Button, Popconfirm, message, Typography, Modal, InputNumber, Space } from 'antd';
import { DeleteOutlined } from '@ant-design/icons';
import { useState } from 'react';
import { formatPercent, formatBytes, formatBps, formatUptime } from '../../utils/format';
import { useI18n } from '../../i18n/context';
import { CountryFlag } from './CountryFlag';
import type { ApiEnvelope, NodeDisplayRow } from '../../api/types';
import api from '../../api/client';
import { cpuSummary, memSummary, wsDownTag, systemConnectionsText } from './shared';
import { DiskList, hasDiskList } from './NodeResourceBar';

interface Props {
  row: NodeDisplayRow | null;
  open: boolean;
  onClose: () => void;
  isAdmin: boolean;
  panelProtocol: number;
  onDeleted?: () => void;
  /** v1.5.1: called after the node name (label) was saved, to refresh rows. */
  onChanged?: () => void;
}

/** Full-metric detail drawer for one node. Admin sees extra fields (node_id,
 *  config protocol, interface, disk mount, process uptime, listener errors, a
 *  delete-status action). Regular users see only safe metrics — no node_id,
 *  no token, no config protocol, no listener errors, no management actions. */
export function NodeDetailDrawer({ row, open, onClose, isAdmin, panelProtocol, onDeleted, onChanged }: Props) {
  const { t } = useI18n();
  const labels = { d: t('uptimeDay'), h: t('uptimeHour'), m: t('uptimeMinute'), s: t('uptimeSecond') };
  // v1.6.1: cumulative traffic correction dialog (admin only).
  const GB = 1024 ** 3;
  const [offsetOpen, setOffsetOpen] = useState(false);
  const [offsetSaving, setOffsetSaving] = useState(false);
  const [totalUpGb, setTotalUpGb] = useState<number>(0);
  const [totalDownGb, setTotalDownGb] = useState<number>(0);

  /** v1.5.1: save the node's display name (the admin-given label). The random
   *  node_id stays the immutable internal key — renaming it would orphan the
   *  node's status / latency history / traffic policy. */
  const saveLabel = async (next: string) => {
    if (!row || !row.node_id) return;
    if (next.trim() === (row.label ?? '')) return;
    try {
      const res = await api.put<unknown, ApiEnvelope<string | null>>(
        `/nodes/${row.group_id}/label/${encodeURIComponent(row.node_id)}`,
        { label: next },
      );
      if (res.code !== 0) {
        message.error(res.message || t('nodeLabelSaveFailed'));
        return;
      }
      message.success(t('nodeLabelSaved'));
      onChanged?.();
    } catch {
      message.error(t('nodeLabelSaveFailed'));
    }
  };

  const handleDelete = async () => {
    if (!row) return;
    const gid = row.group_id;
    const nid = row.node_id;
    const url = nid
      ? `/nodes/${gid}?node_id=${encodeURIComponent(nid)}`
      : `/nodes/${gid}`;
    try {
      const res = await api.delete<unknown, ApiEnvelope<null>>(url);
      if (res.code !== 0) { message.error(res.message); return; }
      message.success(t('nodeStatusDeleted'));
      onDeleted?.();
      onClose();
    } catch {
      message.error(t('nodeStatusDeleteFailed'));
    }
  };

  const openOffset = () => {
    if (!row) return;
    setTotalUpGb(Number(((row.boot_upload_bytes ?? 0) / GB).toFixed(4)));
    setTotalDownGb(Number(((row.boot_download_bytes ?? 0) / GB).toFixed(4)));
    setOffsetOpen(true);
  };

  const saveOffset = async () => {
    if (!row || !row.node_id) return;
    setOffsetSaving(true);
    try {
      const res = await api.put<unknown, ApiEnvelope<unknown>>(
        `/nodes/${row.group_id}/traffic-offset/${encodeURIComponent(row.node_id)}`,
        {
          upload_total_bytes: Math.max(0, Math.round((totalUpGb ?? 0) * GB)),
          download_total_bytes: Math.max(0, Math.round((totalDownGb ?? 0) * GB)),
        },
      );
      if (res.code !== 0) {
        message.error(res.message || t('trafficOffsetSaveFailed'));
        return;
      }
      message.success(t('trafficOffsetSaved'));
      setOffsetOpen(false);
      onChanged?.();
    } catch {
      message.error(t('trafficOffsetSaveFailed'));
    } finally {
      setOffsetSaving(false);
    }
  };

  const v4 = row?.public_ipv4 ?? row?.public_ip;
  const v6 = row?.public_ipv6;

  return (
    <Drawer title={row?.group_name || t('resourceDetails')} open={open} onClose={onClose} size={440}>
      {row && (
        <Descriptions column={1} size="small" bordered>
          <Descriptions.Item label={t('nodeLabel')}>
            {isAdmin && row.node_id ? (
              <Typography.Text
                editable={{
                  text: row.label ?? '',
                  maxLength: 40,
                  tooltip: t('nodeLabelEdit'),
                  triggerType: ['icon'],
                  onChange: (next: string) => {
                    void saveLabel(next);
                  },
                }}
              >
                {row.label || t('nodeLabelAdd')}
              </Typography.Text>
            ) : (
              row.label || '-'
            )}
          </Descriptions.Item>
          <Descriptions.Item label={t('status')}>
            {row.online ? <><Tag color="green">{t('online')}</Tag>{wsDownTag(row, t)}</> : <Tag>{t('offline')}</Tag>}
          </Descriptions.Item>

          {/* Dual-stack network — flag pill + IP, no country name. Unknown
           *  regions render "--" inside the pill (see CountryFlag). */}
          {v4 && (
            <Descriptions.Item label="IPv4">
              <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
                <CountryFlag code={row.ipv4_country_code} />
                <span className="rp-mono">{v4}</span>
              </span>
            </Descriptions.Item>
          )}
          {v6 && (
            <Descriptions.Item label="IPv6">
              <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
                <CountryFlag code={row.ipv6_country_code} />
                <span className="rp-mono">{v6}</span>
              </span>
            </Descriptions.Item>
          )}

          <Descriptions.Item label={t('nodeVersion')}>{row.node_version || '-'}</Descriptions.Item>
          <Descriptions.Item label={t('connections')}>{row.connections || 0}</Descriptions.Item>
          {isAdmin && systemConnectionsText(row) && (
            <Descriptions.Item label={t('systemConnections')}>{systemConnectionsText(row)}</Descriptions.Item>
          )}
          <Descriptions.Item label="CPU">{formatPercent(row.cpu)}</Descriptions.Item>
          {/* v1.2.13: model + core count come from node-v1.2.7+ via the admin
           *  /nodes row; the user view has neither, so it gets no empty row. */}
          {(isAdmin || row.cpu_model || row.cpu_cores) && (
            <Descriptions.Item label={t('cpuModel')}>{cpuSummary(row, t('cpuCores')) ?? '-'}</Descriptions.Item>
          )}
          <Descriptions.Item label={t('mem')}>
            {formatPercent(row.mem)}{memSummary(row) && ` (${memSummary(row)})`}
          </Descriptions.Item>
          <Descriptions.Item label={t('disk')}>
            {hasDiskList(row.disks) ? (
              <DiskList disks={row.disks} />
            ) : row.disk_usage_percent == null && row.disk_used == null
              ? '-'
              : `${formatPercent(row.disk_usage_percent)} (${formatBytes(row.disk_used)}/${formatBytes(row.disk_total)})`}
          </Descriptions.Item>
          <Descriptions.Item label={`${t('uploadRate')}/${t('downloadRate')}`}>
            {formatBps(row.upload_bps)} / {formatBps(row.download_bps)}
          </Descriptions.Item>
          <Descriptions.Item label={`${t('totalUpload')}/${t('totalDownload')}`}>
            <Space size={8} wrap>
              <span>{formatBytes(row.boot_upload_bytes)} / {formatBytes(row.boot_download_bytes)}</span>
              {isAdmin && row.node_id && (
                <Button size="small" type="link" style={{ padding: 0 }} onClick={openOffset}>
                  {t('trafficOffsetEdit')}
                </Button>
              )}
            </Space>
          </Descriptions.Item>
          <Descriptions.Item label={t('systemUptime')}>{formatUptime(row.uptime, labels)}</Descriptions.Item>
          <Descriptions.Item label={t('lastSeen')}>{row.last_seen || '-'}</Descriptions.Item>

          {/* Admin-only fields */}
          {isAdmin && (
            <>
              <Descriptions.Item label={t('nodeIdLabel')}>
                <span className="rp-mono">{row.node_id || '-'}</span>
              </Descriptions.Item>
              <Descriptions.Item label={t('configProtocolVersion')}>
                {(() => {
                  const v = row.config_protocol_version;
                  if (v == null) return '-';
                  if (panelProtocol > 0 && v !== panelProtocol) return <Tag color="red">v{v}</Tag>;
                  return <Tag color="green">v{v}</Tag>;
                })()}
              </Descriptions.Item>
              <Descriptions.Item label={t('networkInterface')}>{row.network_interface || '-'}</Descriptions.Item>
              <Descriptions.Item label={t('diskMount')}>{row.disk_mount || '-'}</Descriptions.Item>
              {row.process_uptime != null && (
                <Descriptions.Item label={t('processUptime')}>{formatUptime(row.process_uptime, labels)}</Descriptions.Item>
              )}
              <Descriptions.Item label={t('listeners')}>
                {(() => {
                  const errs = row.listener_errors;
                  if (!errs || errs.length === 0) return <Tag color="green">{t('ok')}</Tag>;
                  return <Tag color="red">{errs.length} {t('failed')}</Tag>;
                })()}
              </Descriptions.Item>
            </>
          )}
        </Descriptions>

      )}
      {isAdmin && row && (
        <div style={{ marginTop: 16 }}>
          <Popconfirm title={t('nodeStatusDeleteConfirm')} onConfirm={handleDelete}>
            <Button danger icon={<DeleteOutlined />}>{t('nodeStatusDelete')}</Button>
          </Popconfirm>
        </div>
      )}
      <Modal
        title={t('trafficOffsetTitle')}
        open={offsetOpen}
        onCancel={() => setOffsetOpen(false)}
        onOk={() => void saveOffset()}
        confirmLoading={offsetSaving}
        okText={t('save')}
        cancelText={t('cancel')}
        destroyOnClose
      >
        <div style={{ marginBottom: 12, color: 'var(--rp-text-tertiary)', fontSize: 12 }}>{t('trafficOffsetHint')}</div>
        <Space direction="vertical" size={12} style={{ width: '100%' }}>
          <div>
            <div>{t('trafficOffsetUpload')}</div>
            <InputNumber min={0} step={1} precision={4} style={{ width: '100%' }} addonAfter="GB" value={totalUpGb} onChange={(v) => setTotalUpGb(Number(v ?? 0))} />
          </div>
          <div>
            <div>{t('trafficOffsetDownload')}</div>
            <InputNumber min={0} step={1} precision={4} style={{ width: '100%' }} addonAfter="GB" value={totalDownGb} onChange={(v) => setTotalDownGb(Number(v ?? 0))} />
          </div>
        </Space>
      </Modal>
    </Drawer>
  );
}
