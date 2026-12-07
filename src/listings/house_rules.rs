use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use serde::Serialize;

use super::{Error, HouseRule};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HouseRuleOption {
    pub key: &'static str,
    pub label: &'static str,
    pub template: &'static str,
    pub choices: &'static [&'static [&'static str]],
    pub defaults: &'static [&'static str],
}

const fn fixed_rule(
    key: &'static str,
    label: &'static str,
    title: &'static str,
) -> HouseRuleOption {
    HouseRuleOption {
        key,
        label,
        template: title,
        choices: &[],
        defaults: &[],
    }
}

pub(super) static HOUSE_RULE_OPTIONS: &[HouseRuleOption] = &[
    HouseRuleOption {
        key: "quiet_hours",
        label: "Quiet hours",
        template: "Quiet hours: {0} to {1}",
        choices: &[
            &[
                "9:00 PM", "9:30 PM", "10:00 PM", "10:30 PM", "11:00 PM", "11:30 PM", "12:00 AM",
            ],
            &[
                "6:00 AM", "6:30 AM", "7:00 AM", "7:30 AM", "8:00 AM", "8:30 AM", "9:00 AM",
            ],
        ],
        defaults: &["10:00 PM", "8:00 AM"],
    },
    fixed_rule("pets", "Allow pets", "Pets allowed"),
    HouseRuleOption {
        key: "smoking",
        label: "No smoking",
        template: "No smoking {0}",
        choices: &[&["indoors", "anywhere on the property"]],
        defaults: &["indoors"],
    },
    fixed_rule("parties", "No parties or events", "No parties or events"),
    fixed_rule(
        "overnight_guests",
        "No unregistered overnight guests",
        "No unregistered overnight guests",
    ),
    HouseRuleOption {
        key: "visitors",
        label: "Limit daytime visitors",
        template: "Daytime visitors: up to {0}",
        choices: &[&["2", "3", "4", "5", "6", "8", "10"]],
        defaults: &["4"],
    },
    HouseRuleOption {
        key: "parking",
        label: "Limit parking",
        template: "Parking: up to {0}",
        choices: &[&["1 car", "2 cars", "3 cars", "4 cars", "5 cars", "6 cars"]],
        defaults: &["2 cars"],
    },
    fixed_rule("shoes", "No shoes indoors", "No shoes indoors"),
    fixed_rule(
        "flames",
        "No candles or open flames",
        "No candles or open flames",
    ),
    fixed_rule("fireworks", "No fireworks", "No fireworks"),
    fixed_rule(
        "filming",
        "No commercial photo or video shoots",
        "No commercial photo or video shoots",
    ),
    fixed_rule(
        "lock_up",
        "Lock up when leaving",
        "Lock doors and windows when you leave",
    ),
];

pub(super) static RULE_KEYS_BY_TITLE: LazyLock<HashMap<String, &'static str>> =
    LazyLock::new(|| {
        let mut keys = HashMap::new();
        for option in HOUSE_RULE_OPTIONS {
            let mut titles = vec![option.template.to_owned()];
            for (slot, choices) in option.choices.iter().enumerate() {
                let slot = format!("{{{slot}}}");
                titles = titles
                    .iter()
                    .flat_map(|title| {
                        choices
                            .iter()
                            .map(|choice| title.replacen(&slot, choice, 1))
                    })
                    .collect();
            }
            for title in titles {
                keys.insert(title, option.key);
            }
        }
        keys
    });

pub(super) fn validate_rules(rules: &mut [HouseRule]) -> Result<(), Error> {
    let mut picked = HashSet::new();
    for rule in rules {
        rule.title = rule.title.trim().to_owned();
        let key = RULE_KEYS_BY_TITLE
            .get(&rule.title)
            .filter(|_| rule.description.is_empty())
            .ok_or_else(|| Error::InvalidListing("pick house rules from the list".to_owned()))?;
        if !picked.insert(*key) {
            return Err(Error::InvalidListing(
                "each house rule can be picked once".to_owned(),
            ));
        }
    }
    Ok(())
}
