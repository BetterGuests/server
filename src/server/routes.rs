use std::sync::Arc;

use axum::Router;
use axum::extract::Request;
use axum::handler::Handler;
use axum::middleware::from_fn_with_state;
use axum::response::Response;
use axum::routing::{MethodRouter, any};

use super::limits::*;
use super::mux::Mux;
use super::stack::with_middleware;
use super::status::{Pinger, features, health, ready};
use crate::account_deletion::{self, AccountDeletionService};
use crate::agent_api::{self, McpServer};
use crate::agent_oauth::{self, OAuthServer};
use crate::airbnb_prices;
use crate::auth::{Authenticator, optional_sign_in, require_sign_in};
use crate::auto_messages::{self, AutoMessageApi};
use crate::availability;
use crate::bans::{self, BanService};
use crate::bookings::{self, BookingApi};
use crate::boosts;
use crate::calendars;
use crate::cancellations::{self, CancellationService};
use crate::compliance::{self, ComplianceService};
use crate::destinations::{self, DestinationService};
use crate::direct_checkout;
use crate::feedback::{self, FeedbackService};
use crate::guest_mail;
use crate::host_billing;
use crate::host_discounts;
use crate::host_payouts;
use crate::identity_proxy;
use crate::listings::{self, ListingApi};
use crate::manual_id::{self, ManualIdService};
use crate::messages::{self, MessageApi};
use crate::nearby;
use crate::notifications::{self, NotificationApi};
use crate::photo_reviews::{self, PhotoReviewService};
use crate::pricing;
use crate::profiles::{self, ProfileHandlers};
use crate::proofs::{self, ProofApi};
use crate::realtime::{self, RealtimeHandler};
use crate::reports::{self, ReportApi};
use crate::reviews::{self, ReviewApi};
use crate::search_assist;
use crate::site_bookings;
use crate::stay_payouts;
use crate::stays::{self, StayService};
use crate::team_events::{self, TeamEventsService};
use crate::test_skip::{self, Shortcuts};
use crate::third_party_integrations::pms::{self, PmsApi};
use crate::trust;
use crate::verification::{self, VerificationHttp};
use crate::waitlist::{self, WaitlistService};
use crate::wishlists;

pub type Wrapper = Arc<dyn Fn(MethodRouter) -> MethodRouter + Send + Sync>;

#[derive(Clone)]
pub struct AgentAccess {
    pub oauth: Arc<OAuthServer>,
    pub secret: Vec<u8>,
    pub web_url: String,
}

pub struct RouteDeps {
    pub database: Arc<dyn Pinger>,
    pub origins: Vec<String>,
    pub authenticate: Option<Wrapper>,
    pub authenticate_optional: Option<Wrapper>,
    pub agent: Option<AgentAccess>,
    pub account_deletion: Option<Arc<AccountDeletionService>>,
    pub listings: Option<Arc<ListingApi>>,
    pub proofs: Option<Arc<ProofApi>>,
    pub nearby: Option<Arc<dyn nearby::PlaceSearcher>>,
    pub destinations: Option<Arc<DestinationService>>,
    pub reviews: Option<Arc<ReviewApi>>,
    pub bookings: Option<Arc<BookingApi>>,
    pub direct_checkout: Option<Arc<dyn direct_checkout::Quotes>>,
    pub booking_links: Option<Arc<dyn direct_checkout::BookingLinks>>,
    pub host_rules: Option<Arc<dyn direct_checkout::HostRules>>,
    pub verification: Option<Arc<VerificationHttp>>,
    pub identity: Option<Arc<identity_proxy::HttpHandler>>,
    pub trust: Option<Arc<trust::Service>>,
    pub compliance: Option<Arc<ComplianceService>>,
    pub profiles: Option<Arc<ProfileHandlers>>,
    pub messages: Option<Arc<MessageApi>>,
    pub realtime: Option<Arc<RealtimeHandler>>,
    pub waitlist: Option<Arc<WaitlistService>>,
    pub availability: Option<Arc<dyn availability::Reader>>,
    pub pricing: Option<Arc<dyn pricing::Manager>>,
    pub host_discounts: Option<Arc<dyn host_discounts::Manager>>,
    pub stays: Option<Arc<StayService>>,
    pub auto_messages: Option<Arc<AutoMessageApi>>,
    pub inbox: Option<Arc<NotificationApi>>,
    pub cancellations: Option<Arc<CancellationService>>,
    pub user_map: Option<Arc<dyn crate::user_map::Reader>>,
    pub team_events: Option<Arc<TeamEventsService>>,
    pub reports: Option<Arc<ReportApi>>,
    pub feedback: Option<Arc<FeedbackService>>,
    pub shortcuts: Option<Shortcuts>,
    pub bans: Option<Arc<BanService>>,
    pub manual_id: Option<Arc<ManualIdService>>,
    pub photo_reviews: Option<Arc<PhotoReviewService>>,
    pub pms: Option<Arc<PmsApi>>,
    pub host_billing: Option<Arc<host_billing::Service>>,
    pub host_payouts: Option<Arc<host_payouts::Service>>,
    pub stay_payouts: Option<Arc<stay_payouts::Service>>,
    pub site_bookings: Option<Arc<site_bookings::PostgresStore>>,
    pub stripe_events: Option<Arc<host_payouts::EventReceiver>>,
    pub guest_mail: Option<Arc<guest_mail::Receiver>>,
    pub boosts: Option<Arc<boosts::Service>>,
    pub calendars: Option<Arc<dyn calendars::Manager>>,
    pub search_assist: Option<Arc<dyn search_assist::Interpreter>>,
    pub wishlists: Option<Arc<dyn wishlists::Shelf>>,
    pub airbnb_prices: Option<Arc<airbnb_prices::Service>>,
}

impl RouteDeps {
    pub fn new(database: Arc<dyn Pinger>) -> Self {
        Self {
            database,
            origins: Vec::new(),
            authenticate: None,
            authenticate_optional: None,
            agent: None,
            account_deletion: None,
            listings: None,
            proofs: None,
            nearby: None,
            destinations: None,
            reviews: None,
            bookings: None,
            direct_checkout: None,
            booking_links: None,
            host_rules: None,
            verification: None,
            identity: None,
            trust: None,
            compliance: None,
            profiles: None,
            messages: None,
            realtime: None,
            waitlist: None,
            availability: None,
            pricing: None,
            host_discounts: None,
            stays: None,
            auto_messages: None,
            inbox: None,
            cancellations: None,
            user_map: None,
            team_events: None,
            reports: None,
            feedback: None,
            shortcuts: None,
            bans: None,
            manual_id: None,
            photo_reviews: None,
            pms: None,
            host_billing: None,
            host_payouts: None,
            stay_payouts: None,
            site_bookings: None,
            stripe_events: None,
            guest_mail: None,
            boosts: None,
            calendars: None,
            search_assist: None,
            wishlists: None,
            airbnb_prices: None,
        }
    }

    pub fn sign_in_with(&mut self, authenticator: &Authenticator) {
        let required = authenticator.clone();
        self.authenticate = Some(Arc::new(move |route: MethodRouter| {
            route.layer(from_fn_with_state(required.clone(), require_sign_in))
        }));
        let optional = authenticator.clone();
        self.authenticate_optional = Some(Arc::new(move |route: MethodRouter| {
            route.layer(from_fn_with_state(optional.clone(), optional_sign_in))
        }));
    }

    fn adult(&self, route: MethodRouter) -> MethodRouter {
        match &self.compliance {
            Some(compliance) => route.layer(from_fn_with_state(
                compliance.clone(),
                compliance::require_adult,
            )),
            None => any(unwired),
        }
    }
}

async fn unwired() -> Response {
    panic!("the handler for this route is not wired")
}

fn call<H, T, S>(handler: H, state: &Option<S>) -> MethodRouter
where
    H: Handler<T, S>,
    T: 'static,
    S: Clone + Send + Sync + 'static,
{
    match state {
        Some(state) => any(handler).with_state(state.clone()),
        None => any(unwired),
    }
}

fn dispatch(mux: Mux) -> MethodRouter {
    let mux = Arc::new(mux);
    any(move |request: Request| {
        let mux = mux.clone();
        async move { mux.serve(request).await }
    })
}

pub struct Tables {
    pub public: Mux,
    pub signed_in: Option<Mux>,
    agent: Option<Arc<McpServer>>,
}

pub fn tables(deps: &RouteDeps) -> Tables {
    let mut public = Mux::new();
    public.handle("GET /health", any(health));
    public.handle("GET /ready", any(ready).with_state(deps.database.clone()));
    mount_verification(deps, &mut public);
    mount_public(deps, &mut public);
    mount_stripe_events(deps, &mut public);
    mount_guest_mail(deps, &mut public);
    let signed_in = deps.authenticate.as_ref().map(|authenticate| {
        let api = authenticated_api(deps);
        public.handle(
            "/api/v1/",
            authenticate(limit_account_writes(dispatch(api.clone()))),
        );
        api
    });
    let agent = mount_agent_access(deps, &mut public);
    Tables {
        public,
        signed_in,
        agent,
    }
}

pub fn routes(deps: &RouteDeps) -> Router {
    let tables = tables(deps);
    let handler = with_middleware(
        Router::new().fallback_service(dispatch(tables.public)),
        &deps.origins,
    );
    if let Some(agent) = tables.agent {
        agent.set_upstream(handler.clone());
    }
    handler
}

fn mount_agent_access(deps: &RouteDeps, mux: &mut Mux) -> Option<Arc<McpServer>> {
    let access = deps.agent.as_ref()?;
    let oauth = &Some(access.oauth.clone());
    mux.handle(
        "GET /.well-known/oauth-protected-resource",
        call(agent_oauth::protected_resource, oauth),
    );
    mux.handle(
        "GET /.well-known/oauth-protected-resource/mcp",
        call(agent_oauth::protected_resource, oauth),
    );
    mux.handle(
        "GET /.well-known/oauth-authorization-server",
        call(agent_oauth::server_metadata, oauth),
    );
    mux.handle(
        "POST /oauth/register",
        per_account(OAUTH_REGISTER, call(agent_oauth::register, oauth)),
    );
    mux.handle(
        "POST /oauth/token",
        per_account(OAUTH_TOKEN, call(agent_oauth::token, oauth)),
    );
    mux.handle("GET /oauth/authorize", call(agent_oauth::authorize, oauth));
    mux.handle(
        "GET /api/v1/oauth/authorization",
        per_account(OAUTH_REGISTER, call(agent_oauth::describe, oauth)),
    );
    let agent = Arc::new(McpServer::new(
        access.oauth.resource_metadata_url(),
        access.secret.clone(),
        &access.web_url,
    ));
    mux.handle(
        "/mcp",
        per_account(AGENT_CALL, call(agent_api::mcp, &Some(agent.clone()))),
    );
    Some(agent)
}

fn mount_verification(deps: &RouteDeps, mux: &mut Mux) {
    let (Some(_), Some(authenticate)) = (&deps.verification, &deps.authenticate) else {
        return;
    };
    mux.handle(
        "DELETE /api/v1/verification/data",
        authenticate(call(verification::delete_id_data, &deps.verification)),
    );
}

fn mount_public(deps: &RouteDeps, mux: &mut Mux) {
    let listings = &deps.listings;
    if listings.is_some() {
        mux.handle(
            "GET /api/v1/listings",
            call(listings::list_listings, listings),
        );
        mux.handle(
            "GET /api/v1/listings/featured",
            call(listings::featured, listings),
        );
        mux.handle(
            "GET /api/v1/listings/search",
            limit_destination_search(call(listings::search, listings)),
        );
        mux.handle(
            "GET /api/v1/listings/{listing_id}",
            call(listings::get_listing, listings),
        );
        mux.handle(
            "GET /api/v1/listings/{listing_id}/cover",
            call(listings::cover, listings),
        );
    }
    mux.handle(
        "GET /api/v1/features",
        any(features).with_state(deps.search_assist.is_some()),
    );
    if deps.search_assist.is_some() {
        mux.handle(
            "POST /api/v1/search/interpret",
            limit_search_assist(call(search_assist::interpret, &deps.search_assist)),
        );
    }
    if deps.nearby.is_some() {
        mux.handle(
            "GET /api/v1/listings/{listing_id}/nearby",
            call(nearby::search, &deps.nearby),
        );
    }
    if deps.destinations.is_some() {
        mux.handle(
            "GET /api/v1/destinations/suggest",
            limit_destination_search(call(destinations::suggest, &deps.destinations)),
        );
        mux.handle(
            "GET /api/v1/destinations/resolve",
            limit_destination_search(call(destinations::resolve, &deps.destinations)),
        );
    }
    if deps.availability.is_some() {
        mux.handle(
            "GET /api/v1/listings/{listing_id}/booked-dates",
            call(availability::list_booked_dates, &deps.availability),
        );
    }
    if deps.host_rules.is_some() {
        mux.handle(
            "GET /api/v1/listings/{listing_id}/stay-rules",
            call(direct_checkout::stay_rules, &deps.host_rules),
        );
    }
    if deps.realtime.is_some() {
        mux.handle(
            "GET /api/v1/realtime",
            call(realtime::connect, &deps.realtime),
        );
    }
    if deps.waitlist.is_some() {
        mux.handle(
            "POST /api/v1/waitlist",
            per_account(WAITLIST_JOIN, call(waitlist::join, &deps.waitlist)),
        );
    }
    let reviews = &deps.reviews;
    if reviews.is_some() {
        mux.handle(
            "GET /api/v1/listings/{listing_id}/reviews",
            call(reviews::listing_reviews, reviews),
        );
        mux.handle(
            "GET /api/v1/listings/{listing_id}/reviews/summary",
            call(reviews::listing_review_summary, reviews),
        );
        mux.handle(
            "GET /api/v1/reviews",
            call(reviews::reviews_for_listings, reviews),
        );
    }
    if deps.pricing.is_some() {
        let quote = call(pricing::quote, &deps.pricing);
        let quote = match &deps.authenticate_optional {
            Some(optional) => optional(quote),
            None => quote,
        };
        mux.handle("GET /api/v1/listings/{listing_id}/quote", quote);
    }
    if deps.profiles.is_some() {
        mux.handle(
            "GET /api/v1/users/{user_id}",
            call(profiles::get_public_profile, &deps.profiles),
        );
    }
    if deps.calendars.is_some() {
        mux.handle(
            "GET /api/v1/calendars/{file}",
            call(calendars::export_calendar, &deps.calendars),
        );
    }
    if deps.inbox.is_some() {
        mux.handle(
            "GET /api/v1/email/unsubscribe",
            any(notifications::unsubscribe_page),
        );
        mux.handle(
            "POST /api/v1/email/unsubscribe",
            call(notifications::unsubscribe, &deps.inbox),
        );
    }
}

fn mount_guest_mail(deps: &RouteDeps, mux: &mut Mux) {
    if deps.guest_mail.is_some() {
        mux.handle(
            "POST /webhooks/resend",
            call(guest_mail::webhook, &deps.guest_mail),
        );
    }
}

fn mount_stripe_events(deps: &RouteDeps, mux: &mut Mux) {
    if deps.stripe_events.is_some() {
        mux.handle(
            "POST /webhooks/stripe",
            call(host_payouts::webhook, &deps.stripe_events),
        );
    }
}

fn authenticated_api(deps: &RouteDeps) -> Mux {
    let mut api = Mux::new();
    mount_agent_consent(deps, &mut api);
    mount_compliance(deps, &mut api);
    mount_calendar_sync(deps, &mut api);
    mount_identity(deps, &mut api);
    mount_trust(deps, &mut api);
    mount_property_import(deps, &mut api);
    mount_hosting(deps, &mut api);
    mount_listing_management(deps, &mut api);
    mount_reviews_and_stays(deps, &mut api);
    mount_team(deps, &mut api);
    mount_test_shortcuts(deps, &mut api);
    mount_inbox(deps, &mut api);
    mount_bookings(deps, &mut api);
    mount_conversations(deps, &mut api);
    mount_account(deps, &mut api);
    mount_wishlists(deps, &mut api);
    mount_airbnb_prices(deps, &mut api);
    api
}

fn mount_agent_consent(deps: &RouteDeps, api: &mut Mux) {
    let Some(access) = &deps.agent else {
        return;
    };
    let oauth = &Some(access.oauth.clone());
    api.handle(
        "POST /api/v1/oauth/consent",
        per_account(OAUTH_CONSENT, call(agent_oauth::consent, oauth)),
    );
    api.handle(
        "GET /api/v1/oauth/connections",
        call(agent_oauth::connections, oauth),
    );
    api.handle(
        "DELETE /api/v1/oauth/connections/{client_id}",
        per_account(OAUTH_CONSENT, call(agent_oauth::disconnect, oauth)),
    );
}

fn mount_compliance(deps: &RouteDeps, api: &mut Mux) {
    let compliance = &deps.compliance;
    api.handle(
        "GET /api/v1/compliance/status",
        call(compliance::get_status, compliance),
    );
    api.handle(
        "POST /api/v1/compliance/age",
        call(compliance::confirm_age, compliance),
    );
    api.handle(
        "POST /api/v1/compliance/consents",
        call(compliance::grant_consent, compliance),
    );
    api.handle(
        "POST /api/v1/listings",
        per_account(
            LISTING_CREATE,
            deps.adult(call(listings::create_listing, &deps.listings)),
        ),
    );
}

fn mount_calendar_sync(deps: &RouteDeps, api: &mut Mux) {
    let calendars = &deps.calendars;
    if calendars.is_none() {
        return;
    }
    api.handle(
        "GET /api/v1/listings/{listing_id}/calendar-sync",
        call(calendars::calendar_overview, calendars),
    );
    api.handle(
        "POST /api/v1/listings/{listing_id}/calendar-sync/feeds",
        per_account(
            CALENDAR_SYNC,
            deps.adult(call(calendars::add_calendar_feed, calendars)),
        ),
    );
    api.handle(
        "POST /api/v1/listings/{listing_id}/calendar-sync/feeds/{feed_id}/refresh",
        per_account(
            CALENDAR_SYNC,
            deps.adult(call(calendars::refresh_calendar_feed, calendars)),
        ),
    );
    api.handle(
        "DELETE /api/v1/listings/{listing_id}/calendar-sync/feeds/{feed_id}",
        deps.adult(call(calendars::remove_calendar_feed, calendars)),
    );
    api.handle(
        "POST /api/v1/listings/{listing_id}/calendar-sync/link",
        per_account(
            CALENDAR_SYNC,
            deps.adult(call(calendars::reset_calendar_link, calendars)),
        ),
    );
    api.handle(
        "POST /api/v1/listings/{listing_id}/calendar-sync/blocks",
        per_account(
            CALENDAR_SYNC,
            deps.adult(call(calendars::block_calendar_dates, calendars)),
        ),
    );
    api.handle(
        "DELETE /api/v1/listings/{listing_id}/calendar-sync/blocks/{block_id}",
        deps.adult(call(calendars::unblock_calendar_dates, calendars)),
    );
}

fn mount_identity(deps: &RouteDeps, api: &mut Mux) {
    let identity = &deps.identity;
    if identity.is_none() {
        return;
    }
    api.handle(
        "POST /api/v1/identity/sessions",
        per_account(
            ID_SESSION,
            deps.adult(call(identity_proxy::start, identity)),
        ),
    );
    api.handle(
        "POST /api/v1/identity/sessions/claim",
        per_account(ID_CLAIM, call(identity_proxy::claim, identity)),
    );
    api.handle(
        "GET /api/v1/identity/sessions/{session_id}/status",
        call(identity_proxy::session_status, identity),
    );
    api.handle(
        "POST /api/v1/identity/sessions/{session_id}/upload",
        per_account(ID_UPLOAD, call(identity_proxy::upload, identity)),
    );
    api.handle(
        "POST /api/v1/identity/sessions/{session_id}/submit",
        per_account(ID_SESSION, call(identity_proxy::submit, identity)),
    );
    api.handle(
        "POST /api/v1/identity/sessions/{session_id}/cancel",
        per_account(ID_SESSION, call(identity_proxy::cancel, identity)),
    );
    api.handle(
        "GET /api/v1/identity/status",
        call(identity_proxy::status, identity),
    );
    api.handle(
        "GET /api/v1/identity/requirements",
        call(identity_proxy::requirements, identity),
    );
    api.handle(
        "GET /api/v1/admin/identity/reviews",
        per_account(ID_REVIEW, call(identity_proxy::review_queue, identity)),
    );
    api.handle(
        "GET /api/v1/admin/identity/reviews/{session_id}",
        per_account(ID_REVIEW, call(identity_proxy::review_item, identity)),
    );
    api.handle(
        "GET /api/v1/admin/identity/reviews/{session_id}/documents/{document_id}",
        per_account(ID_REVIEW, call(identity_proxy::review_photo, identity)),
    );
    api.handle(
        "POST /api/v1/admin/identity/reviews/{session_id}/decision",
        per_account(ID_REVIEW, call(identity_proxy::decide, identity)),
    );
    api.handle(
        "POST /api/v1/admin/identity/reviews/{session_id}/hold",
        per_account(ID_REVIEW, call(identity_proxy::legal_hold, identity)),
    );
}

fn mount_trust(deps: &RouteDeps, api: &mut Mux) {
    let trust = &deps.trust;
    if trust.is_none() {
        return;
    }
    api.handle("GET /api/v1/trust/status", call(trust::status, trust));
    api.handle(
        "POST /api/v1/trust/phone",
        per_account(ID_SESSION, call(trust::sync_phone, trust)),
    );
    api.handle(
        "POST /api/v1/trust/agreement",
        per_account(ID_SESSION, call(trust::accept_agreement, trust)),
    );
    api.handle(
        "GET /api/v1/trust/requirements",
        per_account(ACCOUNT_WRITES, call(trust::requirements, trust)),
    );
    api.handle(
        "GET /api/v1/listings/{listing_id}/guest-id-requirement",
        call(trust::listing_requirement, trust),
    );
    api.handle(
        "PUT /api/v1/listings/{listing_id}/guest-id-requirement",
        per_account(
            ACCOUNT_WRITES,
            deps.adult(call(trust::listing_requirement, trust)),
        ),
    );
    api.handle(
        "PUT /api/v1/admin/accounts/{account_id}/id-requirement",
        per_account(ID_REVIEW, call(trust::team_requirement, trust)),
    );
    api.handle(
        "PUT /api/v1/admin/accounts/{account_id}/link-clearance",
        per_account(ID_REVIEW, call(trust::link_clearance, trust)),
    );
}

fn mount_property_import(deps: &RouteDeps, api: &mut Mux) {
    let pms = &deps.pms;
    if pms.is_none() {
        return;
    }
    api.handle(
        "GET /api/v1/hosting/pms/providers",
        call(pms::providers, pms),
    );
    api.handle(
        "POST /api/v1/hosting/pms/authorize",
        per_account(PMS_SIGN_IN, deps.adult(call(pms::authorize, pms))),
    );
    api.handle(
        "POST /api/v1/hosting/pms/connect",
        per_account(PMS_SIGN_IN, deps.adult(call(pms::connect, pms))),
    );
    api.handle(
        "POST /api/v1/hosting/pms/preview",
        per_account(PMS_PREVIEW, deps.adult(call(pms::preview, pms))),
    );
    api.handle(
        "POST /api/v1/hosting/pms/import",
        per_account(PMS_IMPORT, deps.adult(call(pms::import_properties, pms))),
    );
    api.handle(
        "POST /api/v1/hosting/pms/sync/preview",
        per_account(PMS_PREVIEW, deps.adult(call(pms::sync_preview, pms))),
    );
    api.handle(
        "POST /api/v1/hosting/pms/sync",
        per_account(PMS_IMPORT, deps.adult(call(pms::sync_places, pms))),
    );
    api.handle(
        "DELETE /api/v1/hosting/pms/tokens/{provider}",
        per_account(PMS_SIGN_IN, call(pms::forget_token, pms)),
    );
    api.handle(
        "GET /api/v1/hosting/pms/photos",
        call(pms::photo_progress, pms),
    );
    api.handle(
        "GET /api/v1/hosting/pms/connections",
        call(pms::connections, pms),
    );
    api.handle(
        "DELETE /api/v1/hosting/pms/connections/{provider}",
        per_account(PMS_SIGN_IN, call(pms::disconnect, pms)),
    );
}

fn mount_hosting(deps: &RouteDeps, api: &mut Mux) {
    let billing = &deps.host_billing;
    api.handle(
        "GET /api/v1/hosting/billing",
        call(host_billing::summary, billing),
    );
    api.handle(
        "POST /api/v1/hosting/billing/setup",
        per_account(
            ACCOUNT_WRITES,
            deps.adult(call(host_billing::start_setup, billing)),
        ),
    );
    api.handle(
        "POST /api/v1/hosting/billing/card",
        per_account(
            ACCOUNT_WRITES,
            deps.adult(call(host_billing::finish_setup, billing)),
        ),
    );
    api.handle(
        "PUT /api/v1/hosting/billing/cards/{card_id}/default",
        per_account(ACCOUNT_WRITES, call(host_billing::make_default, billing)),
    );
    api.handle(
        "DELETE /api/v1/hosting/billing/cards/{card_id}",
        per_account(ACCOUNT_WRITES, call(host_billing::remove_card, billing)),
    );
    api.handle(
        "PUT /api/v1/hosting/billing/listings/{listing_id}",
        per_account(
            ACCOUNT_WRITES,
            call(host_billing::choose_listing_card, billing),
        ),
    );
    let payouts = &deps.host_payouts;
    api.handle(
        "GET /api/v1/hosting/payments",
        call(host_payouts::status, payouts),
    );
    api.handle(
        "POST /api/v1/hosting/payments/sign-up",
        per_account(
            PAYMENTS_SIGN_UP,
            deps.adult(call(host_payouts::sign_up, payouts)),
        ),
    );
    let sent = &deps.stay_payouts;
    api.handle(
        "GET /api/v1/hosting/payments/payouts",
        call(stay_payouts::overview, sent),
    );
    api.handle(
        "GET /api/v1/hosting/payments/payouts/{booking_id}",
        call(stay_payouts::one, sent),
    );
    api.handle(
        "POST /api/v1/hosting/payments/bank-details",
        per_account(
            PAYMENTS_SIGN_UP,
            deps.adult(call(stay_payouts::bank_details, sent)),
        ),
    );
    api.handle(
        "GET /api/v1/hosting/site-bookings",
        call(site_bookings::overview, &deps.site_bookings),
    );
    api.handle(
        "POST /api/v1/hosting/site-bookings/{site_booking_id}/answer",
        per_account(
            ACCOUNT_WRITES,
            call(site_bookings::answer, &deps.site_bookings),
        ),
    );
    api.handle(
        "POST /api/v1/hosting/site-bookings/{site_booking_id}/dispute",
        per_account(
            ACCOUNT_WRITES,
            call(site_bookings::dispute, &deps.site_bookings),
        ),
    );
    let boosts = &deps.boosts;
    api.handle("GET /api/v1/hosting/boosts", call(boosts::overview, boosts));
    api.handle(
        "POST /api/v1/hosting/listings/{listing_id}/boost",
        per_account(ACCOUNT_WRITES, deps.adult(call(boosts::purchase, boosts))),
    );
    api.handle(
        "DELETE /api/v1/hosting/listings/{listing_id}/boost",
        per_account(
            ACCOUNT_WRITES,
            deps.adult(call(boosts::stop_renewing, boosts)),
        ),
    );
    api.handle(
        "PUT /api/v1/hosting/listings/{listing_id}/boost",
        per_account(
            ACCOUNT_WRITES,
            deps.adult(call(boosts::resume_renewing, boosts)),
        ),
    );
}

fn mount_listing_management(deps: &RouteDeps, api: &mut Mux) {
    let listings = &deps.listings;
    let proofs = &deps.proofs;
    api.handle(
        "POST /api/v1/listings/{listing_id}/publish",
        per_account(
            LISTING_PUBLISH,
            deps.adult(call(listings::publish_listing, listings)),
        ),
    );
    api.handle(
        "POST /api/v1/listings/{listing_id}/proof/uploads",
        per_account(
            PROOF_UPLOAD,
            deps.adult(call(proofs::request_upload, proofs)),
        ),
    );
    api.handle(
        "POST /api/v1/listings/{listing_id}/proof",
        per_account(PROOF_UPLOAD, deps.adult(call(proofs::submit, proofs))),
    );
    api.handle(
        "GET /api/v1/listings/{listing_id}/proof",
        call(proofs::status, proofs),
    );
    api.handle(
        "GET /api/v1/listings/{listing_id}/setup",
        call(listings::get_setup, listings),
    );
    api.handle(
        "POST /api/v1/listings/{listing_id}/photos/uploads",
        per_account(
            PHOTO_UPLOAD,
            deps.adult(call(listings::request_photo_upload, listings)),
        ),
    );
    api.handle(
        "POST /api/v1/listings/{listing_id}/photos",
        per_account(
            PHOTO_UPLOAD,
            deps.adult(call(listings::add_photo, listings)),
        ),
    );
    api.handle(
        "DELETE /api/v1/listings/{listing_id}/photos/{photo_id}",
        deps.adult(call(listings::remove_photo, listings)),
    );
    api.handle(
        "PUT /api/v1/listings/{listing_id}/photos/order",
        deps.adult(call(listings::reorder_photos, listings)),
    );
    api.handle(
        "PUT /api/v1/listings/{listing_id}/words",
        deps.adult(call(listings::set_words, listings)),
    );
    api.handle(
        "PUT /api/v1/listings/{listing_id}/rules",
        deps.adult(call(listings::set_rules, listings)),
    );
    api.handle(
        "PUT /api/v1/listings/{listing_id}/price",
        deps.adult(call(listings::set_price, listings)),
    );
    api.handle(
        "PUT /api/v1/listings/{listing_id}/minimum-nights",
        deps.adult(call(listings::set_minimum_nights, listings)),
    );
    api.handle(
        "PUT /api/v1/listings/{listing_id}/booking-link",
        deps.adult(call(listings::set_booking_link, listings)),
    );
    if deps.pricing.is_some() {
        api.handle(
            "GET /api/v1/listings/{listing_id}/night-rates",
            call(pricing::rates, &deps.pricing),
        );
    }
    let discounts = &deps.host_discounts;
    if discounts.is_some() {
        api.handle(
            "GET /api/v1/hosting/discount-tiers",
            call(host_discounts::get, discounts),
        );
        api.handle(
            "GET /api/v1/guest/listing-discounts",
            call(host_discounts::guest_listing_discounts, discounts),
        );
        api.handle(
            "PUT /api/v1/hosting/discount-tiers",
            deps.adult(call(host_discounts::put, discounts)),
        );
    }
    api.handle(
        "DELETE /api/v1/listings/{listing_id}",
        deps.adult(call(listings::delete_listing, listings)),
    );
}

fn mount_reviews_and_stays(deps: &RouteDeps, api: &mut Mux) {
    let reviews = &deps.reviews;
    api.handle(
        "POST /api/v1/reviews",
        per_account(REVIEW, call(reviews::create_review, reviews)),
    );
    api.handle(
        "GET /api/v1/reviews/pending",
        call(reviews::pending_reviews, reviews),
    );
    api.handle(
        "GET /api/v1/reviews/about-me",
        call(reviews::reviews_about_me, reviews),
    );
    api.handle(
        "GET /api/v1/bookings/{booking_id}/reviews",
        call(reviews::booking_reviews, reviews),
    );
    api.handle(
        "GET /api/v1/hosting/conversations/{conversation_id}/guest-reviews",
        call(reviews::conversation_guest_reviews, reviews),
    );
    api.handle(
        "GET /api/v1/hosting/bookings/{booking_id}/guest-reviews",
        call(reviews::booking_guest_reviews, reviews),
    );
    api.handle(
        "GET /api/v1/hosting/bookings/{booking_id}/guest-reviews/summary",
        call(reviews::booking_guest_review_summary, reviews),
    );
    let stays = &deps.stays;
    api.handle(
        "GET /api/v1/bookings/{booking_id}/stay",
        call(stays::get_stay, stays),
    );
    api.handle(
        "POST /api/v1/bookings/{booking_id}/check-in",
        call(stays::check_in, stays),
    );
    api.handle(
        "POST /api/v1/bookings/{booking_id}/check-out",
        call(stays::check_out, stays),
    );
    api.handle(
        "GET /api/v1/listings/{listing_id}/arrival-guide",
        call(stays::get_guide, stays),
    );
    api.handle(
        "PUT /api/v1/listings/{listing_id}/arrival-guide",
        deps.adult(call(stays::save_guide, stays)),
    );
    let auto = &deps.auto_messages;
    api.handle(
        "GET /api/v1/listings/{listing_id}/auto-messages",
        call(auto_messages::list_auto_messages, auto),
    );
    api.handle(
        "POST /api/v1/listings/{listing_id}/auto-messages",
        deps.adult(call(auto_messages::create_auto_message, auto)),
    );
    api.handle(
        "PUT /api/v1/listings/{listing_id}/auto-messages/{auto_message_id}",
        deps.adult(call(auto_messages::update_auto_message, auto)),
    );
    api.handle(
        "DELETE /api/v1/listings/{listing_id}/auto-messages/{auto_message_id}",
        deps.adult(call(auto_messages::delete_auto_message, auto)),
    );
    api.handle(
        "GET /api/v1/auto-messages",
        call(auto_messages::list_auto_messages, auto),
    );
    api.handle(
        "POST /api/v1/auto-messages",
        deps.adult(call(auto_messages::create_auto_message, auto)),
    );
    api.handle(
        "PUT /api/v1/auto-messages/{auto_message_id}",
        deps.adult(call(auto_messages::update_auto_message, auto)),
    );
    api.handle(
        "DELETE /api/v1/auto-messages/{auto_message_id}",
        deps.adult(call(auto_messages::delete_auto_message, auto)),
    );
    let cancellations = &deps.cancellations;
    api.handle(
        "GET /api/v1/bookings/{booking_id}/cancellation",
        call(cancellations::get_cancellation, cancellations),
    );
    api.handle(
        "POST /api/v1/bookings/{booking_id}/cancellation",
        call(cancellations::cancel_stay, cancellations),
    );
    api.handle(
        "POST /api/v1/bookings/{booking_id}/report",
        per_account(
            STAY_REPORT,
            call(cancellations::report_problem, cancellations),
        ),
    );
}

fn mount_team(deps: &RouteDeps, api: &mut Mux) {
    let proofs = &deps.proofs;
    let cancellations = &deps.cancellations;
    api.handle("GET /api/v1/admin/me", call(proofs::me, proofs));
    api.handle(
        "GET /api/v1/admin/user-map",
        call(crate::user_map::summary, &deps.user_map),
    );
    api.handle(
        "GET /api/v1/admin/events",
        call(team_events::team_event_feed, &deps.team_events),
    );
    api.handle(
        "GET /api/v1/admin/property-proofs",
        call(proofs::list_for_review, proofs),
    );
    api.handle(
        "POST /api/v1/admin/property-proofs/{proof_id}/revoke",
        call(proofs::revoke, proofs),
    );
    api.handle(
        "POST /api/v1/admin/property-proofs/{proof_id}/overturn",
        call(proofs::overturn, proofs),
    );
    api.handle(
        "POST /api/v1/admin/property-proofs/{proof_id}/erase",
        call(proofs::erase, proofs),
    );
    api.handle(
        "POST /api/v1/admin/property-proofs/{proof_id}/decision",
        call(proofs::decide, proofs),
    );
    api.handle(
        "GET /api/v1/admin/stay-reports",
        call(cancellations::list_stay_reports, cancellations),
    );
    api.handle("GET /api/v1/admin/bans", call(bans::list_bans, &deps.bans));
    api.handle(
        "POST /api/v1/admin/bans",
        call(bans::create_ban, &deps.bans),
    );
    api.handle(
        "POST /api/v1/admin/bans/{ban_id}/lift",
        call(bans::lift_ban, &deps.bans),
    );
    api.handle(
        "POST /api/v1/identity/manual-check",
        per_account(
            MANUAL_ID,
            call(manual_id::ask_manual_check, &deps.manual_id),
        ),
    );
    api.handle(
        "GET /api/v1/admin/identity/manual-checks",
        call(manual_id::list_manual_checks, &deps.manual_id),
    );
    api.handle(
        "POST /api/v1/admin/identity/manual-checks/{account_id}/verify",
        call(manual_id::verify_manual_check, &deps.manual_id),
    );
    api.handle(
        "GET /api/v1/admin/listing-photos",
        call(photo_reviews::list_photos, &deps.photo_reviews),
    );
    api.handle(
        "POST /api/v1/admin/listing-photos/{photo_id}/decision",
        call(photo_reviews::decide_photo, &deps.photo_reviews),
    );
    api.handle(
        "GET /api/v1/admin/site-booking-disputes",
        call(site_bookings::disputes, &deps.site_bookings),
    );
    api.handle(
        "POST /api/v1/admin/site-booking-disputes/{site_booking_id}/decision",
        call(site_bookings::settle_dispute, &deps.site_bookings),
    );
    api.handle(
        "POST /api/v1/admin/site-bookings/{site_booking_id}/cleaning",
        call(site_bookings::set_cleaning, &deps.site_bookings),
    );
    api.handle(
        "POST /api/v1/admin/bookings/{booking_id}/cancellation",
        call(cancellations::team_cancel, cancellations),
    );
    api.handle(
        "GET /api/v1/admin/listings",
        call(cancellations::admin_listings, cancellations),
    );
    api.handle(
        "GET /api/v1/admin/listings/popular",
        call(cancellations::popular_listings, cancellations),
    );
    api.handle(
        "POST /api/v1/admin/listings/{listing_id}/pause",
        call(cancellations::pause_listing, cancellations),
    );
    api.handle(
        "DELETE /api/v1/admin/listings/{listing_id}/pause",
        call(cancellations::unpause_listing, cancellations),
    );
    api.handle(
        "POST /api/v1/admin/stay-reports/{booking_id}/decision",
        call(cancellations::resolve_stay_report, cancellations),
    );
    api.handle(
        "POST /api/v1/reports",
        per_account(USER_REPORT, call(reports::file_report, &deps.reports)),
    );
    api.handle(
        "GET /api/v1/admin/user-reports",
        call(reports::list_reports, &deps.reports),
    );
    api.handle(
        "POST /api/v1/admin/user-reports/{report_id}/decision",
        call(reports::resolve_report, &deps.reports),
    );
    api.handle(
        "POST /api/v1/feedback",
        per_account(FEEDBACK, call(feedback::send_feedback, &deps.feedback)),
    );
    api.handle(
        "GET /api/v1/admin/feedback",
        call(feedback::list_feedback, &deps.feedback),
    );
    api.handle(
        "GET /api/v1/admin/feedback/{feedback_id}/screenshot",
        call(feedback::feedback_screenshot, &deps.feedback),
    );
    api.handle(
        "POST /api/v1/admin/feedback/{feedback_id}/resolve",
        call(feedback::resolve_feedback, &deps.feedback),
    );
}

fn mount_test_shortcuts(deps: &RouteDeps, api: &mut Mux) {
    let Some(shortcuts) = &deps.shortcuts else {
        return;
    };
    let testers = |route: MethodRouter| {
        route.layer(from_fn_with_state(
            shortcuts.testers.clone(),
            test_skip::only_testers,
        ))
    };
    let time = &Some(shortcuts.time_skip.clone());
    api.handle(
        "GET /api/v1/test/bookings/{booking_id}/time-skip",
        testers(call(test_skip::time_skip_stages, time)),
    );
    api.handle(
        "POST /api/v1/test/bookings/{booking_id}/time-skip",
        testers(call(test_skip::skip_time, time)),
    );
    api.handle(
        "GET /api/v1/test/verification/skip",
        testers(any(test_skip::id_skip_available)),
    );
    api.handle(
        "POST /api/v1/test/verification/skip",
        testers(call(
            test_skip::skip_id_check,
            &Some(shortcuts.id_skip.clone()),
        )),
    );
}

fn mount_inbox(deps: &RouteDeps, api: &mut Mux) {
    let inbox = &deps.inbox;
    api.handle(
        "GET /api/v1/email/preferences",
        call(notifications::email_preferences, inbox),
    );
    api.handle(
        "PUT /api/v1/email/preferences",
        call(notifications::save_email_preferences, inbox),
    );
    api.handle(
        "POST /api/v1/email/interests",
        per_account(INTEREST, call(notifications::record_interest, inbox)),
    );
    api.handle(
        "GET /api/v1/notifications",
        call(notifications::list_notifications, inbox),
    );
    api.handle(
        "POST /api/v1/notifications/read",
        call(notifications::mark_all_notifications_read, inbox),
    );
    api.handle(
        "POST /api/v1/notifications/{notification_id}/read",
        call(notifications::mark_notification_read, inbox),
    );
}

fn mount_bookings(deps: &RouteDeps, api: &mut Mux) {
    let bookings = &deps.bookings;
    api.handle(
        "POST /api/v1/bookings",
        per_account(
            BOOKING_REQUEST,
            deps.adult(call(bookings::create_booking, bookings)),
        ),
    );
    api.handle(
        "GET /api/v1/bookings",
        call(bookings::list_my_bookings, bookings),
    );
    api.handle(
        "GET /api/v1/bookings/{booking_id}",
        call(bookings::get_booking, bookings),
    );
    api.handle(
        "POST /api/v1/bookings/{booking_id}/cancel",
        call(bookings::cancel_booking, bookings),
    );
    api.handle(
        "POST /api/v1/bookings/{booking_id}/checkout",
        per_account(CHECKOUT_PAGE, call(bookings::continue_checkout, bookings)),
    );
    api.handle(
        "GET /api/v1/hosting/booking-requests",
        call(bookings::list_host_requests, bookings),
    );
    api.handle(
        "GET /api/v1/hosting/bookings",
        call(bookings::list_host_bookings, bookings),
    );
    api.handle(
        "GET /api/v1/hosting/listings",
        call(listings::list_host_listings, &deps.listings),
    );
    api.handle(
        "POST /api/v1/hosting/bookings/{booking_id}/approve",
        call(bookings::approve_booking, bookings),
    );
    api.handle(
        "POST /api/v1/hosting/bookings/{booking_id}/decline",
        call(bookings::decline_booking, bookings),
    );
    api.handle(
        "POST /api/v1/listings/{listing_id}/booking-link",
        limit_checkout_quotes(deps.adult(call(
            direct_checkout::open_booking_link,
            &deps.booking_links,
        ))),
    );
    if deps.direct_checkout.is_some() {
        api.handle(
            "POST /api/v1/listings/{listing_id}/checkout-quote",
            limit_checkout_quotes(
                deps.adult(call(direct_checkout::checkout_quote, &deps.direct_checkout)),
            ),
        );
    }
}

fn mount_conversations(deps: &RouteDeps, api: &mut Mux) {
    let messages = &deps.messages;
    api.handle(
        "GET /api/v1/conversations",
        call(messages::list_conversations, messages),
    );
    api.handle(
        "POST /api/v1/conversations",
        per_account(
            CONVERSATION,
            deps.adult(call(messages::open_conversation, messages)),
        ),
    );
    api.handle(
        "GET /api/v1/conversations/{conversation_id}",
        call(messages::get_conversation, messages),
    );
    api.handle(
        "DELETE /api/v1/conversations/{conversation_id}",
        call(messages::delete_conversation, messages),
    );
    api.handle(
        "PUT /api/v1/conversations/{conversation_id}/pin",
        call(messages::pin_conversation, messages),
    );
    api.handle(
        "GET /api/v1/conversations/{conversation_id}/messages",
        call(messages::list_messages, messages),
    );
    api.handle(
        "POST /api/v1/conversations/{conversation_id}/messages",
        per_account(MESSAGE, call(messages::send_message, messages)),
    );
    api.handle(
        "POST /api/v1/conversations/{conversation_id}/images",
        per_account(MESSAGE, call(messages::request_image_upload, messages)),
    );
    api.handle(
        "POST /api/v1/conversations/{conversation_id}/read",
        call(messages::mark_read, messages),
    );
    api.handle(
        "POST /api/v1/conversations/{conversation_id}/typing",
        call(messages::typing, messages),
    );
    api.handle(
        "DELETE /api/v1/conversations/{conversation_id}/messages/{message_id}",
        call(messages::delete_message, messages),
    );
    api.handle(
        "POST /api/v1/conversations/{conversation_id}/messages/{message_id}/reactions",
        call(messages::react_to_message, messages),
    );
}

fn mount_account(deps: &RouteDeps, api: &mut Mux) {
    let profiles = &deps.profiles;
    api.handle(
        "GET /api/v1/profile",
        call(profiles::get_own_profile, profiles),
    );
    api.handle(
        "GET /api/v1/profile/banner",
        call(profiles::get_banner, profiles),
    );
    if deps.account_deletion.is_some() {
        api.handle(
            "GET /api/v1/account/deletion",
            call(account_deletion::preview_deletion, &deps.account_deletion),
        );
        api.handle(
            "DELETE /api/v1/account",
            call(account_deletion::delete_account, &deps.account_deletion),
        );
    }
    api.handle(
        "POST /api/v1/profile/banner/upload",
        per_account(PHOTO_UPLOAD, call(profiles::request_upload, profiles)),
    );
    api.handle(
        "PUT /api/v1/profile/banner",
        call(profiles::save_banner, profiles),
    );
    api.handle(
        "DELETE /api/v1/profile/banner",
        call(profiles::remove_banner, profiles),
    );
    api.handle(
        "GET /api/v1/verification/status",
        call(verification::get_status, &deps.verification),
    );
}

fn mount_airbnb_prices(deps: &RouteDeps, api: &mut Mux) {
    let prices = &deps.airbnb_prices;
    if prices.is_none() {
        return;
    }
    api.handle(
        "GET /api/v1/listings/{listing_id}/airbnb",
        call(airbnb_prices::get, prices),
    );
    api.handle(
        "PUT /api/v1/listings/{listing_id}/airbnb",
        deps.adult(call(airbnb_prices::put, prices)),
    );
    api.handle(
        "DELETE /api/v1/listings/{listing_id}/airbnb",
        deps.adult(call(airbnb_prices::remove, prices)),
    );
}

fn mount_wishlists(deps: &RouteDeps, api: &mut Mux) {
    let shelf = &deps.wishlists;
    if shelf.is_none() {
        return;
    }
    api.handle(
        "GET /api/v1/wishlists",
        call(wishlists::list_wishlists, shelf),
    );
    api.handle(
        "POST /api/v1/wishlists/import",
        per_account(WISHLIST_IMPORT, call(wishlists::import_wishlists, shelf)),
    );
    api.handle(
        "PUT /api/v1/wishlists/{wishlist_id}",
        call(wishlists::save_wishlist, shelf),
    );
    api.handle(
        "PATCH /api/v1/wishlists/{wishlist_id}",
        call(wishlists::rename_wishlist, shelf),
    );
    api.handle(
        "DELETE /api/v1/wishlists/{wishlist_id}",
        call(wishlists::delete_wishlist, shelf),
    );
    api.handle(
        "PUT /api/v1/wishlists/{wishlist_id}/listings/{listing_id}",
        call(wishlists::add_wishlist_stay, shelf),
    );
    api.handle(
        "DELETE /api/v1/wishlists/{wishlist_id}/listings/{listing_id}",
        call(wishlists::remove_wishlist_stay, shelf),
    );
    api.handle(
        "DELETE /api/v1/wishlists/listings/{listing_id}",
        call(wishlists::remove_stay_everywhere, shelf),
    );
}
