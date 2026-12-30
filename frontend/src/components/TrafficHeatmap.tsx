import { Button, Card, Empty, message, Spin, Typography } from 'antd';
import { ReloadOutlined } from '@ant-design/icons';
import { useCallback, useEffect, useMemo, useState } from 'react';
import api from '../api/client';
import type { ApiEnvelope, TrafficHistoryResponse } from '../api/types';
import { useI18n } from '../i18n/context';
import { formatBytes } from '../utils/format';

const { Text } = Typography;
const HOURS = Array.from({ length: 24 }, (_, i) => i);

function localDateKey(d: Date): string {
  const y = d.getFullYear();
  const m = String(d.getMonth() + 1).padStart(2, '0');
  const day = String(d.getDate()).padStart(2, '0');
  return `${y}-${m}-${day}`;
}

function parseUtcBucket(raw: string): Date | null {
  const d = new Date(`${raw.replace(' ', 'T')}Z`);
  return Number.isNaN(d.getTime()) ? null : d;
}

function heatColor(value: number, max: number): string {
  if (value <= 0 || max <= 0) return '#f4f4f5';
  const t = Math.max(0, Math.min(1, value / max));
  // Light indigo → deep indigo, readable with both dark and light text.
  const lightness = 95 - Math.round(t * 52);
  return `hsl(243 75% ${lightness}%)`;
}

function cellTextColor(value: number, max: number): string {
  if (value <= 0 || max <= 0) return 'var(--rp-text-tertiary)';
  return value / max > 0.48 ? '#fff' : '#312e81';
}

/** 7-day × 24-hour traffic heatmap. Buckets are stored as UTC and folded into
 *  the viewer's local day/hour so the grid matches the traffic chart. */
export default function TrafficHeatmap() {
  const { t } = useI18n();
  const [resp, setResp] = useState<TrafficHistoryResponse | null>(null);
  const [loading, setLoading] = useState(true);

  const load = useCallback(async () => {
    setLoading(true);
    try {
      const res = await api.get<unknown, ApiEnvelope<TrafficHistoryResponse>>('/stats/traffic?range=7d');
      if (res.code !== 0 || !res.data) {
        message.error(res.message || t('trafficHeatmapLoadFailed'));
        return;
      }
      setResp(res.data);
    } catch {
      message.error(t('trafficHeatmapLoadFailed'));
    } finally {
      setLoading(false);
    }
  }, [t]);

  useEffect(() => { void load(); }, [load]);

  const { days, cells, max } = useMemo(() => {
    const now = new Date();
    const dayList = Array.from({ length: 7 }, (_, i) => {
      const d = new Date(now.getFullYear(), now.getMonth(), now.getDate() - (6 - i));
      return { key: localDateKey(d), label: `${String(d.getMonth() + 1).padStart(2, '0')}-${String(d.getDate()).padStart(2, '0')}` };
    });
    const known = new Set(dayList.map((d) => d.key));
    const values = new Map<string, number>();
    let high = 0;
    for (const bucket of resp?.buckets ?? []) {
      const d = parseUtcBucket(bucket.bucket);
      if (!d) continue;
      const key = localDateKey(d);
      if (!known.has(key)) continue;
      const cellKey = `${key}:${d.getHours()}`;
      const bytes = Math.max(0, bucket.real_upload + bucket.real_download);
      const next = (values.get(cellKey) ?? 0) + bytes;
      values.set(cellKey, next);
      if (next > high) high = next;
    }
    return { days: dayList, cells: values, max: high };
  }, [resp]);

  const hasData = max > 0;

  return (
    <Card
      title={t('trafficHeatmapTitle')}
      style={{ marginTop: 16 }}
      extra={<Button size="small" icon={<ReloadOutlined />} loading={loading} onClick={() => void load()}>{t('refresh')}</Button>}
    >
      <Text type="secondary" style={{ display: 'block', marginBottom: 12, fontSize: 12 }}>
        {t('trafficHeatmapHint')}
      </Text>
      <Spin spinning={loading}>
        {!loading && !hasData ? (
          <Empty image={Empty.PRESENTED_IMAGE_SIMPLE} description={t('trafficHeatmapEmpty')} />
        ) : (
          <div style={{ overflowX: 'auto', paddingBottom: 4 }}>
            <div style={{ minWidth: 760, display: 'grid', gridTemplateColumns: '52px repeat(24, minmax(22px, 1fr))', gap: 3, alignItems: 'center' }}>
              <span />
              {HOURS.map((h) => (
                <Text key={h} type="secondary" style={{ fontSize: 10, textAlign: 'center' }}>{String(h).padStart(2, '0')}</Text>
              ))}
              {days.map((day) => (
                <div key={day.key} style={{ display: 'contents' }}>
                  <Text type="secondary" style={{ fontSize: 11, paddingRight: 4 }}>{day.label}</Text>
                  {HOURS.map((hour) => {
                    const value = cells.get(`${day.key}:${hour}`) ?? 0;
                    const title = `${day.key} ${String(hour).padStart(2, '0')}:00 · ${formatBytes(value)}`;
                    return (
                      <div
                        key={`${day.key}:${hour}`}
                        title={title}
                        aria-label={title}
                        style={{
                          height: 26,
                          borderRadius: 4,
                          background: heatColor(value, max),
                          color: cellTextColor(value, max),
                          display: 'flex',
                          alignItems: 'center',
                          justifyContent: 'center',
                          fontSize: 9,
                          fontFamily: 'var(--rp-font-mono)',
                          userSelect: 'none',
                        }}
                      >
                        {value > 0 ? formatBytes(value).replace(' ', '') : ''}
                      </div>
                    );
                  })}
                </div>
              ))}
            </div>
            <div style={{ display: 'flex', alignItems: 'center', gap: 8, marginTop: 12 }}>
              <Text type="secondary" style={{ fontSize: 11 }}>0</Text>
              <div style={{ width: 120, height: 10, borderRadius: 5, background: 'linear-gradient(90deg, #f4f4f5, hsl(243 75% 43%))' }} />
              <Text type="secondary" style={{ fontSize: 11 }}>{formatBytes(max)}</Text>
              <Text style={{ marginLeft: 'auto', fontSize: 11 }}>{t('trafficHeatmapLegend')}</Text>
            </div>
          </div>
        )}
      </Spin>
    </Card>
  );
}