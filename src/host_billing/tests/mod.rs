mod cards;
mod database;
pub(crate) mod fakes;
mod lost_reply;
mod service;
mod stripe;

use super::StripeGateway;
use crate::stripe_api::fake_stripe::{self, FakeStripe};

impl FakeStripe {
    fn gateway(&self) -> StripeGateway {
        StripeGateway::new("sk_test_fake").with_base_url(&self.url)
    }
}
