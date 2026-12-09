use axum::body::Body;
use axum::extract::State as Shared;
use axum::routing::{get, post};

use super::*;
use crate::listings::HostPms;
use crate::testing;
use crate::web::MaybeUser;

struct ImporterStub(fn() -> Error);

#[async_trait]
impl Importer for ImporterStub {
    async fn preview(
        &self,
        _: Uuid,
        _: &ProviderName,
        _: &Credentials,
    ) -> Result<Vec<Candidate>, Error> {
        Err((self.0)())
    }

    async fn import(
        &self,
        _: Uuid,
        _: &ProviderName,
        _: &Credentials,
        _: &Selection,
    ) -> Result<Vec<Outcome>, Error> {
        Ok(vec![])
    }
}

async fn answered(response: Response) -> (u16, String) {
    let status = response.status().as_u16();
    let body = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (status, String::from_utf8(body.to_vec()).unwrap())
}

fn api(refusal: fn() -> Error) -> Shared<Arc<PmsApi>> {
    Shared(Arc::new(PmsApi::new(Arc::new(ImporterStub(refusal)))))
}

#[tokio::test]
async fn requests_are_checked_the_way_the_previous_server_checked_them() {
    let user = MaybeUser(Some(Uuid::new_v4()));
    let unsigned = preview(
        api(|| Error::ProviderBusy),
        MaybeUser(None),
        Body::from("{}"),
    )
    .await;
    assert_eq!(
        answered(unsigned).await,
        (401, "{\"error\":\"authentication required\"}\n".to_owned())
    );
    for body in [
        "{\"unknown\":1}",
        "{} {}",
        "[]",
        "{\"answers\":{\"1\":[]}}",
        "{\"answers\":{\"1\":{\"x\":1}}}",
    ] {
        let refused = import_properties(api(|| Error::ProviderBusy), user, Body::from(body)).await;
        assert_eq!(
            answered(refused).await,
            (400, "{\"error\":\"invalid JSON request\"}\n".to_owned()),
            "{body}"
        );
    }
    let accepted = import_properties(
        api(|| Error::ProviderBusy),
        user,
        Body::from(r#"{"property_ids":[null],"answers":{"1":null},"secret":null}"#),
    )
    .await;
    assert_eq!(
        answered(accepted).await,
        (200, "{\"results\":[]}\n".to_owned())
    );
    let off = authorize(api(|| Error::ProviderBusy), user, Body::from("{}")).await;
    assert_eq!(
        answered(off).await,
        (
            400,
            "{\"error\":\"that property system is not supported\"}\n".to_owned()
        )
    );
    let listed = providers(api(|| Error::ProviderBusy), user).await;
    assert_eq!(
        answered(listed).await,
        (200, "{\"connected\":false,\"sign_in\":[]}\n".to_owned())
    );
}

#[tokio::test]
async fn failures_keep_their_status_and_hide_the_detail() {
    type Refusal = fn() -> Error;
    let cases: [(Refusal, u16, &str); 3] = [
        (
            || {
                Error::Context(
                    "read lodgify properties".to_owned(),
                    Box::new(Error::ProviderFailed(": status 500".to_owned())),
                )
            },
            502,
            "we could not read from that system, try again",
        ),
        (
            || Error::SignInExpired,
            422,
            "that sign in ran out, connect again",
        ),
        (
            || Error::Other("broken".into()),
            500,
            "could not import your places",
        ),
    ];
    for (refusal, status, message) in cases {
        let response = preview(
            api(refusal),
            MaybeUser(Some(Uuid::new_v4())),
            Body::from("{}"),
        )
        .await;
        assert_eq!(
            answered(response).await,
            (status, format!("{{\"error\":\"{message}\"}}\n"))
        );
    }
}

#[tokio::test]
async fn a_connection_is_remembered_once() {
    let Some(pool) = testing::pool().await else {
        return;
    };
    let host = testing::signed_up_account(&pool).await;
    let store = PostgresConnectionStore::new(pool);

    assert!(!store.connected(host).await.unwrap());
    store.record(host, &ProviderName::LODGIFY).await.unwrap();
    store.record(host, &ProviderName::LODGIFY).await.unwrap();

    assert!(store.connected(host).await.unwrap());
    assert!(!store.connected(Uuid::new_v4()).await.unwrap());
}

#[tokio::test]
async fn the_handlers_mount_as_routes() {
    let state = Arc::new(PmsApi::new(Arc::new(ImporterStub(|| Error::ProviderBusy))));

    let _: Router = Router::new()
        .route("/providers", get(providers))
        .route("/authorize", post(authorize))
        .route("/connect", post(connect))
        .route("/preview", post(preview))
        .route("/import", post(import_properties))
        .with_state(state);
}
