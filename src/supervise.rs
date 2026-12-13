//! Small pieces that keep the program's tasks accountable: a task handle that can't leak
//! its task, systemd notifications, and the stop signals.

use tokio::signal::unix::{SignalKind, signal};
use tokio::task::{JoinError, JoinHandle};

/// A task that is aborted when this handle is dropped, so a task can't outlive whatever
/// owns it.
pub struct AbortOnDrop<T>(JoinHandle<T>);

impl<T> AbortOnDrop<T> {
    pub fn new(handle: JoinHandle<T>) -> Self {
        AbortOnDrop(handle)
    }

    pub fn is_finished(&self) -> bool {
        self.0.is_finished()
    }

    /// Waits for the task to end. If the waiting is itself cancelled, the task is aborted
    /// when the handle goes.
    pub async fn join(&mut self) -> Result<T, JoinError> {
        (&mut self.0).await
    }
}

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Tells systemd something, when it is listening. Outside systemd this does nothing.
pub fn notify(state: sd_notify::NotifyState) {
    if let Err(e) = sd_notify::notify(&[state]) {
        log::debug!("Couldn't notify systemd: {e}");
    }
}

/// Waits for SIGTERM or SIGINT, the requests to stop.
pub async fn stop_requested() {
    let (Ok(mut terminate), Ok(mut interrupt)) = (
        signal(SignalKind::terminate()),
        signal(SignalKind::interrupt()),
    ) else {
        log::warn!("Can't handle stop signals; stopping won't be orderly");
        return std::future::pending().await;
    };
    tokio::select! {
        _ = terminate.recv() => {}
        _ = interrupt.recv() => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn dropping_the_handle_ends_the_task() {
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let task = AbortOnDrop::new(tokio::spawn(async move {
            let _tx = tx; // dropped, and the receiver told, when the task ends
            std::future::pending::<()>().await;
        }));
        drop(task);
        assert!(rx.await.is_err(), "the task ended");
    }

    #[tokio::test]
    async fn a_panic_comes_back_as_an_error() {
        let mut task = AbortOnDrop::new(tokio::spawn(async {
            panic!("a bug in a task (this panic is part of the test)");
        }));
        assert!(task.join().await.unwrap_err().is_panic());
    }
}
