import { getSymbolPrefix } from './multipliers'

export interface SectorMeta {
  id: string
  label: string
  color: string
  rank: number
}

interface SectorDefinition {
  id: string
  label: string
  color: string
  prefixes: readonly string[]
}

/**
 * 7 大板块归属与组内顺序定义（覆盖线上 32 个关注品种，一品种仅属一板块）：
 * - 能化（10）：后续 C 方案统一环境指标目标成分
 * - 两碱 · 玻璃（3）、油脂 · 油料（5）：待研究环境指标
 * - 未列入的品种自动落入「其他」，并保持原有相对顺序
 *
 * 注意：仅更新前端板块展示与排序，后端 V2 环境指标计算口径保持不变。
 */
export const SECTOR_DEFINITIONS: readonly SectorDefinition[] = [
  {
    id: 'energy_chem',
    label: '能化',
    color: '#d97706',
    prefixes: ['PP', 'L', 'MA', 'EG', 'EB', 'PX', 'TA', 'BU', 'FU', 'V'],
  },
  {
    id: 'alkali_glass',
    label: '两碱 · 玻璃',
    color: '#7c3aed',
    prefixes: ['SA', 'FG', 'SH'],
  },
  {
    id: 'other_chem',
    label: '其他化工',
    color: '#0891b2',
    prefixes: ['UR', 'SP'],
  },
  {
    id: 'ferrous',
    label: '黑色 · 合金',
    color: '#334155',
    prefixes: ['RB', 'SF', 'SM', 'SS'],
  },
  {
    id: 'metals_new',
    label: '有色 · 新能源',
    color: '#b45309',
    prefixes: ['PB', 'SI', 'AO'],
  },
  {
    id: 'oilseeds',
    label: '油脂 · 油料',
    color: '#0f766e',
    prefixes: ['B', 'M', 'Y', 'OI', 'A'],
  },
  {
    id: 'other_agri',
    label: '其他农产品',
    color: '#16a34a',
    prefixes: ['C', 'SR', 'CF', 'CJ', 'JD'],
  },
]

const OTHER_SECTOR: SectorMeta = {
  id: 'other',
  label: '其他',
  color: '#94a3b8',
  rank: SECTOR_DEFINITIONS.length,
}

const PREFIX_LOOKUP = new Map<string, { meta: SectorMeta; itemRank: number }>()
SECTOR_DEFINITIONS.forEach((def, sectorRank) => {
  const meta: SectorMeta = {
    id: def.id,
    label: def.label,
    color: def.color,
    rank: sectorRank,
  }
  def.prefixes.forEach((prefix, itemRank) => {
    PREFIX_LOOKUP.set(prefix, { meta, itemRank })
  })
})

export function getSymbolSector(code: string): SectorMeta {
  const prefix = getSymbolPrefix(code)
  return PREFIX_LOOKUP.get(prefix)?.meta ?? OTHER_SECTOR
}

/**
 * 稳定按板块顺序重排代码数组：
 * 板块顺序 → 组内定义顺序 → 原始相对顺序
 */
export function sortCodesBySector(codes: readonly string[]): string[] {
  return codes
    .map((code, index) => {
      const hit = PREFIX_LOOKUP.get(getSymbolPrefix(code))
      return {
        code,
        sectorRank: hit?.meta.rank ?? OTHER_SECTOR.rank,
        itemRank: hit?.itemRank ?? Number.MAX_SAFE_INTEGER,
        index,
      }
    })
    .sort((a, b) =>
      a.sectorRank - b.sectorRank
      || a.itemRank - b.itemRank
      || a.index - b.index,
    )
    .map((entry) => entry.code)
}

/** 按已保存顺序对齐当前品种集合：保留有效旧顺序，忽略已移除品种，新加入品种追加到末尾 */
export function reconcileOrder(
  currentCodes: readonly string[],
  savedOrder?: readonly string[],
): string[] {
  if (!savedOrder?.length) return [...currentCodes]
  const currentSet = new Set(currentCodes)
  const seen = new Set<string>()
  const result: string[] = []
  for (const code of savedOrder) {
    if (currentSet.has(code) && !seen.has(code)) {
      seen.add(code)
      result.push(code)
    }
  }
  for (const code of currentCodes) {
    if (!seen.has(code)) {
      seen.add(code)
      result.push(code)
    }
  }
  return result
}
