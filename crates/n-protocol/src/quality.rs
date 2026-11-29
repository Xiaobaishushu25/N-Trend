//! Additive display-only contract; never an execution or probability input.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct QualityContribution {
    pub name: String,
    pub score: f64,
    pub weight: f64,
    pub contribution: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct V3ScoreDto {
    pub version: String,
    pub v3_clean: Option<f64>,
    pub v3_equal: Option<f64>,
    pub v3_two_factor: Option<f64>,
    pub factor_scores: [Option<f64>; 4],
    pub b_decay_observed: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SignalQualityDto {
    pub event_id: i64,
    pub event_key: String,
    pub warning_ts: String,
    pub timeframe: String,
    pub feature_version: String,
    pub rules_version: String,
    pub parameter_hash: String,
    pub input_hash: String,
    pub origin: String,
    pub status: String,
    pub morphology_score: Option<f64>,
    pub space_score: Option<f64>,
    pub quality_score: Option<f64>,
    pub trend_score: Option<f64>,
    pub a_score: Option<f64>,
    pub b_score: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub v3: Option<V3ScoreDto>,
    pub features: BTreeMap<String, Option<f64>>,
    pub contributions: Vec<QualityContribution>,
    pub explanations: Vec<String>,
    pub flags: Vec<String>,
}

/// Frozen v2 research candidate, presented beside v1 without changing execution.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ReviewScoreDto {
    pub candidate_version: String,
    pub status: String,
    pub morphology_score: Option<f64>,
    pub quality_score: Option<f64>,
    pub a_score: Option<f64>,
    pub b_score: Option<f64>,
    pub levels_score: Option<f64>,
    pub levels_partial: bool,
    pub explanations: Vec<String>,
    pub evidence: Option<serde_json::Value>,
}
