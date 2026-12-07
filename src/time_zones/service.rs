use tzf_rs::DefaultFinder;

use super::Locator;

fn supported_zone(regional_zone: &str) -> Option<&'static str> {
    match regional_zone {
        "America/New_York"
        | "America/Detroit"
        | "America/Kentucky/Louisville"
        | "America/Kentucky/Monticello"
        | "America/Indiana/Indianapolis"
        | "America/Indiana/Marengo"
        | "America/Indiana/Petersburg"
        | "America/Indiana/Vevay"
        | "America/Indiana/Vincennes"
        | "America/Indiana/Winamac" => Some("America/New_York"),
        "America/Chicago"
        | "America/Indiana/Knox"
        | "America/Indiana/Tell_City"
        | "America/Menominee"
        | "America/North_Dakota/Beulah"
        | "America/North_Dakota/Center"
        | "America/North_Dakota/New_Salem" => Some("America/Chicago"),
        "America/Denver" | "America/Boise" => Some("America/Denver"),
        "America/Phoenix" => Some("America/Phoenix"),
        "America/Los_Angeles" => Some("America/Los_Angeles"),
        "America/Anchorage" | "America/Juneau" | "America/Metlakatla" | "America/Nome"
        | "America/Sitka" | "America/Yakutat" => Some("America/Anchorage"),
        "Pacific/Honolulu" | "America/Adak" => Some("Pacific/Honolulu"),
        _ => None,
    }
}

pub struct TimeZoneService {
    finder: DefaultFinder,
}

impl TimeZoneService {
    pub fn new() -> Self {
        Self {
            finder: DefaultFinder::new(),
        }
    }
}

impl Default for TimeZoneService {
    fn default() -> Self {
        Self::new()
    }
}

impl Locator for TimeZoneService {
    fn zone_at(&self, latitude: f64, longitude: f64) -> Option<String> {
        supported_zone(self.finder.get_tz_name(longitude, latitude)).map(str::to_owned)
    }
}
