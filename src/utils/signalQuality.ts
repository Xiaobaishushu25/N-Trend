import type { SignalQualityDto } from '../types'

export function qualityNumber(quality: SignalQualityDto | null | undefined): number | null {
  const value = quality?.quality_score
  return quality?.status === 'ok' && typeof value === 'number' && Number.isFinite(value) ? value : null
}

/** Presentation only: unknown scores stay last; ties retain the existing order. */
export function compareQuality(a: SignalQualityDto | null | undefined, b: SignalQualityDto | null | undefined): number {
  const left = qualityNumber(a), right = qualityNumber(b)
  if (left == null) return right == null ? 0 : 1
  if (right == null) return -1
  return right - left
}

export function qualityText(value: number | null | undefined, digits = 1): string {
  return typeof value === 'number' && Number.isFinite(value) ? value.toFixed(digits) : '—'
}

/** Display-only color marker; never an execution or sizing input. */
export function isV3MidFavorable(quality: SignalQualityDto | null | undefined): boolean {
  const total = quality?.v3?.v3_clean
  const b1 = quality?.v3?.factor_scores?.[2]
  return typeof total === 'number' && Number.isFinite(total)
    && typeof b1 === 'number' && Number.isFinite(b1)
    && total >= 38 && total < 50 && b1 < 50
}
