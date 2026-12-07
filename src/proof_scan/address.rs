use unicode_general_category::{GeneralCategory, get_general_category};

use super::{Address, is_letter};

fn short_form(word: &str) -> &str {
    match word {
        "street" => "st",
        "avenue" | "av" => "ave",
        "drive" => "dr",
        "road" => "rd",
        "boulevard" => "blvd",
        "lane" => "ln",
        "court" => "ct",
        "place" => "pl",
        "terrace" => "ter",
        "circle" => "cir",
        "parkway" => "pkwy",
        "highway" => "hwy",
        "trail" => "trl",
        "north" => "n",
        "south" => "s",
        "east" => "e",
        "west" => "w",
        "northeast" => "ne",
        "northwest" => "nw",
        "southeast" => "se",
        "southwest" => "sw",
        "apartment" => "apt",
        "suite" => "ste",
        other => other,
    }
}

fn address_words(text: &str) -> Vec<String> {
    let cleaned: String = text
        .chars()
        .map(|character| {
            if is_letter(character)
                || get_general_category(character) == GeneralCategory::DecimalNumber
            {
                character.to_lowercase().next().unwrap_or(character)
            } else {
                ' '
            }
        })
        .collect();
    cleaned
        .split_whitespace()
        .map(|word| short_form(word).to_owned())
        .collect()
}

fn contains_run(haystack: &[String], needle: &[String]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|run| run == needle)
}

pub fn address_matches(text: &str, address: &Address) -> bool {
    let street = address_words(&address.line1);
    if street.is_empty() {
        return false;
    }
    let found = address_words(text);
    if !contains_run(&found, &street) {
        return false;
    }
    let postal = address_words(&address.postal_code);
    match postal.get(..1) {
        Some(prefix) => contains_run(&found, prefix),
        None => contains_run(&found, &address_words(&address.city)),
    }
}
