use std::time::Duration;

use axum::http::{HeaderMap, header};
use reqwest::{Client, StatusCode, Url, redirect::Policy};

use crate::tools::ApiRequest;

const TIMEOUT: Duration = Duration::from_secs(20);
const FORWARDED: [&str; 4] = [
    "authorization",
    "x-real-ip",
    "x-forwarded-for",
    "user-agent",
];
pub const SERVICE_SECRET_HEADER: &str = "x-agent-service-secret";

#[derive(Clone)]
pub struct Api {
    client: Client,
    base: String,
    service_secret: String,
}

impl Api {
    pub fn new(base: String, service_secret: String) -> Result<Self, reqwest::Error> {
        let client = Client::builder()
            .timeout(TIMEOUT)
            .redirect(Policy::none())
            .no_proxy()
            .build()?;
        Ok(Self {
            client,
            base,
            service_secret,
        })
    }

    pub async fn send(
        &self,
        request: ApiRequest,
        caller: &HeaderMap,
    ) -> Option<(StatusCode, String)> {
        let mut url = Url::parse(&format!("{}{}", self.base, request.path)).ok()?;
        if !request.query.is_empty() {
            url.query_pairs_mut().extend_pairs(&request.query);
        }
        let mut outgoing = if request.post {
            self.client.post(url)
        } else {
            self.client.get(url)
        };
        for name in FORWARDED {
            if let Some(value) = caller.get(name) {
                outgoing = outgoing.header(name, value);
            }
        }
        outgoing = outgoing.header(SERVICE_SECRET_HEADER, &self.service_secret);
        if let Some(body) = request.body {
            outgoing = outgoing
                .header(header::CONTENT_TYPE, "application/json")
                .body(body.to_string());
        }
        let response = outgoing.send().await.ok()?;
        let status = response.status();
        Some((status, response.text().await.ok()?))
    }
}
