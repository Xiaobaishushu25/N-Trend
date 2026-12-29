import { createRouter, createWebHashHistory } from 'vue-router'

export default createRouter({
  history: createWebHashHistory(),
  routes: [
    { path: '/', name: 'dashboard', component: () => import('../views/DashboardView.vue') },
    {
      path: '/chart/:symbol',
      name: 'chart',
      component: () => import('../views/ChartView.vue'),
      meta: { bare: true },
    },
    {
      path: '/settings',
      name: 'settings',
      component: () => import('../views/SettingsView.vue'),
      meta: { bare: true },
    },
    {
      path: '/review',
      name: 'review',
      component: () => import('../views/ReviewView.vue'),
      meta: { bare: true },
    },
    {
      path: '/review-chart/:symbol?',
      name: 'review-chart',
      component: () => import('../views/ReviewChartView.vue'),
      meta: { bare: true },
    },
    {
      path: '/trade-review',
      // 旧「量化复盘工作台」已并入复盘中心的交易票据页签。
      redirect: { name: 'review', query: { tab: 'tickets' } },
    },
    {
      path: '/zones/:symbol?',
      name: 'zone-monitor',
      component: () => import('../views/ZoneMonitorView.vue'),
      meta: { bare: true },
    },
    {
      path: '/zone-replay',
      name: 'zone-replay',
      component: () => import('../views/ZoneReplayView.vue'),
      meta: { bare: true },
    },
    {
      path: '/breakout-replay',
      name: 'breakout-replay',
      component: () => import('../views/BreakoutReplayView.vue'),
      meta: { bare: true },
    },
    {
      path: '/live-trader',
      name: 'live-trader',
      component: () => import('../views/LiveTraderView.vue'),
      meta: { bare: true },
    },
    {
      path: '/notifications',
      name: 'notifications',
      component: () => import('../views/NotificationsView.vue'),
      meta: { bare: true },
    },
    // [TEMP] signal-blind-review: 复盘结束后可连同 src/features/signal-blind-review 与 public/research/signal-blind-review 一并删除
    {
      path: '/signal-blind-review',
      name: 'signal-blind-review',
      component: () => import('../features/signal-blind-review/SignalBlindReviewView.vue'),
      meta: { bare: true },
    },
  ],
})
