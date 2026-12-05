import { defineStore } from 'pinia'
import { api } from '../services/api'
import type { V2ModelRow, V2PredictionRow, V2ReportBundle } from '../types'

/**
 * 概率模型诊断独立于复盘快照：只保存模型清单、报告与预测。
 * 旧 0–5 分统计已随复盘中心总览退场，不再在这里重复请求 /review/stats。
 */
export const useReviewModelsStore = defineStore('review-models', {
  state: () => ({
    models: [] as V2ModelRow[],
    report: null as V2ReportBundle | null,
    predictions: [] as V2PredictionRow[],
    selectedModel: '',
    /** 复盘 K 线评分列使用全模型预测，与面板选中的模型分开保存。 */
    marketPredictions: [] as V2PredictionRow[],
    loading: false,
    refreshing: false,
    error: '',
  }),
  actions: {
    async load() {
      if (this.loading) return
      this.loading = true
      this.error = ''
      try {
        const [models, report] = await Promise.all([
          api.getV2Models().catch(() => [] as V2ModelRow[]),
          api.getV2Report().catch(() => null as unknown as V2ReportBundle),
        ])
        this.models = models ?? []
        this.report = report ?? null
        if (!this.models.some((model) => model.model_id === this.selectedModel)) {
          this.selectedModel =
            this.models.find((model) => model.model_id.startsWith('logistic-'))?.model_id ??
            this.models[0]?.model_id ??
            ''
        }
        await this.loadPredictions()
      } catch (error) {
        this.error = String(error)
      } finally {
        this.loading = false
      }
    },
    async loadPredictions(modelId?: string) {
      if (modelId !== undefined) this.selectedModel = modelId
      try {
        this.predictions = await api.getV2Predictions(this.selectedModel || null)
      } catch {
        this.predictions = []
      }
    },
    /** 供 ChartView 的评分列使用：不改变面板选中的模型。 */
    async loadMarketPredictions() {
      try {
        this.marketPredictions = await api.getV2Predictions(null)
      } catch {
        this.marketPredictions = []
      }
    },
    async refresh() {
      this.refreshing = true
      try {
        await this.load()
        await this.loadMarketPredictions()
      } finally {
        this.refreshing = false
      }
    },
  },
})
