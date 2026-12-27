use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use serde::Serialize;
use sqlx::SqlitePool;
use tauri::{AppHandle, Emitter};
use tracing::error;

/// A future returned by a [`ProgressCallback`] that, when awaited, persists
/// the progress update to `job_status`.
pub type ProgressFuture = Pin<Box<dyn Future<Output = ()> + Send + 'static>>;

/// Progress callback invoked by tasks to report 0..=100 percent completion.
///
/// The callback is **async**: the task must `.await` the returned future to
/// persist the update. This serializes progress writes with task execution
/// (mirroring the Python sync `update_progress` behavior) and eliminates
/// races with the terminal status update in `run_job`.
///
/// Held inside an `Arc` so it's cheap to clone per task invocation.
pub type ProgressCallback = Arc<dyn Fn(i32, Option<String>) -> ProgressFuture + Send + Sync>;

/// Event payload emitted alongside each row update when an `AppHandle` is
/// attached. The UI subscribes to `job_progress` / `job_queued` /
/// `job_finished` / `job_failed` and reacts instead of polling.
#[derive(Debug, Clone, Serialize)]
pub struct JobProgressEvent {
    pub job_id: String,
    pub percentage: i32,
    pub message: Option<String>,
    pub file_name: Option<String>,
    pub status: String,
}

impl JobProgressEvent {
    pub fn new(
        job_id: impl Into<String>,
        percentage: i32,
        status: impl Into<String>,
        file_name: Option<String>,
        message: Option<String>,
    ) -> Self {
        Self {
            job_id: job_id.into(),
            percentage: percentage.clamp(0, 100),
            message,
            file_name,
            status: status.into(),
        }
    }
}

/// Message stored on a cancelled row and shown in the UI.
pub const CANCELLED_MESSAGE: &str = "Cancelled by user";

/// Emit a job lifecycle event if an app handle is available.
pub fn emit_job_event(app: &AppHandle, event_name: &str, event: &JobProgressEvent) {
    if let Err(e) = app.emit(event_name, event) {
        error!("emit {event_name} failed for job {}: {e:#}", event.job_id);
    }
}

/// Emit a standardized `job_cancelled` event.
pub fn emit_job_cancelled(app: &AppHandle, job_id: &str, file_name: Option<String>) {
    emit_job_event(
        app,
        "job_cancelled",
        &JobProgressEvent::new(
            job_id,
            100,
            "CANCELLED",
            file_name,
            Some(CANCELLED_MESSAGE.to_string()),
        ),
    );
}

/// Emit a standardized `job_finished` event.
pub fn emit_job_finished(
    app: &AppHandle,
    job_id: &str,
    file_name: Option<String>,
    message: Option<String>,
) {
    emit_job_event(
        app,
        "job_finished",
        &JobProgressEvent::new(job_id, 100, "FINISHED", file_name, message),
    );
}

/// A no-op progress callback for tests / tasks that don't report progress.
pub fn noop_progress() -> ProgressCallback {
    Arc::new(|_pct, _msg| Box::pin(async {}))
}

/// Build a progress callback bound to a specific `job_id` that updates the
/// `job_status` row on every invocation. No UI event emission — used by tests
/// and any task that runs without a Tauri `AppHandle`.
pub fn progress_for_job(pool: SqlitePool, job_id: String) -> ProgressCallback {
    Arc::new(move |pct, msg| {
        let pool = pool.clone();
        let job_id = job_id.clone();
        Box::pin(async move {
            if let Err(e) = update_job_progress(&pool, &job_id, pct, msg.as_deref()).await {
                error!("progress update failed for job {job_id}: {e:#}");
            }
        })
    })
}

/// How often progress is written to SQLite. The UI event fires on every
/// update; only the persisted row is throttled, so a fast pipeline cannot
/// saturate the database with writes.
const PROGRESS_PERSIST_INTERVAL: Duration = Duration::from_millis(500);

/// Rate-limits database writes for progress updates.
struct PersistGate {
    last: Mutex<Instant>,
    interval: Duration,
}

impl PersistGate {
    fn new(interval: Duration) -> Self {
        Self {
            last: Mutex::new(Instant::now()),
            interval,
        }
    }

    /// True when enough time has passed since the last allowed write.
    fn allow(&self) -> bool {
        let mut last = self
            .last
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if last.elapsed() < self.interval {
            return false;
        }
        *last = Instant::now();
        true
    }
}

/// Build a progress callback bound to a specific `job_id` that also pushes
/// a `job_progress` Tauri event via the supplied `AppHandle`.
///
/// Every call emits an event so the UI always shows movement, but the
/// `job_status` row is written at most once per [`PROGRESS_PERSIST_INTERVAL`].
/// The row is a recovery/`get_active_jobs` record, not the live display.
pub fn progress_for_job_with_app(
    pool: SqlitePool,
    job_id: String,
    app: AppHandle,
    file_name: Option<String>,
) -> ProgressCallback {
    let gate = Arc::new(PersistGate::new(PROGRESS_PERSIST_INTERVAL));
    Arc::new(move |pct, msg| {
        let pool = pool.clone();
        let job_id = job_id.clone();
        let app = app.clone();
        let file_name = file_name.clone();
        let gate = gate.clone();
        Box::pin(async move {
            if gate.allow() {
                if let Err(e) = update_job_progress(&pool, &job_id, pct, msg.as_deref()).await {
                    error!("progress update failed for job {job_id}: {e:#}");
                }
            }
            let event = JobProgressEvent::new(job_id.clone(), pct, "RUNNING", file_name, msg);
            emit_job_event(&app, "job_progress", &event);
        })
    })
}

/// Update `job_status.progress_percentage` (clamped to 0..=100) and
/// `updated_at`. Mirrors the Python `update_progress`, which only updates
/// the percentage (not the result/message columns).
pub async fn update_job_progress(
    pool: &SqlitePool,
    job_id: &str,
    pct: i32,
    _msg: Option<&str>,
) -> Result<()> {
    let clamped = pct.clamp(0, 100);
    let now = now_iso();
    sqlx::query(
        "UPDATE job_status SET progress_percentage = ?, updated_at = ? WHERE job_id = ? AND status = 'RUNNING'",
    )
    .bind(clamped)
    .bind(&now)
    .bind(job_id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Set the terminal status of a job. `result` is stored when status is
/// `FINISHED`; `error` is stored when status is `FAILED`. Only updates rows
/// that are still `RUNNING`, so concurrent cancellation or stale-job reclaim
/// cannot be overwritten by a later terminal transition.
pub async fn set_job_status(
    pool: &SqlitePool,
    job_id: &str,
    status: &str,
    result: Option<&str>,
    error: Option<&str>,
) -> Result<bool> {
    let now = now_iso();
    let res = sqlx::query(
        "UPDATE job_status SET status = ?, updated_at = ?, result = ?, error_message = ? \
         WHERE job_id = ? AND status = 'RUNNING'",
    )
    .bind(status)
    .bind(&now)
    .bind(result)
    .bind(error)
    .bind(job_id)
    .execute(pool)
    .await?;
    Ok(res.rows_affected() > 0)
}

/// Atomically mark a `RUNNING` job `FINISHED` at 100% while storing its result.
/// Returns whether the row transitioned (false if it was already terminal).
pub async fn finish_job_running(
    pool: &SqlitePool,
    job_id: &str,
    result: Option<&str>,
) -> Result<bool> {
    let now = now_iso();
    let res = sqlx::query(
        "UPDATE job_status SET status = 'FINISHED', progress_percentage = 100, updated_at = ?, \
         result = ?, error_message = NULL WHERE job_id = ? AND status = 'RUNNING'",
    )
    .bind(&now)
    .bind(result)
    .bind(job_id)
    .execute(pool)
    .await?;
    Ok(res.rows_affected() > 0)
}

/// ISO 8601 UTC timestamp. SQLite stores datetimes as text in this format
/// (matches the migration's `DATETIME` columns).
pub fn now_iso() -> String {
    use chrono::Utc;
    Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persist_gate_rate_limits_writes() {
        let gate = PersistGate::new(Duration::from_millis(50));
        // The first call right after construction is skipped, so a burst of
        // progress events produces at most one write per interval.
        assert!(!gate.allow());
        std::thread::sleep(Duration::from_millis(60));
        assert!(gate.allow());
        assert!(!gate.allow());
    }

    #[test]
    fn job_progress_event_clamps_percentage() {
        let e = JobProgressEvent::new("j1", 150, "RUNNING", Some("a.pdf".into()), None);
        assert_eq!(e.percentage, 100);
        assert_eq!(e.file_name.as_deref(), Some("a.pdf"));
        assert_eq!(e.status, "RUNNING");

        let e2 = JobProgressEvent::new("j2", -5, "PENDING", None, Some("queued".into()));
        assert_eq!(e2.percentage, 0);
        assert_eq!(e2.message.as_deref(), Some("queued"));
    }

    #[tokio::test]
    async fn noop_progress_does_not_panic() {
        let p = noop_progress();
        p(50, Some("hello".to_string())).await;
        p(100, None).await;
    }

    #[tokio::test]
    async fn update_job_progress_clamps_to_range() -> Result<()> {
        use sqlx::Row;
        let dir = tempfile::tempdir()?;
        let pool = open_in_memory_pool(&dir).await?;

        sqlx::query(
            "INSERT INTO job_status (job_id, status, progress_percentage) VALUES (?, 'RUNNING', 0)",
        )
        .bind("job-1")
        .execute(&pool)
        .await?;

        update_job_progress(&pool, "job-1", 150, Some("past 100")).await?;
        let row = sqlx::query("SELECT progress_percentage FROM job_status WHERE job_id = ?")
            .bind("job-1")
            .fetch_one(&pool)
            .await?;
        assert_eq!(row.get::<i64, _>(0), 100);

        update_job_progress(&pool, "job-1", -10, None).await?;
        let row = sqlx::query("SELECT progress_percentage FROM job_status WHERE job_id = ?")
            .bind("job-1")
            .fetch_one(&pool)
            .await?;
        assert_eq!(row.get::<i64, _>(0), 0);

        Ok(())
    }

    #[tokio::test]
    async fn set_job_status_records_terminal_state() -> Result<()> {
        use sqlx::Row;
        let dir = tempfile::tempdir()?;
        let pool = open_in_memory_pool(&dir).await?;

        sqlx::query(
            "INSERT INTO job_status (job_id, status, progress_percentage, result) VALUES (?, 'RUNNING', 50, 'in-progress')",
        )
        .bind("job-2")
        .execute(&pool)
        .await?;

        assert!(set_job_status(&pool, "job-2", "FINISHED", Some("done"), None).await?);
        let row =
            sqlx::query("SELECT status, result, error_message FROM job_status WHERE job_id = ?")
                .bind("job-2")
                .fetch_one(&pool)
                .await?;
        assert_eq!(row.get::<String, _>(0), "FINISHED");
        assert_eq!(row.get::<String, _>(1), "done");
        assert!(row.get::<Option<String>, _>(2).is_none());

        // Terminal rows cannot be overwritten by another terminal transition.
        assert!(!set_job_status(&pool, "job-2", "FAILED", None, Some("boom")).await?);
        let row =
            sqlx::query("SELECT status, result, error_message FROM job_status WHERE job_id = ?")
                .bind("job-2")
                .fetch_one(&pool)
                .await?;
        assert_eq!(row.get::<String, _>(0), "FINISHED");
        assert_eq!(row.get::<String, _>(1), "done");
        assert!(row.get::<Option<String>, _>(2).is_none());
        Ok(())
    }

    #[tokio::test]
    async fn finish_job_running_sets_progress_and_finishes_once() -> Result<()> {
        use sqlx::Row;
        let dir = tempfile::tempdir()?;
        let pool = open_in_memory_pool(&dir).await?;
        sqlx::query(
            "INSERT INTO job_status (job_id, status, progress_percentage) VALUES (?, 'RUNNING', 40)",
        )
        .bind("job-3")
        .execute(&pool)
        .await?;
        assert!(finish_job_running(&pool, "job-3", Some("ok")).await?);
        let row =
            sqlx::query("SELECT status, progress_percentage, result FROM job_status WHERE job_id = ?")
                .bind("job-3")
                .fetch_one(&pool)
                .await?;
        assert_eq!(row.get::<String, _>(0), "FINISHED");
        assert_eq!(row.get::<i64, _>(1), 100);
        assert_eq!(row.get::<Option<String>, _>(2).as_deref(), Some("ok"));
        assert!(!finish_job_running(&pool, "job-3", Some("again")).await?);
        Ok(())
    }

    async fn open_in_memory_pool(dir: &tempfile::TempDir) -> Result<SqlitePool> {
        let path = dir.path().join("app.db");
        let options = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true)
            .foreign_keys(true);
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .connect_with(options)
            .await?;
        sqlx::migrate!("./migrations").run(&pool).await?;
        Ok(pool)
    }
}
