use axum::body::Body;
use serde_json::{Value, json};

use super::hospitable::{
    WEB_URL, answered, calls, connected_at_repull, state_of, without_database,
};
use super::*;
use crate::web::MaybeUser;

const FINISH_AGAIN: &str = "the sign in did not finish, connect again to continue";

fn asking(body: &Value) -> Body {
    Body::from(body.to_string())
}

fn returned(provider: &str, status: &str, connection_id: &str, state: &str) -> Body {
    asking(&json!({
        "provider": provider,
        "status": status,
        "connection_id": connection_id,
        "state": state,
    }))
}

#[tokio::test]
async fn both_systems_are_offered_only_to_hosts_it_is_on_for() {
    let fake = FakeRepull::start().await;
    let api = without_database(&fake, &HOST.to_string());

    let offered = connect_providers(api.clone(), MaybeUser(Some(HOST))).await;
    let stranger = connect_providers(api.clone(), MaybeUser(Some(Uuid::new_v4()))).await;
    let unsigned = connect_providers(api, MaybeUser(None)).await;

    assert_eq!(
        answered(offered).await,
        (200, json!({ "providers": ["hospitable", "guesty"] }))
    );
    assert_eq!(answered(stranger).await, (200, json!({ "providers": [] })));
    assert_eq!(answered(unsigned).await.0, 401);
}

#[tokio::test]
async fn starting_opens_repulls_page_for_that_one_system_and_returns_to_our_site() {
    let fake = FakeRepull::start().await;
    let api = without_database(&fake, &HOST.to_string());

    for provider in ["guesty", "hospitable"] {
        let started = start_connect(
            api.clone(),
            MaybeUser(Some(HOST)),
            asking(&json!({ "provider": provider })),
        )
        .await;

        assert_eq!(
            answered(started).await,
            (
                200,
                json!({ "url": "https://connect.pretend.test/cs_pretend_picker" })
            )
        );
        let (_, sent) = fake.world().calls.last().cloned().unwrap();
        assert_eq!(sent["allowedProviders"], json!([provider]));
        assert_eq!(
            sent["redirectUrl"],
            format!("{WEB_URL}/hosting/connect/{provider}")
        );
        assert!(!sent.to_string().contains(&HOST.to_string()));
    }
}

#[tokio::test]
async fn starting_turns_away_strangers_bad_requests_and_other_systems() {
    let fake = FakeRepull::start().await;
    let api = without_database(&fake, &HOST.to_string());
    let guesty = json!({ "provider": "guesty" });

    let unsigned = start_connect(api.clone(), MaybeUser(None), asking(&guesty)).await;
    let stranger = MaybeUser(Some(Uuid::new_v4()));
    let not_on = start_connect(api.clone(), stranger, asking(&guesty)).await;
    let odd = json!({ "provider": "guesty", "return_url": "https://elsewhere.test" });
    let unreadable = start_connect(api.clone(), MaybeUser(Some(HOST)), asking(&odd)).await;
    let other = json!({ "provider": "airbnb" });
    let unknown = start_connect(api, MaybeUser(Some(HOST)), asking(&other)).await;

    assert_eq!(answered(unsigned).await.0, 401);
    assert_eq!(answered(not_on).await.0, 403);
    assert_eq!(answered(unreadable).await.0, 400);
    assert_eq!(answered(unknown).await.0, 400);
    assert!(calls(&fake).is_empty());
}

#[tokio::test]
async fn finishing_needs_the_same_host_the_same_system_and_a_connected_answer() {
    let fake = FakeRepull::start().await;
    let other_host = Uuid::new_v4();
    let api = without_database(&fake, &format!("{HOST},{other_host}"));
    let started = start_connect(
        api.clone(),
        MaybeUser(Some(HOST)),
        asking(&json!({ "provider": "guesty" })),
    )
    .await;
    assert_eq!(answered(started).await.0, 200);
    let state = state_of(&fake);
    let connection = connected_at_repull(&fake, "hospitable");
    let calls_before = calls(&fake).len();

    for (host, body) in [
        (
            other_host,
            returned("guesty", "connected", &connection, &state),
        ),
        (
            HOST,
            returned("hospitable", "connected", &connection, &state),
        ),
        (
            HOST,
            returned("guesty", "connected", &connection, "made-up"),
        ),
        (HOST, returned("guesty", "cancelled", "", &state)),
    ] {
        let refused = finish_connect(api.clone(), MaybeUser(Some(host)), body).await;
        assert_eq!(
            answered(refused).await,
            (409, json!({ "error": FINISH_AGAIN }))
        );
    }
    assert_eq!(calls(&fake).len(), calls_before);

    for wrong in [connection.as_str(), "99", "1/../2"] {
        let refused = finish_connect(
            api.clone(),
            MaybeUser(Some(HOST)),
            returned("guesty", "connected", wrong, &state),
        )
        .await;
        assert_eq!(
            answered(refused).await,
            (409, json!({ "error": FINISH_AGAIN })),
            "{wrong}"
        );
    }
    assert!(!fake.world().connections[0].imported);
}
