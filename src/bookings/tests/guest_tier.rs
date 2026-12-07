use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use serde_json::{Value, json};
use uuid::Uuid;

use super::super::*;
use super::stubs::*;
use crate::guest_tier::Tier;

#[derive(Default)]
struct TierStub {
    tiers: HashMap<Uuid, Tier>,
    fails: bool,
    calls: AtomicUsize,
}

impl TierStub {
    fn knowing(tiers: impl IntoIterator<Item = (Uuid, Tier)>) -> Arc<Self> {
        Arc::new(Self {
            tiers: tiers.into_iter().collect(),
            ..Self::default()
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl GuestTierResolver for TierStub {
    async fn tier_of(&self, guest_id: Uuid) -> anyhow::Result<Tier> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.fails {
            anyhow::bail!("down");
        }
        Ok(self.tiers.get(&guest_id).copied().unwrap_or_default())
    }
}

fn discounted_detail(role: Role) -> Detail {
    Detail {
        booking: Booking {
            id: Uuid::new_v4(),
            guest_id: Uuid::new_v4(),
            status: Status::Requested,
            discount_percent: 10,
            ..Booking::default()
        },
        host_id: Uuid::new_v4(),
        role,
        stay_cents: 54_000,
        discount_cents: 6_000,
        ..Detail::default()
    }
}

fn viewing(state: DetailState, tiers: Arc<TierStub>) -> BookingService {
    service_with(Arc::default())
        .with_details(DetailStub::holding(state))
        .with_guest_tiers(tiers)
}

#[test]
fn detail_json_carries_the_discount_fields() {
    let mut detail = discounted_detail(Role::Guest);
    detail.stay_before_discount_cents = detail.stay_cents + detail.discount_cents;
    let fields: Value = serde_json::to_value(&detail).unwrap();
    assert_eq!(fields["discount_percent"], json!(10));
    assert_eq!(fields["discount_cents"], json!(6_000));
    assert_eq!(fields["stay_before_discount_cents"], json!(60_000));
    assert_eq!(fields["stay_cents"], json!(54_000));
    assert!(fields.get("guest_tier").is_none());
}

#[test]
fn detail_json_reports_zero_discount_fields() {
    let fields: Value = serde_json::to_value(Detail {
        stay_cents: 1_000,
        ..Detail::default()
    })
    .unwrap();
    for name in [
        "discount_percent",
        "discount_cents",
        "stay_before_discount_cents",
    ] {
        assert!(fields.get(name).is_some(), "{name} missing");
    }
}

#[tokio::test]
async fn host_get_shows_the_guest_tier() {
    let detail = discounted_detail(Role::Host);
    let service = viewing(
        DetailState {
            detail: detail.clone(),
            ..DetailState::default()
        },
        TierStub::knowing([(detail.booking.guest_id, Tier::Great)]),
    );
    let got = service
        .get(detail.host_id, detail.booking.id)
        .await
        .unwrap();
    assert_eq!(got.guest_tier, "great");
}

#[tokio::test]
async fn guest_get_and_list_never_show_a_tier() {
    let detail = discounted_detail(Role::Guest);
    let tiers = TierStub::knowing([(detail.booking.guest_id, Tier::Top)]);
    let service = viewing(
        DetailState {
            detail: detail.clone(),
            guest_list: vec![detail.clone()],
            ..DetailState::default()
        },
        tiers.clone(),
    );
    let got = service
        .get(detail.booking.guest_id, detail.booking.id)
        .await
        .unwrap();
    let listed = service
        .list_for_guest(detail.booking.guest_id)
        .await
        .unwrap();
    assert_eq!(got.guest_tier, "");
    assert_eq!(listed[0].guest_tier, "");
    assert_eq!(tiers.calls(), 0);
}

#[tokio::test]
async fn host_lists_show_tiers_and_look_each_guest_up_once() {
    let first = discounted_detail(Role::Host);
    let mut second = discounted_detail(Role::Host);
    second.booking.guest_id = first.booking.guest_id;
    let third = discounted_detail(Role::Host);
    let tiers = TierStub::knowing([
        (first.booking.guest_id, Tier::Good),
        (third.booking.guest_id, Tier::New),
    ]);
    let service = viewing(
        DetailState {
            host_list: vec![first.clone(), second, third],
            ..DetailState::default()
        },
        tiers.clone(),
    );
    let shown = |details: Vec<Detail>| {
        details
            .into_iter()
            .map(|detail| detail.guest_tier)
            .collect::<Vec<_>>()
    };
    let bookings = service.list_for_host(first.host_id).await.unwrap();
    assert_eq!(shown(bookings), ["good", "good", "new"]);
    assert_eq!(tiers.calls(), 2);
    let requests = service.list_requests_for_host(first.host_id).await.unwrap();
    assert_eq!(shown(requests), ["good", "good", "new"]);
    assert_eq!(tiers.calls(), 4);
}

#[tokio::test]
async fn host_view_still_loads_when_a_tier_cannot_be_worked_out() {
    let detail = discounted_detail(Role::Host);
    let service = viewing(
        DetailState {
            host_list: vec![detail.clone()],
            ..DetailState::default()
        },
        Arc::new(TierStub {
            fails: true,
            ..TierStub::default()
        }),
    );
    let got = service
        .list_requests_for_host(detail.host_id)
        .await
        .unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].guest_tier, "");
}

#[tokio::test]
async fn approve_answers_the_host_with_a_tier_but_never_tells_the_guest() {
    let fixture = approval_fixture();
    let tiers = TierStub::knowing([(fixture.detail.booking.guest_id, Tier::Top)]);
    let approved = fixture
        .service
        .with_guest_tiers(tiers)
        .approve(fixture.detail.host_id, fixture.detail.booking.id)
        .await
        .unwrap();
    assert_eq!(approved.guest_tier, "top");
    let events = fixture.publisher.events();
    assert_eq!(
        serde_json::to_value(events[0].2).unwrap(),
        json!({ "booking_id": fixture.detail.booking.id, "status": "confirmed" })
    );
}
