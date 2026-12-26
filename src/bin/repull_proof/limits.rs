use std::ops::RangeInclusive;

use betterguests::third_party_integrations::repull::{Night, Place};
use chrono::{Days, NaiveDate};

pub const KEY_VARIABLE: &str = "REPULL_API_KEY";
pub const USAGE: &str = "usage: repull_proof [--pretend] [--keep]";
pub const MOST_CALLS: u32 = 150;
pub const MOST_CALLS_BEFORE_CLEANUP: u32 = 110;
pub const NIGHTS: u64 = 2;
pub const PLACE_NAMES: [&str; 3] = ["BG Playground 1", "BG Playground 2", "BG Playground 3"];

const LIVE_PREFIX: &str = "sk_live_";
const PLACE_PREFIX: &str = "BG Playground ";
const DAYS_BETWEEN_STAYS: u64 = 5;
const LONGEST_KEY: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    pub pretend: bool,
    pub keep: bool,
}

pub fn options(arguments: impl IntoIterator<Item = String>) -> Result<Options, String> {
    let mut chosen = Options {
        pretend: false,
        keep: false,
    };
    for argument in arguments {
        match argument.as_str() {
            "--pretend" => chosen.pretend = true,
            "--keep" => chosen.keep = true,
            _ => return Err(USAGE.to_owned()),
        }
    }
    Ok(chosen)
}

pub fn live_key(value: Option<String>, pretend_key: &str) -> Result<String, String> {
    value
        .filter(|key| (LIVE_PREFIX.len() + 1..=LONGEST_KEY).contains(&key.len()))
        .filter(|key| key.starts_with(LIVE_PREFIX) && key != pretend_key)
        .filter(|key| key.bytes().all(|byte| byte.is_ascii_graphic()))
        .ok_or_else(|| {
            format!("{KEY_VARIABLE} must be a Repull key that starts with {LIVE_PREFIX}")
        })
}

pub fn is_playground(place: &Place) -> bool {
    place.name.starts_with(PLACE_PREFIX)
}

pub fn refuse_connected(place: &Place, has_system: bool) -> Result<(), String> {
    if has_system || !place.channels.is_empty() {
        return Err(format!(
            "{} is connected to a booking system or channel, so it is not touched",
            place.name
        ));
    }
    Ok(())
}

pub fn places_to_use(all: &[Place]) -> Result<[Option<Place>; 3], String> {
    for place in all.iter().filter(|place| is_playground(place)) {
        refuse_connected(place, false)?;
    }
    let chosen = PLACE_NAMES.map(|name| {
        all.iter()
            .filter(|place| place.name == name)
            .min_by_key(|place| (!place.active, place.id))
            .cloned()
    });
    let others = all
        .iter()
        .filter(|place| place.active && !chosen.iter().flatten().any(|used| used.id == place.id))
        .count();
    if others > 0 {
        return Err(format!(
            "{others} other active places at Repull plus the {} playground places would pass the {} free places",
            PLACE_NAMES.len(),
            PLACE_NAMES.len()
        ));
    }
    Ok(chosen)
}

fn is_open(nights: &[Night], date: NaiveDate) -> bool {
    nights
        .iter()
        .any(|night| night.date == date && night.available && night.price_cents > Some(0))
}

pub fn open_stays(
    nights: &[Night],
    allowed: RangeInclusive<NaiveDate>,
    wanted: usize,
) -> Vec<NaiveDate> {
    let mut stays: Vec<NaiveDate> = Vec::new();
    for check_in in allowed.start().iter_days() {
        if check_in > *allowed.end() || stays.len() == wanted {
            break;
        }
        let far_enough = stays
            .last()
            .is_none_or(|last| check_in >= *last + Days::new(DAYS_BETWEEN_STAYS));
        let mut night_before_to_night_after = (check_in - Days::new(1))
            .iter_days()
            .take(NIGHTS as usize + 2);
        if far_enough && night_before_to_night_after.all(|date| is_open(nights, date)) {
            stays.push(check_in);
        }
    }
    stays
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_owned).collect()
    }

    fn place(id: i64, name: &str, active: bool) -> Place {
        Place {
            id,
            name: name.to_owned(),
            active,
            currency: "USD".to_owned(),
            channels: Vec::new(),
        }
    }

    fn date(day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2027, 3, day).unwrap()
    }

    fn calendar() -> Vec<Night> {
        (1..=31)
            .map(|day| Night {
                date: date(day),
                available: true,
                price_cents: Some(12_000),
                minimum_nights: Some(1),
            })
            .collect()
    }

    #[test]
    fn only_the_two_flags_are_understood() {
        for (line, pretend, keep) in [
            ("", false, false),
            ("--pretend", true, false),
            ("--keep", false, true),
            ("--keep --pretend", true, true),
        ] {
            assert_eq!(
                options(words(line)),
                Ok(Options { pretend, keep }),
                "{line}"
            );
        }
        for line in ["--real", "pretend", "--pretend yes", "--keep=1"] {
            assert_eq!(options(words(line)), Err(USAGE.to_owned()), "{line}");
        }
    }

    #[test]
    fn only_a_real_repull_key_is_accepted_and_no_key_is_echoed() {
        let accepted = live_key(Some("sk_live_abc".to_owned()), "sk_live_pretend");
        assert_eq!(accepted.as_deref(), Ok("sk_live_abc"));
        assert!(live_key(None, "sk_live_pretend").is_err());
        for key in [
            "",
            "sk_live_",
            "sk_test_abc",
            " sk_live_abc",
            "sk_live_abc\n",
            "xsk_live_abc",
            "sk_live_pretend_abc",
        ] {
            let refusal = live_key(Some(key.to_owned()), "sk_live_pretend_abc").unwrap_err();
            assert!(!refusal.contains("abc"), "{refusal}");
        }
    }

    #[test]
    fn existing_playground_places_are_used_again() {
        assert_eq!(places_to_use(&[]), Ok([None, None, None]));
        let all = [
            place(9, "BG Playground 2", false),
            place(4, "BG Playground 2", false),
            place(7, "BG Playground 1", true),
            place(3, "BG Playground 1", false),
            place(1, "Somebody's cabin", false),
        ];
        let used = places_to_use(&all).unwrap();
        assert_eq!(
            used.map(|place| place.map(|place| place.id)),
            [Some(7), Some(4), None]
        );
    }

    #[test]
    fn a_fourth_active_place_is_refused() {
        for name in ["Somebody's cabin", "BG Playground 4", "BG Playground 1"] {
            let all = [
                place(1, "BG Playground 1", true),
                place(2, name, true),
                place(3, "BG Playground 3", true),
            ];
            let refusal = places_to_use(&all).unwrap_err();
            assert!(refusal.starts_with("1 other active places"), "{refusal}");
        }
    }

    #[test]
    fn a_connected_playground_place_is_refused() {
        let mut connected = place(1, "BG Playground 1", false);
        assert!(refuse_connected(&connected, true).is_err());
        assert!(refuse_connected(&connected, false).is_ok());
        connected.channels = vec!["airbnb".to_owned()];
        assert!(refuse_connected(&connected, false).is_err());
        assert!(places_to_use(&[connected]).is_err());
    }

    #[test]
    fn stays_are_picked_apart_from_each_other_and_from_closed_nights() {
        let mut nights = calendar();
        let whole_month = date(2)..=date(28);
        assert_eq!(
            open_stays(&nights, whole_month.clone(), 3),
            [date(2), date(7), date(12)]
        );
        nights[7].available = false;
        nights[13].price_cents = None;
        assert_eq!(
            open_stays(&nights, whole_month.clone(), 3),
            [date(2), date(10), date(16)]
        );
        nights.retain(|night| night.date != date(20));
        assert_eq!(open_stays(&nights, whole_month, 9).len(), 4);
        assert!(open_stays(&[], date(2)..=date(28), 1).is_empty());
    }
}
