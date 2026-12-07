//! A project's autonomy setting (ADR 0106 point 1, ADR 0107): a hashed,
//! versioned record only a person writes that tells the runtime's steward how
//! far it may go on its own. Every limit the steward obeys is a field here
//! with a default (the ADR 0106 amendment's liquid rules); none is compiled
//! into the steward.
use crate::{hash_value, DomainError};
use serde::{Deserialize, Serialize};

pub const AUTONOMY_SCHEMA: &str = "luuna-autonomy/1";

/// How far the steward goes on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutonomyLevel {
    /// The steward does nothing.
    Off,
    /// The steward asks before it starts anything.
    #[default]
    Ask,
    /// The steward prepares plans and proposes them; a person approves.
    Propose,
    /// The steward runs what the standing approval policy allows.
    Run,
}

impl AutonomyLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Ask => "ask",
            Self::Propose => "propose",
            Self::Run => "run",
        }
    }
}

fn default_schema() -> String {
    AUTONOMY_SCHEMA.to_owned()
}
fn default_pick_up() -> Vec<String> {
    vec!["all".to_owned()]
}
fn default_max_concurrent() -> u32 {
    1
}
fn default_max_new_per_day() -> u32 {
    20
}
fn default_max_cycles_per_ticket() -> u32 {
    3
}
fn default_failure_pause_threshold() -> u32 {
    3
}
fn default_max_approved_unstarted() -> u32 {
    2
}

/// The setting a person writes (`schemas/autonomy.schema.json`). Omitted
/// fields other than `schema` take their defaults, so the hash is over the complete setting.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutonomySetting {
    pub schema: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub level: AutonomyLevel,
    /// Ticket labels the steward picks up, or `["all"]`.
    #[serde(default = "default_pick_up")]
    pub pick_up: Vec<String>,
    #[serde(default = "default_max_concurrent")]
    pub max_concurrent: u32,
    #[serde(default = "default_max_new_per_day")]
    pub max_new_per_day: u32,
    #[serde(default = "default_max_cycles_per_ticket")]
    pub max_cycles_per_ticket: u32,
    #[serde(default = "default_failure_pause_threshold")]
    pub failure_pause_threshold: u32,
    #[serde(default = "default_max_approved_unstarted")]
    pub max_approved_unstarted: u32,
    /// Hours between explorations; 0 never explores.
    #[serde(default)]
    pub explore_every_hours: u32,
    /// The run recipe the steward watches, when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watch: Option<String>,
    #[serde(default)]
    pub paused: bool,
    /// `HH:MM-HH:MM` in the runtime's local time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_hours: Option<String>,
    /// `HH:MM` times at which open questions are gathered into one digest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question_digest: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub models_allowed: Option<Vec<String>>,
    /// Workflow timeout; omitted means baseline-sized (at least one hour).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_timeout_seconds: Option<u64>,
    /// Workflow dollars, independent of scouting (default $1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_cost_usd: Option<f64>,
    /// Workflow attempts, independent of scout count (default 3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_attempts: Option<u32>,
    /// US dollars per day.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daily_spend_cap: Option<f64>,
}

impl Default for AutonomySetting {
    fn default() -> Self {
        Self {
            schema: default_schema(),
            enabled: false,
            level: AutonomyLevel::default(),
            pick_up: default_pick_up(),
            max_concurrent: default_max_concurrent(),
            max_new_per_day: default_max_new_per_day(),
            max_cycles_per_ticket: default_max_cycles_per_ticket(),
            failure_pause_threshold: default_failure_pause_threshold(),
            max_approved_unstarted: default_max_approved_unstarted(),
            explore_every_hours: 0,
            watch: None,
            paused: false,
            quiet_hours: None,
            question_digest: None,
            models_allowed: None,
            daily_spend_cap: None,
            plan_timeout_seconds: None,
            plan_cost_usd: None,
            plan_attempts: None,
        }
    }
}

fn clock(value: &str) -> bool {
    let b = value.as_bytes();
    b.len() == 5
        && b[2] == b':'
        && b[..2].iter().chain(&b[3..]).all(u8::is_ascii_digit)
        && value[..2].parse::<u32>().is_ok_and(|h| h < 24)
        && value[3..].parse::<u32>().is_ok_and(|m| m < 60)
}

fn label(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 128 && !value.chars().any(char::is_control)
}

fn unique(items: &[String]) -> bool {
    items
        .iter()
        .collect::<std::collections::BTreeSet<_>>()
        .len()
        == items.len()
}

impl AutonomySetting {
    /// Shape checks.
    pub fn validate(&self) -> Result<(), DomainError> {
        let invalid = |m: &str| Err(DomainError::Invalid(format!("autonomy setting: {m}")));
        if self.schema != AUTONOMY_SCHEMA {
            return invalid("schema must be luuna-autonomy/1");
        }
        if self.pick_up.is_empty() || self.pick_up.len() > 64 {
            return invalid("pick_up must list 1 to 64 labels, or [\"all\"]");
        }
        if !self.pick_up.iter().all(|l| label(l)) || !unique(&self.pick_up) {
            return invalid("pick_up labels must be non-empty and must not repeat");
        }
        if self.pick_up.len() > 1 && self.pick_up.iter().any(|l| l == "all") {
            return invalid("\"all\" must be the only pick_up entry");
        }
        if self.max_concurrent == 0 || self.max_concurrent > 64 {
            return invalid("max_concurrent must be 1 to 64");
        }
        if self.max_cycles_per_ticket == 0 || self.failure_pause_threshold == 0 {
            return invalid("max_cycles_per_ticket and failure_pause_threshold must be at least 1");
        }
        if self.max_new_per_day > 10_000 || self.max_approved_unstarted > 1_000 {
            return invalid("max_new_per_day or max_approved_unstarted is too large");
        }
        if self.explore_every_hours > 24 * 366 {
            return invalid("explore_every_hours must be at most a year");
        }
        if let Some(watch) = &self.watch {
            if !label(watch) {
                return invalid("watch must name a run recipe");
            }
        }
        if let Some(quiet) = &self.quiet_hours {
            match quiet.split_once('-') {
                Some((from, to)) if clock(from) && clock(to) && from != to => {}
                _ => return invalid("quiet_hours must be \"HH:MM-HH:MM\""),
            }
        }
        if let Some(times) = &self.question_digest {
            if times.is_empty() || times.len() > 24 || !times.iter().all(|t| clock(t)) {
                return invalid("question_digest must list 1 to 24 \"HH:MM\" times");
            }
            if !unique(times) {
                return invalid("question_digest times must not repeat");
            }
        }
        if let Some(models) = &self.models_allowed {
            if models.is_empty()
                || models.len() > 64
                || !models.iter().all(|m| label(m))
                || !unique(models)
            {
                return invalid("models_allowed must list 1 to 64 distinct model names");
            }
        }
        if self
            .plan_timeout_seconds
            .is_some_and(|v| !(1..=86_400).contains(&v))
        {
            return invalid("plan_timeout_seconds must be 1 to 86400");
        }
        if self.plan_attempts.is_some_and(|v| !(1..=10).contains(&v)) {
            return invalid("plan_attempts must be 1 to 10");
        }
        if self
            .plan_cost_usd
            .is_some_and(|v| !v.is_finite() || !(0.000001..=1000.0).contains(&v))
        {
            return invalid("plan_cost_usd must be 0.000001 to 1000");
        }
        if let Some(cap) = self.daily_spend_cap {
            if !cap.is_finite() || cap < 0.0 {
                return invalid("daily_spend_cap must be a non-negative number");
            }
        }
        Ok(())
    }

    /// The setting's content identity (`sha256:`), over its canonical JSON.
    pub fn hash(&self) -> Result<String, DomainError> {
        hash_value(&serde_json::to_value(self)?)
    }

    /// Whether the steward may act now: enabled, not paused, not `off`.
    pub fn active(&self) -> bool {
        self.enabled && !self.paused && self.level != AutonomyLevel::Off
    }

    /// Whether a ticket with `labels` is one the steward picks up.
    pub fn picks_up(&self, labels: &[String]) -> bool {
        self.pick_up.iter().any(|p| p == "all") || labels.iter().any(|l| self.pick_up.contains(l))
    }
}

/// One stored revision of a project's autonomy setting. `setting: None`
/// records that a person cleared it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutonomyRecord {
    pub project_id: String,
    pub revision: u64,
    pub hash: Option<String>,
    pub setting: Option<AutonomySetting>,
    pub acknowledged_by: String,
    pub updated_at: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn omitted_fields_take_defaults() {
        let s: AutonomySetting =
            serde_json::from_str(r#"{"schema":"luuna-autonomy/1","enabled":true}"#).unwrap();
        assert_eq!(s.level, AutonomyLevel::Ask);
        assert_eq!(s.pick_up, vec!["all".to_owned()]);
        assert_eq!(s.max_new_per_day, 20);
        assert!(s.validate().is_ok());
        assert!(s.active());
        assert_eq!(
            s.hash().unwrap(),
            AutonomySetting {
                enabled: true,
                ..Default::default()
            }
            .hash()
            .unwrap()
        );
        assert!(serde_json::from_str::<AutonomySetting>(
            r#"{"schema":"luuna-autonomy/1","surprise":1}"#
        )
        .is_err());
    }

    #[test]
    fn validation_refuses_bad_shapes() {
        let bad = |f: fn(&mut AutonomySetting)| {
            let mut s = AutonomySetting::default();
            f(&mut s);
            s.validate().is_err()
        };
        assert!(bad(|s| s.plan_timeout_seconds = Some(0)));
        assert!(bad(|s| s.plan_timeout_seconds = Some(86_401)));
        assert!(bad(|s| s.plan_attempts = Some(0)));
        assert!(bad(|s| s.plan_cost_usd = Some(f64::NAN)));
        assert!(bad(|s| s.plan_cost_usd = Some(0.0)));
        assert!(bad(|s| s.max_concurrent = 0));
        assert!(bad(|s| s.pick_up = vec!["all".into(), "bug".into()]));
        assert!(bad(|s| s.quiet_hours = Some("22:00-25:00".into())));
        assert!(bad(|s| s.question_digest = Some(vec!["9:00".into()])));
        assert!(bad(|s| s.daily_spend_cap = Some(f64::NAN)));
        assert!(bad(|s| s.schema = "x".into()));
        let ok = AutonomySetting {
            quiet_hours: Some("22:00-07:00".into()),
            question_digest: Some(vec!["09:00".into(), "17:30".into()]),
            pick_up: vec!["bug".into()],
            ..Default::default()
        };
        assert!(ok.validate().is_ok());
        assert!(ok.picks_up(&["bug".into()]));
        assert!(!ok.picks_up(&["docs".into()]));
    }
}
