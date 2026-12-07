use std::sync::atomic::{AtomicBool, Ordering};

use tokio::task::JoinSet;

use super::*;
use crate::{db, testing};

#[derive(Default)]
struct FakeStore {
    seen: Mutex<Vec<Account>>,
    failing: AtomicBool,
}

#[async_trait]
impl AccountStore for FakeStore {
    async fn ensure(&self, account: &Account) -> Result<(), Error> {
        if self.failing.load(Ordering::SeqCst) {
            return Err(Error::Other("store down".into()));
        }
        self.seen.lock().unwrap().push(account.clone());
        Ok(())
    }
}

fn identity(current: &str, original: &str) -> Identity {
    Identity {
        clerk_user_id: current.into(),
        original_clerk_user_id: original.into(),
    }
}

#[test]
fn account_ids_match_the_ones_already_stored() {
    assert_eq!(deterministic_id(""), Uuid::nil());
    assert_eq!(
        deterministic_id("user_2abc").to_string(),
        "a4ac9ef9-5870-5022-9998-81eab02395aa"
    );
}

#[tokio::test]
async fn an_account_is_stored_once_and_a_failure_is_retried() {
    let store = Arc::new(FakeStore::default());
    let service = AccountService::new(store.clone());
    store.failing.store(true, Ordering::SeqCst);
    assert!(
        service
            .ensure_account(&identity("user_a", ""))
            .await
            .is_err()
    );
    store.failing.store(false, Ordering::SeqCst);
    let first = service
        .ensure_account(&identity("user_a", ""))
        .await
        .unwrap();
    let second = service
        .ensure_account(&identity("user_a", ""))
        .await
        .unwrap();
    assert_eq!(first, second);
    assert_eq!(store.seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_moved_user_keeps_their_first_account_and_stores_the_new_id() {
    let store = Arc::new(FakeStore::default());
    let service = AccountService::new(store.clone());
    let id = service
        .ensure_account(&identity("user_new", "user_old"))
        .await
        .unwrap();
    assert_eq!(id, deterministic_id("user_old"));
    assert_eq!(store.seen.lock().unwrap()[0].clerk_user_id, "user_new");
    for refused in [identity("", "user_old"), identity("", "")] {
        assert!(matches!(
            service.ensure_account(&refused).await,
            Err(Error::InvalidClerkUserId)
        ));
    }
}

#[tokio::test]
async fn a_new_users_parallel_first_requests_all_get_the_same_account() {
    let Some(pool) = testing::pool().await else {
        return;
    };
    let service = Arc::new(AccountService::new(Arc::new(PostgresAccountStore::new(
        pool,
    ))));
    for _ in 0..25 {
        let clerk_user_id = format!("clerk-{}", Uuid::new_v4());
        let mut requests = JoinSet::new();
        for _ in 0..16 {
            let service = service.clone();
            let identity = identity(&clerk_user_id, "");
            requests.spawn(async move { service.ensure_account(&identity).await });
        }
        for outcome in requests.join_all().await {
            assert_eq!(
                outcome.expect("a parallel first request"),
                deterministic_id(&clerk_user_id)
            );
        }
    }
}

#[tokio::test]
async fn a_provisioned_account_is_stored_once_and_only_it_can_see_the_row() {
    let Some(pool) = testing::pool().await else {
        return;
    };
    let store = PostgresAccountStore::new(pool.clone());
    let clerk_user_id = format!("clerk-{}", Uuid::new_v4());
    let account = Account {
        id: deterministic_id(&clerk_user_id),
        clerk_user_id: clerk_user_id.clone(),
    };
    store.ensure(&account).await.unwrap();
    store.ensure(&account).await.expect("a second ensure");
    assert_eq!(
        store.clerk_user_id(account.id).await.unwrap(),
        clerk_user_id
    );

    let mut tx = db::user_tx(&pool, Uuid::new_v4()).await.unwrap();
    let visible: i64 = sqlx::query_scalar("SELECT count(*) FROM app.accounts WHERE id = $1")
        .bind(account.id)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(visible, 0, "another account saw the provisioned row");
}

#[tokio::test]
async fn parallel_first_requests_succeed_and_another_accounts_sign_up_is_refused() {
    let Some(pool) = testing::pool().await else {
        return;
    };
    let store = PostgresAccountStore::new(pool);
    let account = Account {
        id: Uuid::new_v4(),
        clerk_user_id: format!("user_test_{}", Uuid::new_v4()),
    };
    let (first, second) = tokio::join!(store.ensure(&account), store.ensure(&account));
    first.unwrap();
    second.unwrap();
    assert_eq!(
        store.clerk_user_id(account.id).await.unwrap(),
        account.clerk_user_id
    );
    let intruder = Account {
        id: Uuid::new_v4(),
        clerk_user_id: account.clerk_user_id.clone(),
    };
    assert!(matches!(
        store.ensure(&intruder).await,
        Err(Error::SignUpTaken)
    ));
}
