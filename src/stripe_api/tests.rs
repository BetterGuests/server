use serde_json::{Value, json};

use super::fake_stripe::{Answer, FakeStripe, reply};
use super::*;

const SECRET_KEY: &str = "sk_test_neverShowThis123";
const LINK: &str = "https://accounts.stripe.com/r/acct_1#alu_test_neverShowThis";
const CLIENT_SECRET: &str = "pi_1_secret_neverShowThis";
const HIDDEN_PART: &str = "neverShowThis";

fn client(stripe: &FakeStripe) -> Client {
    let mut client = Client::new(SECRET_KEY.to_owned());
    client.set_base_url(&stripe.url);
    client
}

#[tokio::test]
async fn plain_calls_keep_the_old_version_and_form_bodies() {
    let stripe = FakeStripe::start(|_, _| reply(200, "{}")).await;
    let mut form = Form::default();
    form.add("a[b]", "c d");
    let _: Value = client(&stripe)
        .post("/v1/things", &form, Some("key"))
        .await
        .unwrap();
    let _: Value = client(&stripe)
        .get("/v1/things", &Form::default())
        .await
        .unwrap();
    let received = stripe.received();
    assert_eq!(received[0].body, "a[b]=c+d");
    assert_eq!(received[0].header("idempotency-key"), "key");
    for request in received {
        assert_eq!(request.header("stripe-version"), "2025-08-27.basil");
        assert_eq!(request.header("content-type"), FORM_CONTENT_TYPE);
        assert!(!request.headers.contains_key("stripe-account"));
        assert_eq!(
            request.header("authorization"),
            format!("Bearer {SECRET_KEY}")
        );
    }
}

#[tokio::test]
async fn v2_calls_send_json_with_one_key_for_every_try() {
    let stripe = FakeStripe::start(|_, index| match index {
        0 => Answer::Drop,
        _ => reply(200, r#"{"id":"acct_1"}"#),
    })
    .await;
    let body = json!({ "dashboard": "express", "include": ["identity"] });
    let created: Value = client(&stripe)
        .with_version("2026-12-16.endive")
        .post_json("/v2/core/accounts", &body, None)
        .await
        .unwrap();
    assert_eq!(created["id"], "acct_1");
    let received = stripe.received();
    assert_eq!(received.len(), 2);
    let key = received[0].header("idempotency-key");
    assert!(!key.is_empty());
    for request in &received {
        assert_eq!(request.header("idempotency-key"), key);
        assert_eq!(request.header("content-type"), JSON_CONTENT_TYPE);
        assert_eq!(request.header("stripe-version"), "2026-12-16.endive");
        assert_eq!(serde_json::from_str::<Value>(&request.body).unwrap(), body);
    }
}

#[tokio::test]
async fn an_account_or_version_applies_only_where_it_was_asked_for() {
    let stripe = FakeStripe::start(|_, _| reply(200, "{}")).await;
    let platform = client(&stripe);
    let host = platform
        .for_account("acct_1")
        .with_version("2026-12-16.preview");
    let _: Value = host
        .post("/v1/payouts", &Form::default(), None)
        .await
        .unwrap();
    let _: Value = platform.get("/v1/balance", &Form::default()).await.unwrap();
    let received = stripe.received();
    assert_eq!(received[0].header("stripe-account"), "acct_1");
    assert_eq!(received[0].header("stripe-version"), "2026-12-16.preview");
    assert!(!received[1].headers.contains_key("stripe-account"));
    assert_eq!(received[1].header("stripe-version"), DEFAULT_API_VERSION);
}

#[tokio::test]
async fn json_is_refused_outside_v2_before_anything_is_sent() {
    let stripe = FakeStripe::start(|_, _| reply(200, "{}")).await;
    let refused: Result<Value, StripeFailure> = client(&stripe)
        .post_json("/v1/payouts", &json!({}), None)
        .await;
    assert!(matches!(refused, Err(StripeFailure::Transport(_))));
    assert!(stripe.received().is_empty());
}

#[tokio::test]
async fn failures_never_carry_a_secret() {
    let long_reply = format!("{}{CLIENT_SECRET}", "x".repeat(BODY_SAMPLE_BYTES - 12));
    for (name, answer) in [
        (
            "the key echoed in a refusal",
            reply(
                401,
                format!(
                    r#"{{"error":{{"type":"invalid_request_error","message":"Invalid API Key: {SECRET_KEY}"}}}}"#
                ),
            ),
        ),
        (
            "a refusal without an error",
            reply(400, format!(r#"{{"url":"{LINK}"}}"#)),
        ),
        ("an unreadable success", reply(200, format!("<{LINK}>"))),
        ("a secret cut by the sample", reply(200, long_reply)),
        (
            "a secret in the wrong field",
            reply(200, format!(r#"{{"amount":"{CLIENT_SECRET}"}}"#)),
        ),
    ] {
        #[derive(Debug, Deserialize)]
        struct Money {
            #[serde(rename = "amount")]
            _amount: i64,
        }
        let stripe = FakeStripe::start(move |_, _| answer.clone()).await;
        let mut client = client(&stripe);
        client.set_max_network_retries(0);
        let failure = client
            .get::<Money>("/v1/things", &Form::default())
            .await
            .expect_err(name);
        let shown = format!("{failure} {failure:?}");
        for part in 6..=HIDDEN_PART.len() {
            assert!(!shown.contains(&HIDDEN_PART[..part]), "{name}: {shown}");
        }
        assert!(shown.contains("[hidden]"), "{name}: {shown}");
    }
}
