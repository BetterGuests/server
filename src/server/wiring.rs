use std::collections::HashMap;
use std::sync::Arc;

use anyhow::anyhow;
use sqlx::PgPool;

use super::adapters::{
    AccountContacts, AccountLegalNames, BannerObjects, BookingHostFees, ClerkPhones,
    ListingLocations, ManualCheckEmails, Verified,
};
use super::routes::{AgentAccess, RouteDeps};
use crate::account_deletion::{AccountDeletionService, Dependencies, PostgresAccountDeletionStore};
use crate::accounts::{AccountService, PostgresAccountStore};
use crate::agent_oauth::{self, AgentOAuthService, OAuthServer, PostgresOAuthStore};
use crate::airbnb_prices;
use crate::auth::{
    AuthService, Authenticator, ClerkConfig, ClerkTokenVerifier, ClerkUsers, NamingProvisioner,
};
use crate::auto_messages::{AutoMessageApi, AutoMessageService, PostgresAutoMessageStore};
use crate::availability::{AvailabilityService, PostgresAvailabilityStore};
use crate::bans::{BanService, PostgresBanStore};
use crate::bookings::{BookingApi, BookingService, PostgresBookingStore};
use crate::boosts;
use crate::calendars::{self, CalendarService, PostgresCalendarStore};
use crate::cancellations::{CancellationService, PostgresCancellationStore};
use crate::compliance::{ComplianceService, PostgresComplianceStore};
use crate::destinations::{self, DestinationService, PostgresDestinationStore};
use crate::direct_checkout::{self, CheckoutService, PostgresCheckoutStore};
use crate::email::{self, ResendClient};
use crate::feedback::{FeedbackService, PostgresFeedbackStore};
use crate::guest_tier::{GuestTierService, PostgresGuestTierStore};
use crate::host_billing;
use crate::host_discounts::{HostDiscountService, PostgresHostDiscountStore};
use crate::identity_proxy;
use crate::listings::{
    self, ListingApi, ListingService, PostgresListingStore, PublicListingService, PurgeJob,
};
use crate::manual_id::{ManualIdService, PostgresManualIdStore};
use crate::messages::{
    self, ChatImages, MessageApi, MessageService, PostgresMessageStore, TypingReceiver,
};
use crate::nearby::{self, NearbyService};
use crate::notifications::{
    AccountEmails, EmailPreferenceService, JourneyService, MailService, NotificationApi,
    NotificationService, NudgingPublisher, PostgresNotificationStore,
};
use crate::object_store::{self, S3Store};
use crate::payment_links;
use crate::pricing::{PostgresPricingStore, PricingService};
use crate::profiles::{
    PostgresProfileStore, ProfileHandlers, ProfileService, PublicProfileService,
};
use crate::proof_scan;
use crate::proofs::{self, PostgresProofStore, ProofApi, ProofService};
use crate::public_web;
use crate::realtime::{RealtimeHandler, RealtimeService};
use crate::reports::{PostgresReportStore, ReportApi, ReportService};
use crate::review_digest::{self, ReviewDigestService};
use crate::reviews::{PostgresReviewStore, ReviewApi, ReviewService};
use crate::screening::{self, ScreeningService};
use crate::search_assist::{self, SearchAssistService};
use crate::stays::{PostgresStayStore, StayService};
use crate::team_events::{PostgresTeamEventsStore, TeamEventsService};
use crate::test_skip::Shortcuts;
use crate::third_party_integrations::pms::{self, PmsApi};
use crate::third_party_integrations::{channex, talus};
use crate::time_zones::TimeZoneService;
use crate::trust;
use crate::user_map::{ClerkDirectory, UserMapService};
use crate::verification::{
    CurrentVerifier, DeletionService, PostgresVerificationStore, RedactionConfig, RedactionService,
    VerificationHttp, VerificationPauseService,
};
use crate::waitlist::{PostgresWaitlistStore, WaitlistService};
use crate::wishlists::{PostgresWishlistStore, WishlistService};

pub type Lookup<'a> = &'a dyn Fn(&str) -> String;

const GUEST_VERIFICATION_VARIABLE: &str = "GUEST_VERIFICATION";
const TRUST_HASH_KEY_VARIABLE: &str = "TRUST_HASH_KEY";
const MINIMUM_AGENT_SECRET_BYTES: usize = 32;

pub struct RouteJobs {
    pub host_billing: Arc<host_billing::Service>,
    pub boosts: Arc<boosts::Service>,
    pub trip_updates: Arc<JourneyService>,
    pub calendar_sync: Arc<CalendarService>,
    pub account_deletion: Arc<AccountDeletionService>,
    pub listing_purge: Arc<PurgeJob>,
    pub channel_feed: Option<Arc<channex::ChannelService>>,
}

fn photo_storage(lookup: Lookup<'_>) -> anyhow::Result<Option<Arc<dyn object_store::Store>>> {
    let Some(config) = object_store::config_from_lookup(lookup)? else {
        return Ok(None);
    };
    Ok(Some(Arc::new(S3Store::new(config)?)))
}

pub fn allowed_origins(raw: &str) -> Result<Vec<String>, String> {
    if raw.trim().is_empty() {
        return Err("unexpected end of JSON input".to_owned());
    }
    let origins: Option<Vec<Option<String>>> =
        serde_json::from_str(raw).map_err(|error| error.to_string())?;
    Ok(origins
        .unwrap_or_default()
        .into_iter()
        .map(Option::unwrap_or_default)
        .collect())
}

enum GuestVerification {
    Off,
    IdAlways,
    Progressive,
}

fn guest_verification(lookup: Lookup<'_>) -> Result<GuestVerification, String> {
    match lookup(GUEST_VERIFICATION_VARIABLE)
        .trim()
        .to_lowercase()
        .as_str()
    {
        "" | "id_always" => Ok(GuestVerification::IdAlways),
        "progressive" => Ok(GuestVerification::Progressive),
        "none" => Ok(GuestVerification::Off),
        _ => Err(format!(
            "{GUEST_VERIFICATION_VARIABLE} must be \"id_always\", \"progressive\" or \"none\""
        )),
    }
}

pub fn progressive_verification(lookup: Lookup<'_>) -> Result<bool, String> {
    Ok(matches!(
        guest_verification(lookup)?,
        GuestVerification::Progressive
    ))
}

pub fn id_checks_enabled(lookup: Lookup<'_>) -> Result<bool, String> {
    Ok(!matches!(
        guest_verification(lookup)?,
        GuestVerification::Off
    ))
}

fn trust_service(
    lookup: Lookup<'_>,
    pool: &PgPool,
    phones: ClerkPhones,
    verified: Arc<Verified>,
) -> Result<Option<Arc<trust::Service>>, String> {
    if !progressive_verification(lookup)? {
        return Ok(None);
    }
    let hasher = trust::Hasher::new(&lookup(TRUST_HASH_KEY_VARIABLE))
        .map_err(|error| format!("{TRUST_HASH_KEY_VARIABLE}: {error}"))?;
    tracing::info!("Progressive guest verification is on: ID checks only when a trigger fires");
    Ok(Some(Arc::new(trust::Service::new(
        Arc::new(trust::PostgresStore::new(pool.clone())),
        Arc::new(phones),
        Some(verified),
        hasher,
    ))))
}

struct AgentSignIn {
    service: Arc<AgentOAuthService>,
    access: AgentAccess,
}

fn agent_sign_in(lookup: Lookup<'_>, pool: &PgPool) -> anyhow::Result<Option<AgentSignIn>> {
    let api_url = lookup("API_PUBLIC_URL").trim().to_owned();
    let web_url = lookup("APP_WEB_URL").trim().to_owned();
    if api_url.is_empty() || web_url.is_empty() {
        tracing::warn!("AI agent access is off: API_PUBLIC_URL and APP_WEB_URL must both be set");
        return Ok(None);
    }
    let secret = lookup("AGENT_CONFIRM_SECRET").trim().to_owned();
    if secret.len() < MINIMUM_AGENT_SECRET_BYTES {
        return Err(anyhow!(
            "AGENT_CONFIRM_SECRET must be set to at least 32 characters when AI agent access is on"
        ));
    }
    let service = Arc::new(AgentOAuthService::new(Arc::new(PostgresOAuthStore::new(
        pool.clone(),
    ))));
    let oauth = Arc::new(OAuthServer::new(service.clone(), &api_url, &web_url));
    Ok(Some(AgentSignIn {
        service,
        access: AgentAccess {
            oauth,
            secret: secret.into_bytes(),
        },
    }))
}

struct PropertySystems {
    api: PmsApi,
    host_tokens: Arc<dyn pms::HostTokens>,
    hospitable_quotes: Option<Arc<dyn pms::Quoter>>,
}

fn property_import(
    lookup: Lookup<'_>,
    listing_store: Arc<PostgresListingStore>,
    listing_service: Arc<ListingService>,
    connections: Arc<pms::PostgresConnectionStore>,
) -> anyhow::Result<PropertySystems> {
    let apps = pms::apps_from_lookup(lookup)?;
    let sign_ins = Arc::new(pms::SignInService::new(&apps).with_vault(connections.clone()));
    let personal = match lookup("PMS_TOKEN_KEY").trim() {
        "" => None,
        key => Some(Arc::new(pms::PersonalTokens::new(
            key,
            connections.clone(),
        )?)),
    };
    let token_source = Arc::new(pms::HospitableSource::new("", ""));
    let hospitable_quotes = apps
        .iter()
        .find(|app| app.provider == pms::ProviderName::HOSPITABLE)
        .and_then(|app| app.quoter.clone())
        .or_else(|| {
            personal
                .is_some()
                .then(|| token_source.clone() as Arc<dyn pms::Quoter>)
        });
    let mut sources: HashMap<pms::ProviderName, Arc<dyn pms::Source>> = HashMap::new();
    sources.insert(
        pms::ProviderName::LODGIFY,
        Arc::new(pms::LodgifySource::new()),
    );
    sources.insert(
        pms::ProviderName::HOSTAWAY,
        Arc::new(pms::HostawaySource::new()),
    );
    for app in &apps {
        if let Some(source) = &app.source {
            sources.insert(app.provider.clone(), source.clone());
        }
    }
    if personal.is_some() {
        sources
            .entry(pms::ProviderName::HOSPITABLE)
            .or_insert(token_source);
    }
    let photos = pms::WebPhotoFetcher::new(public_web::Client::new(pms::PHOTO_DOWNLOAD_DEADLINE)?);
    let mut importer =
        pms::ImportService::new(sources, listing_store, listing_service, Arc::new(photos))
            .with_sign_ins(sign_ins.clone())
            .with_connections(connections.clone())
            .with_links(connections.clone());
    if let Some(personal) = &personal {
        importer = importer.with_personal_tokens(personal.clone());
    }
    let mut api = PmsApi::new(Arc::new(importer))
        .with_sign_ins(sign_ins.clone())
        .with_connection_check(connections.clone())
        .with_connection_book(connections);
    if let Some(personal) = &personal {
        api = api.with_personal_tokens(personal.clone());
    }
    Ok(PropertySystems {
        api,
        host_tokens: Arc::new(pms::EitherTokens { personal, sign_ins }),
        hospitable_quotes,
    })
}

fn direct_checkout(
    pool: &PgPool,
    systems: &PropertySystems,
    links: Arc<pms::PostgresConnectionStore>,
    contacts: AccountContacts,
    screening: Arc<BookingService>,
) -> Option<Arc<CheckoutService>> {
    let Some(quoter) = systems.hospitable_quotes.clone() else {
        tracing::warn!("Hospitable checkout is off: HOSPITABLE_CLIENT_ID is not set");
        return None;
    };
    Some(Arc::new(
        CheckoutService::new(
            links,
            systems.host_tokens.clone(),
            quoter,
            Arc::new(PostgresCheckoutStore::new(pool.clone())),
            screening,
        )
        .with_contacts(Arc::new(contacts)),
    ))
}

fn destination_service(pool: &PgPool) -> anyhow::Result<Arc<DestinationService>> {
    let catalog = destinations::EmbeddedCatalog::new()?;
    let config = destinations::config_from_env();
    let geocoder = (!config.api_key.is_empty()).then(|| {
        Arc::new(destinations::GeoapifyGeocoder::new(config)) as Arc<dyn destinations::Geocoder>
    });
    Ok(Arc::new(DestinationService::new(
        Arc::new(catalog),
        Arc::new(PostgresDestinationStore::new(pool.clone())),
        geocoder,
    )))
}

fn nearby_search(
    lookup: Lookup<'_>,
    listing_store: Arc<PostgresListingStore>,
) -> Option<Arc<dyn nearby::PlaceSearcher>> {
    let config = nearby::GeoapifyConfig::from_lookup(lookup);
    if !config.configured() {
        tracing::warn!("Nearby places are disabled: GEOAPIFY_API_KEY is not set");
        return None;
    }
    let locations = ListingLocations(Arc::new(PublicListingService::new(listing_store, None)));
    Some(Arc::new(NearbyService::new(
        Arc::new(locations),
        Arc::new(nearby::GeoapifySource::new(config)),
    )))
}

fn identity_check(
    lookup: Lookup<'_>,
    names: AccountLegalNames,
) -> anyhow::Result<Option<Arc<identity_proxy::HttpHandler>>> {
    let wrap = |error: &dyn std::fmt::Display| anyhow!("identity service configuration: {error}");
    let Some(config) = identity_proxy::Config::from_lookup(lookup).map_err(|error| wrap(&error))?
    else {
        tracing::warn!("nobody can verify their ID: IDENTITY_SERVICE_URL is not set");
        return Ok(None);
    };
    let client = identity_proxy::Client::new(config).map_err(|error| wrap(&error))?;
    let probe = client.clone();
    tokio::spawn(async move { probe.log_reachability().await });
    Ok(Some(Arc::new(
        identity_proxy::HttpHandler::new(client).with_names(Arc::new(names)),
    )))
}

pub fn route_deps(pool: &PgPool, lookup: Lookup<'_>) -> anyhow::Result<(RouteDeps, RouteJobs)> {
    let origins = allowed_origins(&lookup("ALLOWED_ORIGINS"))
        .map_err(|error| anyhow!("CORS configuration: {error}"))?;

    let clerk_error = |error: anyhow::Error| anyhow!("clerk configuration: {error:#}");
    let clerk_config = ClerkConfig::from_lookup(lookup).map_err(clerk_error)?;
    let token_verifier = ClerkTokenVerifier::new(&clerk_config)
        .map_err(|error| anyhow!("clerk configuration: {error}"))?;
    let account_store = PostgresAccountStore::new(pool.clone());
    let account_service = AccountService::new(Arc::new(account_store.clone()));
    let clerk = Arc::new(ClerkUsers::new(&clerk_config).map_err(clerk_error)?);
    let ban_store = Arc::new(PostgresBanStore::new(pool.clone()));
    let deletion_store = Arc::new(PostgresAccountDeletionStore::new(pool.clone()));
    let mut auth_service = AuthService::new(
        Arc::new(token_verifier),
        Arc::new(NamingProvisioner::new(
            Arc::new(account_service),
            clerk.clone(),
            Arc::new(account_store.clone()),
        )),
    )
    .with_bans(ban_store.clone())
    .with_deletions(deletion_store.clone());
    let agent = agent_sign_in(lookup, pool)?;
    if let Some(agent) = &agent {
        auth_service = auth_service.with_agent_tokens(agent.service.clone());
    }
    let auth_service = Arc::new(auth_service);
    let authenticator = Authenticator::new(auth_service.clone())
        .with_agent_allowlist(agent_oauth::allowed_for_agent);
    let realtime = Arc::new(RealtimeService::new());

    let notification_store = Arc::new(PostgresNotificationStore::new(pool.clone()));
    let journey = Arc::new(JourneyService::new(
        notification_store.clone(),
        realtime.clone(),
    ));
    let trip_publisher = Arc::new(NudgingPublisher::new(realtime.clone(), journey.clone()));
    let stay_store = Arc::new(PostgresStayStore::new(pool.clone()));
    let stay_service =
        Arc::new(StayService::new(stay_store.clone(), stay_store).with_nudger(journey.clone()));
    let review_store = Arc::new(PostgresReviewStore::new(pool.clone()));
    let mut review_service = ReviewService::new(review_store.clone()).with_nudger(journey.clone());
    match review_digest::config_from_lookup(lookup) {
        Some(config) => {
            review_service = review_service
                .with_summaries(review_store, Arc::new(ReviewDigestService::new(&config)));
        }
        None => tracing::warn!("review summaries are off: ANTHROPIC_API_KEY is not set"),
    }
    let review_service = Arc::new(review_service);
    journey.with_lifecycle(stay_service.clone(), review_service.clone());
    let search_assist = match search_assist::config_from_lookup(lookup) {
        Some(config) => {
            Some(Arc::new(SearchAssistService::new(&config)) as Arc<dyn search_assist::Interpreter>)
        }
        None => {
            tracing::warn!(
                "smart search is off: set SMART_SEARCH_ENABLED=true and ANTHROPIC_API_KEY to turn it on"
            );
            None
        }
    };

    let compliance = Arc::new(ComplianceService::new(Arc::new(
        PostgresComplianceStore::new(pool.clone()),
    )));

    let verification_store = Arc::new(PostgresVerificationStore::new(pool.clone()));
    let id_deletion = Arc::new(DeletionService::new(verification_store.clone()));
    let verified = Arc::new(Verified(Arc::new(CurrentVerifier::new(
        verification_store.clone(),
    ))));

    let auto_store = Arc::new(PostgresAutoMessageStore::new(pool.clone()));
    let auto_messages = Arc::new(
        AutoMessageService::new(auto_store.clone(), auto_store.clone(), auto_store)
            .with_publisher(realtime.clone())
            .with_nudger(journey.clone()),
    );
    journey.with_automatic_messages(auto_messages.clone());

    let mut message_service =
        MessageService::new(Arc::new(PostgresMessageStore::new(pool.clone())))
            .with_publisher(realtime.clone())
            .with_private_bodies(auto_messages.clone())
            .with_focus(realtime.clone());
    let chat_storage =
        photo_storage(lookup).map_err(|error| anyhow!("photo storage configuration: {error:#}"))?;
    if let (Some(storage), Some(config)) = (chat_storage, screening::config_from_lookup(lookup)) {
        message_service = message_service.with_images(ChatImages::new(
            storage,
            Arc::new(ScreeningService::new(&config)),
        ));
    }
    let message_service = Arc::new(message_service);
    realtime.with_focus_listener(message_service.clone());

    let stripe_key = lookup("STRIPE_SECRET_KEY").trim().to_owned();
    let shortcuts = Shortcuts::from_lookup(
        lookup,
        &stripe_key,
        pool.clone(),
        stay_service.clone(),
        verification_store.clone(),
    )
    .map_err(|error| anyhow!("time skip configuration: {error}"))?;

    journey.with_team_alerts(notification_store.clone());
    match email::config_from_env().map_err(|error| anyhow!("email configuration: {error:#}"))? {
        Some(config) => {
            let web_url = config.web_url.clone();
            let api_url = config.api_url.clone();
            let mail = MailService::new(
                notification_store.clone(),
                Arc::new(ResendClient::new(config)),
                Arc::new(AccountEmails::new(account_store.clone(), clerk.clone())),
                &web_url,
            )
            .with_unsubscribe_links(&api_url)
            .with_booking_details(notification_store.clone())
            .with_picks(notification_store.clone());
            journey.with_mail(Arc::new(mail));
            if api_url.is_empty() {
                tracing::warn!("reminder and message emails are off: API_PUBLIC_URL is not set");
            }
        }
        None => tracing::warn!("email is off: RESEND_API_KEY is not set"),
    }

    let guest_tiers = Arc::new(GuestTierService::new(
        Arc::new(PostgresGuestTierStore::new(pool.clone())),
        verified.clone(),
    ));
    let guest_discounts = Arc::new(HostDiscountService::new(
        Arc::new(PostgresHostDiscountStore::new(pool.clone())),
        guest_tiers.clone(),
    ));
    let host_billing_service = host_billing::Service::new(
        Arc::new(host_billing::PostgresStore::new(pool.clone())),
        Arc::new(host_billing::StripeGateway::new(stripe_key)),
    );
    let host_billing = Arc::new(host_billing_service.clone());
    let boosts = Arc::new(boosts::Service::new(
        Arc::new(boosts::PostgresStore::new(pool.clone())),
        host_billing.clone(),
    ));
    let pms_connections = Arc::new(pms::PostgresConnectionStore::new(pool.clone()));
    let booking_store = Arc::new(PostgresBookingStore::new(pool.clone()));
    let trust = trust_service(
        lookup,
        pool,
        ClerkPhones {
            accounts: account_store.clone(),
            clerk: clerk.clone(),
        },
        verified.clone(),
    )
    .map_err(|error| anyhow!("guest verification configuration: {error}"))?;

    let storage =
        photo_storage(lookup).map_err(|error| anyhow!("photo storage configuration: {error:#}"))?;
    let listing_photos = storage.clone().map(listings::listing_objects_from);

    let mut cancellations = CancellationService::new(
        Arc::new(PostgresCancellationStore::new(pool.clone())),
        trip_publisher.clone(),
    )
    .with_host_fees(host_billing.clone());
    if let Some(photos) = &listing_photos {
        cancellations = cancellations.with_listing_photos(photos.clone());
    }
    let cancellations = Arc::new(cancellations);
    journey.with_upkeep(cancellations.clone());

    let listing_store = Arc::new(PostgresListingStore::new(pool.clone()));
    let purge_days = listings::purge_days_from(lookup).map_err(|error| anyhow!(error))?;
    let listing_purge = Arc::new(PurgeJob::new(listing_store.clone(), purge_days));
    let id_checks_on = id_checks_enabled(lookup).map_err(|error| anyhow!(error))?;
    let mut listing_service = ListingService::new(listing_store.clone())
        .with_time_zones(Arc::new(TimeZoneService::new()))
        .with_publishing(listing_store.clone(), verified.clone())
        .with_host_verification_required(id_checks_on)
        .with_card_requirement(host_billing.clone())
        .with_media(listing_store.clone(), listing_photos.clone());
    match screening::config_from_lookup(lookup) {
        Some(config) => {
            listing_service =
                listing_service.with_screening(Arc::new(ScreeningService::new(&config)));
        }
        None => tracing::warn!("listing photos are not screened: ANTHROPIC_API_KEY is not set"),
    }
    let listing_service = Arc::new(listing_service);

    let property_systems = property_import(
        lookup,
        listing_store.clone(),
        listing_service.clone(),
        pms_connections.clone(),
    )
    .map_err(|error| anyhow!("property system configuration: {error:#}"))?;

    let calendar_service = Arc::new(CalendarService::new(
        Arc::new(PostgresCalendarStore::new(pool.clone())),
        Arc::new(calendars::WebFetcher::new(public_web::Client::new(
            calendars::CALENDAR_FETCH_DEADLINE,
        )?)),
    ));

    let mut booking_service = BookingService::new(booking_store.clone())
        .with_discounts(guest_discounts.clone())
        .with_guest_tiers(guest_tiers)
        .with_details(booking_store)
        .with_host_fees(Arc::new(BookingHostFees(host_billing_service)))
        .with_publisher(trip_publisher)
        .with_bans(ban_store.clone())
        .with_calendars(calendar_service.clone());
    if id_checks_on {
        booking_service = booking_service.with_verification(verified.clone());
    }
    if let Some(trust) = &trust {
        booking_service = booking_service
            .with_gate(trust.clone())
            .with_link_check(trust.clone());
    }
    let booking_service = Arc::new(booking_service);
    let direct_checkout = direct_checkout(
        pool,
        &property_systems,
        pms_connections,
        AccountContacts {
            accounts: account_store.clone(),
            clerk: clerk.clone(),
        },
        booking_service.clone(),
    );

    let proof_store = Arc::new(PostgresProofStore::new(pool.clone()));
    let proof_objects = storage.clone().map(|store| {
        Arc::new(proofs::StoredProofObjects::new(store)) as Arc<dyn proofs::ObjectStore>
    });
    let proof_service = Arc::new(ProofService::new(proof_store, proof_objects));
    let user_directory = ClerkDirectory::new(&clerk_config.secret_key).map_err(clerk_error)?;

    let report_service = Arc::new(ReportService::new(
        Arc::new(PostgresReportStore::new(pool.clone())),
        proof_service.clone(),
    ));
    let feedback = Arc::new(FeedbackService::new(
        Arc::new(PostgresFeedbackStore::new(pool.clone())),
        proof_service.clone(),
    ));
    let profile_store = Arc::new(PostgresProfileStore::new(pool.clone()));
    let banners = storage
        .map(|store| Arc::new(BannerObjects(store)) as Arc<dyn crate::profiles::ObjectStore>);
    let profile_service = ProfileService::new(profile_store.clone(), banners);

    let account_deletion = Arc::new(AccountDeletionService::new(Dependencies {
        store: deletion_store,
        sign_ins: clerk.clone(),
        canceller: cancellations.clone(),
        id_data: id_deletion.clone(),
        disconnector: realtime.clone(),
    }));

    let public_listings = Arc::new(
        PublicListingService::new(
            listing_store.clone(),
            listing_photos.map(|photos| photos as Arc<dyn listings::PhotoSigner>),
        )
        .with_searcher(listing_store.clone())
        .with_featured(listing_store.clone()),
    );
    let destinations = destination_service(pool)?;
    let identity = identity_check(
        lookup,
        AccountLegalNames {
            accounts: Arc::new(account_store.clone()),
            fetcher: clerk.clone(),
        },
    )?;

    let listing_api = ListingApi::new()
        .with_creator(listing_service.clone())
        .with_publisher(listing_service.clone())
        .with_media(listing_service.clone())
        .with_host_reader(listing_store.clone())
        .with_public_reader(public_listings.clone())
        .with_featured(public_listings.clone())
        .with_search(public_listings, destinations.clone(), destinations.clone());
    let mut pricing = PricingService::new(Arc::new(PostgresPricingStore::new(pool.clone())))
        .with_discounts(guest_discounts.clone());
    if let Some(checkout) = &direct_checkout {
        pricing = pricing.with_direct_checkout(checkout.clone());
    }
    let realtime_handler = RealtimeHandler::new(realtime.clone(), auth_service, &origins)
        .with_receiver(
            messages::TYPING_EVENT_KIND,
            Arc::new(TypingReceiver::new(message_service.clone())),
        );
    let inbox = NotificationApi::new(Arc::new(NotificationService::new(
        notification_store.clone(),
    )))
    .with_unsubscriber(notification_store.clone())
    .with_preferences(Arc::new(EmailPreferenceService::new(notification_store)));

    let mut deps = RouteDeps::new(Arc::new(pool.clone()));
    deps.sign_in_with(&authenticator);
    deps.origins = origins;
    deps.agent = agent.map(|agent| agent.access);
    deps.search_assist = search_assist;
    deps.identity = identity;
    deps.trust = trust;
    deps.account_deletion = Some(account_deletion.clone());
    deps.listings = Some(Arc::new(listing_api));
    deps.destinations = Some(destinations);
    deps.proofs = Some(Arc::new(ProofApi::for_service(proof_service.clone())));
    deps.nearby = nearby_search(lookup, listing_store);
    deps.reviews = Some(Arc::new(ReviewApi::from_service(review_service)));
    let mut payment_links = payment_links::Service::new(
        Arc::new(payment_links::PostgresStore::new(pool.clone())),
        booking_service.clone(),
    );
    if let Some(checkout) = &direct_checkout {
        payment_links = payment_links.with_live_checkout(checkout.clone());
    }
    deps.payment_links = Some(Arc::new(payment_links));
    deps.bookings = Some(Arc::new(
        BookingApi::new(booking_service.clone())
            .with_reader(booking_service.clone())
            .with_responder(booking_service),
    ));
    deps.direct_checkout =
        direct_checkout.map(|checkout| checkout as Arc<dyn direct_checkout::Quotes>);
    deps.messages = Some(Arc::new(MessageApi::from_service(message_service)));
    deps.realtime = Some(Arc::new(realtime_handler));
    deps.verification = Some(Arc::new(VerificationHttp::new(
        Some(verification_store.clone()),
        Some(id_deletion),
    )));
    deps.compliance = Some(compliance);
    deps.profiles = Some(Arc::new(ProfileHandlers {
        banners: Arc::new(profile_service),
        public: Some(Arc::new(PublicProfileService::new(
            profile_store,
            Some(verified),
        ))),
    }));
    deps.waitlist = Some(Arc::new(WaitlistService::new(Arc::new(
        PostgresWaitlistStore::new(pool.clone()),
    ))));
    deps.availability = Some(Arc::new(AvailabilityService::new(Arc::new(
        PostgresAvailabilityStore::new(pool.clone()),
    ))));
    deps.pricing = Some(Arc::new(pricing));
    deps.host_discounts = Some(guest_discounts);
    deps.stays = Some(stay_service);
    deps.auto_messages = Some(Arc::new(AutoMessageApi::new(auto_messages)));
    deps.inbox = Some(Arc::new(inbox));
    deps.cancellations = Some(cancellations);
    deps.user_map = Some(Arc::new(UserMapService::new(
        Arc::new(user_directory),
        proof_service.clone(),
    )));
    deps.team_events = Some(Arc::new(TeamEventsService::new(
        Arc::new(PostgresTeamEventsStore::new(pool.clone())),
        proof_service.clone(),
    )));
    deps.reports = Some(Arc::new(ReportApi::new(
        report_service.clone(),
        report_service,
    )));
    deps.calendars = Some(calendar_service.clone());
    deps.pms = Some(Arc::new(property_systems.api));
    deps.host_billing = Some(host_billing.clone());
    deps.boosts = Some(boosts.clone());
    deps.feedback = Some(feedback);
    deps.wishlists = Some(Arc::new(WishlistService::new(Arc::new(
        PostgresWishlistStore::new(pool.clone()),
    ))));
    deps.airbnb_prices = Some(Arc::new(airbnb_prices::Service::new(Arc::new(
        airbnb_prices::PostgresStore::new(pool.clone()),
    ))));
    deps.shortcuts = shortcuts;
    deps.bans = Some(Arc::new(BanService::new(
        ban_store,
        proof_service.clone(),
        realtime,
    )));
    deps.manual_id = Some(Arc::new(ManualIdService::new(
        Arc::new(PostgresManualIdStore::new(pool.clone())),
        proof_service,
        Arc::new(ManualCheckEmails(AccountEmails::new(
            account_store.clone(),
            clerk.clone(),
        ))),
    )));

    let payments_contacts = AccountContacts {
        accounts: account_store.clone(),
        clerk: clerk.clone(),
    };
    deps.payments = payments(lookup, pool, payments_contacts)?;
    let channel_feed = channels(lookup, pool)?;
    deps.channels = channel_feed
        .clone()
        .map(|service| Arc::new(channex::ChannelApi { service }));

    let jobs = RouteJobs {
        host_billing,
        boosts,
        trip_updates: journey,
        calendar_sync: calendar_service,
        account_deletion,
        listing_purge,
        channel_feed,
    };
    Ok((deps, jobs))
}

fn payments(
    lookup: Lookup<'_>,
    pool: &PgPool,
    contacts: AccountContacts,
) -> anyhow::Result<Option<Arc<talus::TalusApi>>> {
    let Some(settings) = talus::settings_from_lookup(lookup)
        .map_err(|error| anyhow!("payments configuration: {error}"))?
    else {
        tracing::warn!("Host payments are off: TALUS_ACCOUNT_ID is not set");
        return Ok(None);
    };
    let service = talus::PaymentsService::new(
        Arc::new(talus::TalusClient::new(
            &settings.address,
            settings.credentials,
        )),
        Arc::new(talus::PostgresMerchantStore::new(pool.clone())),
        Arc::new(contacts),
        &settings.webhook_secret,
        &lookup("APP_WEB_URL"),
    );
    Ok(Some(Arc::new(talus::TalusApi { service })))
}

fn channels(
    lookup: Lookup<'_>,
    pool: &PgPool,
) -> anyhow::Result<Option<Arc<channex::ChannelService>>> {
    let Some(settings) = channex::settings_from_lookup(lookup)
        .map_err(|error| anyhow!("channel manager configuration: {error}"))?
    else {
        tracing::warn!("Listing on other sites is off: CHANNEX_API_KEY is not set");
        return Ok(None);
    };
    Ok(Some(Arc::new(channex::ChannelService::new(
        Arc::new(channex::ChannexClient::new(
            &settings.address,
            &settings.api_key,
        )),
        Arc::new(channex::PostgresChannelStore::new(pool.clone())),
        &settings.webhook_secret,
    ))))
}

pub fn redaction(pool: &PgPool) -> anyhow::Result<RedactionService> {
    let config = RedactionConfig::from_env()
        .map_err(|error| anyhow!("ID retention configuration: {error}"))?;
    Ok(RedactionService::new(
        Arc::new(PostgresVerificationStore::new(pool.clone())),
        config,
    ))
}

pub fn document_retention(
    pool: &PgPool,
    lookup: Lookup<'_>,
) -> anyhow::Result<proofs::FileRetentionService> {
    let storage = photo_storage(lookup)
        .map_err(|error| anyhow!("document storage configuration: {error:#}"))?;
    let files = storage.map(|store| {
        Arc::new(proofs::StoredProofObjects::new(store)) as Arc<dyn proofs::FileRemover>
    });
    Ok(proofs::FileRetentionService::new(
        Arc::new(PostgresProofStore::new(pool.clone())),
        files,
    ))
}

pub fn document_scan(pool: &PgPool, lookup: Lookup<'_>) -> Option<proof_scan::Service> {
    if !proof_scan::enabled(lookup) {
        return None;
    }
    let missing = proof_scan::missing_tools();
    if !missing.is_empty() {
        tracing::warn!(
            missing = ?missing,
            "ownership documents are not scanned: OCR tools are missing"
        );
        return None;
    }
    let storage = match photo_storage(lookup) {
        Ok(storage) => storage,
        Err(error) => {
            tracing::warn!(
                error = %format!("{error:#}"),
                "ownership documents are not scanned: document storage is not configured"
            );
            return None;
        }
    };
    let Some(storage) = storage else {
        tracing::warn!("ownership documents are not scanned: document storage cannot be read");
        return None;
    };
    Some(proof_scan::Service::new(
        Arc::new(proof_scan::PostgresStore::new(
            pool.clone(),
            proof_scan::auto_approve_enabled(lookup),
        )),
        Arc::new(proof_scan::StoredDocuments::new(storage)),
        Arc::new(proof_scan::CommandExtractor::new()),
    ))
}

pub fn verification_pauses(pool: &PgPool) -> VerificationPauseService {
    VerificationPauseService::new(Arc::new(PostgresVerificationStore::new(pool.clone())))
}
