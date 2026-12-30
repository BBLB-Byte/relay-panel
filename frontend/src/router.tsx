// router.tsx is the route configuration (not a React component file). The
// react-refresh/only-export-components rule flags the `lazy(() => ...)`` page
// imports because it can't tell they're components — but fast-refresh doesn't
// apply to a router config, so suppress the rule for this file only (targeted,
// not a blanket suppression of real warnings).
/* eslint-disable react-refresh/only-export-components */
import { lazy, Suspense } from 'react';
import { createBrowserRouter } from 'react-router-dom';
import { Spin } from 'antd';
// EAGER: the authenticated shell + its route guards load up front so the
// sidebar/menu renders immediately after login (and the guards run before any
// lazy chunk is fetched, so a 403 redirect doesn't wait on a page download).
import MainLayout from './layouts/MainLayout';
import { RequireAuth } from './RequireAuth';
import { RequireAdmin } from './RequireAdmin';
// LAZY: every full page is code-split so the login page (and the initial JS
// payload) doesn't pull in Dashboard / Rules / Nodes / etc. Each page
// loads on first navigation. The authenticated pages share a <Suspense> in
// MainLayout (wrapping <Outlet/>); the top-level public pages wrap their own.
const Login = lazy(() => import('./pages/Login'));
const ForcePasswordChange = lazy(() => import('./pages/ForcePasswordChange'));
const Rules = lazy(() => import('./pages/Rules'));
const Groups = lazy(() => import('./pages/Groups'));
const NodeStatus = lazy(() => import('./pages/NodeStatus'));
const NodeLatency = lazy(() => import('./pages/NodeLatency'));
const NetworkMonitor = lazy(() => import('./pages/NetworkMonitor'));
const LegacyGroupLatencyRedirect = lazy(() =>
  import('./pages/NetworkMonitor').then((m) => ({ default: m.LegacyGroupLatencyRedirect })),
);
const Account = lazy(() => import('./pages/Account'));
const AuditLog = lazy(() => import('./pages/AuditLog'));
const SiteSettings = lazy(() => import('./pages/SiteSettings'));
const NotifySettings = lazy(() => import('./pages/NotifySettings'));
const SecuritySettings = lazy(() => import('./pages/SecuritySettings'));
const BackupSettings = lazy(() => import('./pages/BackupSettings'));
const TrafficControl = lazy(() => import('./pages/TrafficControl'));
const HealthChecks = lazy(() => import('./pages/HealthChecks'));
const Connections = lazy(() => import('./pages/Connections'));
const Topology = lazy(() => import('./pages/Topology'));
const Forbidden = lazy(() => import('./pages/Forbidden'));
const RoleHome = lazy(() => import('./RoleHome'));

/** A centered spinner used as the Suspense fallback for lazy pages. */
function PageSpin() {
  return (
    <div style={{ textAlign: 'center', padding: 48 }}>
      <Spin />
    </div>
  );
}

/** Wrap a lazy element in its own Suspense (for top-level public routes that
 *  don't go through MainLayout's <Outlet/> Suspense). */
function withSuspense(el: React.ReactElement) {
  return <Suspense fallback={<PageSpin />}>{el}</Suspense>;
}

export const router = createBrowserRouter([
  { path: '/login', element: withSuspense(<Login />) },
  // v0.4.10 PR4: forced password change. TOP-LEVEL (not under RequireAuth) so
  // RequireAuth's must-change redirect can't loop back to itself. The page
  // itself relies on the logged-in token to call PUT /user/password.
  { path: '/force-password-change', element: withSuspense(<ForcePasswordChange />) },
  {
    path: '/',
    element: <RequireAuth><MainLayout /></RequireAuth>,
    children: [
      // v0.4.10: the index route renders RoleHome. Admins get the Dashboard;
      // regular users are redirected to /account (the regular-user dashboard
      // was removed in v1.0.7). No RequireAdmin — regular users land here.
      { index: true, element: <RoleHome /> },
      // Owner-scoped resources — any authenticated user manages their own.
      { path: 'rules', element: <Rules /> },
      // Device groups are admin-only shared infrastructure (v0.4.12; the API
      // is AdminOnly). v1.2.12: guard the route too, so a regular user who
      // types /groups gets the 403 page instead of a page of failing calls.
      { path: 'groups', element: <RequireAdmin><Groups /></RequireAdmin> },
      { path: 'nodes', element: <NodeStatus /> },
      { path: 'node-status', element: <NodeStatus /> },
      // Admin top-level network monitor entry (group latency comparison + group switcher).
      { path: 'latency', element: <RequireAdmin><NetworkMonitor /></RequireAdmin> },
      // v1.2.21: one node's latency to the admin's targets. Reached from the icon
      // beside the node's IP; highlights Network Monitor in the sidebar.
      { path: 'nodes/:nodeId/latency', element: <RequireAdmin><NodeLatency /></RequireAdmin> },
      // Legacy group latency URL kept working via redirect to /latency?group=<id>.
      { path: 'groups/:groupId/latency', element: <RequireAdmin><LegacyGroupLatencyRedirect /></RequireAdmin> },
      // v1.2.4: admin audit trail (read-only).
      { path: 'audit-log', element: <RequireAdmin><AuditLog /></RequireAdmin> },
      // Operator-configurable site identity.
      { path: 'site-settings', element: <RequireAdmin><SiteSettings /></RequireAdmin> },
      // Notification settings are their own entry in the System Settings
      // submenu.
      { path: 'notify-settings', element: <RequireAdmin><NotifySettings /></RequireAdmin> },
      { path: 'security-settings', element: <RequireAdmin><SecuritySettings /></RequireAdmin> },
      { path: 'backup-settings', element: <RequireAdmin><BackupSettings /></RequireAdmin> },
      { path: 'traffic-control', element: <RequireAdmin><TrafficControl /></RequireAdmin> },
      { path: 'health-checks', element: <RequireAdmin><HealthChecks /></RequireAdmin> },
      // v1.3.x: live connection list (admin) — all online nodes' open connections.
      { path: 'connections', element: <RequireAdmin><Connections /></RequireAdmin> },
      // v1.3.x: node topology diagram (admin) — groups, nodes and rules as a flow chart.
      { path: 'topology', element: <RequireAdmin><Topology /></RequireAdmin> },
      // Account is open to every authenticated user (admin or not).
      { path: 'account', element: <Account /> },
      // v0.4.10: explicit 403 page for admin-only routes a regular user
      // navigates to directly (vs the old silent redirect to /account).
      { path: '403', element: <Forbidden /> },
    ],
  },
]);
