use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::time::Duration;

use futures_util::FutureExt;

use super::panics;

pub const JOB_RESTART_FIRST: Duration = Duration::from_secs(1);
const JOB_RESTART_LIMIT: Duration = Duration::from_secs(60);

async fn completed(name: &'static str, job: impl Future<Output = ()>) -> bool {
    let Err(panic) = AssertUnwindSafe(job).catch_unwind().await else {
        return true;
    };
    tracing::error!(
        job = name,
        panic = panics::reason(panic.as_ref()),
        stack = panics::last_stack(),
        "Background job panicked"
    );
    false
}

pub async fn supervise<F, Run>(name: &'static str, mut job: F)
where
    F: FnMut() -> Run,
    Run: Future<Output = ()>,
{
    let mut wait = JOB_RESTART_FIRST;
    while !completed(name, job()).await {
        tracing::error!(
            job = name,
            restart_in = u64::try_from(wait.as_nanos()).unwrap_or(u64::MAX),
            "Background job crashed, restarting"
        );
        tokio::time::sleep(wait).await;
        wait = (wait * 2).min(JOB_RESTART_LIMIT);
    }
}
