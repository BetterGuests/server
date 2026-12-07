use async_trait::async_trait;
use sqlx::{PgPool, Row};

use super::{Bounds, Catalog, CatalogEntry, Error, ListingPlace, PlaceLister, Point};
use crate::db;

const CATALOG_JSON: &str = include_str!("catalog.json");

const LISTING_PLACES: &str = "
			SELECT l.city, coalesce(l.region, ''),
			       round(avg(l.latitude)::numeric, 2)::float8, round(avg(l.longitude)::numeric, 2)::float8, count(*)
			FROM app.listings l
			WHERE l.status = 'published' AND NOT app.listing_taken_down(l.id) AND l.city <> ''
			GROUP BY l.city, l.region
			ORDER BY count(*) DESC, l.city";

#[derive(Debug, thiserror::Error)]
pub enum CatalogError {
    #[error("read destination catalog: {0}")]
    Malformed(#[from] serde_json::Error),
    #[error("read destination catalog: entry {0:?} is incomplete")]
    Incomplete(String),
}

pub struct EmbeddedCatalog {
    entries: Vec<CatalogEntry>,
}

impl EmbeddedCatalog {
    pub fn new() -> Result<Self, CatalogError> {
        let entries: Vec<CatalogEntry> = serde_json::from_str(CATALOG_JSON)?;
        let incomplete = entries.iter().find(|entry| {
            entry.id.is_empty() || entry.aliases.is_empty() || !Bounds::valid(&entry.bounds)
        });
        match incomplete {
            Some(entry) => Err(CatalogError::Incomplete(entry.id.clone())),
            None => Ok(Self { entries }),
        }
    }
}

impl Catalog for EmbeddedCatalog {
    fn entries(&self) -> &[CatalogEntry] {
        &self.entries
    }
}

pub struct PostgresDestinationStore {
    pool: PgPool,
}

impl PostgresDestinationStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    async fn query_places(&self) -> Result<Vec<ListingPlace>, sqlx::Error> {
        let mut tx = db::public_tx(&self.pool).await?;
        let rows = sqlx::query(LISTING_PLACES).fetch_all(&mut *tx).await?;
        let places = rows
            .iter()
            .map(|row| {
                Ok(ListingPlace {
                    city: row.try_get(0)?,
                    region: row.try_get(1)?,
                    center: Point {
                        latitude: row.try_get(2)?,
                        longitude: row.try_get(3)?,
                    },
                    listings: row.try_get(4)?,
                })
            })
            .collect::<Result<Vec<_>, sqlx::Error>>()?;
        tx.commit().await?;
        Ok(places)
    }
}

#[async_trait]
impl PlaceLister for PostgresDestinationStore {
    async fn listing_places(&self) -> Result<Vec<ListingPlace>, Error> {
        self.query_places()
            .await
            .map_err(|error| Error::ListingPlaces(Box::new(error)))
    }
}
