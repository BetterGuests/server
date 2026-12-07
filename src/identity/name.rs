use unicode_general_category::{GeneralCategory, get_general_category};
use unicode_normalization::UnicodeNormalization;

use super::{Assurance, DocumentType, LicenseFacts, Outcome, PassportFacts, ReviewReason};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NameParts {
    pub first: String,
    pub middle: String,
    pub last: String,
    pub suffix: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AccountName {
    pub first: String,
    pub last: String,
}

impl AccountName {
    pub fn known(&self) -> bool {
        !name_tokens(&self.first).is_empty() && !name_tokens(&self.last).is_empty()
    }
}

impl NameParts {
    pub fn known(&self) -> bool {
        !name_tokens(&self.first).is_empty() && !name_tokens(&self.last).is_empty()
    }
}

pub(super) fn go_upper(value: &str) -> String {
    value
        .chars()
        .map(|character| {
            let mut upper = character.to_uppercase();
            match (upper.next(), upper.next()) {
                (Some(single), None) => single,
                _ => character,
            }
        })
        .collect()
}

fn letter_or_digit(character: char) -> bool {
    use GeneralCategory as C;
    matches!(
        get_general_category(character),
        C::UppercaseLetter
            | C::LowercaseLetter
            | C::TitlecaseLetter
            | C::ModifierLetter
            | C::OtherLetter
            | C::DecimalNumber
    )
}

fn name_tokens(value: &str) -> Vec<String> {
    let stripped: String = value
        .nfd()
        .filter(|&character| get_general_category(character) != GeneralCategory::NonspacingMark)
        .nfc()
        .collect();
    go_upper(&stripped)
        .split(|character| !letter_or_digit(character))
        .filter(|token| !token.is_empty())
        .map(str::to_owned)
        .collect()
}

fn contains_all(have: &[String], want: &[String]) -> bool {
    want.iter().all(|token| have.contains(token))
}

pub fn names_match(document: &NameParts, typed: &AccountName) -> bool {
    if !document.known() || !typed.known() {
        return false;
    }
    let typed_first = name_tokens(&typed.first);
    let typed_last = name_tokens(&typed.last);
    let mut document_first = name_tokens(&document.first);
    document_first.extend(name_tokens(&document.middle));
    let document_last = name_tokens(&document.last);
    let first_matches = contains_all(&document_first, &typed_first[..1]);
    first_matches
        && (contains_all(&document_last, &typed_last) || contains_all(&typed_last, &document_last))
}

impl Outcome {
    pub(super) fn with_name_check(
        mut self,
        kind: DocumentType,
        license: &LicenseFacts,
        passport: &PassportFacts,
        typed: &AccountName,
    ) -> Outcome {
        let document = match kind {
            DocumentType::DriversLicense | DocumentType::StateId if license.read => {
                license.name.clone()
            }
            DocumentType::Passport if passport.read => NameParts {
                first: passport.mrz.given_names.clone(),
                last: passport.mrz.surname.clone(),
                ..NameParts::default()
            },
            _ => return self,
        };
        let problem = if !typed.known() {
            Some(ReviewReason::NameMissing)
        } else if !names_match(&document, typed) {
            Some(ReviewReason::NameMismatch)
        } else {
            None
        };
        if let Some(reason) = problem {
            self.add_reason(reason);
        }
        self.signals
            .insert("name_matches".to_owned(), problem.is_none().into());
        self
    }

    pub(super) fn add_reason(&mut self, reason: ReviewReason) {
        if !self.reasons.contains(&reason) {
            self.reasons.push(reason);
        }
    }

    pub fn clean_match(&self) -> bool {
        let matched = self
            .signals
            .get("name_matches")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        matched
            && self.assurance == Assurance::FormatValidated
            && self.reasons.is_empty()
            && self.face.is_none()
    }
}
