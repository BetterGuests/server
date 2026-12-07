use std::collections::HashSet;
use std::sync::LazyLock;

use chrono::{DateTime, NaiveDate, Utc};
use regex::Regex;

use super::*;

const MAX_OWNER_NAME_LENGTH: usize = 200;
const MIN_OWNER_CONTACT_LENGTH: usize = 3;
const MAX_OWNER_CONTACT_LENGTH: usize = 254;

static DATE_ONLY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[0-9]{4}-[0-9]{2}-[0-9]{2}$").expect("date pattern"));

struct AuthorityRule {
    documents: &'static [&'static str],
    required: &'static [&'static str],
    optional: &'static [&'static str],
    needs_owner: bool,
}

const OWNERSHIP_DOCUMENTS: &[&str] = &[DEED, PROPERTY_TAX_BILL, UTILITY_BILL];

fn authority_rule(relationship: &str) -> Option<AuthorityRule> {
    let (documents, required, optional, needs_owner): (_, &'static [_], &'static [_], _) =
        match relationship {
            OWNER => (OWNERSHIP_DOCUMENTS, &[], &[], false),
            COMPANY_OWNER => (
                OWNERSHIP_DOCUMENTS,
                &[COMPANY_REGISTRATION],
                &[SIGNING_AUTHORIZATION],
                false,
            ),
            PROPERTY_MANAGER => (OWNERSHIP_DOCUMENTS, &[MANAGEMENT_AGREEMENT], &[], true),
            RENTER => (&[LEASE] as &[_], &[LANDLORD_PERMISSION], &[], true),
            _ => return None,
        };
    Some(AuthorityRule {
        documents,
        required,
        optional,
        needs_owner,
    })
}

pub(super) fn known_document_type(document_type: &str) -> bool {
    [UTILITY_BILL, DEED, LEASE, PROPERTY_TAX_BILL].contains(&document_type)
}

pub(super) fn checked_submission(
    mut submission: Submission,
    today: DateTime<Utc>,
) -> Result<Submission, Error> {
    if submission.relationship.is_empty() {
        submission.relationship = OWNER.to_owned();
    }
    let rule = authority_rule(&submission.relationship).ok_or(Error::InvalidRelationship)?;
    if !known_document_type(&submission.document_type) {
        return Err(Error::InvalidDocument);
    }
    if !rule.documents.contains(&submission.document_type.as_str()) {
        return Err(Error::WrongDocument);
    }
    if !attachments_satisfy(&submission.attachments, &rule) {
        return Err(Error::Attachments);
    }
    if !rule.needs_owner {
        submission.owner_name.clear();
        submission.owner_contact.clear();
        submission.expires_on.clear();
        return Ok(submission);
    }
    submission.owner_name = submission.owner_name.trim().to_owned();
    submission.owner_contact = submission.owner_contact.trim().to_owned();
    let name_length = submission.owner_name.chars().count();
    let contact_length = submission.owner_contact.chars().count();
    if name_length == 0
        || name_length > MAX_OWNER_NAME_LENGTH
        || !(MIN_OWNER_CONTACT_LENGTH..=MAX_OWNER_CONTACT_LENGTH).contains(&contact_length)
    {
        return Err(Error::OwnerDetails);
    }
    if expired(&submission.expires_on, today) {
        return Err(Error::Expiry);
    }
    Ok(submission)
}

fn attachments_satisfy(attachments: &[SubmittedAttachment], rule: &AuthorityRule) -> bool {
    let mut kinds = HashSet::new();
    let mut keys = HashSet::new();
    for attachment in attachments {
        let kind = attachment.kind.as_str();
        let allowed = rule.required.contains(&kind) || rule.optional.contains(&kind);
        if !allowed || !kinds.insert(kind) || !keys.insert(attachment.object_key.as_str()) {
            return false;
        }
    }
    rule.required.iter().all(|kind| kinds.contains(kind))
}

fn expired(date: &str, today: DateTime<Utc>) -> bool {
    if !DATE_ONLY.is_match(date) {
        return true;
    }
    NaiveDate::parse_from_str(date, "%Y-%m-%d").map_or(true, |ends| ends < today.date_naive())
}
