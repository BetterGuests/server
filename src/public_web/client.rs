use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::redirect::{Attempt, Policy};
use reqwest::{IntoUrl, Method, RequestBuilder};
use url::{Host, Url};

use super::Error;

const CONNECT_DEADLINE: Duration = Duration::from_secs(5);
const TLS_HANDSHAKE_DEADLINE: Duration = Duration::from_secs(5);
const MAX_REDIRECTS: usize = 3;
const PREVIOUS_USER_AGENT: &str = "Go-http-client/1.1";

pub fn is_public(address: IpAddr) -> bool {
    match address.to_canonical() {
        IpAddr::V4(address) => {
            let [first, second, ..] = address.octets();
            let shared = first == 100 && (64..128).contains(&second);
            !(address == Ipv4Addr::UNSPECIFIED
                || address.is_broadcast()
                || address.is_loopback()
                || address.is_multicast()
                || address.is_link_local()
                || address.is_private()
                || shared)
        }
        IpAddr::V6(address) => {
            let segments = address.segments();
            // NAT64 (64:ff9b::/96, 64:ff9b:1::/48), 6to4 (2002::/16) and IPv4-compatible
            // (::a.b.c.d) addresses can carry a private IPv4 address inside them.
            let embeds_ipv4 = (segments[0] == 0x64 && segments[1] == 0xff9b)
                || segments[0] == 0x2002
                || segments[..6] == [0; 6];
            !(embeds_ipv4
                || address.is_unspecified()
                || address.is_loopback()
                || address.is_multicast()
                || address.is_unicast_link_local()
                || address.is_unique_local())
        }
    }
}

fn refuse_private_literal(url: &Url) -> Result<(), Error> {
    let literal = match url.host() {
        Some(Host::Ipv4(address)) => IpAddr::V4(address),
        Some(Host::Ipv6(address)) => IpAddr::V6(address),
        _ => return Ok(()),
    };
    if is_public(literal) {
        Ok(())
    } else {
        Err(Error::PrivateAddress)
    }
}

struct PublicResolver;

impl Resolve for PublicResolver {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let public: Vec<SocketAddr> = tokio::net::lookup_host((name.as_str(), 0))
                .await?
                .filter(|address| is_public(address.ip()))
                .collect();
            if public.is_empty() {
                return Err(Error::PrivateAddress.into());
            }
            Ok(Box::new(public.into_iter()) as Addrs)
        })
    }
}

fn check_redirect(attempt: Attempt<'_>) -> reqwest::redirect::Action {
    if attempt.previous().len() > MAX_REDIRECTS || attempt.url().scheme() != "https" {
        return attempt.error(Error::UnsafeRedirect);
    }
    match refuse_private_literal(attempt.url()) {
        Ok(()) => attempt.follow(),
        Err(error) => attempt.error(error),
    }
}

#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    guarded: bool,
}

impl Client {
    pub fn new(deadline: Duration) -> Result<Self, Error> {
        let http = reqwest::Client::builder()
            .timeout(deadline)
            .connect_timeout(CONNECT_DEADLINE + TLS_HANDSHAKE_DEADLINE)
            .redirect(Policy::custom(check_redirect))
            .dns_resolver(Arc::new(PublicResolver))
            .user_agent(PREVIOUS_USER_AGENT)
            .http1_only()
            .no_proxy()
            .build()?;
        Ok(Self {
            http,
            guarded: true,
        })
    }

    pub fn unrestricted(http: reqwest::Client) -> Self {
        Self {
            http,
            guarded: false,
        }
    }

    pub fn request(&self, method: Method, url: impl IntoUrl) -> Result<RequestBuilder, Error> {
        let url = url.into_url()?;
        if self.guarded {
            refuse_private_literal(&url)?;
        }
        Ok(self.http.request(method, url))
    }

    pub fn get(&self, url: impl IntoUrl) -> Result<RequestBuilder, Error> {
        self.request(Method::GET, url)
    }
}
