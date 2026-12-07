use std::collections::HashSet;
use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::Response;
use uuid::Uuid;

use super::Error;
use crate::accounts;
use crate::web::{self, CurrentUser};

pub const TESTERS_VARIABLE: &str = "TEST_SKIP_ACCOUNTS";

const EVERYONE_SETTING: &str = "all";
const CLERK_USER_PREFIX: &str = "user_";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Testers {
    everyone: bool,
    accounts: HashSet<Uuid>,
}

impl Testers {
    pub fn from_lookup(lookup: impl Fn(&str) -> String) -> Result<Self, Error> {
        let value = lookup(TESTERS_VARIABLE);
        let fields: Vec<&str> = value
            .split([',', ' ', '\t', '\n', '\r'])
            .filter(|field| !field.is_empty())
            .collect();
        let mut testers = Testers::default();
        for field in &fields {
            if field.eq_ignore_ascii_case(EVERYONE_SETTING) {
                if fields.len() != 1 {
                    return Err(Error::InvalidTesters("use \"all\" on its own".to_owned()));
                }
                testers.everyone = true;
                continue;
            }
            testers.accounts.insert(account_for(field)?);
        }
        Ok(testers)
    }

    pub fn allows(&self, account_id: Uuid) -> bool {
        self.everyone || self.accounts.contains(&account_id)
    }

    pub fn describe(&self) -> String {
        if self.everyone {
            "every signed-in account".to_owned()
        } else if self.accounts.is_empty() {
            format!("nobody (set {TESTERS_VARIABLE})")
        } else {
            format!("{} listed account(s)", self.accounts.len())
        }
    }
}

fn account_for(field: &str) -> Result<Uuid, Error> {
    if field.starts_with(CLERK_USER_PREFIX) {
        return Ok(accounts::deterministic_id(field));
    }
    Uuid::parse_str(field)
        .ok()
        .filter(|id| !id.is_nil())
        .ok_or_else(|| Error::InvalidTesters(format!("{field:?}")))
}

pub async fn only_testers(
    State(testers): State<Arc<Testers>>,
    CurrentUser(account_id): CurrentUser,
    request: Request,
    next: Next,
) -> Response {
    if !testers.allows(account_id) {
        return web::error(StatusCode::NOT_FOUND, "not found");
    }
    next.run(request).await
}
