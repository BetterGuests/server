use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use unicode_general_category::{GeneralCategory, get_general_category};
use unicode_normalization::UnicodeNormalization;

use super::{
    Bounds, Catalog, CatalogEntry, Destination, Error, GeoapifyConfig, GeocodedPlace, Geocoder,
    Kind, ListingPlace, PlaceLister, Point, Resolver, Source, Suggester, Suggestion,
};

const DEFAULT_GEOAPIFY_URL: &str = "https://api.geoapify.com";
const DEFAULT_USER_AGENT: &str = "BetterGuests/1.0 (destination search)";
const KM_PER_DEGREE: f64 = 111.32;
const TOWN_RADIUS_KM: f64 = 25.0;
const NEIGHBORHOOD_RADIUS_KM: f64 = 10.0;
const WIDE_AREA_MARGIN_KM: f64 = 5.0;
const MAX_SUGGESTIONS: usize = 6;
const PLACES_LIFETIME: Duration = Duration::from_secs(60);
const GEOCODE_LIFETIME: Duration = Duration::from_secs(24 * 60 * 60);
const MAX_CACHED_GEOCODES: usize = 512;
const SHORTEST_FUZZY_LENGTH: usize = 5;

const US_STATES: [(&str, &str); 51] = [
    ("AL", "Alabama"),
    ("AK", "Alaska"),
    ("AZ", "Arizona"),
    ("AR", "Arkansas"),
    ("CA", "California"),
    ("CO", "Colorado"),
    ("CT", "Connecticut"),
    ("DE", "Delaware"),
    ("DC", "District of Columbia"),
    ("FL", "Florida"),
    ("GA", "Georgia"),
    ("HI", "Hawaii"),
    ("ID", "Idaho"),
    ("IL", "Illinois"),
    ("IN", "Indiana"),
    ("IA", "Iowa"),
    ("KS", "Kansas"),
    ("KY", "Kentucky"),
    ("LA", "Louisiana"),
    ("ME", "Maine"),
    ("MD", "Maryland"),
    ("MA", "Massachusetts"),
    ("MI", "Michigan"),
    ("MN", "Minnesota"),
    ("MS", "Mississippi"),
    ("MO", "Missouri"),
    ("MT", "Montana"),
    ("NE", "Nebraska"),
    ("NV", "Nevada"),
    ("NH", "New Hampshire"),
    ("NJ", "New Jersey"),
    ("NM", "New Mexico"),
    ("NY", "New York"),
    ("NC", "North Carolina"),
    ("ND", "North Dakota"),
    ("OH", "Ohio"),
    ("OK", "Oklahoma"),
    ("OR", "Oregon"),
    ("PA", "Pennsylvania"),
    ("RI", "Rhode Island"),
    ("SC", "South Carolina"),
    ("SD", "South Dakota"),
    ("TN", "Tennessee"),
    ("TX", "Texas"),
    ("UT", "Utah"),
    ("VT", "Vermont"),
    ("VA", "Virginia"),
    ("WA", "Washington"),
    ("WV", "West Virginia"),
    ("WI", "Wisconsin"),
    ("WY", "Wyoming"),
];

fn area_kind(result_type: &str) -> Option<Kind> {
    match result_type {
        "city" | "postcode" => Some(Kind::City),
        "suburb" | "district" => Some(Kind::Neighborhood),
        "county" => Some(Kind::County),
        "state" => Some(Kind::State),
        _ => None,
    }
}

pub fn config_from_env() -> GeoapifyConfig {
    GeoapifyConfig {
        base_url: DEFAULT_GEOAPIFY_URL.to_owned(),
        api_key: std::env::var("GEOAPIFY_API_KEY")
            .unwrap_or_default()
            .trim()
            .to_owned(),
        user_agent: DEFAULT_USER_AGENT.to_owned(),
    }
}

fn is_letter_or_digit(character: char) -> bool {
    use GeneralCategory::*;
    matches!(
        get_general_category(character),
        UppercaseLetter
            | LowercaseLetter
            | TitlecaseLetter
            | ModifierLetter
            | OtherLetter
            | DecimalNumber
    )
}

pub fn normalize(text: &str) -> String {
    let folded: String = text
        .nfd()
        .filter(|character| get_general_category(*character) != GeneralCategory::NonspacingMark)
        .nfc()
        .map(|character| character.to_lowercase().next().unwrap_or(character))
        .collect();
    let mut words: Vec<&str> = folded
        .split(|character| !is_letter_or_digit(character))
        .filter(|word| !word.is_empty())
        .collect();
    if words.len() > 1 && words[0] == "the" {
        words.remove(0);
    }
    words.join(" ")
}

pub fn edit_distance(first: &str, second: &str) -> usize {
    let a: Vec<char> = first.chars().collect();
    let b: Vec<char> = second.chars().collect();
    let mut rows = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for (i, row) in rows.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, cell) in rows[0].iter_mut().enumerate() {
        *cell = j;
    }
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            rows[i][j] = (rows[i - 1][j] + 1)
                .min(rows[i][j - 1] + 1)
                .min(rows[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                rows[i][j] = rows[i][j].min(rows[i - 2][j - 2] + 1);
            }
        }
    }
    rows[a.len()][b.len()]
}

fn allowed_edits(name: &str) -> usize {
    match name.chars().count() {
        length if length < SHORTEST_FUZZY_LENGTH => 0,
        length if length < 9 => 1,
        _ => 2,
    }
}

fn same_ignoring_case(first: &str, second: &str) -> bool {
    first.to_lowercase() == second.to_lowercase()
}

struct Candidate {
    alias: String,
    destination: Arc<Destination>,
    listings: i64,
    priority: u8,
    state: String,
}

impl Candidate {
    fn matches_state(&self, state: &str) -> bool {
        state.is_empty() || same_ignoring_case(&self.state, state)
    }
}

fn closest<'a>(query: &str, candidates: &'a [Candidate]) -> Option<&'a Candidate> {
    candidates
        .iter()
        .filter_map(|option| {
            let distance = edit_distance(query, &option.alias);
            (distance != 0 && distance <= allowed_edits(&option.alias))
                .then_some((distance, option))
        })
        .min_by_key(|(distance, option)| (*distance, option.priority))
        .map(|(_, option)| option)
}

fn split_state_suffix(query: &str) -> (&str, &'static str) {
    for (code, name) in US_STATES {
        for suffix in [code.to_lowercase(), name.to_lowercase()] {
            if let Some(town) = query
                .strip_suffix(&suffix)
                .and_then(|rest| rest.strip_suffix(' '))
                && !town.is_empty()
            {
                return (town, name);
            }
        }
    }
    (query, "")
}

fn from_catalog(entry: &CatalogEntry) -> Destination {
    let bounds = entry.bounds;
    Destination {
        id: entry.id.clone(),
        name: entry.name.clone(),
        label: entry.label.clone(),
        kind: entry.kind,
        source: Source::Catalog,
        center: bounds.center(),
        bounds: Some(bounds),
        area: Some(bounds.expanded(entry.margin_km)),
        ..Destination::default()
    }
}

fn from_state(code: &str, name: &str, places: &[ListingPlace]) -> Destination {
    let framed = places
        .iter()
        .filter(|place| same_ignoring_case(&place.region, name))
        .map(|place| around_point(place.center, TOWN_RADIUS_KM))
        .reduce(Bounds::union);
    Destination {
        id: format!("state:{}", code.to_lowercase()),
        name: name.to_owned(),
        label: format!("{name}, United States"),
        kind: Kind::State,
        source: Source::State,
        region: name.to_owned(),
        center: framed.map(Bounds::center).unwrap_or_default(),
        bounds: framed,
        ..Destination::default()
    }
}

fn from_listing_place(place: &ListingPlace) -> Destination {
    let area = around_point(place.center, TOWN_RADIUS_KM);
    let label = if place.region.is_empty() {
        place.city.clone()
    } else {
        format!("{}, {}", place.city, place.region)
    };
    Destination {
        id: format!(
            "city:{}:{}",
            normalize(&place.city),
            normalize(&place.region)
        ),
        name: place.city.clone(),
        label,
        kind: Kind::City,
        source: Source::Listings,
        center: place.center,
        bounds: Some(area),
        area: Some(area),
        ..Destination::default()
    }
}

fn from_geocoded(place: &GeocodedPlace, kind: Kind) -> Destination {
    let name = if place.name.is_empty() {
        place.label.clone()
    } else {
        place.name.clone()
    };
    let region = match kind {
        Kind::State if place.region.is_empty() => place.name.clone(),
        Kind::State => place.region.clone(),
        _ => String::new(),
    };
    let radius = match kind {
        Kind::City => Some(TOWN_RADIUS_KM),
        Kind::Neighborhood => Some(NEIGHBORHOOD_RADIUS_KM),
        _ => None,
    };
    let area = match (place.bounds, radius) {
        (Some(bounds), Some(radius)) => around_point(place.center, radius).union(bounds),
        (Some(bounds), None) => bounds.expanded(WIDE_AREA_MARGIN_KM),
        (None, radius) => around_point(place.center, radius.unwrap_or(TOWN_RADIUS_KM)),
    };
    Destination {
        id: format!(
            "geo:{}:{:.4},{:.4}",
            kind.as_str(),
            place.center.latitude,
            place.center.longitude
        ),
        name,
        label: place.label.clone(),
        kind,
        source: Source::Geocoder,
        center: place.center,
        bounds: Some(place.bounds.unwrap_or(area)),
        area: Some(area),
        region,
        ..Destination::default()
    }
}

fn suggestion_score(query: &str, alias: &str) -> Option<usize> {
    if alias == query {
        return Some(0);
    }
    if alias.starts_with(query) {
        return Some(1);
    }
    if query.len() >= 3 && alias.split_whitespace().any(|word| word.starts_with(query)) {
        return Some(2);
    }
    let query_length = query.chars().count();
    let prefix: String = alias.chars().take(query_length).collect();
    let distance = edit_distance(query, &prefix);
    (query_length >= SHORTEST_FUZZY_LENGTH && distance <= allowed_edits(query))
        .then_some(3 + distance)
}

struct CachedPlaces {
    places: Arc<Vec<GeocodedPlace>>,
    expires: Instant,
}

#[derive(Default)]
struct Cache {
    places: Option<(Arc<Vec<ListingPlace>>, Instant)>,
    geocodes: HashMap<String, CachedPlaces>,
}

pub struct DestinationService {
    catalog: Arc<dyn Catalog>,
    places: Arc<dyn PlaceLister>,
    geocoder: Option<Arc<dyn Geocoder>>,
    cache: Mutex<Cache>,
}

impl DestinationService {
    pub fn new(
        catalog: Arc<dyn Catalog>,
        places: Arc<dyn PlaceLister>,
        geocoder: Option<Arc<dyn Geocoder>>,
    ) -> Self {
        Self {
            catalog,
            places,
            geocoder,
            cache: Mutex::default(),
        }
    }

    fn cache(&self) -> MutexGuard<'_, Cache> {
        self.cache.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub async fn resolve(&self, text: &str) -> Result<Destination, Error> {
        let query = normalize(text);
        if query.is_empty() {
            return Err(Error::EmptyQuery);
        }
        let places = self.listing_places().await?;
        {
            let candidates = self.candidates(&places);
            let (city, state_hint) = split_state_suffix(&query);
            for wanted in [query.as_str(), city] {
                let found = candidates.iter().find(|option| {
                    option.alias == wanted && (wanted == query || option.matches_state(state_hint))
                });
                if let Some(option) = found {
                    return Ok(Destination::clone(&option.destination));
                }
            }
            if let Some(best) = closest(&query, &candidates) {
                let mut destination = Destination::clone(&best.destination);
                destination.corrected = text.trim().to_owned();
                return Ok(destination);
            }
        }
        self.geocode(text.trim()).await
    }

    fn candidates(&self, places: &[ListingPlace]) -> Vec<Candidate> {
        let mut options = Vec::new();
        for entry in self.catalog.entries() {
            let destination = Arc::new(from_catalog(entry));
            let listings = places
                .iter()
                .filter(|place| {
                    destination
                        .area
                        .is_some_and(|area| area.contains(place.center))
                })
                .map(|place| place.listings)
                .sum();
            options.extend(entry.aliases.iter().map(|alias| Candidate {
                alias: normalize(alias),
                destination: destination.clone(),
                listings,
                priority: 0,
                state: String::new(),
            }));
        }
        for (code, name) in US_STATES {
            let destination = Arc::new(from_state(code, name, places));
            let listings = places
                .iter()
                .filter(|place| same_ignoring_case(&place.region, name))
                .map(|place| place.listings)
                .sum();
            options.extend(
                [normalize(name), code.to_lowercase()].map(|alias| Candidate {
                    alias,
                    destination: destination.clone(),
                    listings,
                    priority: 1,
                    state: String::new(),
                }),
            );
        }
        options.extend(places.iter().map(|place| Candidate {
            alias: normalize(&place.city),
            destination: Arc::new(from_listing_place(place)),
            listings: place.listings,
            priority: 2,
            state: place.region.clone(),
        }));
        options
    }

    async fn geocode(&self, text: &str) -> Result<Destination, Error> {
        let Some(geocoder) = &self.geocoder else {
            return Err(Error::UnknownDestination);
        };
        let key = normalize(text);
        let cached = self
            .cache()
            .geocodes
            .get(&key)
            .filter(|cached| Instant::now() <= cached.expires)
            .map(|cached| cached.places.clone());
        let places = match cached {
            Some(places) => places,
            None => {
                let places = Arc::new(geocoder.geocode(text).await?);
                let mut cache = self.cache();
                if cache.geocodes.len() >= MAX_CACHED_GEOCODES {
                    cache.geocodes.clear();
                }
                cache.geocodes.insert(
                    key,
                    CachedPlaces {
                        places: places.clone(),
                        expires: Instant::now() + GEOCODE_LIFETIME,
                    },
                );
                places
            }
        };
        places
            .iter()
            .filter(|place| place.country.is_empty() || place.country == "US")
            .find_map(|place| area_kind(&place.result_type).map(|kind| from_geocoded(place, kind)))
            .ok_or(Error::UnknownDestination)
    }

    pub async fn suggest(&self, text: &str) -> Result<Vec<Suggestion>, Error> {
        let query = normalize(text);
        if query.is_empty() {
            return Ok(Vec::new());
        }
        let places = self.listing_places().await?;
        let mut ranked: Vec<(usize, u8, Suggestion)> = Vec::new();
        let mut positions: HashMap<String, usize> = HashMap::new();
        for option in self.candidates(&places) {
            let Some(score) = suggestion_score(&query, &option.alias) else {
                continue;
            };
            let destination = &option.destination;
            if destination.kind == Kind::State && option.listings == 0 {
                continue;
            }
            let entry = (
                score,
                option.priority,
                Suggestion {
                    destination: Destination::clone(destination),
                    listings: option.listings,
                },
            );
            match positions.get(&destination.id) {
                Some(&at) if ranked[at].0 <= score => {}
                Some(&at) => ranked[at] = entry,
                None => {
                    positions.insert(destination.id.clone(), ranked.len());
                    ranked.push(entry);
                }
            }
        }
        ranked.sort_by(|first, second| {
            first
                .0
                .cmp(&second.0)
                .then_with(|| second.2.listings.cmp(&first.2.listings))
                .then_with(|| first.1.cmp(&second.1))
                .then_with(|| first.2.destination.name.cmp(&second.2.destination.name))
        });
        Ok(ranked
            .into_iter()
            .take(MAX_SUGGESTIONS)
            .map(|(_, _, suggestion)| suggestion)
            .collect())
    }

    async fn listing_places(&self) -> Result<Arc<Vec<ListingPlace>>, Error> {
        if let Some((places, expires)) = &self.cache().places
            && Instant::now() < *expires
        {
            return Ok(places.clone());
        }
        let places = Arc::new(self.places.listing_places().await?);
        self.cache().places = Some((places.clone(), Instant::now() + PLACES_LIFETIME));
        Ok(places)
    }
}

#[async_trait]
impl Resolver for DestinationService {
    async fn resolve(&self, text: &str) -> Result<Destination, Error> {
        DestinationService::resolve(self, text).await
    }
}

#[async_trait]
impl Suggester for DestinationService {
    async fn suggest(&self, text: &str) -> Result<Vec<Suggestion>, Error> {
        DestinationService::suggest(self, text).await
    }
}

impl Bounds {
    pub(super) fn valid(&self) -> bool {
        self.south >= -90.0
            && self.north <= 90.0
            && self.south <= self.north
            && self.west >= -180.0
            && self.east <= 180.0
            && self.west <= self.east
    }

    pub fn center(self) -> Point {
        Point {
            latitude: (self.south + self.north) / 2.0,
            longitude: (self.west + self.east) / 2.0,
        }
    }

    pub fn contains(self, point: Point) -> bool {
        point.latitude >= self.south
            && point.latitude <= self.north
            && point.longitude >= self.west
            && point.longitude <= self.east
    }

    pub fn union(self, other: Bounds) -> Bounds {
        Bounds {
            west: self.west.min(other.west),
            south: self.south.min(other.south),
            east: self.east.max(other.east),
            north: self.north.max(other.north),
        }
    }

    pub fn expanded(self, km: f64) -> Bounds {
        let latitude_margin = km / KM_PER_DEGREE;
        let middle = (self.south + self.north) / 2.0;
        let longitude_margin = km / (KM_PER_DEGREE * (middle * std::f64::consts::PI / 180.0).cos());
        Bounds {
            west: (self.west - longitude_margin).max(-180.0),
            south: (self.south - latitude_margin).max(-90.0),
            east: (self.east + longitude_margin).min(180.0),
            north: (self.north + latitude_margin).min(90.0),
        }
    }
}

fn around_point(point: Point, km: f64) -> Bounds {
    Bounds {
        west: point.longitude,
        east: point.longitude,
        south: point.latitude,
        north: point.latitude,
    }
    .expanded(km)
}
