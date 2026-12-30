import { useState } from 'react';
import type { ReactNode } from 'react';
import { Button, message, Modal, Popconfirm, Space, Tag } from 'antd';
import { PauseCircleOutlined, PlayCircleOutlined, ReloadOutlined } from '@ant-design/icons';
import api from '../../api/client';
import type { ApiEnvelope, NodeDisplayRow } from '../../api/types';
import type { Tfn } from './types';

type Action = 'pause' | 'resume' | 'restart';

interface BatchResult {
  group_id: number;
  node_id: string;
  ok: boolean;
}

interface BatchResponse {
  results: BatchResult[];
  succeeded: number;
  failed: number;
}

interface Props {
  /** 可操作的节点（仅在线且带 node_id 的） */
  nodes: NodeDisplayRow[];
  t: Tfn;
  onDone?: () => void;
}

/** v1.6.1: 批量暂停 / 恢复 / 重启在线节点（通过 WS 下发 node_control）。 */
export function BatchNodeControl({ nodes, t, onDone }: Props) {
  const [busy, setBusy] = useState<Action | null>(null);
  const [result, setResult] = useState<{ action: Action; data: BatchResponse; targets: NodeDisplayRow[] } | null>(null);

  if (nodes.length === 0) return null;

  const run = async (action: Action, targets: NodeDisplayRow[]) => {
    const list = targets.filter((n) => n.node_id);
    if (list.length === 0) return;
    setBusy(action);
    try {
      const res = await api.post<unknown, ApiEnvelope<BatchResponse>>('/admin/nodes/batch-control', {
        action,
        targets: list.map((n) => ({ group_id: n.group_id, node_id: n.node_id })),
      });
      if (res.code !== 0 || !res.data) {
        message.error(res.message || t('batchNodeControlFailed'));
        return;
      }
      setResult({ action, data: res.data, targets: list });
      if (res.data.failed === 0) {
        message.success(t('batchNodeControlDone').replace('{n}', String(res.data.succeeded)));
      }
      onDone?.();
    } catch {
      message.error(t('batchNodeControlFailed'));
    } finally {
      setBusy(null);
    }
  };

  const failed = result
    ? result.targets.filter((n) =>
        result.data.results.some((r) => r.group_id === n.group_id && r.node_id === n.node_id && !r.ok),
      )
    : [];

  const btn = (action: Action, label: string, icon: ReactNode, confirm: string) => (
    <Popconfirm title={confirm} onConfirm={() => void run(action, nodes)} disabled={busy !== null}>
      <Button size="small" icon={icon} loading={busy === action} disabled={busy !== null}>
        {label}
      </Button>
    </Popconfirm>
  );

  return (
    <>
      <Space size={6} data-testid="batch-node-control">
        {btn('pause', t('batchNodePause'), <PauseCircleOutlined />, t('batchNodePauseConfirm'))}
        {btn('resume', t('batchNodeResume'), <PlayCircleOutlined />, t('batchNodeResumeConfirm'))}
        {btn('restart', t('batchNodeRestart'), <ReloadOutlined />, t('batchNodeRestartConfirm'))}
      </Space>
      <Modal
        title={t('batchNodeResultTitle')}
        open={result !== null}
        onCancel={() => setResult(null)}
        footer={
          <Space>
            {failed.length > 0 && result && (
              <Button
                onClick={() => void run(result.action, failed)}
                loading={busy !== null}
              >
                {t('batchNodeRetryFailed')}
              </Button>
            )}
            <Button type="primary" onClick={() => setResult(null)}>{t('ok')}</Button>
          </Space>
        }
      >
        {result && (
          <Space direction="vertical" size={8} style={{ width: '100%' }}>
            <div>
              {t('batchNodeResultOk')
                .replace('{ok}', String(result.data.succeeded))
                .replace('{fail}', String(result.data.failed))}
            </div>
            {failed.length > 0 && (
              <Space wrap size={[6, 6]}>
                {failed.map((n) => (
                  <Tag key={`${n.group_id}:${n.node_id}`} color="red">
                    {n.label || n.group_name || n.node_id}
                  </Tag>
                ))}
              </Space>
            )}
          </Space>
        )}
      </Modal>
    </>
  );
}
