use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::http::Request;
use axum::routing::post;
use tower::ServiceExt;

use super::*;
use crate::testing;

#[derive(Default)]
struct StubStore {
    added: Mutex<Vec<Signup>>,
    fails: bool,
}

#[async_trait]
impl Store for StubStore {
    async fn add(&self, signup: &Signup) -> Result<(), Error> {
        self.added.lock().unwrap().push(signup.clone());
        if self.fails {
            return Err(Error::Database(sqlx::Error::Protocol(
                "secret detail".into(),
            )));
        }
        Ok(())
    }
}

type Stored<'a> = Option<(&'a str, &'a str)>;
type Case<'a> = (&'a str, &'a str, bool, u16, Stored<'a>);

#[tokio::test]
async fn joining() {
    let oversized = format!(r#"{{"email":"{}@example.com"}}"#, "a".repeat(250));
    let plain = r#"{"email":"ana@example.com"}"#;
    let ana = Some(("ana@example.com", ""));
    let cases: [Case; 14] = [
        (
            "normalizes email and country",
            r#"{"email":"  Ana@Example.COM ","country":"fr"}"#,
            false,
            204,
            Some(("ana@example.com", "FR")),
        ),
        ("country is optional", plain, false, 204, ana),
        (
            "accepts the tor country code",
            r#"{"email":"ana@example.com","country":"T1"}"#,
            false,
            204,
            Some(("ana@example.com", "T1")),
        ),
        ("rejects empty email", r#"{"email":""}"#, false, 400, None),
        (
            "rejects display name form",
            r#"{"email":"Ana <ana@example.com>"}"#,
            false,
            400,
            None,
        ),
        (
            "rejects domain without a dot",
            r#"{"email":"ana@localhost"}"#,
            false,
            400,
            None,
        ),
        ("rejects oversized email", &oversized, false, 400, None),
        (
            "rejects long country",
            r#"{"email":"ana@example.com","country":"FRA"}"#,
            false,
            400,
            None,
        ),
        (
            "rejects a country that only upper cases to two letters",
            r#"{"email":"ana@example.com","country":"ß"}"#,
            false,
            400,
            None,
        ),
        (
            "rejects doubled dots",
            r#"{"email":"ana..b@example.com"}"#,
            false,
            400,
            None,
        ),
        (
            "accepts an address literal",
            r#"{"email":"ana@[192.0.2.1]"}"#,
            false,
            204,
            Some(("ana@[192.0.2.1]", "")),
        ),
        (
            "rejects unknown fields",
            r#"{"email":"ana@example.com","admin":true}"#,
            false,
            400,
            None,
        ),
        (
            "rejects trailing data",
            r#"{"email":"ana@example.com"}{}"#,
            false,
            400,
            None,
        ),
        ("hides store failures", plain, true, 500, ana),
    ];
    for (name, body, fails, status, stored) in cases {
        let store = Arc::new(StubStore {
            fails,
            ..StubStore::default()
        });
        let app = Router::new()
            .route("/api/v1/waitlist", post(join))
            .with_state(Arc::new(WaitlistService::new(store.clone())));
        let request = Request::post("/api/v1/waitlist")
            .body(Body::from(body.to_owned()))
            .unwrap();
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status().as_u16(), status, "{name}");
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert!(
            !String::from_utf8_lossy(&bytes).contains("secret detail"),
            "{name}"
        );
        let added = store.added.lock().unwrap();
        let added: Vec<_> = added
            .iter()
            .map(|signup| (signup.email.as_str(), signup.country.as_str()))
            .collect();
        assert_eq!(added, Vec::from_iter(stored), "{name}");
    }
}

#[tokio::test]
async fn the_database_store_is_write_only_and_ignores_duplicates() {
    let Some(pool) = testing::pool().await else {
        return;
    };
    let store = PostgresWaitlistStore::new(pool.clone());
    let email = format!("{}@example.test", Uuid::new_v4());
    for _ in 0..2 {
        let signup = Signup {
            id: Uuid::new_v4(),
            email: email.clone(),
            country: String::new(),
        };
        store.add(&signup).await.unwrap();
    }
    let read: Result<i64, _> = sqlx::query_scalar("SELECT count(*) FROM app.waitlist_signups")
        .fetch_one(&pool)
        .await;
    assert!(read.is_err(), "the app role could read waitlist rows");
}
