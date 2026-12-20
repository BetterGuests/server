use std::net::SocketAddr;
use std::time::Duration;

use super::*;

#[test]
fn requests_never_reach_private_addresses() {
    for address in [
        "127.0.0.1:443",
        "10.0.0.4:443",
        "169.254.169.254:80",
        "[::1]:443",
        "[fd12::1]:443",
        "100.100.0.1:443",
        "[::ffff:192.168.1.1]:443",
        "0.0.0.0:443",
        "224.0.0.1:443",
        "[fe80::1]:443",
        "[64:ff9b::a9fe:a9fe]:80",
        "[64:ff9b:1::a00:1]:443",
        "[2002:a9fe:a9fe::1]:80",
        "[::a9fe:a9fe]:80",
    ] {
        let target: SocketAddr = address.parse().unwrap();
        assert!(!is_public(target.ip()), "{address} was allowed");
    }
    assert!(
        is_public("93.184.216.34".parse().unwrap()),
        "public address refused"
    );
    assert!(
        is_public("2606:4700:4700::1111".parse().unwrap()),
        "public IPv6 address refused"
    );
}

#[tokio::test]
async fn the_client_refuses_private_literals_and_private_names() {
    let client = Client::new(Duration::from_secs(5)).unwrap();
    for url in [
        "https://127.0.0.1/",
        "https://2130706433/",
        "https://[::1]/",
        "http://169.254.169.254/latest",
    ] {
        assert!(
            matches!(client.get(url), Err(Error::PrivateAddress)),
            "{url} was allowed"
        );
    }
    let named = client.get("http://localhost:1/").unwrap().send().await;
    let mut reasons = String::new();
    let error = named.expect_err("a private name was reached");
    let mut cause: Option<&dyn std::error::Error> = Some(&error);
    while let Some(error) = cause {
        reasons.push_str(&error.to_string());
        cause = error.source();
    }
    assert!(reasons.contains("address is not public"), "{reasons}");
}
