import { useEffect, useState } from 'react';
import { Button, Empty, message, Modal, Tag, Typography } from 'antd';
import { HolderOutlined } from '@ant-design/icons';
import {
  DndContext,
  KeyboardSensor,
  PointerSensor,
  closestCenter,
  useSensor,
  useSensors,
  type DragEndEvent,
} from '@dnd-kit/core';
import {
  SortableContext,
  arrayMove,
  sortableKeyboardCoordinates,
  useSortable,
  verticalListSortingStrategy,
} from '@dnd-kit/sortable';
import { CSS } from '@dnd-kit/utilities';
import api from '../api/client';
import type { ApiEnvelope, ForwardRule } from '../api/types';
import { useI18n } from '../i18n/context';

const { Text } = Typography;

function SortableRule({ rule }: { rule: ForwardRule }) {
  const { t } = useI18n();
  const {
    attributes,
    listeners,
    setNodeRef,
    setActivatorNodeRef,
    transform,
    transition,
    isDragging,
  } = useSortable({ id: rule.id });

  return (
    <div
      ref={setNodeRef}
      style={{
        transform: CSS.Transform.toString(transform),
        transition,
        display: 'flex',
        alignItems: 'center',
        gap: 10,
        padding: '10px 12px',
        marginBottom: 8,
        border: '1px solid var(--rp-border)',
        borderRadius: 8,
        background: isDragging ? '#eef2ff' : '#fff',
        boxShadow: isDragging ? '0 4px 14px rgba(15, 23, 42, 0.12)' : undefined,
        opacity: isDragging ? 0.9 : 1,
        position: 'relative',
        zIndex: isDragging ? 2 : 1,
      }}
    >
      <span
        ref={setActivatorNodeRef}
        {...attributes}
        {...listeners}
        aria-label={t('dragToReorderRule')}
        title={t('dragToReorderRule')}
        style={{
          cursor: 'grab',
          touchAction: 'none',
          color: 'var(--rp-text-tertiary)',
          display: 'inline-flex',
          padding: 4,
          flexShrink: 0,
        }}
      >
        <HolderOutlined />
      </span>
      <div style={{ minWidth: 0, flex: 1 }}>
        <SpaceLine>
          <Text strong ellipsis>{rule.name}</Text>
          <Text type="secondary" className="rp-mono">#{rule.id}</Text>
          {rule.paused && <Tag color="red">{t('paused')}</Tag>}
        </SpaceLine>
        <SpaceLine>
          <Text type="secondary" style={{ fontSize: 12 }}>{rule.protocol} :{rule.listen_port}</Text>
          {rule.category?.trim() && <Tag style={{ marginInlineEnd: 0 }}>{rule.category.trim()}</Tag>}
        </SpaceLine>
      </div>
    </div>
  );
}

function SpaceLine({ children }: { children: React.ReactNode }) {
  return <div style={{ display: 'flex', alignItems: 'center', gap: 8, minWidth: 0, flexWrap: 'wrap' }}>{children}</div>;
}

interface Props {
  open: boolean;
  rules: ForwardRule[];
  onCancel: () => void;
  onSaved: (rules: ForwardRule[]) => void;
}

/** Drag-and-drop rule ordering. Kept in a focused modal so the main table's
 *  filtering, selection and pagination stay untouched. */
export function RuleSortModal({ open, rules, onCancel, onSaved }: Props) {
  const { t } = useI18n();
  const [items, setItems] = useState<ForwardRule[]>(rules);
  const [saving, setSaving] = useState(false);
  const sensors = useSensors(
    useSensor(PointerSensor, { activationConstraint: { distance: 6 } }),
    useSensor(KeyboardSensor, { coordinateGetter: sortableKeyboardCoordinates }),
  );

  useEffect(() => {
    if (open) setItems(rules);
  }, [open, rules]);

  const onDragEnd = (event: DragEndEvent) => {
    const { active, over } = event;
    if (!over || active.id === over.id) return;
    setItems((prev) => {
      const oldIndex = prev.findIndex((r) => r.id === active.id);
      const newIndex = prev.findIndex((r) => r.id === over.id);
      if (oldIndex < 0 || newIndex < 0) return prev;
      return arrayMove(prev, oldIndex, newIndex);
    });
  };

  const save = async () => {
    setSaving(true);
    try {
      const res = await api.put<unknown, ApiEnvelope<null>>('/rules/order', {
        ids: items.map((r) => r.id),
      });
      if (res.code !== 0) {
        message.error(res.message || t('reorderRulesFailed'));
        return;
      }
      message.success(t('reorderRulesSaved'));
      onSaved(items);
    } catch {
      message.error(t('reorderRulesFailed'));
    } finally {
      setSaving(false);
    }
  };

  return (
    <Modal
      title={t('reorderRulesTitle')}
      open={open}
      onCancel={onCancel}
      width={620}
      footer={[
        <Button key="cancel" onClick={onCancel}>{t('cancel')}</Button>,
        <Button key="save" type="primary" loading={saving} disabled={items.length < 1} onClick={() => void save()}>
          {t('save')}
        </Button>,
      ]}
    >
      <Text type="secondary" style={{ display: 'block', marginBottom: 12 }}>
        {t('reorderRulesHint')}
      </Text>
      {items.length === 0 ? (
        <Empty image={Empty.PRESENTED_IMAGE_SIMPLE} description={t('noRulesToSort')} />
      ) : (
        <DndContext sensors={sensors} collisionDetection={closestCenter} onDragEnd={onDragEnd}>
          <SortableContext items={items.map((r) => r.id)} strategy={verticalListSortingStrategy}>
            <div style={{ maxHeight: '55vh', overflow: 'auto', paddingRight: 4 }}>
              {items.map((rule) => <SortableRule key={rule.id} rule={rule} />)}
            </div>
          </SortableContext>
        </DndContext>
      )}
    </Modal>
  );
}