use betterguests::stripe_api::Form;
use serde_json::{Value, json};

pub const STABLE_VERSION: &str = "2026-12-16.endive";
pub const CURRENCY: &str = "usd";
pub const ACCOUNTS: &str = "/v2/core/accounts";
pub const WORKING_BANK_ACCOUNT: &str = "000123456789";
pub const FAILING_BANK_ACCOUNT: &str = "000111111116";
pub const FAILING_BANK_CODE: &str = "no_account";
const ROUTING_NUMBER: &str = "110000000";

pub fn dollars(cents: i64) -> String {
    let sign = if cents < 0 { "-" } else { "" };
    let whole = (cents.unsigned_abs() / 100).to_string();
    let mut grouped = String::new();
    for (index, digit) in whole.chars().enumerate() {
        if index > 0 && (whole.len() - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    format!("{sign}${grouped}.{:02}", cents.unsigned_abs() % 100)
}

pub fn form(pairs: &[(&str, &str)]) -> Form {
    let mut form = Form::default();
    for (key, value) in pairs {
        form.add(key, *value);
    }
    form
}

pub fn bank_account(number: &str) -> Form {
    form(&[
        ("external_account[object]", "bank_account"),
        ("external_account[country]", "US"),
        ("external_account[currency]", CURRENCY),
        ("external_account[routing_number]", ROUTING_NUMBER),
        ("external_account[account_number]", number),
    ])
}

pub fn express_host() -> Value {
    json!({
        "contact_email": "proof.express@example.com",
        "display_name": "Proof Express host",
        "dashboard": "express",
        "defaults": {
            "currency": CURRENCY,
            "responsibilities": {
                "fees_collector": "application",
                "losses_collector": "application"
            }
        },
        "identity": { "country": "us" },
        "configuration": {
            "recipient": {
                "capabilities": {
                    "stripe_balance": { "stripe_transfers": { "requested": true } }
                }
            }
        },
        "include": ["configuration.recipient", "identity", "requirements"]
    })
}

pub fn scripted_host() -> Value {
    let mut host = express_host();
    host["contact_email"] = json!("proof.scripted@example.com");
    host["display_name"] = json!("Proof scripted host");
    host["dashboard"] = json!("none");
    host["defaults"]["profile"] = json!({
        "business_url": "https://accessible.stripe.com",
        "product_description": "Short stays, sandbox proof"
    });
    host["identity"] = json!({
        "country": "us",
        "entity_type": "individual",
        "individual": {
            "given_name": "Jenny",
            "surname": "Rosen",
            "email": "proof.scripted@example.com",
            "phone": "0000000000",
            "date_of_birth": { "day": 1, "month": 1, "year": 1902 },
            "address": {
                "line1": "address_full_match",
                "city": "South San Francisco",
                "state": "CA",
                "postal_code": "94080",
                "country": "us"
            },
            "id_numbers": [{ "type": "us_ssn", "value": "222222222" }]
        },
        "attestations": {
            "terms_of_service": {
                "account": {
                    "date": chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(),
                    "ip": "172.18.80.19"
                }
            }
        }
    });
    host
}
