use crate::contact_info;

pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid listing: {0}")]
    InvalidListing(String),
    #[error("invalid listing: {}", contact_info::NOTICE)]
    ListingContact,
    #[error("listing not found")]
    ListingNotFound,
    #[error("listing search is not set up")]
    SearchUnavailable,
    #[error("a paused listing cannot be deleted")]
    DeletePaused,
    #[error("a listing with bookings cannot be deleted")]
    DeleteHasBookings,
    #[error("a listing with current or upcoming bookings cannot be removed")]
    RemoveUpcoming,
    #[error("a listing guests have messaged you about cannot be deleted")]
    DeleteHasMessages,
    #[error("its ownership proof was withdrawn in the last 90 days, so it is kept until then")]
    DeleteProofHeld,
    #[error("a published listing already exists at this address")]
    DuplicateListing,
    #[error("only the host can publish this listing")]
    NotListingOwner,
    #[error("a current ID verification is required to publish a listing")]
    VerificationRequired,
    #[error("connect your property system before listing a place")]
    PropertySystemRequired,
    #[error("paste the full link to this place's booking page, starting with https://")]
    InvalidBookingLink,
    #[error("set a nightly price before publishing")]
    PriceRequired,
    #[error("add a card before listing a place")]
    CardRequired,
    #[error("a booking fee did not go through on your card, add your card again to publish")]
    CardDeclined,
    #[error("add at least 5 photos before publishing")]
    PhotoRequired,
    #[error("photo uploads are not available")]
    UploadsDisabled,
    #[error("photo must be a still JPEG, PNG or WebP image up to 10 MB")]
    PhotoRejected,
    #[error("that photo cannot be used: {0}")]
    PhotoNotAllowed(super::PhotoRefusal),
    #[error("we could not check that photo right now, try again: {0}")]
    PhotoCheckFailed(#[source] BoxError),
    #[error("photo must be 7 MB or smaller")]
    PhotoTooLargeToCheck,
    #[error("photo key is not valid for this listing")]
    InvalidPhotoKey,
    #[error("photo was not uploaded")]
    PhotoNotUploaded,
    #[error("that photo is already on the listing")]
    PhotoAlreadyAdded,
    #[error("it is already on your listing")]
    DuplicatePhoto,
    #[error("the photo order must list each photo on the listing once")]
    PhotoOrderMismatch,
    #[error("a listing can have up to 50 photos")]
    TooManyPhotos,
    #[error("photo not found")]
    PhotoNotFound,
    #[error("a published listing needs at least 5 photos")]
    LastPhoto,
    #[error("some photos cannot be used, remove them to publish")]
    PhotosRefused,
    #[error(
        "our team is still checking some photos, publish when they are done or remove them now"
    )]
    PhotosInReview,
    #[error("we are still checking your photos, try again in a moment")]
    PhotosStillChecking,
    #[error("nightly price must be between $1 and $100,000")]
    InvalidPrice,
    #[error("the minimum stay must be from 1 to 90 nights")]
    InvalidMinimumNights,
    #[error("{0}: {1}")]
    Context(&'static str, #[source] BoxError),
    #[error("{0}")]
    Database(#[from] sqlx::Error),
    #[error("{0}")]
    Other(#[source] BoxError),
}

impl Error {
    pub fn is_invalid_listing(&self) -> bool {
        matches!(self, Self::InvalidListing(_) | Self::ListingContact)
    }

    pub fn is_listing_in_use(&self) -> bool {
        matches!(
            self,
            Self::DeletePaused
                | Self::DeleteHasBookings
                | Self::RemoveUpcoming
                | Self::DeleteHasMessages
                | Self::DeleteProofHeld
        )
    }

    pub fn is_temporary(&self) -> bool {
        matches!(
            self,
            Self::PhotoCheckFailed(_)
                | Self::PhotosStillChecking
                | Self::Context(..)
                | Self::Database(_)
                | Self::Other(_)
        )
    }

    pub(super) fn context(context: &'static str, error: impl Into<BoxError>) -> Self {
        Self::Context(context, error.into())
    }
}
