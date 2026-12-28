use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use futures_util::future::BoxFuture;
use tokio::sync::Semaphore;
use tokio::time::Instant;
use uuid::Uuid;

use super::markup::{clip, plain_text};
use super::personal_tokens::PersonalTokens;
use super::text::{go_lower, go_upper, with_scheme};
use super::{
    Answer, Candidate, ConnectionRecorder, Credentials, Draft, DraftWriter, Error, HostTokens,
    Importer, Link, ListingRefresher, MAX_CREDENTIAL_LENGTH, MAX_HOST_LISTINGS,
    MAX_PHOTOS_PER_LISTING, MAX_PROPERTIES, MAX_PROPERTIES_PER_BATCH, MINIMUM_BOOKING_AGE,
    MISSING_BATHROOMS, MISSING_BEDS, MISSING_PROPERTY_TYPE, Outcome, PARALLEL_PHOTO_JOBS,
    PHOTO_JOB_DEADLINE, PHOTO_PROGRESS_KEPT, PHOTO_RETRY_DELAYS, PLATFORM_CURRENCY,
    PROVIDER_DEADLINE, PassOpener, PhotoError, PhotoFetcher, PhotoProgress, Property,
    PropertyLinks, ProviderName, Selection, Source, State,
};
use crate::contact_info;
use crate::listings::{
    self, Address, CreateListingInput, HostListingReader, ListingService, ListingStatus,
    ListingType, is_property_type,
};

type BackgroundSpawner = Box<dyn Fn(BoxFuture<'static, ()>) + Send + Sync>;
pub(super) type Taken = HashMap<String, Option<Uuid>>;
pub(super) type Filling = Arc<Mutex<HashMap<Uuid, Fill>>>;

pub struct ImportService {
    sources: HashMap<ProviderName, Arc<dyn Source>>,
    existing: Arc<dyn HostListingReader>,
    writer: Arc<dyn DraftWriter>,
    pub(super) photos: Arc<dyn PhotoFetcher>,
    passes: Option<Arc<dyn PassOpener>>,
    personal: Option<Arc<PersonalTokens>>,
    pub(super) connections: Option<Arc<dyn ConnectionRecorder>>,
    pub(super) links: Option<Arc<dyn PropertyLinks>>,
    pub(super) refresher: Option<Arc<dyn ListingRefresher>>,
    pub(super) photo_slots: Arc<Semaphore>,
    pub(super) filling: Filling,
    pub(super) in_background: BackgroundSpawner,
}

pub(super) struct Fill {
    host_id: Uuid,
    total: usize,
    pub(super) saved: usize,
    settled_at: Option<Instant>,
}

pub(super) struct Claim {
    pub(super) listing_id: Uuid,
    filling: Filling,
}

impl Claim {
    pub(super) fn take(
        host_id: Uuid,
        listing_id: Uuid,
        total: usize,
        filling: &Filling,
    ) -> Option<Self> {
        let mut fills = filling.lock().unwrap_or_else(PoisonError::into_inner);
        fills.retain(|_, fill| {
            fill.settled_at
                .is_none_or(|settled| settled.elapsed() < PHOTO_PROGRESS_KEPT)
        });
        if fills
            .get(&listing_id)
            .is_some_and(|fill| fill.settled_at.is_none())
        {
            return None;
        }
        fills.insert(
            listing_id,
            Fill {
                host_id,
                total,
                saved: 0,
                settled_at: None,
            },
        );
        Some(Self {
            listing_id,
            filling: filling.clone(),
        })
    }

    pub(super) fn update(&self, change: impl FnOnce(&mut Fill)) {
        if let Some(fill) = self
            .filling
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_mut(&self.listing_id)
        {
            change(fill);
        }
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        self.update(|fill| fill.settled_at = Some(Instant::now()));
    }
}

struct PhotoJob {
    claim: Claim,
    addresses: Vec<String>,
    publish_after: bool,
}

struct Owned {
    taken: Taken,
    linked: HashMap<String, Uuid>,
    count: usize,
    drafts_without_photos: HashSet<Uuid>,
}

struct Brought<'a> {
    outcomes: Vec<Outcome>,
    links: Vec<Link>,
    photos: PhotoQueue<'a>,
}

struct PhotoQueue<'a> {
    service: &'a ImportService,
    host_id: Uuid,
    jobs: Vec<PhotoJob>,
}

impl Drop for PhotoQueue<'_> {
    fn drop(&mut self) {
        let jobs = std::mem::take(&mut self.jobs);
        self.service.fetch_later(self.host_id, jobs);
    }
}

impl ImportService {
    pub fn new(
        sources: HashMap<ProviderName, Arc<dyn Source>>,
        existing: Arc<dyn HostListingReader>,
        writer: Arc<dyn DraftWriter>,
        photos: Arc<dyn PhotoFetcher>,
    ) -> Self {
        Self {
            sources,
            existing,
            writer,
            photos,
            passes: None,
            personal: None,
            connections: None,
            links: None,
            refresher: None,
            photo_slots: Arc::new(Semaphore::new(PARALLEL_PHOTO_JOBS)),
            filling: Filling::default(),
            in_background: Box::new(|work| {
                tokio::spawn(work);
            }),
        }
    }

    pub fn with_sign_ins(mut self, passes: Arc<dyn PassOpener>) -> Self {
        self.passes = Some(passes);
        self
    }

    pub fn with_personal_tokens(mut self, personal: Arc<PersonalTokens>) -> Self {
        self.personal = Some(personal);
        self
    }

    pub fn with_connections(mut self, recorder: Arc<dyn ConnectionRecorder>) -> Self {
        self.connections = Some(recorder);
        self
    }

    pub fn with_links(mut self, links: Arc<dyn PropertyLinks>) -> Self {
        self.links = Some(links);
        self
    }

    pub fn with_sync(mut self, refresher: Arc<dyn ListingRefresher>) -> Self {
        self.refresher = Some(refresher);
        self
    }

    pub fn with_background(
        mut self,
        spawn: impl Fn(BoxFuture<'static, ()>) + Send + Sync + 'static,
    ) -> Self {
        self.in_background = Box::new(spawn);
        self
    }

    pub(super) async fn read(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
        credentials: &Credentials,
    ) -> Result<Vec<Property>, Error> {
        let source = self.sources.get(provider).ok_or(Error::UnknownProvider)?;
        let mut credentials = Credentials {
            account: credentials.account.trim().to_owned(),
            secret: credentials.secret.trim().to_owned(),
        };
        let deadline = Instant::now() + PROVIDER_DEADLINE;
        let personal = self
            .personal
            .as_ref()
            .filter(|personal| personal.accepts(provider));
        let mut from_vault = false;
        if let Some(personal) = personal.filter(|_| credentials.secret.is_empty()) {
            let saved = tokio::time::timeout_at(
                deadline,
                personal.access_token(host_id, provider, deadline),
            )
            .await
            .unwrap_or_else(|elapsed| Err(Error::Other(elapsed.into())));
            credentials.secret = match saved {
                Ok(token) => token,
                Err(Error::SignInExpired) => return Err(Error::CredentialsRequired),
                Err(error) => return Err(error),
            };
            from_vault = true;
        }
        if credentials.secret.is_empty()
            || (needs_account(provider) && credentials.account.is_empty())
        {
            return Err(Error::CredentialsRequired);
        }
        if credentials.account.len() > MAX_CREDENTIAL_LENGTH
            || credentials.secret.len() > MAX_CREDENTIAL_LENGTH
        {
            return Err(Error::CredentialsRefused);
        }
        let mut keep_token = personal.is_some() && !from_vault;
        if let Some(passes) = self
            .passes
            .as_ref()
            .filter(|passes| !from_vault && passes.handles(provider))
        {
            match passes.token(host_id, provider, &credentials.secret) {
                Ok(token) => {
                    keep_token = false;
                    credentials = Credentials {
                        account: String::new(),
                        secret: token,
                    };
                }
                Err(_) if personal.is_some() => {}
                Err(error) => return Err(error),
            }
        }
        let mut properties = source
            .properties(&credentials, deadline)
            .await
            .map_err(|error| {
                Error::Context(format!("read {provider} properties"), Box::new(error))
            })?;
        if let Some(personal) = personal.filter(|_| keep_token) {
            let kept = tokio::time::timeout_at(
                deadline,
                personal.keep(host_id, provider, &credentials.secret),
            )
            .await
            .unwrap_or_else(|elapsed| Err(Error::Other(elapsed.into())));
            if let Err(error) = kept {
                tracing::warn!(
                    host = %host_id,
                    provider = %provider,
                    %error,
                    "keep personal access token"
                );
            }
        }
        self.record_connection(host_id, provider, deadline).await;
        properties.truncate(MAX_PROPERTIES);
        Ok(properties)
    }

    async fn record_connection(&self, host_id: Uuid, provider: &ProviderName, deadline: Instant) {
        let Some(connections) = &self.connections else {
            return;
        };
        let recorded = tokio::time::timeout_at(deadline, connections.record(host_id, provider))
            .await
            .unwrap_or_else(|elapsed| Err(Error::Other(elapsed.into())));
        if let Err(error) = recorded {
            tracing::warn!(
                host = %host_id,
                provider = %provider,
                %error,
                "record property system connection"
            );
        }
    }

    async fn bring_in<'a>(
        &'a self,
        host_id: Uuid,
        provider: &ProviderName,
        properties: &[Property],
        wanted: impl Fn(&Property) -> bool,
        answers: &HashMap<String, Answer>,
    ) -> Result<Brought<'a>, Error> {
        let Owned {
            mut taken,
            linked,
            count: mut owned,
            drafts_without_photos,
        } = self.owned(host_id).await?;
        let shared = shared_keys(properties);
        let mut outcomes = Vec::new();
        let mut links = Vec::new();
        let mut queue = PhotoQueue {
            service: self,
            host_id,
            jobs: Vec::new(),
        };
        for property in properties.iter().filter(|property| wanted(property)) {
            let answer = answers.get(&property.id).cloned();
            let completed = answered(property.clone(), answer.unwrap_or_default());
            let candidate = candidate_for(&completed, &taken, &linked);
            let mut outcome = Outcome {
                id: property.id.clone(),
                title: candidate.draft.title.clone(),
                city: candidate.draft.address.city.clone(),
                state: candidate.state,
                listing_id: None,
                photos_queued: 0,
                price_set: false,
                message: String::new(),
            };
            match candidate.state {
                State::AlreadyAdded => {
                    if let Some(link) = already_added(&candidate, &taken, &linked, &shared) {
                        if drafts_without_photos.contains(&link.listing_id)
                            && let Some(mut job) =
                                self.photo_job(host_id, link.listing_id, property)
                        {
                            outcome.photos_queued = job.addresses.len();
                            job.publish_after = true;
                            queue.jobs.push(job);
                        }
                        links.push(link);
                    }
                }
                State::NeedsDetails => {
                    outcome.message = format!("Missing {}", candidate.missing.join(", "));
                }
                _ if owned >= MAX_HOST_LISTINGS => {
                    outcome.state = State::Failed;
                    outcome.message = "You have reached the listing limit".to_owned();
                }
                _ => {
                    let key = listing_key(&candidate.draft.title, &candidate.draft.address.city);
                    let job = self
                        .create(host_id, property, candidate.draft, &mut outcome)
                        .await;
                    if let Some(listing_id) = outcome.listing_id {
                        owned += 1;
                        taken.entry(key).or_insert(Some(listing_id));
                        links.push(Link {
                            listing_id,
                            property_id: property.id.clone(),
                        });
                    }
                    queue.jobs.extend(job);
                }
            }
            outcomes.push(outcome);
        }
        if outcomes
            .iter()
            .any(|outcome| outcome.state == State::Imported)
            && let Some(connections) = &self.connections
            && let Err(error) = connections.imported(host_id, provider).await
        {
            tracing::warn!(
                host = %host_id,
                provider = %provider,
                %error,
                "record property system import"
            );
        }
        Ok(Brought {
            outcomes,
            links,
            photos: queue,
        })
    }

    async fn owned(&self, host_id: Uuid) -> Result<Owned, Error> {
        let linked = match &self.links {
            Some(links) => links.linked(host_id, &ProviderName::HOSPITABLE).await?,
            None => Vec::new(),
        };
        let owned = self
            .existing
            .list_for_host(host_id)
            .await
            .map_err(|error| Error::Other(error.into()))?;
        let mut taken = Taken::new();
        for listing in &owned {
            taken
                .entry(listing_key(&listing.title, &listing.city))
                .and_modify(|only| *only = None)
                .or_insert(Some(listing.id));
        }
        Ok(Owned {
            taken,
            linked: linked
                .into_iter()
                .filter(|link| owned.iter().any(|listing| listing.id == link.listing_id))
                .map(|link| (link.property_id, link.listing_id))
                .collect(),
            count: owned.len(),
            drafts_without_photos: owned
                .iter()
                .filter(|listing| listing.status == ListingStatus::DRAFT && !listing.has_photos)
                .map(|listing| listing.id)
                .collect(),
        })
    }

    async fn link(&self, host_id: Uuid, provider: &ProviderName, links: Vec<Link>) {
        let Some(recorder) = self
            .links
            .as_ref()
            .filter(|_| *provider == ProviderName::HOSPITABLE && !links.is_empty())
        else {
            return;
        };
        let deadline = Instant::now() + PROVIDER_DEADLINE;
        let linked = tokio::time::timeout_at(deadline, recorder.link(host_id, provider, &links))
            .await
            .unwrap_or_else(|elapsed| Err(Error::Other(elapsed.into())));
        if let Err(error) = linked {
            tracing::warn!(
                host = %host_id,
                provider = %provider,
                %error,
                "link imported listings to their property system"
            );
        }
    }

    async fn create(
        &self,
        host_id: Uuid,
        property: &Property,
        draft: Draft,
        outcome: &mut Outcome,
    ) -> Option<PhotoJob> {
        let input = CreateListingInput {
            title: draft.title,
            description: draft.description,
            address: draft.address,
            listing_type: draft.listing_type,
            property_type: draft.property_type,
            max_guests: draft.max_guests,
            minimum_age_to_book: MINIMUM_BOOKING_AGE,
            bedrooms: draft.bedrooms,
            beds: draft.beds,
            bathrooms: draft.bathrooms,
            ..CreateListingInput::default()
        };
        let listing = match self.writer.create_listing(host_id, input).await {
            Ok(listing) => listing,
            Err(error) => {
                outcome.state = State::Failed;
                outcome.message = match error {
                    listings::Error::ListingContact => contact_info::NOTICE.to_owned(),
                    error if error.is_invalid_listing() => {
                        "Some details are not accepted, add this one by hand".to_owned()
                    }
                    error => {
                        tracing::error!(%error, "import listing draft");
                        "We could not save this one, try again".to_owned()
                    }
                };
                return None;
            }
        };
        outcome.state = State::Imported;
        outcome.listing_id = Some(listing.id);
        if property.nightly_cents > 0 && property.currency.eq_ignore_ascii_case(PLATFORM_CURRENCY) {
            match self
                .writer
                .set_price(host_id, listing.id, property.nightly_cents)
                .await
            {
                Ok(_) => outcome.price_set = true,
                Err(error) => {
                    tracing::warn!(listing = %listing.id, %error, "import listing price");
                }
            }
        }
        let mut job = self.photo_job(host_id, listing.id, property)?;
        outcome.photos_queued = job.addresses.len();
        job.publish_after = true;
        Some(job)
    }

    fn photo_job(&self, host_id: Uuid, listing_id: Uuid, property: &Property) -> Option<PhotoJob> {
        let addresses: Vec<String> = property
            .photo_urls
            .iter()
            .take(MAX_PHOTOS_PER_LISTING)
            .cloned()
            .collect();
        if addresses.is_empty() {
            return None;
        }
        Some(PhotoJob {
            claim: Claim::take(host_id, listing_id, addresses.len(), &self.filling)?,
            addresses,
            publish_after: false,
        })
    }

    fn fetch_later(&self, host_id: Uuid, jobs: Vec<PhotoJob>) {
        if jobs.is_empty() {
            return;
        }
        let slots = self.photo_slots.clone();
        let photos = self.photos.clone();
        let writer = self.writer.clone();
        (self.in_background)(Box::pin(async move {
            let Ok(_slot) = slots.acquire_owned().await else {
                return;
            };
            for job in jobs {
                let deadline = Instant::now() + PHOTO_JOB_DEADLINE;
                fetch_photos(photos.as_ref(), writer.as_ref(), host_id, job, deadline).await;
            }
        }));
    }
}

async fn copy_photo(
    photos: &dyn PhotoFetcher,
    writer: &dyn DraftWriter,
    host_id: Uuid,
    listing_id: Uuid,
    address: &str,
) -> Result<(), listings::BoxError> {
    let (data, content_type) = photos.fetch(address).await?;
    writer
        .import_photo(host_id, listing_id, &content_type, data)
        .await?;
    Ok(())
}

pub(super) fn worth_another_try(error: &listings::BoxError) -> bool {
    error
        .downcast_ref::<PhotoError>()
        .is_some_and(PhotoError::is_temporary)
        || error
            .downcast_ref::<listings::Error>()
            .is_some_and(listings::Error::is_temporary)
}

async fn fetch_photos(
    photos: &dyn PhotoFetcher,
    writer: &dyn DraftWriter,
    host_id: Uuid,
    job: PhotoJob,
    deadline: Instant,
) {
    let listing_id = job.claim.listing_id;
    for (position, address) in job.addresses.iter().enumerate() {
        let copy = async {
            for delay in PHOTO_RETRY_DELAYS {
                match copy_photo(photos, writer, host_id, listing_id, address).await {
                    Err(error) if worth_another_try(&error) => tokio::time::sleep(delay).await,
                    settled => return settled,
                }
            }
            copy_photo(photos, writer, host_id, listing_id, address).await
        };
        let copied = if Instant::now() >= deadline {
            Err("context deadline exceeded".into())
        } else {
            tokio::time::timeout_at(deadline, copy)
                .await
                .unwrap_or_else(|_| Err("context deadline exceeded".into()))
        };
        match copied {
            Ok(()) => job.claim.update(|fill| fill.saved += 1),
            Err(error) => tracing::warn!(
                listing = %listing_id,
                position,
                %error,
                "import listing photo"
            ),
        }
    }
    if job.publish_after
        && let Err(error) = writer.publish(host_id, listing_id).await
    {
        tracing::warn!(listing = %listing_id, %error, "publish imported listing");
    }
}

#[async_trait]
impl Importer for ImportService {
    async fn preview(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
        credentials: &Credentials,
    ) -> Result<Vec<Candidate>, Error> {
        let properties = self.read(host_id, provider, credentials).await?;
        let owned = self.owned(host_id).await?;
        let candidates: Vec<Candidate> = properties
            .iter()
            .map(|property| candidate_for(property, &owned.taken, &owned.linked))
            .collect();
        let shared = shared_keys(&properties);
        let mut links = Vec::new();
        let mut jobs = Vec::new();
        for (property, candidate) in properties.iter().zip(&candidates) {
            let Some(link) = already_added(candidate, &owned.taken, &owned.linked, &shared) else {
                continue;
            };
            if owned.drafts_without_photos.contains(&link.listing_id) {
                jobs.extend(self.photo_job(host_id, link.listing_id, property));
            }
            links.push(link);
        }
        self.fetch_later(host_id, jobs);
        self.link(host_id, provider, links).await;
        Ok(candidates)
    }

    async fn import(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
        credentials: &Credentials,
        selection: &Selection,
    ) -> Result<Vec<Outcome>, Error> {
        let wanted = &selection.property_ids;
        if wanted.is_empty() {
            return Err(Error::NothingSelected);
        }
        if wanted.len() > MAX_PROPERTIES_PER_BATCH {
            return Err(Error::TooManySelected);
        }
        let properties = self.read(host_id, provider, credentials).await?;
        let brought = self
            .bring_in(
                host_id,
                provider,
                &properties,
                |property| wanted.contains(&property.id),
                &selection.answers,
            )
            .await?;
        self.link(host_id, provider, brought.links).await;
        drop(brought.photos);
        Ok(brought.outcomes)
    }

    fn photo_progress(&self, host_id: Uuid) -> Vec<PhotoProgress> {
        self.filling
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter(|(_, fill)| fill.host_id == host_id)
            .map(|(listing_id, fill)| PhotoProgress {
                listing_id: *listing_id,
                total: fill.total,
                saved: fill.saved,
                done: fill.settled_at.is_some(),
            })
            .collect()
    }
}

#[async_trait]
impl DraftWriter for ListingService {
    async fn create_listing(
        &self,
        host_id: Uuid,
        input: CreateListingInput,
    ) -> Result<listings::Listing, listings::Error> {
        ListingService::create_listing(self, host_id, input).await
    }

    async fn set_price(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        nightly_cents: i64,
    ) -> Result<listings::Setup, listings::Error> {
        ListingService::set_price(self, host_id, listing_id, nightly_cents).await
    }

    async fn import_photo(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        content_type: &str,
        data: Vec<u8>,
    ) -> Result<(), listings::Error> {
        ListingService::import_photo(self, host_id, listing_id, content_type, data).await
    }

    async fn publish(&self, host_id: Uuid, listing_id: Uuid) -> Result<(), listings::Error> {
        ListingService::publish_listing(self, host_id, listing_id).await
    }
}

fn needs_account(provider: &ProviderName) -> bool {
    *provider == ProviderName::GUESTY || *provider == ProviderName::HOSTAWAY
}

fn collapsed(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(super) fn listing_key(title: &str, city: &str) -> String {
    go_lower(&format!("{}\0{}", collapsed(title), collapsed(city)))
}

pub(super) fn street_key(line1: &str, city: &str) -> String {
    let words = |text: &str| {
        go_lower(text)
            .split(|letter: char| !letter.is_alphanumeric())
            .filter(|word| !word.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    };
    format!("{}\0{}", words(line1), words(city))
}

fn draft_key(property: &Property) -> String {
    let draft = draft_from(property);
    listing_key(&draft.title, &draft.address.city)
}

fn shared_keys(properties: &[Property]) -> HashSet<String> {
    let mut seen = HashSet::new();
    properties
        .iter()
        .map(draft_key)
        .filter(|key| !seen.insert(key.clone()))
        .collect()
}

fn already_added(
    candidate: &Candidate,
    taken: &Taken,
    linked: &HashMap<String, Uuid>,
    shared: &HashSet<String>,
) -> Option<Link> {
    if let Some(listing_id) = linked.get(&candidate.id) {
        return Some(Link {
            listing_id: *listing_id,
            property_id: candidate.id.clone(),
        });
    }
    let key = listing_key(&candidate.draft.title, &candidate.draft.address.city);
    if candidate.state != State::AlreadyAdded || shared.contains(&key) {
        return None;
    }
    taken.get(&key).copied().flatten().map(|listing_id| Link {
        listing_id,
        property_id: candidate.id.clone(),
    })
}

fn candidate_for(property: &Property, taken: &Taken, linked: &HashMap<String, Uuid>) -> Candidate {
    let draft = draft_from(property);
    let missing = missing_from(&draft);
    let mut state = State::Ready;
    let mut askable = false;
    if !missing.is_empty() {
        state = State::NeedsDetails;
        askable = missing
            .iter()
            .all(|name| [MISSING_PROPERTY_TYPE, MISSING_BEDS, MISSING_BATHROOMS].contains(name));
    }
    if linked.contains_key(&property.id)
        || taken.contains_key(&listing_key(&draft.title, &draft.address.city))
    {
        state = State::AlreadyAdded;
    }
    Candidate {
        id: property.id.clone(),
        askable,
        state,
        missing,
        photo_count: property.photo_urls.len().min(MAX_PHOTOS_PER_LISTING),
        cover_url: property
            .photo_urls
            .first()
            .map(|address| with_scheme(address))
            .unwrap_or_default(),
        nightly_cents: if property.currency.eq_ignore_ascii_case(PLATFORM_CURRENCY) {
            property.nightly_cents
        } else {
            0
        },
        draft,
    }
}

fn answered(mut property: Property, answer: Answer) -> Property {
    if property.property_type.is_empty() && is_property_type(&answer.property_type) {
        property.property_type = answer.property_type;
    }
    if property.beds < 1 {
        property.beds = answer.beds;
    }
    if property.bathrooms < 0.5 {
        property.bathrooms = answer.bathrooms;
    }
    property
}

fn clean(value: &str, limit: usize) -> String {
    clip(&plain_text(value), limit)
}

pub(super) fn draft_from(property: &Property) -> Draft {
    let address = &property.address;
    let address = Address {
        line1: clean(&address.line1, 300),
        line2: clean(&address.line2, 300),
        city: clean(&address.city, 120),
        region: clean(&address.region, 120),
        postal_code: clean(&address.postal_code, 32),
        country_code: go_upper(address.country_code.trim()),
        latitude: address.latitude,
        longitude: address.longitude,
        place_id: address.place_id.clone(),
    };
    let listing_type = if property.listing_type.is_empty() {
        ListingType::ENTIRE_PLACE
    } else {
        property.listing_type.clone()
    };
    let halves = (property.bathrooms * 2.0).round() / 2.0;
    Draft {
        title: clean(&property.title, 120),
        description: clean(&property.description, 5000),
        address,
        listing_type,
        property_type: property.property_type.clone(),
        max_guests: property.max_guests.min(50),
        bedrooms: property.bedrooms.clamp(0, 50),
        beds: property.beds.min(100),
        bathrooms: if halves > 50.0 { 50.0 } else { halves },
    }
}

fn missing_from(draft: &Draft) -> Vec<&'static str> {
    let address = &draft.address;
    [
        (draft.title.len() < 4, "a title"),
        (draft.description.len() < 20, "a description"),
        (
            address.line1.is_empty() || address.city.is_empty() || address.country_code.len() != 2,
            "the full address",
        ),
        (!on_the_map(address), "a map location"),
        (draft.property_type.is_empty(), MISSING_PROPERTY_TYPE),
        (draft.max_guests < 1, "the guest count"),
        (draft.beds < 1, MISSING_BEDS),
        (draft.bathrooms < 0.5, MISSING_BATHROOMS),
    ]
    .into_iter()
    .filter_map(|(absent, name)| absent.then_some(name))
    .collect()
}

fn on_the_map(address: &Address) -> bool {
    if address.latitude == 0.0 && address.longitude == 0.0 {
        return false;
    }
    address.latitude.abs() <= 90.0 && address.longitude.abs() <= 180.0
}
