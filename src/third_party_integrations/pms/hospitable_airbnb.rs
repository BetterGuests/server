use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::client::{FlexibleId, FlexibleNumber, Payload, detail_address, failed};
use super::{Error, HospitableBookings};
use crate::airbnb_prices::room_url;

const AIRBNB: &str = "airbnb";
const DIRECT: &str = "direct";
const PERCENT: &str = "percent";
const BPS_PER_PERCENT: f64 = 100.0;
const LARGEST_MARKUP_PERCENT: f64 = 300.0;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AirbnbRate {
    pub url: String,
    pub markup_bps: i64,
    pub direct_markup_bps: i64,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct ChannelListing {
    platform: String,
    platform_id: FlexibleId,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Markup {
    platform: String,
    #[serde(rename = "type")]
    kind: String,
    markup: Option<FlexibleNumber>,
    value: Option<FlexibleNumber>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Bookings {
    #[serde(deserialize_with = "crate::web::null_as_default")]
    listing_markups: Vec<Markup>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Channels {
    #[serde(deserialize_with = "crate::web::null_as_default")]
    listings: Vec<ChannelListing>,
    #[serde(deserialize_with = "crate::web::null_as_default")]
    bookings: Bookings,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct ChannelsReply {
    data: Channels,
}

impl Payload for ChannelsReply {}

impl Bookings {
    fn markup_bps(&self, platform: &str) -> Option<i64> {
        self.listing_markups
            .iter()
            .filter(|markup| markup.platform == platform && markup.kind == PERCENT)
            .find_map(|markup| markup.markup.as_ref().or(markup.value.as_ref()))
            .map(|percent| percent.0)
            .filter(|percent| (-BPS_PER_PERCENT..=LARGEST_MARKUP_PERCENT).contains(percent))
            .map(|percent| (percent * BPS_PER_PERCENT).round() as i64)
    }
}

impl Channels {
    fn airbnb(&self) -> Option<AirbnbRate> {
        let url = self
            .listings
            .iter()
            .filter(|listing| listing.platform == AIRBNB)
            .find_map(|listing| room_url(&format!("airbnb.com/rooms/{}", listing.platform_id.0)))?;
        Some(AirbnbRate {
            url,
            markup_bps: self.bookings.markup_bps(AIRBNB)?,
            direct_markup_bps: self.bookings.markup_bps(DIRECT).unwrap_or_default(),
        })
    }
}

impl HospitableBookings {
    pub async fn airbnb_rate(
        &self,
        host_id: Uuid,
        property_id: &str,
    ) -> Result<Option<AirbnbRate>, Error> {
        let address = detail_address(
            self.address(),
            "/v2/properties/",
            property_id,
            "?include=listings,bookings",
        )
        .ok_or_else(|| failed("unusable property id"))?;
        let reply: ChannelsReply = self
            .read(host_id, &address)
            .await?
            .ok_or_else(|| failed("status 404"))?;
        let rate = reply.data.airbnb();
        if rate.is_none() {
            tracing::info!(
                property_id,
                channels = reply.data.listings.len(),
                markups = reply.data.bookings.listing_markups.len(),
                "Hospitable gave no Airbnb price for this place"
            );
        }
        Ok(rate)
    }
}
