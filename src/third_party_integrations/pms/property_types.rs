use unicode_general_category::{GeneralCategory, get_general_category};

use crate::listings::PropertyType;

fn is_letter(character: char) -> bool {
    matches!(
        get_general_category(character),
        GeneralCategory::UppercaseLetter
            | GeneralCategory::LowercaseLetter
            | GeneralCategory::TitlecaseLetter
            | GeneralCategory::ModifierLetter
            | GeneralCategory::OtherLetter
    )
}

pub(in crate::third_party_integrations) fn property_type_named(name: &str) -> PropertyType {
    let simplified: String = name
        .chars()
        .filter(|&character| is_letter(character))
        .map(|character| character.to_lowercase().next().unwrap_or(character))
        .collect();
    match simplified.as_str() {
        "house" | "vacationhome" | "holidayhome" | "countryhouse" | "farmhouse" | "bungalow" => {
            PropertyType::HOUSE
        }
        "apartment" | "servicedapartment" | "loft" | "studio" | "aparthotel" | "penthouse" => {
            PropertyType::APARTMENT
        }
        "condo" | "condominium" => PropertyType::CONDO,
        "townhouse" | "townhome" => PropertyType::TOWNHOUSE,
        "villa" => PropertyType::VILLA,
        "cabin" | "logcabin" | "chalet" | "skichalet" => PropertyType::CABIN,
        "cottage" => PropertyType::COTTAGE,
        "barn"
        | "boat"
        | "houseboat"
        | "camperrv"
        | "rv"
        | "recreationalvehicle"
        | "castle"
        | "cave"
        | "dome"
        | "domehouse"
        | "farmstay"
        | "igloo"
        | "lighthouse"
        | "tent"
        | "tinyhouse"
        | "tipi"
        | "treehouse"
        | "windmill"
        | "yurt" => PropertyType::UNIQUE,
        _ => PropertyType::default(),
    }
}
