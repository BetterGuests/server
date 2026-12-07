use chrono::{NaiveDate, TimeZone, Utc};

use super::super::policy::days_between;
use super::super::service::today;
use super::super::*;

fn ready() -> Facts {
    Facts {
        phone_verified: true,
        agreement_current: true,
        completed_stays: 2,
        total_cents: 40_000,
        nights: 2,
        days_until_start: 10,
        ..Facts::default()
    }
}

type Case = (&'static str, fn(&mut Facts), Option<Trigger>);

#[test]
fn each_trigger_fires_exactly_at_its_limit() {
    let cases: [Case; 12] = [
        ("nothing risky", |_| {}, None),
        (
            "total one cent under the limit",
            |f| f.total_cents = DEFAULT_THRESHOLDS.total_cents - 1,
            None,
        ),
        (
            "total at the limit",
            |f| f.total_cents = DEFAULT_THRESHOLDS.total_cents,
            Some(Trigger::HighTotal),
        ),
        (
            "one night under the long-stay limit",
            |f| f.nights = DEFAULT_THRESHOLDS.nights - 1,
            None,
        ),
        (
            "long stay at the limit",
            |f| f.nights = DEFAULT_THRESHOLDS.nights,
            Some(Trigger::LongStay),
        ),
        (
            "first stay, two days out",
            |f| {
                f.completed_stays = 0;
                f.days_until_start = 2;
            },
            None,
        ),
        (
            "first stay, tomorrow",
            |f| {
                f.completed_stays = 0;
                f.days_until_start = 1;
            },
            Some(Trigger::FirstStaySoon),
        ),
        (
            "first stay, today",
            |f| {
                f.completed_stays = 0;
                f.days_until_start = 0;
            },
            Some(Trigger::FirstStaySoon),
        ),
        ("returning guest, today", |f| f.days_until_start = 0, None),
        (
            "host requires ID",
            |f| f.host_requires_id = true,
            Some(Trigger::HostRequiresId),
        ),
        (
            "team flag",
            |f| f.team_requires_id = true,
            Some(Trigger::TeamRequiresId),
        ),
        (
            "phone or card on another account",
            |f| f.shared_identifier = true,
            Some(Trigger::SharedIdentifier),
        ),
    ];
    for (name, change, trigger) in cases {
        let mut facts = ready();
        change(&mut facts);
        let decision = evaluate(facts, DEFAULT_THRESHOLDS);
        let Some(trigger) = trigger else {
            assert_eq!(decision.level, Level::Basic, "{name}");
            assert!(decision.triggers.is_empty() && decision.ready(), "{name}");
            continue;
        };
        assert_eq!(decision.level, Level::IdCheck, "{name}");
        assert_eq!(decision.triggers, [trigger], "{name}");
        assert_eq!(decision.missing, [Step::IdCheck], "{name}");
        facts.id_verified = true;
        assert!(evaluate(facts, DEFAULT_THRESHOLDS).ready(), "{name}");
    }
}

#[test]
fn basics_are_always_required_and_listed_in_order() {
    let decision = evaluate(
        Facts {
            total_cents: 40_000,
            nights: 2,
            days_until_start: 10,
            completed_stays: 1,
            ..Facts::default()
        },
        DEFAULT_THRESHOLDS,
    );
    assert_eq!(decision.missing, [Step::Phone, Step::Agreement]);
    assert!(!decision.ready());
    let decision = evaluate(
        Facts {
            id_verified: true,
            completed_stays: 1,
            days_until_start: 10,
            ..Facts::default()
        },
        DEFAULT_THRESHOLDS,
    );
    assert_eq!(decision.missing, [Step::Phone, Step::Agreement]);
}

#[test]
fn a_link_to_a_banned_account_blocks_even_a_verified_guest() {
    let mut facts = ready();
    facts.id_verified = true;
    facts.linked_to_ban = true;
    let decision = evaluate(facts, DEFAULT_THRESHOLDS);
    assert!(decision.blocked && !decision.ready());
    assert_eq!(
        serde_json::to_string(&decision).unwrap(),
        r#"{"level":"basic","triggers":[],"missing":[],"blocked":true}"#
    );
}

#[test]
fn decisions_use_the_names_the_website_knows() {
    let triggers = [
        Trigger::HostRequiresId,
        Trigger::HighTotal,
        Trigger::LongStay,
        Trigger::FirstStaySoon,
        Trigger::TeamRequiresId,
        Trigger::SharedIdentifier,
    ];
    assert_eq!(
        serde_json::to_value(triggers).unwrap(),
        serde_json::json!([
            "host_requires_id",
            "high_total",
            "long_stay",
            "first_stay_last_minute",
            "team_requires_id",
            "shared_identifier"
        ])
    );
    for step in [Step::Phone, Step::Agreement, Step::IdCheck] {
        assert_eq!(serde_json::to_value(step).unwrap(), step.as_str());
    }
    for level in [Level::Basic, Level::IdCheck] {
        assert_eq!(serde_json::to_value(level).unwrap(), level.as_str());
    }
}

#[test]
fn triggers_never_use_personal_traits() {
    let Facts {
        phone_verified: _,
        agreement_current: _,
        id_verified: _,
        completed_stays: _,
        team_requires_id: _,
        shared_identifier: _,
        linked_to_ban: _,
        host_requires_id: _,
        total_cents: _,
        nights: _,
        days_until_start: _,
    } = Facts::default();
}

#[test]
fn days_between_uses_calendar_dates() {
    let date = |day| NaiveDate::from_ymd_opt(2026, 12, day).unwrap();
    assert_eq!(days_between(date(1), date(2)), 1);
    let eleven_pm_in_chicago = Utc.with_ymd_and_hms(2026, 12, 2, 5, 0, 0).unwrap();
    assert_eq!(today(eleven_pm_in_chicago, "America/Chicago"), date(1));
    assert_eq!(today(eleven_pm_in_chicago, "Nowhere/Unknown"), date(2));
}
