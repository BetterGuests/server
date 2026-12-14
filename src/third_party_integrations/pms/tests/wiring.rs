use axum::body::Body;
use axum::extract::{Path, State as Shared};
use axum::routing::{delete, get, post};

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
        .route("/connections", get(connections))
        .route("/connections/{provider}", delete(disconnect))
        .with_state(state);
}

#[derive(Default)]
struct BookStub {
    forgotten: Mutex<Vec<(Uuid, String)>>,
}

#[async_trait]
impl ConnectionBook for BookStub {
    async fn list(&self, _: Uuid) -> Result<Vec<Connection>, Error> {
        Ok(vec![Connection {
            provider: "lodgify".to_owned(),
            connected_at: chrono::DateTime::from_timestamp(1_765_584_000, 0).unwrap(),
            last_imported_at: None,
        }])
    }

    async fn forget(&self, host_id: Uuid, provider: &ProviderName) -> Result<(), Error> {
        self.forgotten
            .lock()
            .unwrap()
            .push((host_id, provider.as_str().to_owned()));
        Ok(())
    }
}

#[tokio::test]
async fn hosts_see_and_forget_their_property_systems() {
    let book = Arc::new(BookStub::default());
    let state = Shared(Arc::new(
        PmsApi::new(Arc::new(ImporterStub(|| Error::ProviderBusy)))
            .with_connection_book(book.clone()),
    ));
    let host = Uuid::new_v4();

    let unsigned = connections(state.clone(), MaybeUser(None)).await;
    assert_eq!(answered(unsigned).await.0, 401);
    let listed = connections(state.clone(), MaybeUser(Some(host))).await;
    assert_eq!(
        answered(listed).await,
        (
            200,
            "{\"connections\":[{\"connected_at\":\"2025-12-13T00:00:00Z\",\"last_imported_at\":null,\"provider\":\"lodgify\"}]}\n"
                .to_owned()
        )
    );

    let unsigned = disconnect(state.clone(), MaybeUser(None), Path("lodgify".to_owned())).await;
    assert_eq!(answered(unsigned).await.0, 401);
    assert!(book.forgotten.lock().unwrap().is_empty());
    let forgotten = disconnect(state, MaybeUser(Some(host)), Path("lodgify".to_owned())).await;
    assert_eq!(answered(forgotten).await.0, 204);
    assert_eq!(
        *book.forgotten.lock().unwrap(),
        vec![(host, "lodgify".to_owned())]
    );
}

#[tokio::test]
async fn without_a_store_hosts_have_no_property_systems() {
    let listed = connections(api(|| Error::ProviderBusy), MaybeUser(Some(Uuid::new_v4()))).await;
    assert_eq!(
        answered(listed).await,
        (200, "{\"connections\":[]}\n".to_owned())
    );
}

#[tokio::test]
async fn forgetting_a_system_keeps_other_hosts_and_systems() {
    let Some(pool) = testing::pool().await else {
        return;
    };
    let host = testing::signed_up_account(&pool).await;
    let other = testing::signed_up_account(&pool).await;
    let store = PostgresConnectionStore::new(pool);
    store.record(host, &ProviderName::LODGIFY).await.unwrap();
    store.record(host, &ProviderName::HOSTAWAY).await.unwrap();
    store.record(other, &ProviderName::LODGIFY).await.unwrap();

    store.imported(host, &ProviderName::LODGIFY).await.unwrap();
    let listed = store.list(host).await.unwrap();
    assert_eq!(listed.len(), 2);
    let lodgify = listed
        .iter()
        .find(|found| found.provider == "lodgify")
        .unwrap();
    assert!(lodgify.last_imported_at.is_some());
    let hostaway = listed
        .iter()
        .find(|found| found.provider == "hostaway")
        .unwrap();
    assert!(hostaway.last_imported_at.is_none());

    store.forget(host, &ProviderName::LODGIFY).await.unwrap();
    store.forget(host, &ProviderName::LODGIFY).await.unwrap();
    let left: Vec<String> = store
        .list(host)
        .await
        .unwrap()
        .into_iter()
        .map(|found| found.provider)
        .collect();
    assert_eq!(left, vec!["hostaway".to_owned()]);
    assert_eq!(store.list(other).await.unwrap().len(), 1);
    assert!(store.connected(host).await.unwrap());
}
