use chrono::NaiveDate;
use serde::Serialize;

pub const AGREEMENT_VERSION: &str = "guest-agreement-2026-12-23";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    #[default]
    Basic,
    IdCheck,
}

impl Level {
    pub fn as_str(self) -> &'static str {
        match self {
            Level::Basic => "basic",
            Level::IdCheck => "id_check",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    Phone,
    Agreement,
    IdCheck,
}

impl Step {
    pub fn as_str(self) -> &'static str {
        match self {
            Step::Phone => "phone",
            Step::Agreement => "agreement",
            Step::IdCheck => "id_check",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Trigger {
    HostRequiresId,
    HighTotal,
    LongStay,
    #[serde(rename = "first_stay_last_minute")]
    FirstStaySoon,
    TeamRequiresId,
    SharedIdentifier,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Thresholds {
    pub total_cents: i64,
    pub nights: i64,
    pub last_minute_days: i64,
}

pub const DEFAULT_THRESHOLDS: Thresholds = Thresholds {
    total_cents: 150_000,
    nights: 14,
    last_minute_days: 1,
};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Facts {
    pub phone_verified: bool,
    pub agreement_current: bool,
    pub id_verified: bool,
    pub completed_stays: i64,
    pub team_requires_id: bool,
    pub shared_identifier: bool,
    pub linked_to_ban: bool,
    pub host_requires_id: bool,
    pub total_cents: i64,
    pub nights: i64,
    pub days_until_start: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Decision {
    pub level: Level,
    pub triggers: Vec<Trigger>,
    pub missing: Vec<Step>,
    pub blocked: bool,
}

impl Decision {
    pub fn ready(&self) -> bool {
        !self.blocked && self.missing.is_empty()
    }
}

pub fn evaluate(facts: Facts, limits: Thresholds) -> Decision {
    let mut decision = Decision::default();
    if facts.linked_to_ban {
        decision.blocked = true;
        return decision;
    }
    decision.triggers = [
        (Trigger::HostRequiresId, facts.host_requires_id),
        (
            Trigger::HighTotal,
            limits.total_cents > 0 && facts.total_cents >= limits.total_cents,
        ),
        (
            Trigger::LongStay,
            limits.nights > 0 && facts.nights >= limits.nights,
        ),
        (
            Trigger::FirstStaySoon,
            facts.completed_stays == 0 && facts.days_until_start <= limits.last_minute_days,
        ),
        (Trigger::TeamRequiresId, facts.team_requires_id),
        (Trigger::SharedIdentifier, facts.shared_identifier),
    ]
    .into_iter()
    .filter_map(|(trigger, applies)| applies.then_some(trigger))
    .collect();
    if !decision.triggers.is_empty() {
        decision.level = Level::IdCheck;
    }
    if !facts.phone_verified {
        decision.missing.push(Step::Phone);
    }
    if !facts.agreement_current {
        decision.missing.push(Step::Agreement);
    }
    if decision.level == Level::IdCheck && !facts.id_verified {
        decision.missing.push(Step::IdCheck);
    }
    decision
}

pub(super) fn days_between(today: NaiveDate, day: NaiveDate) -> i64 {
    (day - today).num_days()
}
