//! A task that goes on only as long as somebody holds it.

use tokio::task::{AbortHandle, spawn_local};

pub struct Task(pub AbortHandle);

impl Task {
    pub fn spawn(work: impl Future<Output = ()> + 'static) -> Task {
        Task(spawn_local(work).abort_handle())
    }
}

impl Drop for Task {
    fn drop(&mut self) {
        self.0.abort();
    }
}
