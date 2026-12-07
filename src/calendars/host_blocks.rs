use chrono::NaiveDate;
use uuid::Uuid;

use super::ical::add_years;
use super::{CalendarService, Error, HORIZON_YEARS, Overview, Range};

impl CalendarService {
    pub async fn block(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        starts_on: &str,
        ends_on: &str,
    ) -> Result<Overview, Error> {
        let dates = self.host_range(starts_on, ends_on)?;
        self.store
            .add_host_block(host_id, listing_id, dates)
            .await?;
        self.overview(host_id, listing_id).await
    }

    pub async fn unblock(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        block_id: Uuid,
    ) -> Result<Overview, Error> {
        self.store
            .remove_host_block(host_id, listing_id, block_id)
            .await?;
        self.overview(host_id, listing_id).await
    }

    pub(super) fn host_range(&self, starts_on: &str, ends_on: &str) -> Result<Range, Error> {
        let today = self.today();
        match (date_only(starts_on), date_only(ends_on)) {
            (Some(starts_on), Some(ends_on))
                if ends_on > starts_on
                    && starts_on >= today
                    && ends_on <= add_years(today, HORIZON_YEARS) =>
            {
                Ok(Range { starts_on, ends_on })
            }
            _ => Err(Error::InvalidDates),
        }
    }
}

fn date_only(value: &str) -> Option<NaiveDate> {
    let shaped = value.len() == 10
        && value.bytes().enumerate().all(|(index, byte)| match index {
            4 | 7 => byte == b'-',
            _ => byte.is_ascii_digit(),
        });
    if !shaped {
        return None;
    }
    NaiveDate::parse_from_str(value, "%Y-%m-%d").ok()
}
