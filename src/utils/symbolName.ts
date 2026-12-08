import type { SymbolRow } from '../types'

/**
 * 品种本名：去掉"连续 / 指数 / 主力 / 当月"这类合约后缀。
 * 例：螺纹钢连续 → 螺纹钢；沪深300指数期货连续 → 沪深300指数期货。
 */
export function symbolDisplayName(name?: string): string {
  return (name || '').replace(/(连续|指数|主力|当月)$/, '').trim()
}

/** 代码 → 品种中文名。优先用 name，缺失时退回 variety；与代码相同的忽略。 */
export function buildSymbolNameMap(rows: SymbolRow[]): Map<string, string> {
  const map = new Map<string, string>()
  for (const row of rows) {
    const name = symbolDisplayName(row.name) || symbolDisplayName(row.variety)
    if (name && name !== row.code) map.set(row.code, name)
  }
  return map
}
