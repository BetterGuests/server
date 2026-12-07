pub const COMMISSION_PERCENT: i64 = 10;
pub const FIXED_CENTS: i64 = 30;

const PERCENT: i64 = 100;
const HALF_CENT: i64 = PERCENT / 2;

pub fn host_booking_fee(base_cents: i64) -> i64 {
    if base_cents <= 0 {
        return 0;
    }
    (base_cents * COMMISSION_PERCENT + HALF_CENT) / PERCENT + FIXED_CENTS
}

#[cfg(test)]
mod tests;
