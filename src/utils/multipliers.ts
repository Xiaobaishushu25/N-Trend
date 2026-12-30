import { reactive } from 'vue'
export interface SpecRow {
 symbol:string; instrument:string; contract:string; tick:number; multiple:number|null
 configured:number; status:string; day:string; version:number; sources:SpecSource[]
}
export interface SpecSource { source:string; day:string; tick:number; multiple:number; at:number }
export interface SpecData {items:SpecRow[];defaults:Record<string,{tick:number;multiple:number}>}
export const DEFAULT_MULTIPLIERS = reactive<Record<string,number>>({})
export const DEFAULT_TICKS = reactive<Record<string,number>>({})
export const specRows = reactive<SpecRow[]>([])
export function installSpecs(data:SpecData) {
 const ticks:Record<string,number>={}, mult:Record<string,number>={}
 for(const [code,s] of Object.entries(data.defaults)){
   ticks[code]=s.tick
   mult[code]=s.multiple
 }
 for(const r of data.items){
   const id=r.contract.split('.')[1]?.toUpperCase()
   if(!id || r.status==='pending') continue
   if(r.status==='conflict'){
     for(const key of [id,r.symbol.toUpperCase()]){
       ticks[key]=Number.NaN
       mult[key]=Number.NaN
     }
     continue
   }
   for(const key of [id,r.symbol.toUpperCase()]){
     ticks[key]=r.tick
     if(r.multiple) mult[key]=r.multiple
   }
 }
 for(const key of Object.keys(DEFAULT_MULTIPLIERS)) if(!(key in mult)) delete DEFAULT_MULTIPLIERS[key]
 for(const key of Object.keys(DEFAULT_TICKS)) if(!(key in ticks)) delete DEFAULT_TICKS[key]
 Object.assign(DEFAULT_TICKS,ticks)
 Object.assign(DEFAULT_MULTIPLIERS,mult)
 specRows.splice(0,specRows.length,...data.items)
}
/** 提取代码前缀字母（如 CF0 -> CF, RB2501 -> RB, MA0 -> MA） */
export function getSymbolPrefix(symbol: string): string {
  if (!symbol) return ''
  const m = symbol.match(/^[A-Za-z]+/)
  return m ? m[0].toUpperCase() : symbol.toUpperCase()
}

/** 获取合约乘数 */
export function getSymbolMultiplier(symbol: string, _variety?: string): number {
  const prefix = getSymbolPrefix(symbol)
  return DEFAULT_MULTIPLIERS[(symbol||'').toUpperCase()] ?? DEFAULT_MULTIPLIERS[prefix] ?? Number.NaN
}

export interface TradePnlResult {
  points: number
  amount: number
  pct: number
  isWin: boolean
}

/**
 * 计算单笔交易的点数与金额盈亏
 */
export function calcTradePnl(
  direction: string,
  entryPrice: number,
  exitPrice: number,
  symbol: string,
  lots: number = 1,
): TradePnlResult {
  const dir = direction === 'up' || direction === 'buy' || direction === 'long' ? 1 : -1
  const points = (exitPrice - entryPrice) * dir
  const multiplier = getSymbolMultiplier(symbol)
  const amount = points * multiplier * lots
  const pct = entryPrice > 0 ? (points / entryPrice) * 100 : 0
  const isWin = points > 0

  return {
    points,
    amount,
    pct,
    isWin,
  }
}

/**
 * 格式化点数展示（带正负号与一位小数）
 */
export function formatPnlPoints(points: number | null | undefined): string {
  if (points == null || Number.isNaN(points)) return '—'
  const sign = points > 0 ? '+' : ''
  const dec = Number.isInteger(points) ? points.toFixed(0) : points.toFixed(1)
  return `${sign}${dec} 点`
}

/**
 * 格式化金额展示（人民币元，带千分位与正负号）
 */
export function formatPnlAmount(
  amount: number | null | undefined,
  options?: { decimals?: number; autoWan?: boolean },
): string {
  if (amount == null || Number.isNaN(amount)) return '—'
  const abs = Math.abs(amount)
  const sign = amount > 0 ? '+' : amount < 0 ? '-' : ''
  const decimals = options?.decimals
  const autoWan = options?.autoWan ?? (decimals == null)

  if (autoWan && abs >= 10000) {
    const wanFormatted = (abs / 10000).toFixed(2) + ' 万'
    return `${sign}¥${wanFormatted}`
  }

  const numFormatted = decimals != null
    ? abs.toLocaleString('zh-CN', { minimumFractionDigits: decimals, maximumFractionDigits: decimals })
    : Math.round(abs).toLocaleString('zh-CN')

  return `${sign}¥${numFormatted}`
}

/**
 * 计算平仓记录的金额盈亏（元）
 */
export function calcTradeRecordPnlAmount(
  instrumentIdOrSymbol: string,
  realizedPnlPts: number,
  volume: number = 1,
): number {
  const mult = getSymbolMultiplier(instrumentIdOrSymbol)
  return (realizedPnlPts || 0) * mult * (volume || 1)
}

export function getSymbolTick(symbol: string): number {
  const prefix = getSymbolPrefix(symbol)
  return DEFAULT_TICKS[(symbol||'').toUpperCase()] ?? DEFAULT_TICKS[prefix] ?? Number.NaN
}

export interface SlippageInfo {
  diffPts: number
  ticks: number
  isAdverse: boolean
  label: string
}

export function calcSlippage(
  fillPrice: number,
  plannedPrice: number,
  direction: string,
  instrumentIdOrSymbol: string = '',
): SlippageInfo {
  const isBuy = direction === 'up' || direction === 'buy' || direction === 'long'
  const tick = getSymbolTick(instrumentIdOrSymbol)
  const adversePts = isBuy ? (fillPrice - plannedPrice) : (plannedPrice - fillPrice)
  const diffPts = Math.abs(fillPrice - plannedPrice)
  if (!(tick > 0)) return {diffPts, ticks:0, isAdverse:adversePts>0, label: '合约跳动待核验'}
  const ticks = Math.round(diffPts / tick)
  const isAdverse = adversePts > 1e-4

  let label = ''
  if (Math.abs(adversePts) < 1e-4) {
    label = '零滑点'
  } else if (isAdverse) {
    label = `不利滑点 ${diffPts.toFixed(1)}点 (${ticks}跳)`
  } else {
    label = `有利滑点 ${diffPts.toFixed(1)}点 (${ticks}跳)`
  }

  return {
    diffPts: adversePts,
    ticks,
    isAdverse,
    label,
  }
}

/**
 * 格式化 R 倍数
 */
export function formatRMultiple(r: number | null | undefined): string {
  if (r == null || Number.isNaN(r)) return '—'
  const sign = r >= 0 ? '+' : ''
  return `${sign}${r.toFixed(2)}R`
}


