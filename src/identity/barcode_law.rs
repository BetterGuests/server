use super::name::go_upper;
use super::{DocumentType, Side};

const PASSPORT_ONLY_ISSUERS: [&str; 2] = ["NH", "RI"];
const NO_BARCODE_ISSUERS: [&str; 6] = ["NE", "NH", "OR", "RI", "TX", "VA"];

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Issuer {
    pub region: String,
    pub skip_barcode: bool,
}

impl Issuer {
    pub fn new(region: &str) -> Self {
        Self {
            region: region.to_owned(),
            skip_barcode: false,
        }
    }

    fn normalized_region(&self) -> String {
        go_upper(self.region.trim())
    }

    pub(super) fn passport_only(&self) -> bool {
        PASSPORT_ONLY_ISSUERS.contains(&self.normalized_region().as_str())
    }

    pub(super) fn barcode_allowed(&self) -> bool {
        !self.skip_barcode && !NO_BARCODE_ISSUERS.contains(&self.normalized_region().as_str())
    }
}

pub fn passport_only(region: &str) -> bool {
    Issuer::new(region).passport_only()
}

pub(super) fn is_license(kind: Option<DocumentType>) -> bool {
    matches!(
        kind,
        Some(DocumentType::DriversLicense | DocumentType::StateId)
    )
}

pub(super) fn required_sides(kind: Option<DocumentType>, issuer: &Issuer) -> &'static [Side] {
    if is_license(kind) && !issuer.barcode_allowed() {
        return &[Side::Front];
    }
    kind.unwrap_or(DocumentType::Unknown).sides()
}

pub(super) fn barcode_scan_allowed(region: &str) -> bool {
    Issuer::new(region).barcode_allowed()
}

pub(super) fn valid_issuer(region: &str) -> bool {
    region.len() == 2 && region.bytes().all(|byte| byte.is_ascii_uppercase())
}
