use std::future::Future;
use std::time::Duration;

use sqlx::{PgPool, Postgres, Transaction};

use super::{Config, OpenError};

const BEGIN_ATTEMPTS: u32 = 3;

#[derive(Clone, Copy)]
struct Backoff {
    first: Duration,
    limit: Duration,
}

const STARTUP: Backoff = Backoff {
    first: Duration::from_millis(500),
    limit: Duration::from_secs(8),
};

const BEGIN: Backoff = Backoff {
    first: Duration::from_millis(100),
    limit: Duration::from_millis(400),
};

impl Backoff {
    fn delay(self, attempt: u32) -> Duration {
        self.first
            .saturating_mul(2u32.saturating_pow(attempt))
            .min(self.limit)
    }
}

pub async fn open_with_retry(config: &Config, budget: Duration) -> Result<PgPool, OpenError> {
    retry_open(STARTUP, budget, || super::open(config)).await
}

async fn retry_open<T, F>(
    schedule: Backoff,
    budget: Duration,
    mut open: impl FnMut() -> F,
) -> Result<T, OpenError>
where
    F: Future<Output = Result<T, OpenError>>,
{
    let deadline = tokio::time::Instant::now() + budget;
    let mut attempt = 0;
    loop {
        match open().await {
            Ok(opened) => {
                if attempt > 0 {
                    tracing::info!(attempts = attempt + 1, "Database connected");
                }
                return Ok(opened);
            }
            Err(error @ (OpenError::UnexpectedRole { .. } | OpenError::InvalidUrl(_))) => {
                return Err(error);
            }
            Err(error) => {
                let wait = schedule.delay(attempt);
                tracing::warn!(attempt = attempt + 1, retry_in = ?wait, %error, "Database not reachable yet, retrying");
                if tokio::time::Instant::now() + wait >= deadline {
                    return Err(OpenError::Unreachable {
                        attempts: attempt + 1,
                        last: Box::new(error),
                    });
                }
                tokio::time::sleep(wait).await;
                attempt += 1;
            }
        }
    }
}

pub(super) async fn begin(pool: &PgPool) -> Result<Transaction<'static, Postgres>, sqlx::Error> {
    retry_begin(|| pool.begin()).await
}

async fn retry_begin<T, F>(mut begin: impl FnMut() -> F) -> Result<T, sqlx::Error>
where
    F: Future<Output = Result<T, sqlx::Error>>,
{
    let mut attempt = 0;
    loop {
        match begin().await {
            Ok(tx) => return Ok(tx),
            Err(sqlx::Error::Io(_)) if attempt + 1 < BEGIN_ATTEMPTS => {
                tokio::time::sleep(BEGIN.delay(attempt)).await;
                attempt += 1;
            }
            Err(error) => return Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing;

    const QUICK: Backoff = Backoff {
        first: Duration::from_millis(1),
        limit: Duration::from_millis(2),
    };

    const PATIENT: Duration = Duration::from_secs(30);

    fn refused() -> sqlx::Error {
        sqlx::Error::Io(std::io::ErrorKind::ConnectionRefused.into())
    }

    async fn begin_after(
        failures: u32,
        failure: impl Fn() -> sqlx::Error,
    ) -> (Result<(), sqlx::Error>, u32) {
        let mut calls = 0;
        let result = retry_begin(|| {
            calls += 1;
            let outcome = if calls <= failures {
                Err(failure())
            } else {
                Ok(())
            };
            std::future::ready(outcome)
        })
        .await;
        (result, calls)
    }

    async fn open_after(
        budget: Duration,
        failures: u32,
        failure: impl Fn() -> OpenError,
    ) -> (Result<(), OpenError>, u32) {
        let mut calls = 0;
        let result = retry_open(QUICK, budget, || {
            calls += 1;
            let outcome = if calls <= failures {
                Err(failure())
            } else {
                Ok(())
            };
            std::future::ready(outcome)
        })
        .await;
        (result, calls)
    }

    #[test]
    fn the_wait_doubles_up_to_its_limit() {
        let schedule = Backoff {
            first: Duration::from_millis(100),
            limit: Duration::from_millis(500),
        };
        for (attempt, expected) in [100, 200, 400, 500, 500].into_iter().enumerate() {
            let attempt = u32::try_from(attempt).unwrap();
            assert_eq!(schedule.delay(attempt), Duration::from_millis(expected));
        }
        assert_eq!(STARTUP.delay(40), Duration::from_secs(8));
        assert_eq!(BEGIN.delay(5), Duration::from_millis(400));
    }

    #[tokio::test]
    async fn opening_keeps_trying_until_the_database_answers() {
        let (result, calls) = open_after(PATIENT, 2, || OpenError::Connect(refused())).await;
        assert!(result.is_ok());
        assert_eq!(calls, 3);
    }

    #[tokio::test]
    async fn opening_stops_on_the_wrong_role() {
        let (result, calls) = open_after(PATIENT, 9, || OpenError::UnexpectedRole {
            got: "postgres".to_owned(),
            expected: "betterguests_app".to_owned(),
        })
        .await;
        assert!(matches!(result, Err(OpenError::UnexpectedRole { .. })));
        assert_eq!(calls, 1);
    }

    #[tokio::test]
    async fn opening_stops_on_an_invalid_url() {
        let (result, calls) = open_after(PATIENT, 9, || {
            OpenError::InvalidUrl(sqlx::Error::Configuration("bad".into()))
        })
        .await;
        assert!(matches!(result, Err(OpenError::InvalidUrl(_))));
        assert_eq!(calls, 1);
    }

    #[tokio::test]
    async fn opening_gives_up_with_the_last_error_when_the_startup_window_ends() {
        let (result, calls) = open_after(Duration::from_millis(20), u32::MAX, || {
            OpenError::Connect(refused())
        })
        .await;
        let Err(OpenError::Unreachable { attempts, last }) = result else {
            panic!("expected to give up, got {result:?}");
        };
        assert_eq!(attempts, calls);
        assert!(matches!(*last, OpenError::Connect(sqlx::Error::Io(_))));
    }

    #[tokio::test]
    async fn beginning_retries_when_the_connection_cannot_be_opened() {
        let (result, calls) = begin_after(1, refused).await;
        assert!(result.is_ok());
        assert_eq!(calls, 2);
    }

    #[tokio::test]
    async fn beginning_gives_up_after_three_connection_failures() {
        let (result, calls) = begin_after(4, refused).await;
        assert!(matches!(result, Err(sqlx::Error::Io(_))));
        assert_eq!(calls, BEGIN_ATTEMPTS);
    }

    #[tokio::test]
    async fn beginning_does_not_retry_server_errors() {
        let Some(pool) = testing::pool().await else {
            return;
        };
        let mut calls = 0;
        let result = retry_begin(|| {
            calls += 1;
            sqlx::query("SELECT 1 / 0").execute(&pool)
        })
        .await;
        assert!(matches!(result, Err(sqlx::Error::Database(_))));
        assert_eq!(calls, 1);
    }
}
