use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

const MAX_FIELD: usize = 200;
const PRODUCT_DESCRIPTION: &str = "Short-term vacation rental stays booked online";
const PRODUCT_CATEGORY: &str = "Lodging";
const PRODUCT_SUBCATEGORY: &str = "Lodging - Hotels, Motels, and Resorts";

pub const BUSINESS_TYPES: [&str; 6] = [
    "Sole Proprietor",
    "Limited Liability (LLC)",
    "Partnership",
    "Association/State & Trust",
    "Tax Exempt Org",
    "Corporation",
];
pub const TIN_TYPES: [&str; 3] = ["EIN", "SSN", "ITIN"];
pub const JOB_TITLES: [&str; 12] = [
    "President",
    "Vice President",
    "Treasurer",
    "Owner",
    "Partner",
    "CEO",
    "Secretary",
    "Director",
    "Controller",
    "Accountant",
    "Chairman",
    "Contact Only",
];

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Address {
    pub address: String,
    pub city: String,
    pub state: String,
    pub zip: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BankAccount {
    pub bank_name: String,
    pub routing_number: String,
    pub account_holder_name: String,
    pub account_number: String,
    pub account_number_confirm: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Owner {
    pub first_name: String,
    pub middle_name: String,
    pub last_name: String,
    pub contact_phone: String,
    pub email: String,
    pub job_title: String,
    pub ownership_percentage: String,
    pub date_of_birth: String,
    pub home_address: Address,
    pub ssn: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ContactPerson {
    pub name: String,
    pub email: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Product {
    pub website: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Sales {
    pub average_monthly_in_credit_card: String,
    pub average_ticket_value: String,
    pub highest_amount_to_date: String,
    pub average_amex_monthly_sales: String,
    pub average_amex_ticket_value: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Application {
    pub legal_business_name: String,
    pub doing_business_as: String,
    pub legal_phone: String,
    pub business_type: String,
    pub tin: String,
    pub tin_type: String,
    pub business_established_date: String,
    pub legal_business_address: Address,
    pub bank_account: BankAccount,
    pub owner_one: Owner,
    pub owner_two: Option<Owner>,
    pub owner_three: Option<Owner>,
    pub owner_four: Option<Owner>,
    pub main_contact_person: ContactPerson,
    pub main_product: Product,
    pub current_sales: Sales,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct Invalid(pub String);

fn invalid(message: impl Into<String>) -> Result<(), Invalid> {
    Err(Invalid(message.into()))
}

fn digits(value: &str, length: usize, label: &str) -> Result<(), Invalid> {
    if value.is_empty() || (value.len() == length && value.bytes().all(|b| b.is_ascii_digit())) {
        return Ok(());
    }
    invalid(format!("{label} must be {length} digits"))
}

fn account_digits(value: &str, label: &str) -> Result<(), Invalid> {
    if value.is_empty()
        || ((4..=17).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_digit()))
    {
        return Ok(());
    }
    invalid(format!("{label} must be 4 to 17 digits"))
}

fn one_of(value: &str, allowed: &[&str], label: &str) -> Result<(), Invalid> {
    if value.is_empty() || allowed.contains(&value) {
        return Ok(());
    }
    invalid(format!("choose a {label} from the list"))
}

fn amount(value: &str, label: &str) -> Result<(), Invalid> {
    if value.is_empty()
        || (value.len() <= 12
            && value
                .parse::<f64>()
                .is_ok_and(|n| n.is_finite() && n >= 0.0))
    {
        return Ok(());
    }
    invalid(format!("{label} must be a dollar amount"))
}

fn date(value: &str, label: &str) -> Result<(), Invalid> {
    if value.is_empty() || chrono::NaiveDate::parse_from_str(value, "%m/%d/%Y").is_ok() {
        return Ok(());
    }
    invalid(format!("{label} must be a date"))
}

fn letters(value: &str, length: usize) -> bool {
    value.is_empty() || (value.len() == length && value.bytes().all(|b| b.is_ascii_uppercase()))
}

fn address(value: &Address, label: &str) -> Result<(), Invalid> {
    let state = &value.state;
    if !letters(state, 2) {
        return invalid(format!("{label} state must be a two-letter code"));
    }
    let zip = &value.zip;
    if !zip.is_empty()
        && !((zip.len() == 5 || zip.len() == 9) && zip.bytes().all(|b| b.is_ascii_digit()))
    {
        return invalid(format!("{label} ZIP code must be 5 digits"));
    }
    Ok(())
}

fn owner(value: &Owner, label: &str) -> Result<(), Invalid> {
    digits(&value.ssn, 9, &format!("{label} Social Security number"))?;
    one_of(&value.job_title, &JOB_TITLES, "role")?;
    date(&value.date_of_birth, &format!("{label} date of birth"))?;
    address(&value.home_address, &format!("{label} home address"))?;
    let middle = &value.middle_name;
    if !letters(middle, 1) {
        return invalid("a middle initial is one letter");
    }
    if value.first_name.chars().count() > 25 || value.last_name.chars().count() > 25 {
        return invalid("names can be at most 25 letters");
    }
    let share = &value.ownership_percentage;
    if !share.is_empty() && !share.parse::<u8>().is_ok_and(|n| n <= 100) {
        return invalid(format!("{label} ownership must be 0 to 100"));
    }
    Ok(())
}

fn every_string(value: &Value, check: &mut impl FnMut(&str) -> bool) -> bool {
    match value {
        Value::String(text) => check(text),
        Value::Object(map) => map.values().all(|inner| every_string(inner, check)),
        Value::Array(items) => items.iter().all(|inner| every_string(inner, check)),
        _ => true,
    }
}

impl Application {
    fn owners(&self) -> impl Iterator<Item = &Owner> {
        [&self.owner_two, &self.owner_three, &self.owner_four]
            .into_iter()
            .flatten()
    }

    pub fn validate(&self) -> Result<(), Invalid> {
        let raw = serde_json::to_value(self).unwrap_or_default();
        if !every_string(&raw, &mut |text| text.chars().count() <= MAX_FIELD) {
            return invalid("one of the answers is too long");
        }
        one_of(&self.business_type, &BUSINESS_TYPES, "business type")?;
        one_of(&self.tin_type, &TIN_TYPES, "tax ID type")?;
        digits(&self.tin, 9, "Tax ID")?;
        date(&self.business_established_date, "Start date")?;
        address(&self.legal_business_address, "Business address")?;
        let bank = &self.bank_account;
        digits(&bank.routing_number, 9, "Routing number")?;
        account_digits(&bank.account_number, "Account number")?;
        if bank.account_number != bank.account_number_confirm {
            return invalid("the account numbers do not match");
        }
        owner(&self.owner_one, "Your")?;
        for other in self.owners() {
            owner(other, "Each owner's")?;
        }
        let sales = &self.current_sales;
        amount(&sales.average_monthly_in_credit_card, "Monthly bookings")?;
        amount(&sales.average_ticket_value, "Typical booking")?;
        amount(&sales.highest_amount_to_date, "Largest booking")?;
        amount(
            &sales.average_amex_monthly_sales,
            "American Express bookings",
        )?;
        amount(&sales.average_amex_ticket_value, "American Express booking")?;
        let website = &self.main_product.website;
        if !website.is_empty() && !website.starts_with("https://") {
            return invalid("the website must start with https://");
        }
        Ok(())
    }

    pub fn to_talus(&self) -> Value {
        let mut raw = serde_json::to_value(self).unwrap_or_default();
        if let Some(map) = raw.as_object_mut() {
            for slot in ["owner_two", "owner_three", "owner_four"] {
                let named = map
                    .get(slot)
                    .and_then(|owner| owner.get("first_name"))
                    .and_then(Value::as_str)
                    .is_some_and(|name| !name.trim().is_empty());
                if !named {
                    map.remove(slot);
                }
            }
            for slot in ["owner_one", "owner_two", "owner_three", "owner_four"] {
                if let Some(owner) = map.get_mut(slot).and_then(Value::as_object_mut) {
                    owner.insert("holding_company".to_owned(), json!(false));
                }
            }
            let website = self.main_product.website.trim();
            map.insert(
                "main_product".to_owned(),
                json!({
                    "description": PRODUCT_DESCRIPTION,
                    "category": PRODUCT_CATEGORY,
                    "subcategory": PRODUCT_SUBCATEGORY,
                    "website": website,
                }),
            );
            if let Some(sales) = map.get_mut("current_sales").and_then(Value::as_object_mut) {
                sales.insert(
                    "sales_percentage".to_owned(),
                    json!({
                        "card_swipe_percentage": "0",
                        "online_percentage": "100",
                        "keyed_percentage": "0",
                    }),
                );
            }
        }
        prune(raw)
    }
}

fn prune(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let kept: Map<String, Value> = map
                .into_iter()
                .map(|(key, inner)| (key, prune(inner)))
                .filter(|(_, inner)| !is_blank(inner))
                .collect();
            Value::Object(kept)
        }
        Value::String(text) => Value::String(text.trim().to_owned()),
        other => other,
    }
}

fn is_blank(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::String(text) => text.is_empty(),
        Value::Object(map) => map.is_empty() || map.keys().all(|key| key == "holding_company"),
        _ => false,
    }
}

fn last_four(slot: &mut String) -> Option<String> {
    if slot.is_empty() {
        return None;
    }
    let tail: String = slot
        .chars()
        .rev()
        .filter(char::is_ascii_digit)
        .take(4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    slot.clear();
    Some(tail)
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct OnFile {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub routing_number: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_number: Option<String>,
    pub ssn: Vec<Option<String>>,
}

impl Application {
    pub fn hide_secrets(&mut self) -> OnFile {
        self.bank_account.account_number_confirm.clear();
        let mut ssn = vec![last_four(&mut self.owner_one.ssn)];
        for slot in [
            &mut self.owner_two,
            &mut self.owner_three,
            &mut self.owner_four,
        ] {
            ssn.push(slot.as_mut().and_then(|owner| last_four(&mut owner.ssn)));
        }
        OnFile {
            tin: last_four(&mut self.tin),
            routing_number: last_four(&mut self.bank_account.routing_number),
            account_number: last_four(&mut self.bank_account.account_number),
            ssn,
        }
    }
}
