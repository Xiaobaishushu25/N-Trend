<script setup lang="ts">
import InstrumentSpecs from '../components/InstrumentSpecs.vue'
import { computed, defineComponent, h, onMounted, onUnmounted, ref } from 'vue'
import { useRouter } from 'vue-router'
import {
  NAlert,
  NButton,
  NButtonGroup,
  NCard,
  NDataTable,
  NIcon,
  NInput,
  NInputNumber,
  NPopconfirm,
  NRadioButton,
  NRadioGroup,
  NScrollbar,
  NSelect,
  NSpace,
  NSpin,
  NSwitch,
  NTabPane,
  NTabs,
  NTag,
  NText,
  NTooltip,
  useDialog,
  useMessage,
  type DataTableColumns,
} from 'naive-ui'
import {
  Bell,
  ChartCandle,
  Check,
  Cloud,
  Cpu,
  Database,
  DeviceFloppy,
  Devices,
  Eye,
  EyeOff,
  Folder,
  Help,
  Key,
  Lock,
  Mail,
  Refresh,
  RotateClockwise,
  Ruler,
  Server,
  Settings as SettingsIcon,
  Shield,
  Trash,
} from '@vicons/tabler'
import { isTauri } from '@tauri-apps/api/core'
import { emit } from '@tauri-apps/api/event'
import {
  disable as disableAutoLaunch,
  enable as enableAutoLaunch,
  isEnabled as isAutoLaunchEnabled,
} from '@tauri-apps/plugin-autostart'
import { api } from '../services/api'
import { useAppStore } from '../stores/app'
import { useSettingsStore } from '../stores/settings'
import { useSymbolsStore } from '../stores/symbols'
import { useGroupsStore } from '../stores/groups'
import { usePlatform } from '../utils/platform'
import { useLiveTraderStore } from '../stores/liveTrader'
import type {
  AuthRecord,
  BackupStatus,
  ClientLocalSettings,
  DeviceItemDto,
  MetaDto,
  ServerSettingsDto,
  ServerSettingsUpdate,
  ServerStatusDto,
  SymbolRow,
  FeeScheduleInstanceResult,
  FeeScheduleView,
  HolidayCalendarInstanceResult,
  HolidayCalendarView,
} from '../types'

const appStore = useAppStore()
const settingsStore = useSettingsStore()
const message = useMessage()
const dialog = useDialog()
const inTauri = isTauri()
const router = useRouter()
const { isMobile } = usePlatform()

/** 工具提示组件：自适应视口位置，防止在移动端偏左或偏右被裁剪溢出 */
const Tip = defineComponent({
  name: 'Tip',
  props: { text: { type: String, required: true } },
  setup(props) {
    const triggerRef = ref<HTMLElement | null>(null)
    const placement = ref<'bottom-start' | 'bottom-end' | 'bottom'>('bottom-start')

    const updatePlacement = () => {
      if (!triggerRef.value) return
      const rect = triggerRef.value.getBoundingClientRect()
      const winW = window.innerWidth || document.documentElement.clientWidth || 360
      // 如果触发器靠近屏幕左侧（例如前 40%），采用 bottom-start 靠左对齐，避免向左溢出屏幕
      // 如果靠近屏幕右侧（后 40%），采用 bottom-end 靠右对齐，避免向右溢出屏幕
      if (rect.left < winW * 0.4) {
        placement.value = 'bottom-start'
      } else if (rect.right > winW * 0.6) {
        placement.value = 'bottom-end'
      } else {
        placement.value = 'bottom'
      }
    }

    onMounted(() => {
      updatePlacement()
    })

    return () =>
      h(
        NTooltip,
        {
          trigger: isMobile.value ? 'click' : 'hover',
          placement: placement.value,
          onUpdateShow: (show: boolean) => {
            if (show) updatePlacement()
          },
        },
        {
          trigger: () =>
            h(
              'span',
              {
                ref: triggerRef,
                class: 'tip-trigger-wrap',
                onClick: updatePlacement,
                onTouchstart: updatePlacement,
              },
              [h(NIcon, { component: Help, size: 15, class: 'help-icon' })],
            ),
          default: () =>
            h(
              'div',
              {
                style:
                  'max-width: min(260px, calc(100vw - 36px)); white-space: normal; line-height: 1.5; word-break: break-word;',
              },
              props.text,
            ),
        },
      )
  },
})

// ── 1. 服务端连接状态与配对 ──
const authRecord = ref<AuthRecord>({
  server_url: 'http://127.0.0.1:8081',
  device_id: '',
  device_token: '',
  device_role: 'pc_admin',
  device_name: 'Desktop PC',
})
// Suggest the same host on standard HTTPS. Never send a token while editing the URL.
const httpsSuggestion = computed(() => {
  try {
    const url = new URL(authRecord.value.server_url.trim())
    if (url.protocol !== 'http:' || ['localhost', '127.0.0.1', '[::1]'].includes(url.hostname)
        || url.username || url.password || url.search || url.hash || (url.port && url.port !== '8081')) return ''
    url.protocol = 'https:'
    url.port = ''
    return url.toString().replace(/\/$/, '')
  } catch { return '' }
})
const serverMeta = ref<MetaDto | null>(null)
const serverStatus = ref<ServerStatusDto | null>(null)
const testingConnection = ref(false)
const savingAuth = ref(false)
const pairingKey = ref('')
const pairingDeviceName = ref('Desktop PC')
const pairingBusy = ref(false)
const showPairingKey = ref(false)

async function pasteServerUrl() {
  try {
    const text = await navigator.clipboard?.readText()
    if (text) {
      authRecord.value.server_url = text.trim()
      message.success('已粘贴服务器地址')
    } else {
      message.warning('剪贴板为空')
    }
  } catch {
    message.warning('无法自动读取剪贴板，请长按输入框直接粘贴')
  }
}

async function pastePairingKey() {
  try {
    const text = await navigator.clipboard?.readText()
    if (text) {
      pairingKey.value = text.trim()
      message.success('已从剪贴板粘贴密钥')
    } else {
      message.warning('剪贴板为空')
    }
  } catch {
    message.warning('无法自动读取剪贴板，请长按输入框直接粘贴')
  }
}

const isAdmin = computed(() => authRecord.value.device_role === 'pc_admin' || authRecord.value.device_role === 'admin')

async function loadAuth() {
  try {
    authRecord.value = await api.getAuthRecord()
    if (authRecord.value.device_name) {
      pairingDeviceName.value = authRecord.value.device_name
    } else if (isMobile.value) {
      pairingDeviceName.value = '手机端设备'
    }
  } catch (e) {
    // 忽略
  }
}

async function testConnection() {
  testingConnection.value = true
  try {
    // 自动同步当前输入的地址与参数
    await api.updateAuthRecord(authRecord.value)
    const [meta, status] = await Promise.all([api.getMeta(), api.getServerStatus()])
    serverMeta.value = meta
    serverStatus.value = status
    message.success(`连接成功！服务版本: v${meta.server_version}，行情延迟: ${status.quote_delay_ms ?? 0}ms`)
  } catch (e: any) {
    message.error(`连接失败: ${e?.message || e}`)
  } finally {
    testingConnection.value = false
  }
}

async function saveAuth() {
  savingAuth.value = true
  try {
    await api.updateAuthRecord(authRecord.value)
    message.success('连接信息已保存，正在重新建立连接...')
  } catch (e: any) {
    message.error(`保存失败: ${e?.message || e}`)
  } finally {
    savingAuth.value = false
  }
}

async function pairDevice() {
  if (!pairingKey.value.trim()) {
    message.warning('请输入管理配对密钥')
    return
  }
  pairingBusy.value = true
  try {
    // 自动保存当前输入的服务端地址，确保 Rust 后端即时使用最新地址发起配对
    await api.updateAuthRecord(authRecord.value)
    const res = await api.pairDevice({
      deviceName: pairingDeviceName.value.trim() || 'Desktop PC',
      adminKey: pairingKey.value.trim(),
    })
    authRecord.value.device_id = res.deviceId
    authRecord.value.device_token = res.token
    authRecord.value.device_role = res.role
    await api.updateAuthRecord(authRecord.value)
    pairingKey.value = ''
    message.success(`设备配对成功！分配角色: ${res.role}`)
    await testConnection()
    await loadSymbols()
    await useSymbolsStore().load().catch(() => {})
    await useGroupsStore().load().catch(() => {})
    try {
      await emit('symbols-updated')
    } catch {
      // 浏览器预览等非 Tauri 环境静默忽略
    }
    if (isAdmin.value) {
      await loadServerSettings()
    }
  } catch (e: any) {
    message.error(`配对失败: ${e?.message || e}`)
  } finally {
    pairingBusy.value = false
  }
}

// ── 2. 本地终端偏好 ──
const clientSettings = ref<ClientLocalSettings>({
  serverUrl: 'http://127.0.0.1:8081',
  deviceId: '',
  deviceName: 'Desktop PC',
  theme: 'dark',
  chartDisplayBars: 200,
  mobileChartFullscreenBars: 180,
  chartRightGap: 15,
  minBarSpacing: 6,
  chartAllowMultipleSignals: true,
  timeframes: ['5m', '15m', '30m', '1h', '2h', '4h', '1d'],
  lastGroupId: null,
  desktopNotificationEnabled: true,
  inAppNotificationEnabled: true,
  notificationMinScore: 0.0,
  entryTriggerNotificationEnabled: true,
  manualLevelEvents: ['approach', 'testing', 'breakout', 'rejection', 'retest'],
  logLevel: 'info',
})
const autoLaunch = ref(false)
const autoLaunchBusy = ref(false)
const savingClientSettings = ref(false)
const openingLogDir = ref(false)

const manualLevelEventOptions = [
  { label: '接近关键区域 (approach)', value: 'approach' },
  { label: '测试关键区域 (testing)', value: 'testing' },
  { label: '向上/向下突破 (breakout)', value: 'breakout' },
  { label: '支撑/压力拒绝反弹 (rejection)', value: 'rejection' },
  { label: '突破后回踩确认 (retest)', value: 'retest' },
]

const clientLogLevelOptions = [
  { label: 'DEBUG (调试详细)', value: 'debug' },
  { label: 'INFO (常规信息)', value: 'info' },
  { label: 'WARN (警告提示)', value: 'warn' },
  { label: 'ERROR (仅错误)', value: 'error' },
]

async function handleOpenLogDirectory() {
  openingLogDir.value = true
  try {
    await api.openLogDirectory()
    message.success('已打开日志目录')
  } catch (e: any) {
    message.error(`打开日志目录失败: ${e?.message || e}`)
  } finally {
    openingLogDir.value = false
  }
}

const availableTimeframes = [
  { label: '5分钟 (5m)', value: '5m' },
  { label: '15分钟 (15m)', value: '15m' },
  { label: '30分钟 (30m)', value: '30m' },
  { label: '1小时 (1h)', value: '1h' },
  { label: '2小时 (2h)', value: '2h' },
  { label: '4小时 (4h)', value: '4h' },
  { label: '日线 (1d)', value: '1d' },
]

async function loadClientSettings() {
  try {
    const s = await api.getClientSettings()
    clientSettings.value = {
      serverUrl: s.serverUrl ?? (s as any).server_url ?? 'http://127.0.0.1:8081',
      deviceId: s.deviceId ?? (s as any).device_id ?? '',
      deviceName: s.deviceName ?? (s as any).device_name ?? (isMobile.value ? '移动端设备' : 'Desktop PC'),
      theme: s.theme || 'dark',
      chartDisplayBars: Number(s.chartDisplayBars ?? (s as any).chart_display_bars) || 200,
      mobileChartFullscreenBars: Number(s.mobileChartFullscreenBars ?? (s as any).mobile_chart_fullscreen_bars) || 180,
      chartRightGap: Number(s.chartRightGap ?? (s as any).chart_right_gap) || 15,
      minBarSpacing: Number(s.minBarSpacing ?? (s as any).min_bar_spacing) || 6,
      chartAllowMultipleSignals: s.chartAllowMultipleSignals ?? (s as any).chart_allow_multiple_signals ?? true,
      timeframes: Array.isArray(s.timeframes) && s.timeframes.length > 0 ? s.timeframes : ['5m', '15m', '30m', '1h', '2h', '4h', '1d'],
      lastGroupId: s.lastGroupId ?? (s as any).last_group_id ?? null,
      desktopNotificationEnabled: s.desktopNotificationEnabled ?? (s as any).desktop_notification_enabled ?? true,
      inAppNotificationEnabled: s.inAppNotificationEnabled ?? (s as any).in_app_notification_enabled ?? true,
      notificationMinScore: Number(s.notificationMinScore ?? (s as any).notification_min_score ?? 0),
      entryTriggerNotificationEnabled: s.entryTriggerNotificationEnabled ?? (s as any).entry_trigger_notification_enabled ?? true,
      manualLevelEvents: Array.isArray(s.manualLevelEvents)
        ? s.manualLevelEvents
        : Array.isArray((s as any).manual_level_events)
          ? (s as any).manual_level_events
          : ['approach', 'testing', 'breakout', 'rejection', 'retest'],
      logLevel: s.logLevel || 'info',
    }
  } catch (e) {
    // 忽略
  }
  if (inTauri) {
    try {
      autoLaunch.value = await isAutoLaunchEnabled()
    } catch {
      // 忽略
    }
  }
}

async function saveClientSettings() {
  savingClientSettings.value = true
  try {
    const raw = clientSettings.value
    const chartDisplayBars = Math.max(30, Math.min(1000, Math.round(Number(raw.chartDisplayBars) || 200)))
    const mobileChartFullscreenBars = Math.max(30, Math.min(1000, Math.round(Number(raw.mobileChartFullscreenBars) || 180)))
    const chartRightGap = Math.max(2, Math.min(50, Math.round(Number(raw.chartRightGap) || 15)))
    const minBarSpacing = Math.max(2, Math.min(30, Number(raw.minBarSpacing) || 6))

    // 规整为纯净属性对象，杜绝由于同时包含 camelCase 和 snake_case 别名触发 Serde duplicate field 报错
    const payload: ClientLocalSettings = {
      serverUrl: raw.serverUrl || 'http://127.0.0.1:8081',
      deviceId: raw.deviceId || '',
      deviceName: raw.deviceName || (isMobile.value ? '移动端设备' : 'Desktop PC'),
      theme: raw.theme || 'dark',
      chartDisplayBars,
      mobileChartFullscreenBars,
      chartRightGap,
      minBarSpacing,
      chartAllowMultipleSignals: raw.chartAllowMultipleSignals ?? true,
      timeframes: Array.isArray(raw.timeframes) && raw.timeframes.length > 0 ? raw.timeframes : ['5m', '15m', '30m', '1h', '2h', '4h', '1d'],
      lastGroupId: raw.lastGroupId ?? null,
      desktopNotificationEnabled: raw.desktopNotificationEnabled ?? true,
      inAppNotificationEnabled: raw.inAppNotificationEnabled ?? true,
      notificationMinScore: Number(raw.notificationMinScore ?? 0),
      entryTriggerNotificationEnabled: raw.entryTriggerNotificationEnabled ?? true,
      manualLevelEvents: Array.isArray(raw.manualLevelEvents) ? raw.manualLevelEvents : ['approach', 'testing', 'breakout', 'rejection', 'retest'],
      logLevel: raw.logLevel || 'info',
    }
    await api.updateClientSettings(payload)
    settingsStore.setClientSettings(payload)
    if (inTauri) {
      try {
        await emit('client-settings-updated', payload)
      } catch {
        // 跨窗口同步失败不影响本窗口保存，主窗口下次加载设置时仍会生效。
      }
    }

    // 即时更新 pinia store 中的 UI 设置，使图表视图立即生效
    if (settingsStore.settings?.ui) {
      const ui = settingsStore.settings.ui as any
      ui.chart_display_bars = chartDisplayBars
      ui.chartDisplayBars = chartDisplayBars
      ui.mobile_chart_fullscreen_bars = mobileChartFullscreenBars
      ui.mobileChartFullscreenBars = mobileChartFullscreenBars
      ui.chart_right_gap = chartRightGap
      ui.chartRightGap = chartRightGap
      ui.min_bar_spacing = minBarSpacing
      ui.minBarSpacing = minBarSpacing
      ui.timeframes = payload.timeframes
    }

    // 静默尝试从服务端同步最新状态（若服务端离线或未配对则忽略，不阻碍本地偏好保存）
    try {
      await settingsStore.load()
    } catch {
      // 忽略服务端状态请求异常
    }

    message.success('终端偏好已保存')
  } catch (e: any) {
    message.error(`保存失败: ${e?.message || e}`)
  } finally {
    savingClientSettings.value = false
  }
}


async function toggleAutoLaunch(enabled: boolean) {
  if (!inTauri) return
  autoLaunchBusy.value = true
  try {
    if (enabled) await enableAutoLaunch()
    else await disableAutoLaunch()
    autoLaunch.value = enabled
    message.success(enabled ? '开机自启已开启' : '开机自启已关闭')
  } catch (e: any) {
    message.error(`切换开机自启失败: ${e?.message || e}`)
  } finally {
    autoLaunchBusy.value = false
  }
}

// ── 3. 服务端全局设置 ──
const liveTraderStore = useLiveTraderStore()
const serverSettings = ref<ServerSettingsDto | null>(null)
const serverSettingsUpdate = ref<ServerSettingsUpdate>({ configRevision: 0 })
const newTqPassword = ref('')
const newSmtpPassword = ref('')
const showTqPassword = ref(false)
const showSmtpPassword = ref(false)
const savingServerSettings = ref(false)

const traderInstanceOptions = computed(() => {
  const instances = liveTraderStore.instanceCatalog?.instances || []
  const opts = instances.map((r) => ({
    label: `${r.instance.name || '实盘'} (${r.instance.id})`,
    value: r.instance.id,
  }))
  if (!opts.some((o) => o.value === 'default')) {
    opts.unshift({ label: '默认实盘 (default)', value: 'default' })
  }
  return opts
})

const logLevels = [
  { label: 'trace', value: 'trace' },
  { label: 'debug', value: 'debug' },
  { label: 'info', value: 'info' },
  { label: 'warn', value: 'warn' },
  { label: 'error', value: 'error' },
]

async function loadServerSettings() {
  try {
    const s = await api.getServerSettings()
    serverSettings.value = s
    serverSettingsUpdate.value = {
      configRevision: s.configRevision,
      appConfig: { ...s.appConfig },
      scheduler: { ...s.scheduler },
      fetch: { ...s.fetch },
      quote: { ...s.quote },
      notify: { ...s.notify },
      preclose: { ...s.preclose },
      log: { ...s.log },
      dataSource: { ...s.dataSource },
      email: {
        signal_warning_enabled: true,
        signal_trigger_enabled: true,
        signal_preclose_enabled: true,
        signal_single_bar_enabled: true,
        trade_open_enabled: true,
        trade_close_enabled: true,
        ...s.email,
        trade_instances: Array.isArray(s.email?.trade_instances) ? [...s.email.trade_instances] : ['default'],
      },
    }
    newTqPassword.value = ''
    newSmtpPassword.value = ''
    liveTraderStore.loadInstances().catch(() => {})
  } catch (e: any) {
    console.warn('获取服务端配置失败:', e)
  }
}

async function saveServerSettings() {
  if (!serverSettings.value) return
  savingServerSettings.value = true
  try {
    const req: ServerSettingsUpdate = {
      configRevision: serverSettings.value.configRevision,
      appConfig: serverSettingsUpdate.value.appConfig,
      scheduler: serverSettingsUpdate.value.scheduler,
      fetch: serverSettingsUpdate.value.fetch,
      quote: serverSettingsUpdate.value.quote,
      notify: serverSettingsUpdate.value.notify,
      preclose: serverSettingsUpdate.value.preclose,
      log: serverSettingsUpdate.value.log,
      dataSource: {
        ...serverSettingsUpdate.value.dataSource,
        tqPassword: newTqPassword.value ? newTqPassword.value : undefined,
      },
      email: {
        ...serverSettingsUpdate.value.email,
        smtpPassword: newSmtpPassword.value ? newSmtpPassword.value : undefined,
      },
    }
    const res = await api.updateServerSettings(req)
    message.success(`服务端设置已更新 (版本号: rev${res.newRevision})`)
    if (res.restartRequired && res.restartRequired.length > 0) {
      message.warning(`以下配置修改需要重启服务后生效: ${res.restartRequired.join(', ')}`)
    }
    await loadServerSettings()
  } catch (e: any) {
    message.error(`保存失败: ${e?.message || e}`)
  } finally {
    savingServerSettings.value = false
  }
}

// ── 3b. 全局费用表（版本库 + 自动下发） ──
const feeSchedule = ref<FeeScheduleView | null>(null)
const feeScheduleText = ref('')
const feeScheduleLoading = ref(false)
const feeScheduleSaving = ref(false)
const feeScheduleResults = ref<FeeScheduleInstanceResult[]>([])
const feeScheduleStatusLabel: Record<string, string> = {
  updated: '已更新',
  unchanged: '已是最新',
  skipped: '跳过',
  error: '失败',
}
const feeScheduleUpdatedAt = computed(() => {
  const ts = feeSchedule.value?.created_at
  return ts ? new Date(ts * 1000).toLocaleString('zh-CN', { hour12: false }) : '—'
})

async function loadFeeSchedule() {
  if (!isAdmin.value) return
  feeScheduleLoading.value = true
  try {
    const schedule = await api.getFeeSchedule()
    feeSchedule.value = schedule
    feeScheduleText.value = JSON.stringify(schedule.fees, null, 2)
  } catch (e: any) {
    message.error(`读取费用表失败: ${e?.message || e}`)
  } finally {
    feeScheduleLoading.value = false
  }
}

function formatFeeSchedule() {
  try {
    feeScheduleText.value = JSON.stringify(JSON.parse(feeScheduleText.value), null, 2)
  } catch {
    message.error('费用表 JSON 语法错误')
  }
}

async function saveFeeSchedule() {
  if (feeScheduleSaving.value) return
  let parsed: any
  try {
    parsed = JSON.parse(feeScheduleText.value)
  } catch {
    message.error('费用表 JSON 语法错误，请修正后再保存')
    return
  }
  const fees = parsed && typeof parsed === 'object' && 'fees' in parsed ? parsed.fees : parsed
  feeScheduleSaving.value = true
  try {
    const result = await api.updateFeeSchedule(fees, 'settings-ui')
    feeSchedule.value = result.schedule
    feeScheduleText.value = JSON.stringify(result.schedule.fees, null, 2)
    feeScheduleResults.value = result.instances || []
    const updated = feeScheduleResults.value.filter(row => row.status === 'updated').length
    const failed = feeScheduleResults.value.filter(row => row.status === 'error')
    if (failed.length) {
      message.warning(`费用表 ${result.schedule.version} 已生效，${updated} 个实例更新，${failed.length} 个失败：${failed.map(row => row.name).join('、')}`)
    } else {
      message.success(`费用表 ${result.schedule.version} 已生效，${updated} 个实例已更新`)
    }
    liveTraderStore.loadInstances().catch(() => {})
  } catch (e: any) {
    message.error(`保存费用表失败: ${e?.message || e}`)
  } finally {
    feeScheduleSaving.value = false
  }
}

// ── 3c. 全局交易日历（版本库 + 可选下发，跳过 B5） ──
const holidayCalendar = ref<HolidayCalendarView | null>(null)
const holidayCalendarText = ref('')
const holidayCalendarLoading = ref(false)
const holidayCalendarSaving = ref(false)
const holidayCalendarResults = ref<HolidayCalendarInstanceResult[]>([])
const holidayCalendarUpdatedAt = computed(() => {
  const ts = holidayCalendar.value?.created_at
  return ts ? new Date(ts * 1000).toLocaleString('zh-CN', { hour12: false }) : '—'
})
const holidayCalendarCoverage = computed(() => {
  const cal = holidayCalendar.value?.calendar
  if (!cal) return '—'
  return `${cal.coverage_start} ~ ${cal.coverage_end}（${cal.windows?.length ?? 0} 个节假日窗口）`
})

async function loadHolidayCalendar() {
  if (!isAdmin.value) return
  holidayCalendarLoading.value = true
  try {
    const record = await api.getHolidayCalendar()
    holidayCalendar.value = record
    holidayCalendarText.value = JSON.stringify(record.calendar, null, 2)
  } catch (e: any) {
    message.error(`读取全局交易日历失败: ${e?.message || e}`)
  } finally {
    holidayCalendarLoading.value = false
  }
}

function formatHolidayCalendar() {
  try {
    holidayCalendarText.value = JSON.stringify(JSON.parse(holidayCalendarText.value), null, 2)
  } catch {
    message.error('交易日历 JSON 语法错误')
  }
}

async function saveHolidayCalendar(apply: boolean) {
  if (holidayCalendarSaving.value) return
  let parsed: any
  try {
    parsed = JSON.parse(holidayCalendarText.value)
  } catch {
    message.error('交易日历 JSON 语法错误，请修正后再保存')
    return
  }
  const calendar = parsed && typeof parsed === 'object' && 'calendar' in parsed ? parsed.calendar : parsed
  holidayCalendarSaving.value = true
  try {
    const result = await api.updateHolidayCalendar(calendar, 'settings-ui', apply)
    holidayCalendar.value = result.record
    holidayCalendarText.value = JSON.stringify(result.record.calendar, null, 2)
    holidayCalendarResults.value = result.instances || []
    if (!apply) {
      message.success(`全局交易日历 ${result.record.version} 已保存（未下发到已有实例）`)
    } else {
      const updated = holidayCalendarResults.value.filter(row => row.status === 'updated').length
      const skipped = holidayCalendarResults.value.filter(row => row.status === 'skipped').length
      const failed = holidayCalendarResults.value.filter(row => row.status === 'error')
      if (failed.length) {
        message.warning(`交易日历 ${result.record.version} 已生效，${updated} 个实例更新，${skipped} 个跳过，${failed.length} 个失败：${failed.map(row => row.name).join('、')}`)
      } else {
        message.success(`交易日历 ${result.record.version} 已生效，${updated} 个实例已更新，${skipped} 个跳过`)
      }
      liveTraderStore.loadInstances().catch(() => {})
    }
  } catch (e: any) {
    message.error(`保存交易日历失败: ${e?.message || e}`)
  } finally {
    holidayCalendarSaving.value = false
  }
}

// ── 4. 多端设备管理 ──
const deviceList = ref<DeviceItemDto[]>([])
const loadingDevices = ref(false)

async function loadDevices() {
  if (!isAdmin.value) return
  loadingDevices.value = true
  try {
    deviceList.value = await api.listDevices()
  } catch (e: any) {
    console.warn('加载设备列表失败:', e)
  } finally {
    loadingDevices.value = false
  }
}

async function revokeDevice(deviceId: string) {
  try {
    await api.revokeDevice(deviceId)
    message.success('已撤销该设备授权')
    await loadDevices()
  } catch (e: any) {
    message.error(`撤销失败: ${e?.message || e}`)
  }
}

async function changeDeviceRole(deviceId: string, currentRole: string) {
  const targetRole = currentRole.includes('admin') ? 'standard' : 'admin'
  try {
    await api.updateDeviceRole(deviceId, targetRole)
    message.success(`设备角色已更新为: ${targetRole === 'admin' ? '主管理员' : '标准终端'}`)
    await loadDevices()
  } catch (e: any) {
    message.error(`修改角色失败: ${e?.message || e}`)
  }
}

const deviceColumns: DataTableColumns<DeviceItemDto> = [
  { title: '设备名称', key: 'name' },
  { title: '设备ID', key: 'id', ellipsis: { tooltip: true } },
  {
    title: '角色',
    key: 'role',
    render(row) {
      return h(
        NTag,
        { size: 'small', type: row.role.includes('admin') ? 'primary' : 'default', round: true },
        () => (row.role.includes('admin') ? '主管理员' : '标准终端'),
      )
    },
  },
  { title: '配对时间', key: 'createdAt', ellipsis: { tooltip: true } },
  {
    title: '最后活跃',
    key: 'lastSeenAt',
    render(row) {
      return row.lastSeenAt || '—'
    },
  },
  {
    title: '操作',
    key: 'actions',
    render(row) {
      if (row.id === authRecord.value.device_id) {
        return h(NTag, { size: 'small', type: 'info' }, () => '当前设备 (本机)')
      }
      const isTargetAdmin = row.role.includes('admin')
      return h(NSpace, { size: 'small' }, () => [
        h(
          NButton,
          {
            size: 'tiny',
            quaternary: true,
            type: isTargetAdmin ? 'warning' : 'primary',
            onClick: () => changeDeviceRole(row.id, row.role),
          },
          () => (isTargetAdmin ? '降为标准终端' : '提权为主管'),
        ),
        h(
          NPopconfirm,
          {
            onPositiveClick: () => revokeDevice(row.id),
          },
          {
            trigger: () =>
              h(NButton, { size: 'tiny', type: 'error', quaternary: true }, () => '撤销授权'),
            default: () => '确定撤销该设备的访问授权吗？撤销后该终端将无法访问服务。',
          },
        ),
      ])
    },
  },
]

// ── 5. PC 数据库备份 ──
const backupStatus = ref<BackupStatus | null>(null)
const backingUp = ref(false)
let backupTimer: ReturnType<typeof setInterval> | undefined
onMounted(() => {
  if (isTauri()) backupTimer = setInterval(loadBackupStatus, 30000)
})
onUnmounted(() => clearInterval(backupTimer))

async function loadBackupStatus() {
  try {
    backupStatus.value = await api.getBackupStatus()
  } catch (e) {
    // 忽略
  }
}

async function triggerBackup() {
  backingUp.value = true
  const msgReactive = message.loading('正在由云端生成数据库快照并下载，请稍候...', { duration: 0 })
  try {
    const filename = await api.triggerDatabaseBackup()
    msgReactive.destroy()
    message.success(`一致性数据库备份成功！文件: ${filename}`)
    await loadBackupStatus()
  } catch (e: any) {
    msgReactive.destroy()
    message.error(`备份失败: ${e?.message || e}`)
  } finally {
    backingUp.value = false
  }
}

async function openBackupDir() {
  try {
    await api.openBackupDirectory()
  } catch (e: any) {
    message.error(`打开目录失败: ${e?.message || e}`)
  }
}

// ── 6. 运维控制 ──
const restartingServer = ref(false)
const restartingBridge = ref(false)

async function handleRestartServer() {
  dialog.warning({
    title: '受控重启服务端',
    content: '确定向云服务端发送重启指令吗？服务端将保存状态并退出，由 systemd 自动拉起恢复。',
    positiveText: '确认重启',
    negativeText: '取消',
    onPositiveClick: async () => {
      restartingServer.value = true
      try {
        await api.restartServer()
        message.info('重启指令已发送，服务端将在几秒内恢复...')
      } catch (e: any) {
        message.error(`重启请求失败: ${e?.message || e}`)
      } finally {
        restartingServer.value = false
      }
    },
  })
}

async function handleRestartBridge() {
  restartingBridge.value = true
  try {
    await api.restartBridge()
    message.success('天勤 Python 桥接进程已重启并完成健康检查')
  } catch (e: any) {
    message.error(`重启桥接失败: ${e?.message || e}`)
  } finally {
    restartingBridge.value = false
  }
}

// ── 7. 品种与精度 ──
const symbolRows = ref<SymbolRow[]>([])
const symbolFilter = ref('')
const filteredSymbols = computed(() => {
  const kw = symbolFilter.value.trim().toUpperCase()
  if (!kw) return symbolRows.value
  return symbolRows.value.filter(
    (r) =>
      r.code.toUpperCase().includes(kw) ||
      r.name.toUpperCase().includes(kw) ||
      r.variety.toUpperCase().includes(kw),
  )
})

async function loadSymbols() {
  try {
    symbolRows.value = await api.getSymbols()
  } catch {
    // 忽略
  }
}

function onTickChange(row: SymbolRow, value: number | null) {
  const tick = value ?? 0
  row.tick_size = tick
  api.setSymbolTick(row.code, tick).catch((e) => message.error(String(e)))
}

function tickStep(tick: number): number {
  if (tick <= 0) return 1
  const text = String(tick)
  const dot = text.indexOf('.')
  if (dot < 0) return 1
  return Math.pow(10, -(text.length - dot - 1))
}

function showVariety(row: SymbolRow): boolean {
  const v = row.variety.trim()
  if (!v) return false
  return row.name !== v && !row.name.includes(v)
}

onMounted(async () => {
  await Promise.all([
    loadAuth(),
    loadClientSettings(),
    loadBackupStatus(),
    loadSymbols(),
  ])
  if (isAdmin.value) {
    loadServerSettings()
    loadDevices()
    loadFeeSchedule()
    loadHolidayCalendar()
  }
})
</script>

<template>
  <div class="settings-page" :class="{ 'is-mobile-page': isMobile }">
    <n-tabs
      type="line"
      :placement="isMobile ? 'top' : 'left'"
      class="setting-tabs"
      :class="{ 'is-mobile-tabs': isMobile }"
      default-value="connection"
      scrollable
    >
      <!-- 1. 服务端连接 -->
      <n-tab-pane name="connection">
        <template #tab>
          <div class="custom-tab-label">
            <span class="tab-icon"><n-icon :component="Cloud" /></span>
            <span>服务端连接</span>
          </div>
        </template>
        <div class="tab-pane-container">
          <n-scrollbar class="tab-scroll-area">
            <div class="tab-body-inner">
              <label class="section-title">服务地址与设备凭据</label>
              <n-alert v-if="httpsSuggestion" type="warning" class="pairing-alert-tip">
                已阻止远程 HTTP 明文连接。请确认服务器已启用 HTTPS，再更改地址并测试连接。
                <n-button size="small" @click="authRecord.server_url = httpsSuggestion">改用 HTTPS 地址</n-button>
              </n-alert>
              <div class="setting-card">
                <div class="setting-card-row">
                  <div class="row-label">
                    服务器 API 地址
                    <Tip text="远程访问请使用 HTTPS，SSH 隧道请填本机回环地址。公网 HTTP 已停用。" />
                  </div>
                  <n-input
                    v-model:value="authRecord.server_url"
                    placeholder="http://127.0.0.1:8081"
                    class="setting-input-wide"
                    clearable
                  >
                    <template #suffix>
                      <n-button quaternary size="tiny" type="primary" title="粘贴地址" @click="pasteServerUrl">
                        粘贴
                      </n-button>
                    </template>
                  </n-input>
                </div>
                <div class="setting-card-row">
                  <div class="row-label">
                    设备认证 Token
                    <Tip text="本设备的认证令牌由服务端配对后下发，请勿分享令牌或本机配对配置文件。" />
                  </div>
                  <n-input
                    v-model:value="authRecord.device_token"
                    type="password"
                    show-password-on="click"
                    placeholder="Bearer Token"
                    class="setting-input-wide"
                  />
                </div>
                <div class="setting-card-row">
                  <div class="row-label">设备身份角色</div>
                  <div style="display: flex; align-items: center; gap: 8px; flex-wrap: wrap;">
                    <n-tag :type="isAdmin ? 'primary' : 'default'" size="small" round>
                      {{ isAdmin ? '主管理员 (PC Admin)' : '标准终端 (Standard)' }}
                    </n-tag>
                    <n-text depth="3" style="font-size: 12px">ID: {{ authRecord.device_id || '未配对' }}</n-text>
                  </div>
                </div>
                <div class="setting-card-row">
                  <div class="row-label">连接与测试</div>
                  <n-space>
                    <n-button size="small" :loading="testingConnection" @click="testConnection">
                      测试连通性
                    </n-button>
                    <n-button type="primary" size="small" :loading="savingAuth" @click="saveAuth">
                      保存配置
                    </n-button>
                  </n-space>
                </div>
              </div>

              <label class="section-title">管理密钥快速配对</label>
              <!-- 帮助提示说明卡片 -->
              <n-alert type="info" :show-icon="false" class="pairing-alert-tip">
                <div class="pairing-tip-content">
                  <div class="tip-line"><b>❓ 服务端配对 Admin Key 是什么？</b></div>
                  <div class="tip-line text-muted">
                    这是服务端（云端或本地）在 <code>secrets.json</code> 中配置的管理员主密钥（或通过 <code>NTREND_ADMIN_KEY</code> 设定），仅用于新终端首次接入时的配对鉴权。
                  </div>
                  <div class="tip-line" style="margin-top: 6px;"><b>📱 PC 端与手机端用同一个 Key 吗？</b></div>
                  <div class="tip-line text-muted">
                    <b>是的，完全用同一个！</b>只要连的是同一个后端服务，PC 端和手机端配对时填写的是<b>同一个服务端的 Admin Key</b>。点击“一键配对”后，服务端会自动为这台手机分发专属的 Token，后续通信无需再输入 Key。
                  </div>
                </div>
              </n-alert>

              <div class="setting-card">
                <div class="setting-card-row">
                  <div class="row-label">
                    设备名称
                    <Tip text="用于在服务端管理列表中标识本台设备，如 '我的手机' 或 '张三的办公电脑'。" />
                  </div>
                  <n-input
                    v-model:value="pairingDeviceName"
                    :placeholder="isMobile ? '手机端设备' : 'Desktop PC'"
                    class="setting-input-wide"
                  />
                </div>
                <div class="setting-card-row">
                  <div class="row-label">
                    服务端配对 Admin Key
                    <Tip text="云端 secrets.json 中的 admin_key，仅在初次配对授权时使用。" />
                  </div>
                  <n-input
                    v-model:value="pairingKey"
                    :type="showPairingKey ? 'text' : 'password'"
                    placeholder="输入服务端的 admin_key"
                    class="setting-input-wide"
                    clearable
                    @keyup.enter="pairDevice"
                  >
                    <template #suffix>
                      <n-space :size="4" align="center">
                        <n-button
                          quaternary
                          circle
                          size="tiny"
                          :title="showPairingKey ? '隐藏密钥' : '显示明文'"
                          @click="showPairingKey = !showPairingKey"
                        >
                          <template #icon>
                            <n-icon :component="showPairingKey ? EyeOff : Eye" size="14" />
                          </template>
                        </n-button>
                        <n-button
                          quaternary
                          size="tiny"
                          type="primary"
                          title="从剪贴板粘贴"
                          @click="pastePairingKey"
                        >
                          粘贴
                        </n-button>
                      </n-space>
                    </template>
                  </n-input>
                </div>
                <div class="setting-card-row">
                  <div class="row-label" />
                  <n-button type="primary" size="medium" :block="isMobile" :loading="pairingBusy" @click="pairDevice">
                    一键配对并获取令牌
                  </n-button>
                </div>
              </div>
            </div>
          </n-scrollbar>
        </div>
      </n-tab-pane>

      <!-- 2. 终端偏好 -->
      <n-tab-pane name="instrument_specs" tab="合约参数">
        <InstrumentSpecs :admin="isAdmin" />
      </n-tab-pane>
      <n-tab-pane name="client_prefs">
        <template #tab>
          <div class="custom-tab-label">
            <span class="tab-icon"><n-icon :component="ChartCandle" /></span>
            <span>终端偏好</span>
          </div>
        </template>
        <div class="tab-pane-container">
          <n-scrollbar class="tab-scroll-area">
            <div class="tab-body-inner">
              <label class="section-title">系统与显示</label>
              <div class="setting-card">
                <div class="setting-card-row is-switch-row">
                  <div class="row-label">
                    开机自动启动
                    <Tip text="开机后自动启动客户端；可在 Windows 任务管理器中随时管理。" />
                  </div>
                  <n-switch :value="autoLaunch" :loading="autoLaunchBusy" @update:value="toggleAutoLaunch" />
                </div>
                <div class="setting-card-row">
                  <div class="row-label">
                    K线图默认显示根数
                    <Tip text="初次进入图表时可视区默认展示的K线数量。" />
                  </div>
                  <n-input-number v-model:value="clientSettings.chartDisplayBars" :min="50" :max="1000" class="setting-input-number" />
                </div>
                <div class="setting-card-row">
                  <div class="row-label">
                    {{ isMobile ? '全屏时默认展示的K线根数' : '全屏默认K线根数（移动端）' }}
                    <Tip text="移动端在K线图进入全屏展示时，可视区默认展示的K线数量。" />
                  </div>
                  <n-input-number v-model:value="clientSettings.mobileChartFullscreenBars" :min="30" :max="1000" class="setting-input-number" />
                </div>
                <div class="setting-card-row">
                  <div class="row-label">
                    右侧间隙（根）
                    <Tip text="图表最新K线距离右边界的留白距离。" />
                  </div>
                  <n-input-number v-model:value="clientSettings.chartRightGap" :min="2" :max="50" class="setting-input-number" />
                </div>
                <div class="setting-card-row">
                  <div class="row-label">
                    K线最小间距（像素）
                    <Tip text="图表横向缩放时防止K线过细的最小像素间距。" />
                  </div>
                  <n-input-number v-model:value="clientSettings.minBarSpacing" :min="2" :max="30" class="setting-input-number" />
                </div>
                <div class="setting-card-row is-switch-row">
                  <div class="row-label">
                    允许同时绘制多个信号
                    <Tip text="关闭后，K线图一次只绘制一个信号；点击另一个信号会自动关闭当前绘制。再次点击当前信号仍可隐藏它。" />
                  </div>
                  <n-switch v-model:value="clientSettings.chartAllowMultipleSignals" />
                </div>
                <div class="setting-card-row">
                  <div class="row-label">
                    启用K线周期
                    <Tip text="选择需要在图表切换栏中显示的分析周期。" />
                  </div>
                  <n-select
                    v-model:value="clientSettings.timeframes"
                    multiple
                    :options="availableTimeframes"
                    class="setting-input-wide"
                  />
                </div>
              </div>

              <label class="section-title">信号提醒与通知（当前设备）</label>
              <div class="setting-card">
                <div class="setting-card-row is-switch-row">
                  <div class="row-label">
                    局内卡片通知
                    <Tip text="扫描发现新形态、单K反转或行情触碰时，在当前窗口右下角弹出通知卡片。关闭后仅静默记录到通知历史中。" />
                  </div>
                  <n-switch v-model:value="clientSettings.inAppNotificationEnabled" />
                </div>
                <div class="setting-card-row">
                  <div class="row-label">
                    新形态通知评分阈值
                    <Tip text="当前设备仅当即将触发形态评分达到该阈值时才弹卡片通知；设为 0 表示只要发现形态全部弹窗提示。" />
                  </div>
                  <n-input-number
                    v-model:value="clientSettings.notificationMinScore"
                    :min="0"
                    :max="5"
                    :step="0.1"
                    :precision="1"
                    :disabled="!clientSettings.inAppNotificationEnabled"
                    class="setting-input-number"
                    style="width: 180px"
                  />
                </div>
                <div class="setting-card-row is-switch-row">
                  <div class="row-label">
                    入场价触碰提醒
                    <Tip text="实时行情触及形态入场价时弹出持久通知卡片（突破或跌破入场点）。" />
                  </div>
                  <n-switch
                    v-model:value="clientSettings.entryTriggerNotificationEnabled"
                    :disabled="!clientSettings.inAppNotificationEnabled"
                  />
                </div>
                <div class="setting-card-row">
                  <div class="row-label">
                    关键区域提醒事件
                    <Tip text="选择当前设备接收弹窗通知的关键区域动态事件；未勾选的事件类型将不会在当前设备弹窗打扰。" />
                  </div>
                  <n-select
                    v-model:value="clientSettings.manualLevelEvents"
                    multiple
                    :options="manualLevelEventOptions"
                    placeholder="选择需要提醒的事件类型"
                    class="setting-input-wide"
                    :disabled="!clientSettings.inAppNotificationEnabled && !clientSettings.desktopNotificationEnabled"
                  />
                </div>
                <div class="setting-card-row is-switch-row">
                  <div class="row-label">
                    系统桌面通知
                    <Tip text="入场价触及或关键区域状态变化时，同时发送操作系统级通知（需操作系统通知权限）。" />
                  </div>
                  <n-switch v-model:value="clientSettings.desktopNotificationEnabled" />
                </div>
              </div>

              <label class="section-title">本地日志与存储</label>
              <div class="setting-card">
                <div class="setting-card-row">
                  <div class="row-label">
                    客户端日志级别
                    <Tip text="设置本地 PC 端日志记录级别，保存后重启应用生效；也可通过 RUST_LOG 环境变量整体覆盖。" />
                  </div>
                  <n-select
                    v-model:value="clientSettings.logLevel"
                    :options="clientLogLevelOptions"
                    class="setting-input-number"
                    style="width: 180px"
                  />
                </div>
                <div class="setting-card-row">
                  <div class="row-label">
                    本地日志目录
                    <Tip text="打开存放本地每日运行日志文件 (ntrend.log.YYYY-MM-DD) 的应用数据目录。" />
                  </div>
                  <n-button size="small" :loading="openingLogDir" @click="handleOpenLogDirectory">
                    <template #icon><n-icon :component="Folder" /></template>
                    打开日志目录
                  </n-button>
                </div>
              </div>
            </div>
          </n-scrollbar>
          <!-- 底部固定保存栏 -->
          <div class="tab-footer-bar" :class="{ 'is-mobile-footer': isMobile }">
            <div class="footer-tip">
              <n-text depth="3" style="font-size: 12px">偏好保存在本地客户端配置中</n-text>
            </div>
            <n-button type="primary" :size="isMobile ? 'small' : 'medium'" :block="isMobile" :loading="savingClientSettings" @click="saveClientSettings">
              <template #icon><n-icon :component="DeviceFloppy" /></template>
              保存终端偏好
            </n-button>
          </div>
        </div>
      </n-tab-pane>

      <!-- 3. 服务端设置 (管理员) -->
      <n-tab-pane name="server_settings" :disabled="!isAdmin">
        <template #tab>
          <div class="custom-tab-label">
            <span class="tab-icon"><n-icon :component="Server" /></span>
            <span>服务端设置</span>
          </div>
        </template>
        <div class="tab-pane-container" v-if="serverSettingsUpdate.scheduler">
          <!-- 中间滚动区域，使用 Native 级 NScrollbar，消除丑陋原生滚动条 -->
          <n-scrollbar class="tab-scroll-area">
            <div class="tab-body-inner">
              <label class="section-title">定时调度与形态</label>
              <div class="setting-card">
                <div class="setting-card-row is-switch-row">
                  <div class="row-label">启动时自动运行定时任务</div>
                  <n-switch v-model:value="serverSettingsUpdate.appConfig!.auto_start_scheduler" />
                </div>
                <div class="setting-card-row">
                  <div class="row-label">信号分析版本</div>
                  <n-radio-group v-model:value="serverSettingsUpdate.appConfig!.logic_version" :size="isMobile ? 'small' : 'medium'">
                    <n-radio-button value="1">1.x 原版</n-radio-button>
                    <n-radio-button value="2">2.0 严格N字+箱体</n-radio-button>
                  </n-radio-group>
                </div>
                <div class="setting-card-row" v-if="serverSettingsUpdate.quote">
                  <div class="row-label">
                    实时行情刷新间隔（秒）
                    <Tip text="交易时段内服务端向数据源轮询最新现价的间隔（推荐 3 秒；修改后下一轮即生效）。" />
                  </div>
                  <n-input-number
                    :value="(serverSettingsUpdate.quote.poll_interval_ms || 3000) / 1000"
                    :min="1"
                    :max="60"
                    :step="1"
                    class="setting-input-number"
                    @update:value="(val) => { if (serverSettingsUpdate.quote) serverSettingsUpdate.quote.poll_interval_ms = Math.round((val || 3) * 1000) }"
                  />
                </div>
                <div class="setting-card-row">
                  <div class="row-label">数据刷新间隔（秒）</div>
                  <n-input-number v-model:value="serverSettingsUpdate.scheduler!.refresh_interval_secs" :min="10" :max="600" class="setting-input-number" />
                </div>
                <div class="setting-card-row">
                  <div class="row-label">形态扫描间隔（秒）</div>
                  <n-input-number v-model:value="serverSettingsUpdate.scheduler!.scan_interval_secs" :min="10" :max="600" class="setting-input-number" />
                </div>
                <div class="setting-card-row is-switch-row">
                  <div class="row-label">仅在期货交易时段运行</div>
                  <n-switch v-model:value="serverSettingsUpdate.scheduler!.trading_only" />
                </div>
              </div>

              <label class="section-title">天勤数据源与桥接</label>
              <div class="setting-card">
                <div class="setting-card-row">
                  <div class="row-label">主力数据源</div>
                  <n-radio-group v-model:value="serverSettingsUpdate.dataSource!.primary_source" :size="isMobile ? 'small' : 'medium'">
                    <n-radio-button value="tqsdk">天勤 (tqsdk)</n-radio-button>
                    <n-radio-button value="sina">新浪 (sina)</n-radio-button>
                  </n-radio-group>
                </div>
                <div class="setting-card-row">
                  <div class="row-label">快期账号</div>
                  <n-input v-model:value="serverSettingsUpdate.dataSource!.tq_account" placeholder="快期账号" class="setting-input-wide" />
                </div>
                <div class="setting-card-row">
                  <div class="row-label">
                    快期密码
                    <Tip text="密码在服务端以 0600 权限单独存储于 secrets.json，从不返回客户端。" />
                  </div>
                  <div class="password-row-wrap">
                    <n-input
                      v-model:value="newTqPassword"
                      :type="showTqPassword ? 'text' : 'password'"
                      placeholder="留空保持不变"
                      class="setting-input-wide"
                    >
                      <template #suffix>
                        <n-button quaternary circle size="tiny" @click="showTqPassword = !showTqPassword">
                          <template #icon><n-icon :component="showTqPassword ? EyeOff : Eye" size="14" /></template>
                        </n-button>
                      </template>
                    </n-input>
                    <n-tag size="small" type="success" v-if="serverSettings?.dataSource?.tqPasswordConfigured">已配置</n-tag>
                    <n-tag size="small" type="warning" v-else>未配置</n-tag>
                  </div>
                </div>
                <div class="setting-card-row">
                  <div class="row-label">Python 桥接端口</div>
                  <n-input-number v-model:value="serverSettingsUpdate.dataSource!.bridge_port" class="setting-input-number" />
                </div>
              </div>

              <label class="section-title">邮件服务基础配置 (SMTP)</label>
              <div class="setting-card" v-if="serverSettingsUpdate.email">
                <div class="setting-card-row is-switch-row">
                  <div class="row-label">
                    启用邮件通知服务
                    <Tip text="总开关：关闭后将暂停发送所有类型的邮件通知（包括信号类与实盘类）。" />
                  </div>
                  <n-switch v-model:value="serverSettingsUpdate.email.enabled" />
                </div>
                <div class="setting-card-row">
                  <div class="row-label">SMTP 服务器地址</div>
                  <n-input v-model:value="serverSettingsUpdate.email.smtp_host" placeholder="smtp.qq.com" class="setting-input-wide" />
                </div>
                <div class="setting-card-row">
                  <div class="row-label">SMTP 端口</div>
                  <n-input-number v-model:value="serverSettingsUpdate.email.smtp_port" class="setting-input-number" />
                </div>
                <div class="setting-card-row">
                  <div class="row-label">发件人账号</div>
                  <n-input v-model:value="serverSettingsUpdate.email.smtp_user" placeholder="user@example.com" class="setting-input-wide" />
                </div>
                <div class="setting-card-row">
                  <div class="row-label">授权码 / 密码</div>
                  <div class="password-row-wrap">
                    <n-input
                      v-model:value="newSmtpPassword"
                      :type="showSmtpPassword ? 'text' : 'password'"
                      placeholder="留空保持不变"
                      class="setting-input-wide"
                    >
                      <template #suffix>
                        <n-button quaternary circle size="tiny" @click="showSmtpPassword = !showSmtpPassword">
                          <template #icon><n-icon :component="showSmtpPassword ? EyeOff : Eye" size="14" /></template>
                        </n-button>
                      </template>
                    </n-input>
                    <n-tag size="small" type="success" v-if="serverSettings?.email?.smtpPasswordConfigured">已配置</n-tag>
                    <n-tag size="small" type="warning" v-else>未配置</n-tag>
                  </div>
                </div>
                <div class="setting-card-row">
                  <div class="row-label">接收邮箱</div>
                  <n-input v-model:value="serverSettingsUpdate.email.to" placeholder="recipient@example.com" class="setting-input-wide" />
                </div>
              </div>

              <label class="section-title">信号类邮件通知</label>
              <div class="setting-card" v-if="serverSettingsUpdate.email">
                <div class="setting-card-row is-switch-row">
                  <div class="row-label">
                    预警邮件提醒
                    <Tip text="当检测到候选形态或预计即将触发入场时发送邮件预警。" />
                  </div>
                  <n-switch v-model:value="serverSettingsUpdate.email.signal_warning_enabled" />
                </div>
                <div class="setting-card-row is-switch-row">
                  <div class="row-label">
                    入场触发邮件提醒
                    <Tip text="当行情满足条件并正式触发信号入场点时发送邮件通知。" />
                  </div>
                  <n-switch v-model:value="serverSettingsUpdate.email.signal_trigger_enabled" />
                </div>
                <div class="setting-card-row is-switch-row">
                  <div class="row-label">
                    收盘前预检测邮件提醒
                    <Tip text="在日盘/夜盘各节收盘前推演候选形态时发送邮件提示。" />
                  </div>
                  <n-switch v-model:value="serverSettingsUpdate.email.signal_preclose_enabled" />
                </div>
                <div class="setting-card-row is-switch-row">
                  <div class="row-label">
                    单K锤/针邮件提醒
                    <Tip text="扫描发现 15m 单K锤形态（下影锤/上影锤）或针形态时发送邮件通知。关闭后不再发送此类邮件，不影响其它邮件。" />
                  </div>
                  <n-switch v-model:value="serverSettingsUpdate.email.signal_single_bar_enabled" />
                </div>
                <div class="setting-card-row" v-if="serverSettingsUpdate.notify">
                  <div class="row-label">
                    信号报警评分阈值
                    <Tip text="仅当发现的新形态或触发信号评分达到该阈值时才发送邮件；设为 0 表示不设门槛全部发送。" />
                  </div>
                  <n-input-number
                    v-model:value="serverSettingsUpdate.notify.new_pattern_min_score"
                    :min="0"
                    :max="5"
                    :step="0.1"
                    :precision="1"
                    class="setting-input-number"
                    style="width: 180px"
                  />
                </div>
              </div>

              <label class="section-title">实盘类邮件通知</label>
              <div class="setting-card" v-if="serverSettingsUpdate.email">
                <div class="setting-card-row">
                  <div class="row-label">
                    关注实盘实例
                    <Tip text="选择需要推送开平仓提醒的实盘交易实例；支持选择多个实例；未选择任何实例时不发送实盘提醒。" />
                  </div>
                  <n-select
                    v-model:value="serverSettingsUpdate.email.trade_instances"
                    multiple
                    filterable
                    tag
                    placeholder="请选择实盘交易实例（如 default）"
                    :options="traderInstanceOptions"
                    class="setting-input-wide"
                  />
                </div>
                <div class="setting-card-row is-switch-row">
                  <div class="row-label">
                    实盘开仓提醒
                    <Tip text="当实盘委托成交开仓时发送邮件通知（包含实例、品种、信号编号、成交价、原定入场价、滑点、目标与止损点数及金额、风控比、当前账户资产概况）。" />
                  </div>
                  <n-switch v-model:value="serverSettingsUpdate.email.trade_open_enabled" />
                </div>
                <div class="setting-card-row is-switch-row">
                  <div class="row-label">
                    实盘平仓提醒
                    <Tip text="当实盘委托成交平仓时发送邮件通知（包含实例、品种、平仓原因、滑点、实际盈亏点数及金额、原定盈亏金额对比、当前账户资产概况）。" />
                  </div>
                  <n-switch v-model:value="serverSettingsUpdate.email.trade_close_enabled" />
                </div>
              </div>

              <label class="section-title">收盘前预检测与推演</label>
              <div class="setting-card" v-if="serverSettingsUpdate.preclose">
                <div class="setting-card-row is-switch-row">
                  <div class="row-label">
                    启用收盘前预检测
                    <Tip text="在日盘/夜盘各节收盘前对候选形态提前推演，仅供预警提示，不计入正式胜率。" />
                  </div>
                  <n-switch v-model:value="serverSettingsUpdate.preclose.enabled" />
                </div>
                <div class="setting-card-row">
                  <div class="row-label">
                    提前检测时间
                    <Tip text="在收盘前多少秒执行推演计算与提示。" />
                  </div>
                  <n-radio-group v-model:value="serverSettingsUpdate.preclose.lead_secs" :size="isMobile ? 'small' : 'medium'">
                    <n-radio-button :value="120">提前 2 分钟 (120s)</n-radio-button>
                    <n-radio-button :value="180">提前 3 分钟 (180s)</n-radio-button>
                  </n-radio-group>
                </div>
                <div class="setting-card-row">
                  <div class="row-label">
                    开盘后观察窗口（分钟）
                    <Tip text="下一交易节开盘后持续跟踪观察该推演信号表现的分钟数。" />
                  </div>
                  <n-input-number
                    v-model:value="serverSettingsUpdate.preclose.horizon_minutes"
                    :min="15"
                    :max="240"
                    :step="15"
                    class="setting-input-number"
                    style="width: 180px"
                  />
                </div>
              </div>

              <label class="section-title">服务端日志级别</label>
              <div class="setting-card" v-if="serverSettingsUpdate.log">
                <div class="setting-card-row">
                  <div class="row-label">
                    服务端日志级别
                    <Tip text="设置云端服务端进程的全局日志输出级别。" />
                  </div>
                  <n-select
                    v-model:value="serverSettingsUpdate.log.level"
                    :options="logLevels"
                    class="setting-input-number"
                    style="width: 180px"
                  />
                </div>
              </div>

              <label class="section-title">全局费用表（交易准入）</label>
              <div class="setting-card fee-schedule-card">
                <div class="setting-card-row">
                  <div class="row-label">
                    活动版本
                    <Tip text="费用表按版本不可变保存；更新会写入新版本，并自动下发到全部候选策略实例。" />
                  </div>
                  <div class="fee-schedule-meta">
                    <code>{{ feeSchedule?.version || '—' }}</code>
                    <span>来源 {{ feeSchedule?.source || '—' }} · 更新 {{ feeScheduleUpdatedAt }}</span>
                  </div>
                </div>
                <div class="setting-card-row fee-schedule-editor-row">
                  <div class="row-label">费率 JSON</div>
                  <div class="fee-schedule-actions">
                    <n-button size="small" secondary :loading="feeScheduleLoading" @click="loadFeeSchedule">重新加载</n-button>
                    <n-button size="small" secondary @click="formatFeeSchedule">格式化</n-button>
                  </div>
                </div>
                <n-input
                  v-model:value="feeScheduleText"
                  type="textarea"
                  class="fee-schedule-editor"
                  :autosize="{ minRows: 10, maxRows: 18 }"
                  placeholder='费用表 JSON，例如 {"id":"...","products":{...}}'
                />
                <div class="fee-schedule-foot">
                  <span class="fee-schedule-hint">改费率时请同时更新 JSON 里的 <code>id</code>（版本号）——同一版本号内容不可变。保存后立即写入新版本并自动下发到全部候选策略实例；在途条件单/持仓继续按各自冻结版本运行。</span>
                  <n-button type="primary" size="small" :loading="feeScheduleSaving" @click="saveFeeSchedule">
                    保存并下发到全部实例
                  </n-button>
                </div>
                <div v-if="feeScheduleResults.length" class="fee-schedule-results">
                  <div v-for="row in feeScheduleResults" :key="row.instance_id" class="fee-schedule-result">
                    <span class="fee-schedule-result-name">{{ row.name || row.instance_id }}</span>
                    <span class="fee-schedule-result-status" :class="`is-${row.status}`">{{ feeScheduleStatusLabel[row.status] || row.status }}</span>
                    <span class="fee-schedule-result-detail">{{ row.fee_version || row.detail || '' }}</span>
                  </div>
                </div>
              </div>

              <label class="section-title">全局交易日历（节假日风控）</label>
              <div class="setting-card fee-schedule-card">
                <div class="setting-card-row">
                  <div class="row-label">
                    活动版本
                    <Tip text="交易日历按版本不可变保存；P3 刷新时会自动派生 p3-10m- 前缀并将禁开/强平提前 10 分钟；B5 始终保持冻结日历。" />
                  </div>
                  <div class="fee-schedule-meta">
                    <code>{{ holidayCalendar?.version || '—' }}</code>
                    <span>来源 {{ holidayCalendar?.source || '—' }} · 更新 {{ holidayCalendarUpdatedAt }}</span>
                  </div>
                </div>
                <div class="setting-card-row">
                  <div class="row-label">覆盖范围</div>
                  <div class="fee-schedule-meta">
                    <span>{{ holidayCalendarCoverage }}</span>
                  </div>
                </div>
                <div class="setting-card-row fee-schedule-editor-row">
                  <div class="row-label">日历 JSON</div>
                  <div class="fee-schedule-actions">
                    <n-button size="small" secondary :loading="holidayCalendarLoading" @click="loadHolidayCalendar">重新加载</n-button>
                    <n-button size="small" secondary @click="formatHolidayCalendar">格式化</n-button>
                  </div>
                </div>
                <n-input
                  v-model:value="holidayCalendarText"
                  type="textarea"
                  class="fee-schedule-editor"
                  :autosize="{ minRows: 8, maxRows: 16 }"
                  placeholder='交易日历 JSON，例如 {"id":"holiday-windows-2026-2027-v1","coverage_start":"...","coverage_end":"...","windows":[...]}'
                />
                <div class="fee-schedule-foot">
                  <span class="fee-schedule-hint">修改日历时请同时更新 JSON 里的 <code>id</code>（勿使用 <code>p3-10m-</code> 前缀）。不会在启动时静默改写已有实例；可仅保存全局版本，或显式下发到非冻结实例（自动跳过 B5）。</span>
                  <div class="fee-schedule-actions">
                    <n-button size="small" secondary :loading="holidayCalendarSaving" @click="saveHolidayCalendar(false)">
                      仅保存全局版本
                    </n-button>
                    <n-button type="primary" size="small" :loading="holidayCalendarSaving" @click="saveHolidayCalendar(true)">
                      保存并下发（跳过 B5）
                    </n-button>
                  </div>
                </div>
                <div v-if="holidayCalendarResults.length" class="fee-schedule-results">
                  <div v-for="row in holidayCalendarResults" :key="row.instance_id" class="fee-schedule-result">
                    <span class="fee-schedule-result-name">{{ row.name || row.instance_id }}</span>
                    <span class="fee-schedule-result-status" :class="`is-${row.status}`">{{ feeScheduleStatusLabel[row.status] || row.status }}</span>
                    <span class="fee-schedule-result-detail">{{ row.calendar_version || row.detail || '' }}</span>
                  </div>
                </div>
              </div>
            </div>
          </n-scrollbar>

          <!-- 底部固定保存栏：固定在底部，不随内容滚动 -->
          <div class="tab-footer-bar" :class="{ 'is-mobile-footer': isMobile }">
            <div class="footer-tip">
              <n-text depth="3" style="font-size: 12px">
                配置版本: rev{{ serverSettings?.configRevision ?? 0 }}
              </n-text>
            </div>
            <n-button
              type="primary"
              :size="isMobile ? 'small' : 'medium'"
              :block="isMobile"
              :loading="savingServerSettings"
              @click="saveServerSettings"
            >
              <template #icon>
                <n-icon :component="DeviceFloppy" />
              </template>
              保存服务端设置
            </n-button>
          </div>
        </div>

        <div v-else class="tab-empty-tip">
          <n-spin size="medium" description="正在加载服务端设置..." />
        </div>
      </n-tab-pane>

      <!-- 4. 多端设备管理 (管理员) -->
      <n-tab-pane name="device_mgr" :disabled="!isAdmin">
        <template #tab>
          <div class="custom-tab-label">
            <span class="tab-icon"><n-icon :component="Devices" /></span>
            <span>设备管理</span>
          </div>
        </template>
        <div class="tab-pane-container">
          <n-scrollbar class="tab-scroll-area">
            <div class="tab-body-inner">
              <div style="display: flex; justify-content: space-between; align-items: center; margin-bottom: 12px">
                <label class="section-title" style="margin: 0">已配对终端设备</label>
                <n-button size="small" :loading="loadingDevices" @click="loadDevices">
                  <template #icon><n-icon :component="Refresh" /></template>
                  刷新设备
                </n-button>
              </div>
              <n-data-table
                :columns="deviceColumns"
                :data="deviceList"
                :loading="loadingDevices"
                size="small"
                :scroll-x="isMobile ? 560 : undefined"
                :pagination="{ pageSize: 10 }"
              />
            </div>
          </n-scrollbar>
        </div>
      </n-tab-pane>

      <!-- 5. 数据灾备与备份 (PC) -->
      <n-tab-pane name="backup">
        <template #tab>
          <div class="custom-tab-label">
            <span class="tab-icon"><n-icon :component="Database" /></span>
            <span>数据库备份</span>
          </div>
        </template>
        <div class="tab-pane-container">
          <n-scrollbar class="tab-scroll-area">
            <div class="tab-body-inner">
              <label class="section-title">数据库备份</label>
              <n-text depth="3">
                服务器每天 16:30 起在休市窗口生成快照，无需电脑在线。管理员客户端启动 3 分钟后，
                在北京时间 03:30–08:15、11:45–13:10、15:30–19:30 补下载。各窗口结束前 10 分钟停止发起新下载。
                快照包含主库和已登记的交易实例。启用凭据备份后，CTP 登录信息随快照加密保存，无需每次输入密码。
              </n-text>
              <div class="setting-card">
                <div class="setting-card-row">
                  <div class="row-label">备份目录位置</div>
                  <n-text depth="2" style="font-family: monospace; font-size: 13px; word-break: break-all;">
                    {{ backupStatus?.backup_dir || '加载中...' }}
                  </n-text>
                </div>
                <div class="setting-card-row">
                  <div class="row-label">本机最新快照</div>
                  <n-space align="center">
                    <n-tag :type="backupStatus?.last_error ? 'warning' : 'info'" size="small" round>
                      {{ backupStatus?.running ? '正在备份' : backupStatus?.last_backup_date ?? '暂无本地快照' }}
                    </n-tag>
                    <n-text depth="3" style="font-size: 12px">服务器和本机各保留最近 2 份，本机已有 {{ backupStatus?.backup_count ?? 0 }} 份</n-text>
                    <n-text v-if="backupStatus?.last_error" type="warning">{{ backupStatus.last_error }}</n-text>
                  </n-space>
                </div>
                <div class="setting-card-row">
                  <div class="row-label">备份操作</div>
                  <n-space>
                    <n-button type="primary" size="small" :loading="backingUp" :disabled="backupStatus?.running && !backingUp" @click="triggerBackup">
                      <template #icon><n-icon :component="Database" /></template>
                      {{ backingUp ? '正在备份与下载...' : '立即执行快照备份' }}
                    </n-button>
                    <n-button size="small" @click="openBackupDir">
                      <template #icon><n-icon :component="Folder" /></template>
                      打开备份目录
                    </n-button>
                  </n-space>
                </div>
              </div>
            </div>
          </n-scrollbar>
        </div>
      </n-tab-pane>

      <!-- 6. 服务运维控制 (管理员) -->
      <n-tab-pane name="ops" :disabled="!isAdmin">
        <template #tab>
          <div class="custom-tab-label">
            <span class="tab-icon"><n-icon :component="Shield" /></span>
            <span>服务运维</span>
          </div>
        </template>
        <div class="tab-pane-container">
          <n-scrollbar class="tab-scroll-area">
            <div class="tab-body-inner">
              <label class="section-title">受控服务重启</label>
              <div class="setting-card">
                <div class="setting-card-row">
                  <div class="row-label">
                    重启 ntrend 服务端
                    <Tip text="云端服务将完成当前正在进行的批处理后受控退出，由 systemd 守护进程安全拉起。" />
                  </div>
                  <n-button type="warning" size="small" :block="isMobile" :loading="restartingServer" @click="handleRestartServer">
                    重启服务端主进程
                  </n-button>
                </div>
                <div class="setting-card-row">
                  <div class="row-label">
                    单独重启天勤 Python 桥接
                    <Tip text="当行情连接卡死或需要重置天勤 Python 进程时使用。" />
                  </div>
                  <n-button size="small" :block="isMobile" :loading="restartingBridge" @click="handleRestartBridge">
                    重启天勤 Bridge
                  </n-button>
                </div>
              </div>
            </div>
          </n-scrollbar>
        </div>
      </n-tab-pane>

      <!-- 7. 品种精度设置 -->
      <n-tab-pane name="symbols">
        <template #tab>
          <div class="custom-tab-label">
            <span class="tab-icon"><n-icon :component="Ruler" /></span>
            <span>品种精度</span>
          </div>
        </template>
        <div class="tab-pane-container">
          <div class="symbol-table-header">
            <n-input
              v-model:value="symbolFilter"
              placeholder="搜索品种代码或名称..."
              clearable
              size="small"
              class="symbol-filter-input"
            />
            <span class="symbol-count">共 {{ filteredSymbols.length }} 个品种</span>
          </div>
          <n-scrollbar class="symbol-scroll-area">
            <div class="symbol-list">
              <div v-for="row in filteredSymbols" :key="row.code" class="symbol-item">
                <div class="symbol-info">
                  <span class="sym-code">{{ row.code }}</span>
                  <span class="sym-name">{{ row.name }}</span>
                  <span v-if="showVariety(row)" class="sym-variety">{{ row.variety }}</span>
                </div>
                <div class="symbol-tick-input">
                  <span class="tick-label">最小跳动</span>
                  <n-input-number
                    :value="row.tick_size"
                    :min="0"
                    :step="tickStep(row.tick_size)"
                    size="small"
                    style="width: 110px"
                    @update:value="(val) => onTickChange(row, val)"
                  />
                </div>
              </div>
            </div>
          </n-scrollbar>
        </div>
      </n-tab-pane>
    </n-tabs>
  </div>
</template>

<style scoped>
.settings-page {
  height: 100%;
  max-height: 100%;
  box-sizing: border-box;
  background: var(--n-color);
  padding: 12px 16px 12px 20px;
  overflow: hidden;
  display: flex;
  flex-direction: column;
}

.is-mobile-page {
  padding: 0 !important;
}

.pairing-alert-tip {
  margin-bottom: 14px;
  border-radius: 8px;
}

.pairing-tip-content {
  font-size: 12px;
  line-height: 1.6;
}

.tip-line code {
  background: rgba(0, 0, 0, 0.06);
  padding: 1px 4px;
  border-radius: 4px;
  font-size: 11px;
}

.setting-tabs {
  height: 100%;
  flex: 1;
  min-height: 0;
}

.setting-tabs :deep(.n-tabs-pane-wrapper) {
  height: 100%;
  overflow: hidden;
}

.setting-tabs :deep(.n-tab-pane) {
  height: 100%;
  box-sizing: border-box;
  padding: 0 !important;
  overflow: hidden;
}

.custom-tab-label {
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: 13px;
  padding: 4px 0;
  white-space: nowrap;
}

.tab-icon {
  display: flex;
  align-items: center;
  font-size: 16px;
}

.tab-pane-container {
  display: flex;
  flex-direction: column;
  height: 100%;
  overflow: hidden;
  box-sizing: border-box;
}

.tab-scroll-area {
  flex: 1;
  min-height: 0;
  height: 100%;
}

.tab-body-inner {
  padding: 12px 28px 28px 28px;
  max-width: 1080px;
  width: 100%;
  box-sizing: border-box;
}

.tab-footer-bar {
  flex-shrink: 0;
  display: flex;
  justify-content: space-between;
  align-items: center;
  padding: 12px 28px;
  max-width: 1080px;
  width: 100%;
  box-sizing: border-box;
  background: var(--n-color);
  border-top: 1px solid var(--n-border-color);
  z-index: 10;
}

.footer-tip {
  display: flex;
  align-items: center;
  gap: 8px;
}

.tab-empty-tip {
  display: flex;
  align-items: center;
  justify-content: center;
  height: 100%;
  min-height: 240px;
}

.section-title {
  display: block;
  font-size: 14px;
  font-weight: 600;
  margin: 16px 0 10px 0;
  color: var(--n-text-color);
}

.section-title:first-child {
  margin-top: 0;
}

.setting-card {
  border: 1px solid var(--n-border-color);
  border-radius: 8px;
  background: var(--n-card-color);
  padding: 4px 20px;
  margin-bottom: 16px;
  transition: border-color 0.2s;
}

.setting-card-row {
  display: flex;
  justify-content: space-between;
  align-items: center;
  gap: 20px;
  padding: 12px 0;
  border-bottom: 1px solid var(--n-border-color);
}

.setting-card-row:last-child {
  border-bottom: none;
}

/* 全局费用表 */
.fee-schedule-meta {
  display: flex;
  flex-direction: column;
  align-items: flex-end;
  gap: 2px;
  font-size: 12px;
  color: #64748b;
}
.fee-schedule-meta code {
  font-size: 12px;
  color: var(--n-text-color);
  word-break: break-all;
  text-align: right;
}
.fee-schedule-editor-row {
  padding-bottom: 8px;
}
.fee-schedule-actions {
  display: flex;
  gap: 8px;
}
.fee-schedule-editor {
  margin-bottom: 8px;
}
.fee-schedule-foot {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  flex-wrap: wrap;
  padding: 4px 0 10px;
}
.fee-schedule-hint {
  font-size: 12px;
  color: #64748b;
  line-height: 1.5;
  max-width: 560px;
}
.fee-schedule-results {
  border-top: 1px solid var(--n-border-color);
  padding-top: 8px;
  display: flex;
  flex-direction: column;
  gap: 4px;
}
.fee-schedule-result {
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: 12px;
}
.fee-schedule-result-name {
  min-width: 130px;
  font-weight: 600;
}
.fee-schedule-result-status.is-updated {
  color: #059669;
}
.fee-schedule-result-status.is-error {
  color: #dc2626;
}
.fee-schedule-result-status.is-skipped,
.fee-schedule-result-status.is-unchanged {
  color: #64748b;
}
.fee-schedule-result-detail {
  color: #94a3b8;
  word-break: break-all;
}

.password-row-wrap {
  display: flex;
  align-items: center;
  gap: 8px;
  max-width: 480px;
  width: 100%;
}

.password-row-wrap .setting-input-wide {
  flex: 1;
}

.setting-input-wide {
  width: 100% !important;
  max-width: 480px;
  min-width: 240px;
}

.setting-input-number {
  width: 100% !important;
  max-width: 200px;
  min-width: 120px;
}

.row-label {
  display: flex;
  align-items: center;
  gap: 6px;
  font-size: 13px;
  color: var(--n-text-color);
  flex-shrink: 0;
}

.tip-trigger-wrap {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  -webkit-tap-highlight-color: transparent;
  padding: 1px 3px;
  border-radius: 4px;
}

.tip-trigger-wrap:hover .help-icon,
.tip-trigger-wrap:active .help-icon {
  color: var(--n-primary-color, #2080f0);
}

.help-icon {
  color: var(--n-text-color-3);
  cursor: pointer;
  transition: color 0.15s ease;
}

.symbol-table-header {
  display: flex;
  justify-content: space-between;
  align-items: center;
  padding: 12px 28px 12px 28px;
  max-width: 1080px;
  width: 100%;
  box-sizing: border-box;
  flex-shrink: 0;
}

.symbol-filter-input {
  width: 280px;
  max-width: 100%;
}

.symbol-count {
  font-size: 12px;
  color: var(--n-text-color-3);
}

.symbol-scroll-area {
  flex: 1;
  min-height: 0;
  padding: 0 28px 28px 28px;
  max-width: 1080px;
  width: 100%;
  box-sizing: border-box;
}

.symbol-list {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(320px, 1fr));
  gap: 10px;
}

.symbol-item {
  display: flex;
  justify-content: space-between;
  align-items: center;
  padding: 10px 14px;
  border: 1px solid var(--n-border-color);
  border-radius: 6px;
  background: var(--n-card-color);
  transition: border-color 0.2s;
}

.symbol-item:hover {
  border-color: var(--n-primary-color);
}

.symbol-info {
  display: flex;
  align-items: center;
  gap: 10px;
}

.sym-code {
  font-weight: 600;
  font-family: monospace;
  font-size: 13px;
}

.sym-name {
  font-size: 13px;
}

.sym-variety {
  font-size: 12px;
  color: var(--n-text-color-3);
}

.symbol-tick-input {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-shrink: 0;
}

.tick-label {
  font-size: 12px;
  color: var(--n-text-color-3);
}

/* 移动端专属类样式（适配仿真与原生） */
.is-mobile-page .setting-tabs :deep(.n-tabs-nav) {
  padding: 0 6px;
  background: var(--n-color);
  border-bottom: 1px solid var(--n-border-color);
}

.is-mobile-page .setting-tabs :deep(.n-tabs-wrapper) {
  overflow-x: auto;
}

.is-mobile-page .custom-tab-label {
  gap: 4px;
  font-size: 12px;
  padding: 4px 2px;
}

.is-mobile-page .tab-body-inner {
  padding: 8px 12px 28px 12px;
}

.is-mobile-page .setting-card {
  padding: 4px 12px;
  margin-bottom: 12px;
}

.is-mobile-page .setting-card-row {
  flex-direction: column;
  align-items: stretch;
  gap: 8px;
  padding: 10px 0;
}

.is-mobile-page .setting-card-row.is-switch-row {
  flex-direction: row;
  justify-content: space-between;
  align-items: center;
}

.is-mobile-page .row-label {
  font-size: 13px;
  width: 100%;
  justify-content: flex-start;
}

.is-mobile-page .setting-input-wide,
.is-mobile-page .setting-input-number {
  width: 100% !important;
  max-width: 100% !important;
  min-width: 0 !important;
}

.is-mobile-page .tab-footer-bar {
  padding: 10px 12px;
  flex-direction: column;
  gap: 8px;
  align-items: stretch;
}

.is-mobile-page .tab-footer-bar .footer-tip {
  justify-content: center;
}

.is-mobile-page .password-row-wrap {
  max-width: 100%;
}

.is-mobile-page .symbol-table-header {
  padding: 8px 12px;
  flex-direction: column;
  align-items: stretch;
  gap: 8px;
}

.is-mobile-page .symbol-filter-input {
  width: 100% !important;
  max-width: 100% !important;
}

.is-mobile-page .symbol-scroll-area {
  padding: 0 12px 20px 12px;
}

.is-mobile-page .symbol-list {
  grid-template-columns: 1fr;
  gap: 8px;
}

.is-mobile-page .symbol-item {
  padding: 8px 12px;
}

/* 屏幕媒体查询（保证任何<=768px宽度自动生效） */
@media (max-width: 768px) {
  .settings-page {
    padding: 0 !important;
  }
  .setting-tabs :deep(.n-tabs-nav) {
    padding: 0 6px;
    background: var(--n-color);
    border-bottom: 1px solid var(--n-border-color);
  }
  .setting-tabs :deep(.n-tabs-wrapper) {
    overflow-x: auto;
  }
  .custom-tab-label {
    gap: 4px;
    font-size: 12px;
    padding: 4px 2px;
  }
  .tab-body-inner {
    padding: 8px 12px 28px 12px;
  }
  .setting-card {
    padding: 4px 12px;
    margin-bottom: 12px;
  }
  .setting-card-row {
    flex-direction: column;
    align-items: stretch;
    gap: 8px;
    padding: 10px 0;
  }
  .setting-card-row.is-switch-row {
    flex-direction: row;
    justify-content: space-between;
    align-items: center;
  }
  .row-label {
    font-size: 13px;
    width: 100%;
    justify-content: flex-start;
  }
  .setting-input-wide,
  .setting-input-number {
    width: 100% !important;
    max-width: 100% !important;
    min-width: 0 !important;
  }
  .tab-footer-bar {
    padding: 10px 12px;
    flex-direction: column;
    gap: 8px;
    align-items: stretch;
  }
  .tab-footer-bar .footer-tip {
    justify-content: center;
  }
  .password-row-wrap {
    max-width: 100%;
  }
  .symbol-table-header {
    padding: 8px 12px;
    flex-direction: column;
    align-items: stretch;
    gap: 8px;
  }
  .symbol-filter-input {
    width: 100% !important;
    max-width: 100% !important;
  }
  .symbol-scroll-area {
    padding: 0 12px 20px 12px;
  }
  .symbol-list {
    grid-template-columns: 1fr;
    gap: 8px;
  }
  .symbol-item {
    padding: 8px 12px;
  }
}
</style>

