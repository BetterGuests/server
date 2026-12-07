use chrono::{DateTime, Utc};

use super::{ARRIVAL_LEAD_TIME, FREE_AFTER_APPROVAL};

pub fn arrival_opens_at(
    check_in_at: DateTime<Utc>,
    approved_at: Option<DateTime<Utc>>,
) -> DateTime<Utc> {
    let opens = check_in_at - ARRIVAL_LEAD_TIME;
    match approved_at {
        None => opens,
        Some(approved_at) => (approved_at + FREE_AFTER_APPROVAL)
            .min(check_in_at)
            .max(opens),
    }
}
