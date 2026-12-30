/**
 * Node topology layout.
 *
 * Turns the panel's three list endpoints (device groups, node status rows and
 * forwarding rules) into a deterministic three-column diagram:
 *
 *   入口分组（含节点） → 转发规则 → 出口分组（含节点）
 *
 * Pure data → geometry; the page only draws what this returns. Geometry is in
 * CSS pixels with the origin at the top-left of the canvas.
 */
import type { DeviceGroup, ForwardRule, NodeStatus } from '../api/types';

export const TOPOLOGY_GEOMETRY = {
  groupWidth: 250,
  ruleWidth: 270,
  ruleHeight: 66,
  ruleGap: 12,
  groupGap: 20,
  leftX: 0,
  ruleX: 330,
  rightX: 670,
  topPad: 34,
  bottomPad: 16,
  nodeRowHeight: 24,
  groupHeaderHeight: 42,
  groupPadBottom: 10,
} as const;

export interface TopologyNodeChip {
  key: string;
  label: string;
  online: boolean;
  ip: string | null;
  connections: number | null;
}

export interface TopologyGroupBox {
  id: number;
  name: string;
  kind: string;
  online: number;
  total: number;
  nodes: TopologyNodeChip[];
  x: number;
  y: number;
  w: number;
  h: number;
}

export interface TopologyRuleBox {
  id: number;
  name: string;
  paused: boolean;
  protocol: string;
  listenPort: number;
  target: string;
  groupIn: number;
  groupOut: number | null;
  x: number;
  y: number;
  w: number;
  h: number;
}

export interface TopologyEdge {
  key: string;
  kind: 'in' | 'out';
  path: string;
  paused: boolean;
}

export interface TopologyLayout {
  width: number;
  height: number;
  left: TopologyGroupBox[];
  rules: TopologyRuleBox[];
  right: TopologyGroupBox[];
  edges: TopologyEdge[];
  /** Groups not referenced by any rule (unused inbound/outbound, monitor). */
  unused: TopologyGroupBox[];
}

/** Display label for a rule's ingress transport. */
export function ruleProtocolLabel(
  rule: Pick<ForwardRule, 'protocol' | 'public_transport'>,
): string {
  const pub = (rule.public_transport ?? '').toLowerCase();
  if (pub === 'ws') return 'WS';
  if (pub === 'wss') return 'WSS';
  if (pub === 'tls_simple' || pub === 'tls') return 'TLS';
  return (rule.protocol || 'tcp').toUpperCase();
}

/** One-line target summary: first enabled target (+ count when several). */
export function ruleTargetLabel(
  rule: Pick<ForwardRule, 'targets' | 'target_addr' | 'target_port'>,
): string {
  const enabled = (rule.targets ?? []).filter((t) => t.enabled);
  if (enabled.length > 0) {
    const first = `${enabled[0].host}:${enabled[0].port}`;
    return enabled.length > 1 ? `${first} +${enabled.length - 1}` : first;
  }
  if (rule.target_addr) return `${rule.target_addr}:${rule.target_port}`;
  return '';
}

function shortNodeId(nodeId: string): string {
  return nodeId.length > 12 ? `${nodeId.slice(0, 12)}…` : nodeId;
}

/** Cubic bezier from one point to another, for the SVG edges. */
export function topologyCurve(x1: number, y1: number, x2: number, y2: number): string {
  const dx = Math.max(24, Math.abs(x2 - x1) * 0.45);
  return `M ${x1} ${y1} C ${x1 + dx} ${y1}, ${x2 - dx} ${y2}, ${x2} ${y2}`;
}

export function buildTopology(
  groups: DeviceGroup[],
  nodes: NodeStatus[],
  rules: ForwardRule[],
): TopologyLayout {
  const G = TOPOLOGY_GEOMETRY;
  const width = G.rightX + G.groupWidth;

  const groupById = new Map<number, DeviceGroup>();
  for (const g of groups) groupById.set(g.id, g);

  const nodesByGroup = new Map<number, NodeStatus[]>();
  for (const n of nodes) {
    const list = nodesByGroup.get(n.group_id) ?? [];
    list.push(n);
    nodesByGroup.set(n.group_id, list);
  }

  const makeNodeChips = (groupId: number): TopologyNodeChip[] =>
    (nodesByGroup.get(groupId) ?? [])
      .map((n) => {
        const nodeId = n.node_id ?? '';
        const label = n.label || (nodeId ? shortNodeId(nodeId) : '-');
        return {
          key: `${groupId}:${nodeId || 'legacy'}`,
          label,
          online: Boolean(n.online),
          ip: n.public_ipv4 || n.public_ip || null,
          connections: typeof n.connections === 'number' ? n.connections : null,
        };
      })
      .sort((a, b) => Number(b.online) - Number(a.online) || a.label.localeCompare(b.label));

  const makeGroupBox = (id: number, fallbackName: string): TopologyGroupBox => {
    const chips = makeNodeChips(id);
    const rows = Math.max(1, chips.length);
    const h = G.groupHeaderHeight + rows * G.nodeRowHeight + G.groupPadBottom;
    return {
      id,
      name: groupById.get(id)?.name || fallbackName,
      kind: groupById.get(id)?.group_type || 'other',
      online: chips.filter((c) => c.online).length,
      total: chips.length,
      nodes: chips,
      x: 0,
      y: G.topPad,
      w: G.groupWidth,
      h,
    };
  };

  // Middle column: one box per rule, in the panel's display order
  // (sort_order first; ties / legacy rows fall back to id).
  const ordered = [...rules].sort(
    (a, b) => (a.sort_order ?? 0) - (b.sort_order ?? 0) || a.id - b.id,
  );
  const ruleBoxes: TopologyRuleBox[] = ordered.map((rule, i) => ({
    id: rule.id,
    name: rule.name || `#${rule.id}`,
    paused: Boolean(rule.paused),
    protocol: ruleProtocolLabel(rule),
    listenPort: rule.listen_port,
    target: ruleTargetLabel(rule),
    groupIn: rule.device_group_in,
    groupOut: rule.device_group_out ?? null,
    x: G.ruleX,
    y: G.topPad + i * (G.ruleHeight + G.ruleGap),
    w: G.ruleWidth,
    h: G.ruleHeight,
  }));

  const leftIds: number[] = [];
  const rightIds: number[] = [];
  for (const r of ruleBoxes) {
    if (!leftIds.includes(r.groupIn)) leftIds.push(r.groupIn);
    if (r.groupOut !== null && !rightIds.includes(r.groupOut)) rightIds.push(r.groupOut);
  }

  // Center each group box on the rules it connects to, then sweep top-to-bottom
  // so boxes never overlap even when a tall node list belongs to one rule.
  const placeGroups = (
    ids: number[],
    x: number,
    groupOf: (rule: TopologyRuleBox) => number | null,
  ): TopologyGroupBox[] => {
    const boxes = ids.map((id) => makeGroupBox(id, `#${id}`));
    for (const box of boxes) {
      box.x = x;
      const centers = ruleBoxes
        .filter((r) => groupOf(r) === box.id)
        .map((r) => r.y + r.h / 2);
      if (centers.length > 0) {
        const avg = centers.reduce((a, b) => a + b, 0) / centers.length;
        box.y = Math.max(G.topPad, Math.round(avg - box.h / 2));
      }
    }
    boxes.sort((a, b) => a.y - b.y || a.id - b.id);
    let cursor = G.topPad;
    for (const box of boxes) {
      if (box.y < cursor) box.y = cursor;
      cursor = box.y + box.h + G.groupGap;
    }
    return boxes;
  };

  const left = placeGroups(leftIds, G.leftX, (r) => r.groupIn);
  const right = placeGroups(rightIds, G.rightX, (r) => r.groupOut);
  const leftById = new Map(left.map((b) => [b.id, b]));
  const rightById = new Map(right.map((b) => [b.id, b]));

  const edges: TopologyEdge[] = [];
  for (const r of ruleBoxes) {
    const gin = leftById.get(r.groupIn);
    if (gin) {
      edges.push({
        key: `in-${r.id}`,
        kind: 'in',
        paused: r.paused,
        path: topologyCurve(gin.x + gin.w, gin.y + gin.h / 2, r.x, r.y + r.h / 2),
      });
    }
    if (r.groupOut !== null) {
      const gout = rightById.get(r.groupOut);
      if (gout) {
        edges.push({
          key: `out-${r.id}`,
          kind: 'out',
          paused: r.paused,
          path: topologyCurve(r.x + r.w, r.y + r.h / 2, gout.x, gout.y + gout.h / 2),
        });
      }
    }
  }

  const used = new Set<number>([...leftIds, ...rightIds]);
  const unused = groups
    .filter((g) => !used.has(g.id))
    .map((g) => makeGroupBox(g.id, g.name));

  const bottoms = [
    ...left.map((b) => b.y + b.h),
    ...right.map((b) => b.y + b.h),
    ...ruleBoxes.map((b) => b.y + b.h),
  ];
  const height =
    (bottoms.length > 0 ? Math.max(...bottoms) : G.topPad) + G.bottomPad;

  return {
    width,
    height,
    left,
    rules: ruleBoxes,
    right,
    edges,
    unused,
  };
}