use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use futures_util::FutureExt;
use futures_util::future::{BoxFuture, Shared};
use uuid::Uuid;

use super::{
    CACHE_LIFETIME, Category, Error, LocationReader, MAX_CACHED_SEARCHES, MAX_PLACES, Place,
    PlaceSearcher, PlaceSource, Point,
};

const DEFAULT_GEOAPIFY_URL: &str = "https://api.geoapify.com";
const DEFAULT_USER_AGENT: &str = "BetterGuests-Server/1.0";
const EARTH_RADIUS_KM: f64 = 6371.0;

const CATEGORIES: [Category; 11] = [
    Category {
        id: "drinks",
        keys: &[
            "catering.bar",
            "catering.pub",
            "catering.biergarten",
            "catering.taproom",
            "adult.nightclub",
            "production.brewery",
        ],
    },
    Category {
        id: "liquor",
        keys: &["commercial.food_and_drink.drinks"],
    },
    Category {
        id: "coffee",
        keys: &["catering.cafe"],
    },
    Category {
        id: "food",
        keys: &["catering.restaurant", "catering.fast_food"],
    },
    Category {
        id: "groceries",
        keys: &[
            "commercial.supermarket",
            "commercial.convenience",
            "commercial.food_and_drink.fruit_and_vegetable",
        ],
    },
    Category {
        id: "pharmacy",
        keys: &["healthcare.pharmacy"],
    },
    Category {
        id: "gas",
        keys: &["service.vehicle.fuel"],
    },
    Category {
        id: "beaches",
        keys: &["beach"],
    },
    Category {
        id: "shopping",
        keys: &["commercial.shopping_mall", "commercial.department_store"],
    },
    Category {
        id: "transit",
        keys: &["public_transport"],
    },
    Category {
        id: "attractions",
        keys: &["tourism.attraction", "tourism.sights"],
    },
];

pub(super) fn category(id: &str) -> Option<Category> {
    CATEGORIES.into_iter().find(|category| category.id == id)
}

#[derive(Clone, Default)]
pub struct GeoapifyConfig {
    pub base_url: String,
    pub api_key: String,
    pub user_agent: String,
}

impl GeoapifyConfig {
    pub fn from_lookup(lookup: impl Fn(&str) -> String) -> Self {
        Self {
            base_url: DEFAULT_GEOAPIFY_URL.to_owned(),
            api_key: lookup("GEOAPIFY_API_KEY").trim().to_owned(),
            user_agent: DEFAULT_USER_AGENT.to_owned(),
        }
    }

    pub fn configured(&self) -> bool {
        !self.api_key.is_empty()
    }
}

type Clock = Box<dyn Fn() -> DateTime<Utc> + Send + Sync>;
type Flight = Shared<BoxFuture<'static, Result<Vec<Place>, Error>>>;

struct CachedSearch {
    places: Vec<Place>,
    expires: DateTime<Utc>,
}

struct Shelf {
    now: Clock,
    cache: Mutex<HashMap<String, CachedSearch>>,
    flights: Mutex<HashMap<String, Flight>>,
}

pub struct NearbyService {
    locations: Arc<dyn LocationReader>,
    source: Arc<dyn PlaceSource>,
    shelf: Arc<Shelf>,
}

struct Landing {
    shelf: Arc<Shelf>,
    key: String,
}

impl Drop for Landing {
    fn drop(&mut self) {
        self.shelf
            .flights
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.key);
    }
}

impl Shelf {
    fn remembered(&self, key: &str) -> Option<Vec<Place>> {
        let cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        cache
            .get(key)
            .filter(|entry| (self.now)() < entry.expires)
            .map(|entry| entry.places.clone())
    }

    fn remember(&self, key: String, places: Vec<Place>) {
        let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        if cache.len() >= MAX_CACHED_SEARCHES {
            self.evict(&mut cache);
        }
        let expires = (self.now)() + CACHE_LIFETIME;
        cache.insert(key, CachedSearch { places, expires });
    }

    fn evict(&self, cache: &mut HashMap<String, CachedSearch>) {
        let now = (self.now)();
        cache.retain(|_, entry| now < entry.expires);
        let excess = (cache.len() + 1).saturating_sub(MAX_CACHED_SEARCHES);
        let surplus: Vec<String> = cache.keys().take(excess).cloned().collect();
        for key in surplus {
            cache.remove(&key);
        }
    }
}

impl NearbyService {
    pub fn new(locations: Arc<dyn LocationReader>, source: Arc<dyn PlaceSource>) -> Self {
        Self::with_clock(locations, source, Utc::now)
    }

    pub fn with_clock(
        locations: Arc<dyn LocationReader>,
        source: Arc<dyn PlaceSource>,
        now: impl Fn() -> DateTime<Utc> + Send + Sync + 'static,
    ) -> Self {
        Self {
            locations,
            source,
            shelf: Arc::new(Shelf {
                now: Box::new(now),
                cache: Mutex::default(),
                flights: Mutex::default(),
            }),
        }
    }

    fn flight(&self, key: String, category: Category, origin: Point) -> Flight {
        let mut flights = self
            .shelf
            .flights
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(flight) = flights.get(&key) {
            return flight.clone();
        }
        let source = self.source.clone();
        let landing = Landing {
            shelf: self.shelf.clone(),
            key: key.clone(),
        };
        let task = tokio::spawn(async move {
            let found = source.find(category, origin).await?;
            let ranked = rank(found, origin);
            landing.shelf.remember(landing.key.clone(), ranked.clone());
            Ok(ranked)
        });
        let flight = async move {
            task.await
                .unwrap_or_else(|error| Err(Error::Other(error.to_string())))
        }
        .boxed()
        .shared();
        flights.insert(key, flight.clone());
        flight
    }
}

#[async_trait]
impl PlaceSearcher for NearbyService {
    async fn search(&self, listing_id: Uuid, category_id: &str) -> Result<Vec<Place>, Error> {
        let category = category(category_id).ok_or(Error::UnknownCategory)?;
        let key = format!("{listing_id}:{}", category.id);
        if let Some(places) = self.shelf.remembered(&key) {
            return Ok(places);
        }
        let origin = self.locations.location(listing_id).await?;
        self.flight(key, category, origin).await
    }
}

fn rank(mut places: Vec<Place>, origin: Point) -> Vec<Place> {
    for place in &mut places {
        place.distance_km = distance_km(
            origin,
            Point {
                latitude: place.latitude,
                longitude: place.longitude,
            },
        );
    }
    places.sort_by(|left, right| left.distance_km.total_cmp(&right.distance_km));
    places.truncate(MAX_PLACES);
    places
}

fn distance_km(a: Point, b: Point) -> f64 {
    const RADIANS: f64 = std::f64::consts::PI / 180.0;
    let haversine = ((b.latitude - a.latitude) * RADIANS / 2.0).sin().powi(2)
        + (a.latitude * RADIANS).cos()
            * (b.latitude * RADIANS).cos()
            * ((b.longitude - a.longitude) * RADIANS / 2.0).sin().powi(2);
    2.0 * EARTH_RADIUS_KM * haversine.sqrt().asin()
}
