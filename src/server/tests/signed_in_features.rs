use super::*;
use crate::server::limits::{USER_REPORT, WISHLIST_IMPORT};
use crate::server::routes;
use crate::{reports, wishlists};

#[derive(Default)]
struct ReportDesk(Calls);

#[async_trait]
impl reports::Filer for ReportDesk {
    async fn file(
        &self,
        _: Uuid,
        _: reports::Submission,
    ) -> Result<reports::Receipt, reports::Error> {
        self.0.record("file");
        Ok(reports::Receipt::default())
    }
}

#[async_trait]
impl reports::Desk for ReportDesk {
    async fn list(&self, _: Uuid, _: bool) -> Result<Vec<reports::Report>, reports::Error> {
        self.0.record("list");
        Ok(Vec::new())
    }

    async fn resolve(&self, _: Uuid, _: Uuid, _: reports::Decision) -> Result<(), reports::Error> {
        self.0.record("resolve");
        Ok(())
    }
}

async fn send(
    router: &Router,
    method: &str,
    path: &str,
    body: &str,
    signed_in: bool,
) -> StatusCode {
    let mut headers = vec![("x-forwarded-proto", "https")];
    if signed_in {
        headers.push(("authorization", "Bearer test"));
    }
    answer(router, request(method, path, &headers, body))
        .await
        .status
}

#[tokio::test]
async fn report_routes_need_a_sign_in_and_limit_how_often_one_account_files() {
    let desk = Arc::new(ReportDesk::default());
    let mut deps = bare();
    deps.reports = Some(Arc::new(reports::ReportApi::new(
        desk.clone(),
        desk.clone(),
    )));
    deps.authenticate = Some(sign_in_as(Uuid::new_v4()));
    let router = routes(&deps);

    assert_eq!(
        send(&router, "POST", "/api/v1/reports", "{}", false).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        send(&router, "GET", "/api/v1/admin/user-reports", "", true).await,
        StatusCode::OK
    );
    let decision = format!("/api/v1/admin/user-reports/{}/decision", Uuid::new_v4());
    assert_eq!(
        send(
            &router,
            "POST",
            &decision,
            r#"{"outcome":"dismissed"}"#,
            true
        )
        .await,
        StatusCode::NO_CONTENT
    );
    for attempt in 1..=USER_REPORT.requests {
        assert_eq!(
            send(&router, "POST", "/api/v1/reports", "{}", true).await,
            StatusCode::CREATED,
            "report {attempt}"
        );
    }
    assert_eq!(
        send(&router, "POST", "/api/v1/reports", "{}", true).await,
        StatusCode::TOO_MANY_REQUESTS
    );
}

#[derive(Default)]
struct Shelves(Calls);

#[async_trait]
impl wishlists::Shelf for Shelves {
    async fn list(&self, _: Uuid) -> Result<Vec<wishlists::Wishlist>, wishlists::Error> {
        self.0.record("list");
        Ok(Vec::new())
    }

    async fn save(
        &self,
        _: Uuid,
        _: Uuid,
        _: wishlists::Draft,
    ) -> Result<(wishlists::Wishlist, bool), wishlists::Error> {
        self.0.record("save");
        Ok((wishlists::Wishlist::default(), false))
    }

    async fn rename(
        &self,
        _: Uuid,
        _: Uuid,
        _: &str,
    ) -> Result<wishlists::Wishlist, wishlists::Error> {
        self.0.record("rename");
        Ok(wishlists::Wishlist::default())
    }

    async fn delete(&self, _: Uuid, _: Uuid) -> Result<(), wishlists::Error> {
        self.0.record("delete");
        Ok(())
    }

    async fn add_stay(
        &self,
        _: Uuid,
        _: Uuid,
        _: wishlists::SavedStay,
    ) -> Result<wishlists::Wishlist, wishlists::Error> {
        self.0.record("add");
        Ok(wishlists::Wishlist::default())
    }

    async fn remove_stay(&self, _: Uuid, _: Uuid, _: Uuid) -> Result<(), wishlists::Error> {
        self.0.record("remove");
        Ok(())
    }

    async fn remove_everywhere(&self, _: Uuid, _: Uuid) -> Result<(), wishlists::Error> {
        self.0.record("everywhere");
        Ok(())
    }

    async fn import(
        &self,
        _: Uuid,
        _: Vec<wishlists::Upload>,
    ) -> Result<Vec<wishlists::Wishlist>, wishlists::Error> {
        self.0.record("import");
        Ok(Vec::new())
    }
}

#[tokio::test]
async fn wishlist_routes_need_a_sign_in_and_limit_imports() {
    let shelves = Arc::new(Shelves::default());
    let mut deps = bare();
    deps.wishlists = Some(shelves.clone());
    deps.authenticate = Some(sign_in_as(Uuid::new_v4()));
    let router = routes(&deps);
    let list = format!("/api/v1/wishlists/{}", Uuid::new_v4());
    let stay = format!("/listings/{}", Uuid::new_v4());

    assert_eq!(
        send(&router, "GET", "/api/v1/wishlists", "", false).await,
        StatusCode::UNAUTHORIZED
    );
    for (method, path, body) in [
        ("GET", "/api/v1/wishlists".to_owned(), ""),
        ("PUT", list.clone(), r#"{"name":"Lake"}"#),
        ("PATCH", list.clone(), r#"{"name":"Lake"}"#),
        ("DELETE", list.clone(), ""),
        ("PUT", format!("{list}{stay}"), ""),
        ("DELETE", format!("{list}{stay}"), ""),
        ("DELETE", format!("/api/v1/wishlists{stay}"), ""),
    ] {
        let answered = send(&router, method, &path, body, true).await;
        assert!(
            answered.as_u16() < 300,
            "{method} {path} answered {answered}"
        );
    }
    assert_eq!(
        shelves.0.seen(),
        [
            "list",
            "save",
            "rename",
            "delete",
            "add",
            "remove",
            "everywhere"
        ]
    );
    let import = "/api/v1/wishlists/import";
    for attempt in 1..=WISHLIST_IMPORT.requests {
        assert_eq!(
            send(&router, "POST", import, r#"{"wishlists":[]}"#, true).await,
            StatusCode::OK,
            "import {attempt}"
        );
    }
    assert_eq!(
        send(&router, "POST", import, r#"{"wishlists":[]}"#, true).await,
        StatusCode::TOO_MANY_REQUESTS
    );
}
