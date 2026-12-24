import type { EnergyRegime } from '../types'

/** 与后端 crates/n-core/src/storage/energy_regime/forward.rs 中 FIXED 保持一致 */
export const ENERGY_FIXED_THRESHOLD = 0.22652695834972625

/** 核心能化八品种篮子（仅此八品种写入 peers_pct 与 V2 触发记录） */
export const ENERGY_BASKET = ['BU0', 'EB0', 'EG0', 'MA0', 'PP0', 'L0', 'V0', 'SA0'] as const

export const ENERGY_NAMES: Record<string, string> = {
  BU0: '沥青',
  EB0: '苯乙烯',
  EG0: '乙二醇',
  MA0: '甲醇',
  PP0: '聚丙烯',
  L0: '塑料',
  V0: 'PVC',
  SA0: '纯碱',
}

export type EnergyDirection = 'up' | 'down'

/** 按与后端 forward::regime 一致的规则计算 高顺/高逆/低顺/低逆/高平/低平 */
export function energyRegimeLabel(
  efficiency: number | null | undefined,
  peerPct: number | null | undefined,
  direction: EnergyDirection,
): string | null {
  if (typeof efficiency !== 'number' || !Number.isFinite(efficiency)) return null
  if (typeof peerPct !== 'number' || !Number.isFinite(peerPct)) return null
  const level = efficiency >= ENERGY_FIXED_THRESHOLD ? '高' : '低'
  if (peerPct === 0) return `${level}平`
  const aligned = (peerPct > 0) === (direction === 'up')
  return `${level}${aligned ? '顺' : '逆'}`
}

/**
 * 8 个品种各自剔除自身后的等权均值再求平均，数学上严格等于 8 品种等权板块 23 根累计收益均值。
 * 仅当篮子 8 个品种齐全时返回数值。
 */
export function energyBasketPct(peersPct?: Record<string, number> | null): number | null {
  if (!peersPct) return null
  let sum = 0
  for (const sym of ENERGY_BASKET) {
    const v = peersPct[sym]
    if (typeof v !== 'number' || !Number.isFinite(v)) return null
    sum += v
  }
  return sum / ENERGY_BASKET.length
}

export function formatSignedPct(val: number, digits = 2): string {
  const sign = val > 0 ? '+' : ''
  return `${sign}${val.toFixed(digits)}%`
}

export function legacyStatusLabel(snapshot?: EnergyRegime | null): string {
  switch (snapshot?.status) {
    case 'risk': return '反转震荡'
    case 'normal': return '未触发'
    case 'unavailable': return '数据不足'
    default: return '未记录'
  }
}
