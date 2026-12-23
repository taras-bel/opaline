//! Analytics: invocation telemetry, success rates, staleness — the
//! long-term memory of how skills actually perform.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

/// Skill Analytics — tracks usage, effectiveness, telemetry.
/// Phase 5: Analytics/Telemetry.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct SkillAnalytics {
    /// Per-skill invocation records.
    pub invocations: HashMap<String, Vec<InvocationRecord>>,
    /// Aggregate stats per skill.
    pub stats: HashMap<String, SkillStats>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InvocationRecord {
    pub timestamp: u64,
    pub session_id: String,
    pub success: bool,
    pub duration_ms: u64,
    pub error: Option<String>,
    pub context: HashMap<String, String>, // arbitrary context (task type, etc.)
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct SkillStats {
    pub total_invocations: u64,
    pub successful_invocations: u64,
    pub failed_invocations: u64,
    pub total_duration_ms: u64,
    pub avg_duration_ms: u64,
    pub last_used: Option<u64>,
    pub success_rate: f64,
}

impl SkillAnalytics {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a skill invocation.
    pub fn record(&mut self, slug: &str, record: InvocationRecord) {
        self.invocations.entry(slug.to_string()).or_default().push(record.clone());
        self.update_stats(slug, &record);
    }

    fn update_stats(&mut self, slug: &str, record: &InvocationRecord) {
        let stats = self.stats.entry(slug.to_string()).or_default();
        stats.total_invocations += 1;
        stats.total_duration_ms += record.duration_ms;
        stats.avg_duration_ms = stats.total_duration_ms / stats.total_invocations;
        stats.last_used = Some(record.timestamp);
        if record.success {
            stats.successful_invocations += 1;
        } else {
            stats.failed_invocations += 1;
        }
        stats.success_rate = stats.successful_invocations as f64 / stats.total_invocations as f64;
    }

    /// Get stats for a skill.
    pub fn get_stats(&self, slug: &str) -> Option<&SkillStats> {
        self.stats.get(slug)
    }

    /// Get all stats sorted by usage (most used first).
    pub fn top_skills(&self, limit: usize) -> Vec<(String, &SkillStats)> {
        let mut skills: Vec<_> = self.stats.iter().map(|(k, v)| (k.clone(), v)).collect();
        skills.sort_by(|a, b| b.1.total_invocations.cmp(&a.1.total_invocations));
        skills.into_iter().take(limit).collect()
    }

    /// Get skills with low success rate (needs attention).
    pub fn problematic_skills(&self, threshold: f64) -> Vec<(String, &SkillStats)> {
        self.stats.iter()
            .filter(|(_, s)| s.success_rate < threshold && s.total_invocations > 5)
            .map(|(k, v)| (k.clone(), v))
            .collect()
    }

    /// Get skills not used recently (candidates for deprecation).
    pub fn stale_skills(&self, days: u64) -> Vec<(String, &SkillStats)> {
        let cutoff = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() - days * 86400;
        self.stats.iter()
            .filter(|(_, s)| s.last_used.map_or(true, |t| t < cutoff))
            .map(|(k, v)| (k.clone(), v))
            .collect()
    }

    /// Export analytics as JSON for external tooling.
    pub fn export_json(&self) -> Result<String> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    /// Save analytics to disk.
    pub fn save(&self, path: &Path) -> Result<()> {
        let json = self.export_json()?;
        fs::write(path, json)?;
        Ok(())
    }

    /// Load analytics from disk.
    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::new());
        }
        let json = fs::read_to_string(path)?;
        Ok(serde_json::from_str(&json)?)
    }
}
