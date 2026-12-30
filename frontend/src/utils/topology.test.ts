import { describe, expect, it } from 'vitest';
import type { DeviceGroup, ForwardRule, NodeStatus } from '../api/types';
import {
  TOPOLOGY_GEOMETRY,
  buildTopology,
  ruleProtocolLabel,
  ruleTargetLabel,
  topologyCurve,
} from './topology';

const group = (id: number, name: string, type = 'in'): DeviceGroup => ({
  id,
  name,
  group_type: type,
  token: `t${id}`,
  uid: 1,
  connect_host: '',
  port_range: '1-65535',
  fallback_group: null,
  config: '{}',
  rate: 1,
  created_at: '2025-01-01T00:00:00Z',
});

const node = (groupId: number, nodeId: string, over: Partial<NodeStatus> = {}): NodeStatus => ({
  group_id: groupId,
  node_id: nodeId,
  cpu: 0,
  mem: 0,
  connections: 0,
  uptime: 0,
  last_seen: '2025-01-01T00:00:00Z',
  online: true,
  ...over,
});

const rule = (id: number, over: Partial<ForwardRule> = {}): ForwardRule => ({
  id,
  name: `rule-${id}`,
  uid: 1,
  paused: false,
  listen_port: 10000 + id,
  protocol: 'tcp',
  device_group_in: 1,
  device_group_out: null,
  forward_mode: 'direct',
  target_addr: '10.0.0.1',
  target_port: 22,
  config: '{}',
  traffic_used: 0,
  status: 'active',
  created_at: '2025-01-01T00:00:00Z',
  ...over,
});

describe('buildTopology', () => {
  it('lays out 入口分组 → 规则 → 出口分组 and links them with edges', () => {
    const groups = [group(1, '入口A'), group(2, '出口B', 'out'), group(3, '监控C', 'monitor')];
    const nodes = [
      node(1, 'n1', { label: 'HK-1', online: true }),
      node(1, 'n2', { online: false }),
      node(2, 'n3', { online: true }),
    ];
    const rules = [
      rule(1, { device_group_out: null }),
      rule(2, { device_group_in: 1, device_group_out: 2 }),
      rule(3, { device_group_in: 1, device_group_out: 2 }),
    ];

    const layout = buildTopology(groups, nodes, rules);

    expect(layout.rules.map((r) => r.id)).toEqual([1, 2, 3]);
    expect(layout.rules.every((r) => r.x === TOPOLOGY_GEOMETRY.ruleX)).toBe(true);
    expect(layout.rules[0].y).toBeLessThan(layout.rules[1].y);
    expect(layout.rules[1].y).toBeLessThan(layout.rules[2].y);

    expect(layout.left).toHaveLength(1);
    expect(layout.left[0].name).toBe('入口A');
    expect(layout.left[0].online).toBe(1);
    expect(layout.left[0].total).toBe(2);
    expect(layout.left[0].x).toBe(TOPOLOGY_GEOMETRY.leftX);

    expect(layout.right).toHaveLength(1);
    expect(layout.right[0].name).toBe('出口B');
    expect(layout.right[0].x).toBe(TOPOLOGY_GEOMETRY.rightX);

    // 3 entry edges (one per rule) + 2 outbound edges (rules 2 and 3).
    expect(layout.edges).toHaveLength(5);
    expect(layout.edges.find((e) => e.key === 'out-2')).toBeTruthy();
    expect(layout.edges.find((e) => e.key === 'out-2')?.kind).toBe('out');
    expect(layout.edges.find((e) => e.key === 'out-1')).toBeUndefined();

    // The monitor group is not referenced by any rule.
    expect(layout.unused.map((u) => u.name)).toEqual(['监控C']);
    expect(layout.width).toBe(TOPOLOGY_GEOMETRY.rightX + TOPOLOGY_GEOMETRY.groupWidth);
    expect(layout.height).toBeGreaterThan(TOPOLOGY_GEOMETRY.topPad);
  });

  it('sorts node chips online-first and shortens long unlabeled node ids', () => {
    const nodes = [
      node(1, 'abcdefghijklmnop', { online: false }),
      node(1, 'n2', { label: '东京-1', online: true }),
    ];
    const layout = buildTopology([group(1, '入口')], nodes, [rule(1)]);
    const chips = layout.left[0].nodes;
    expect(chips[0].label).toBe('东京-1');
    expect(chips[0].online).toBe(true);
    expect(chips[1].label).toBe('abcdefghijkl…');
    expect(chips[1].online).toBe(false);
  });

  it('marks edges of paused rules as paused', () => {
    const layout = buildTopology(
      [group(1, '入口')],
      [],
      [rule(1, { paused: true })],
    );
    expect(layout.edges).toHaveLength(1);
    expect(layout.edges[0].paused).toBe(true);
    expect(layout.rules[0].paused).toBe(true);
  });

  it('returns empty columns when there are no rules', () => {
    const layout = buildTopology([group(1, '入口')], [], []);
    expect(layout.rules).toHaveLength(0);
    expect(layout.left).toHaveLength(0);
    expect(layout.right).toHaveLength(0);
    expect(layout.edges).toHaveLength(0);
    expect(layout.unused).toHaveLength(1);
    expect(layout.height).toBe(TOPOLOGY_GEOMETRY.topPad + TOPOLOGY_GEOMETRY.bottomPad);
  });
});

describe('rule labels', () => {
  it('maps ingress transports to display labels', () => {
    expect(ruleProtocolLabel(rule(1, { public_transport: 'ws' }))).toBe('WS');
    expect(ruleProtocolLabel(rule(1, { public_transport: 'wss' }))).toBe('WSS');
    expect(ruleProtocolLabel(rule(1, { public_transport: 'tls_simple' }))).toBe('TLS');
    expect(ruleProtocolLabel(rule(1, { public_transport: 'raw', protocol: 'tcp' }))).toBe('TCP');
    expect(ruleProtocolLabel(rule(1, { public_transport: undefined, protocol: 'udp' }))).toBe('UDP');
  });

  it('summarizes enabled targets, falling back to target_addr', () => {
    const multi = rule(1, {
      targets: [
        { id: 1, rule_id: 1, host: '1.1.1.1', port: 80, position: 0, enabled: true, created_at: '' },
        { id: 2, rule_id: 1, host: '2.2.2.2', port: 81, position: 1, enabled: false, created_at: '' },
        { id: 3, rule_id: 1, host: '3.3.3.3', port: 82, position: 2, enabled: true, created_at: '' },
      ],
    });
    expect(ruleTargetLabel(multi)).toBe('1.1.1.1:80 +1');
    expect(ruleTargetLabel(rule(1))).toBe('10.0.0.1:22');
  });
});

describe('topologyCurve', () => {
  it('produces an SVG cubic bezier path anchored at both endpoints', () => {
    const d = topologyCurve(100, 50, 300, 150);
    expect(d.startsWith('M 100 50 C ')).toBe(true);
    expect(d.endsWith('300 150')).toBe(true);
  });
});