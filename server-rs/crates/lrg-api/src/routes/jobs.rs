//! `GET /v1/jobs/{job_id}` — polling for any async job.
//!
//! The registry in `lrg_common::jobs` was always generic, but the only way to
//! read it used to be `/keywords/cluster/status/{job_id}`, a
//! keyword-clustering-shaped path whose handler contained nothing specific to
//! keyword clustering. The next long-running operation would have had to grow
//! its own near-identical poll route, and clients would have needed to know
//! which one to call for which job.
//!
//! So enqueueing stays with the domain that knows what work to start (e.g.
//! `POST /v1/keywords/clusters/jobs`), and every one of those returns a
//! `job_id` plus the `poll_url` to read it back here.

use std::future::Future;
use std::sync::Arc;

use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use lrg_common::jobs::JobRegistry;
use serde_json::{json, Value};

use crate::state::AppState;

/// The path a job is polled at. Handlers that create jobs hand this to the
/// client so the poll location is never guessed from the enqueue path.
pub fn poll_url(job_id: &str) -> String {
    format!("/v1/jobs/{job_id}")
}

/// Runs `work` in the background as the job `job_id` and records how it ended:
/// its value as the result, or a job error when it panicked.
///
/// `tokio::spawn` alone keeps a panic to itself. The job would then read
/// "running" for good (polling keeps it from expiring), and the client would
/// wait for its own timeout instead of hearing that the work failed.
pub(crate) fn spawn_job(
    jobs: Arc<JobRegistry>,
    job_id: String,
    work: impl Future<Output = Value> + Send + 'static,
) {
    let work = tokio::spawn(work);
    tokio::spawn(async move {
        match work.await {
            Ok(result) => jobs.complete_job(&job_id, result),
            Err(e) => {
                log::error!("job {job_id} ended without a result: {e}");
                jobs.fail_job(
                    &job_id,
                    "The backend hit an internal error. Try again; if it happens again, \
                     the backend log says what went wrong."
                        .to_string(),
                );
            }
        }
    });
}

pub fn router() -> Router<Arc<AppState>> {
    Router::new().route("/jobs/{job_id}", get(job_status))
}

/// A finished job is returned once and then dropped, so a 404 here means
/// either "never existed", "already collected" or "expired after 600s idle" —
/// which is why the message says so rather than claiming the job is unknown.
async fn job_status(State(state): State<Arc<AppState>>, Path(job_id): Path<String>) -> Response {
    match state.jobs.get_job(&job_id) {
        Some(snapshot) => Json(snapshot.to_json()).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({
                "error": "job not found — it may have already been collected or expired",
                "status": null,
                "result": null,
            })),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lrg_common::jobs::{JobSnapshot, JobStatus};

    async fn finished(jobs: &JobRegistry, job_id: &str) -> JobSnapshot {
        for _ in 0..500 {
            let snapshot = jobs.get_job(job_id).expect("the job is known");
            if snapshot.status != JobStatus::Running {
                return snapshot;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("the job still reads as running");
    }

    #[tokio::test]
    async fn a_job_that_panics_is_reported_as_failed() {
        let jobs = Arc::new(JobRegistry::new());
        let id = jobs.create_job();
        spawn_job(jobs.clone(), id.clone(), async { panic!("boom") });
        let snapshot = finished(&jobs, &id).await;
        assert_eq!(snapshot.status, JobStatus::Error);
        assert!(snapshot.error.is_some_and(|e| !e.is_empty()));
        assert_eq!(snapshot.result, None);
    }

    #[tokio::test]
    async fn a_job_that_finishes_hands_back_its_result() {
        let jobs = Arc::new(JobRegistry::new());
        let id = jobs.create_job();
        spawn_job(jobs.clone(), id.clone(), async { json!({"ok": true}) });
        let snapshot = finished(&jobs, &id).await;
        assert_eq!(snapshot.status, JobStatus::Done);
        assert_eq!(snapshot.result, Some(json!({"ok": true})));
    }
}
