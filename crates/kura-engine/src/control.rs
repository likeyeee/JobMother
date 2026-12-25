//! Cooperative pause/stop/deadline controller for async task execution.

use chrono::Utc;
use kura_types::KuraError;
use rand::Rng;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

/// External guard callback (used by `DeliveryScheduler` to pause/stop active batches).
pub type ControlGuard = Arc<dyn Fn() -> Option<String> + Send + Sync>;

/// Narrow persistence hook used by `Controller` so it stays easy to unit-test.
pub trait ControlBackend: Send + Sync {
    fn control_signal(&self, run_id: &str) -> Result<String, KuraError>;
    fn run_note(&self, run_id: &str) -> Result<String, KuraError>;
    fn set_run_status(&self, run_id: &str, status: &str) -> Result<(), KuraError>;
}

/// RAII guard that resets `finishing_delivery` on drop so panics or early returns
/// never leave the controller stuck in the post-deadline bypass state.
pub struct DeliveryFinishGuard<'a> {
    controller: &'a Controller,
}

impl Drop for DeliveryFinishGuard<'_> {
    fn drop(&mut self) {
        self.controller.set_finishing_delivery(false);
    }
}

/// Cooperative controller mirroring legacy `control.py` with `CancellationToken` support.
#[derive(Clone)]
pub struct Controller {
    backend: Arc<dyn ControlBackend>,
    run_id: String,
    deadline: Option<f64>,
    guard: Option<ControlGuard>,
    cancel: CancellationToken,
    stopped: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    finishing_delivery: Arc<AtomicBool>,
    last_heartbeat: Arc<Mutex<Option<Instant>>>,
}

impl Controller {
    pub fn new(
        backend: Arc<dyn ControlBackend>,
        run_id: impl Into<String>,
        deadline: Option<f64>,
        guard: Option<ControlGuard>,
        cancel: CancellationToken,
    ) -> Self {
        Self {
            backend,
            run_id: run_id.into(),
            deadline,
            guard,
            cancel,
            stopped: Arc::new(AtomicBool::new(false)),
            paused: Arc::new(AtomicBool::new(false)),
            finishing_delivery: Arc::new(AtomicBool::new(false)),
            last_heartbeat: Arc::new(Mutex::new(None)),
        }
    }

    pub fn run_id(&self) -> &str {
        &self.run_id
    }

    pub fn cancel_token(&self) -> &CancellationToken {
        &self.cancel
    }

    pub fn request_stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        self.cancel.cancel();
    }

    pub fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst) || self.cancel.is_cancelled()
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
    }

    pub fn is_finishing_delivery(&self) -> bool {
        self.finishing_delivery.load(Ordering::SeqCst)
    }

    pub fn set_finishing_delivery(&self, finishing: bool) {
        self.finishing_delivery.store(finishing, Ordering::SeqCst);
    }

    /// Wait until unpaused, checking stop flags, external schedule guards, and deadline.
    pub async fn checkpoint(&self) -> Result<(), KuraError> {
        loop {
            let mut desired = self
                .backend
                .control_signal(&self.run_id)
                .unwrap_or_else(|_| "run".into());
            if let Some(guard) = &self.guard {
                if let Some(external) = guard() {
                    if external == "stop" || (external == "pause" && desired != "stop") {
                        desired = external;
                    }
                }
            }
            if self.is_stopped() || desired == "stop" {
                let reason = if self.stopped.load(Ordering::SeqCst) {
                    "收到系统停止信号".into()
                } else {
                    self.backend
                        .run_note(&self.run_id)
                        .unwrap_or_default()
                };
                return Err(KuraError::StopRequested(reason));
            }
            if let Some(deadline) = self.deadline {
                if !self.is_finishing_delivery() {
                    let now_secs = Utc::now().timestamp_millis() as f64 / 1000.0;
                    if now_secs >= deadline {
                        return Err(KuraError::WindowEnded(
                            "时间段已结束，停止发起新投递；本批不补投".into(),
                        ));
                    }
                }
            }
            if desired != "pause" {
                if self.paused.swap(false, Ordering::SeqCst) {
                    let _ = self.backend.set_run_status(&self.run_id, "running");
                }
                let needs_heartbeat = {
                    let mut hb = self.last_heartbeat.lock().unwrap();
                    match *hb {
                        None => {
                            *hb = Some(Instant::now());
                            true
                        }
                        Some(last) if last.elapsed() > Duration::from_secs(2) => {
                            *hb = Some(Instant::now());
                            true
                        }
                        Some(_) => false,
                    }
                };
                if needs_heartbeat {
                    let _ = self.backend.set_run_status(&self.run_id, "running");
                }
                return Ok(());
            }
            if !self.paused.swap(true, Ordering::SeqCst) {
                let _ = self.backend.set_run_status(&self.run_id, "paused");
            }
            tokio::select! {
                _ = self.cancel.cancelled() => {},
                _ = tokio::time::sleep(Duration::from_millis(200)) => {},
            }
        }
    }

    /// Pause-aware sleep: time spent paused does NOT consume the delay budget.
    pub async fn sleep(&self, seconds: f64) -> Result<(), KuraError> {
        let mut remaining = Duration::from_secs_f64(seconds.max(0.0));
        while !remaining.is_zero() {
            self.checkpoint().await?;
            let interval = remaining.min(Duration::from_millis(200));
            let started = Instant::now();
            tokio::select! {
                _ = self.cancel.cancelled() => {
                    return self.checkpoint().await;
                }
                _ = tokio::time::sleep(interval) => {}
            }
            remaining = remaining.saturating_sub(started.elapsed());
        }
        self.checkpoint().await
    }

    /// Pause-aware randomized delay within `[low, high]` seconds.
    pub async fn delay(&self, bounds: (f64, f64)) -> Result<(), KuraError> {
        let (low, high) = if bounds.0 <= bounds.1 {
            bounds
        } else {
            (bounds.1, bounds.0)
        };
        let secs = if (high - low).abs() < f64::EPSILON {
            low
        } else {
            let mut rng = rand::thread_rng();
            rng.gen_range(low..=high)
        };
        self.sleep(secs).await
    }

    /// Checkpoint before committing to an irreversible delivery click, then mark
    /// `finishing_delivery = true` so an expired window does not abort an in-flight click.
    pub async fn begin_delivery(&self) -> Result<DeliveryFinishGuard<'_>, KuraError> {
        self.checkpoint().await?;
        self.set_finishing_delivery(true);
        Ok(DeliveryFinishGuard { controller: self })
    }
}

/// Runs an async future while polling `controller.checkpoint()` every 200ms so
/// stop/pause stays responsive during long-running LLM or browser calls.
pub async fn controlled_request<F, T>(future: F, controller: &Controller) -> Result<T, KuraError>
where
    F: std::future::Future<Output = Result<T, KuraError>>,
{
    tokio::pin!(future);
    loop {
        controller.checkpoint().await?;
        tokio::select! {
            res = &mut future => {
                controller.checkpoint().await?;
                return res;
            }
            _ = controller.cancel_token().cancelled() => {
                controller.checkpoint().await?;
            }
            _ = tokio::time::sleep(Duration::from_millis(200)) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockBackend {
        signal: Mutex<String>,
        status: Mutex<String>,
    }

    impl MockBackend {
        fn new(signal: &str) -> Arc<Self> {
            Arc::new(Self {
                signal: Mutex::new(signal.into()),
                status: Mutex::new("running".into()),
            })
        }
    }

    impl ControlBackend for MockBackend {
        fn control_signal(&self, _run_id: &str) -> Result<String, KuraError> {
            Ok(self.signal.lock().unwrap().clone())
        }
        fn run_note(&self, _run_id: &str) -> Result<String, KuraError> {
            Ok("用户停止".into())
        }
        fn set_run_status(&self, _run_id: &str, status: &str) -> Result<(), KuraError> {
            *self.status.lock().unwrap() = status.into();
            Ok(())
        }
    }

    #[tokio::test]
    async fn begin_delivery_allows_finishing_past_deadline() {
        let backend = MockBackend::new("run");
        let past = Utc::now().timestamp_millis() as f64 / 1000.0 - 5.0;
        let ctrl = Controller::new(backend, "r1", Some(past), None, CancellationToken::new());
        assert!(matches!(ctrl.checkpoint().await, Err(KuraError::WindowEnded(_))));

        let ctrl_future = Controller::new(
            MockBackend::new("run"),
            "r2",
            Some(Utc::now().timestamp_millis() as f64 / 1000.0 + 0.05),
            None,
            CancellationToken::new(),
        );
        {
            let _guard = ctrl_future.begin_delivery().await.unwrap();
            assert!(ctrl_future.is_finishing_delivery());
            tokio::time::sleep(Duration::from_millis(80)).await;
            assert!(ctrl_future.checkpoint().await.is_ok());
        }
        assert!(!ctrl_future.is_finishing_delivery());
        assert!(matches!(
            ctrl_future.checkpoint().await,
            Err(KuraError::WindowEnded(_))
        ));
    }

    #[tokio::test]
    async fn pause_and_resume_work_cooperatively() {
        let backend = MockBackend::new("pause");
        let ctrl = Controller::new(
            backend.clone(),
            "r1",
            None,
            None,
            CancellationToken::new(),
        );
        let ctrl_task = ctrl.clone();
        let handle = tokio::spawn(async move { ctrl_task.sleep(0.05).await });
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(ctrl.is_paused());
        assert_eq!(backend.status.lock().unwrap().as_str(), "paused");
        *backend.signal.lock().unwrap() = "run".into();
        handle.await.unwrap().unwrap();
        assert!(!ctrl.is_paused());
        assert_eq!(backend.status.lock().unwrap().as_str(), "running");
    }

    #[tokio::test]
    async fn cancel_token_interrupts_sleep_immediately() {
        let backend = MockBackend::new("run");
        let token = CancellationToken::new();
        let ctrl = Controller::new(backend, "r1", None, None, token.clone());
        let handle = tokio::spawn({
            let c = ctrl.clone();
            async move { c.sleep(30.0).await }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        ctrl.request_stop();
        let res = tokio::time::timeout(Duration::from_secs(1), handle)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(res, Err(KuraError::StopRequested(_))));
    }
}
