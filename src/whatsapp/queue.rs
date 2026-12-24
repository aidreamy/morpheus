//! Reserve a FIFO position before handing work to a spawned task.

use std::future::{Future, ready};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, Waker};

use tokio::sync::{Mutex, OwnedMutexGuard};

pub(super) type QueuedLock = Pin<Box<dyn Future<Output = OwnedMutexGuard<()>> + Send>>;

/// Tokio orders lock requests by their first poll. Reserve that position now,
/// so task scheduling cannot reverse two requests admitted in order.
pub(super) fn enqueue(lock: Arc<Mutex<()>>) -> QueuedLock {
    let mut future = Box::pin(lock.lock_owned());
    match future
        .as_mut()
        .poll(&mut Context::from_waker(Waker::noop()))
    {
        Poll::Ready(guard) => Box::pin(ready(guard)),
        Poll::Pending => future,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn polling_in_reverse_order_does_not_reorder_requests() {
        let lock = Arc::new(Mutex::new(()));
        let holder = Arc::clone(&lock).lock_owned().await;
        let first = enqueue(Arc::clone(&lock));
        let cancelled = enqueue(Arc::clone(&lock));
        let second = enqueue(lock);
        drop(cancelled);

        let mut second = second;
        assert!(
            std::future::poll_fn(|cx| Poll::Ready(second.as_mut().poll(cx)))
                .await
                .is_pending()
        );
        drop(holder);
        drop(first.await);
        drop(second.await);
    }
}
