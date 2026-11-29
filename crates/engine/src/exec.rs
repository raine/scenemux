//! A small single-threaded executor for driving WebKit from the main thread.
//!
//! WebKit's completion handlers run on the main thread's run loop, so the
//! renderer's futures resolve while the executor waits for events. The
//! executor polls every pending future after each event or timer deadline;
//! with a handful of render workers that's cheaper than tracking wakers.
//! Futures that wait on something other than the run loop poll it with
//! [`sleep`].

use std::cell::Cell;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use anyhow::Result;

pub type LocalBoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;

/// Shared cancellation flag: set it (from any thread, e.g. a Ctrl-C handler)
/// and the running [`block_on`] returns [`Cancelled`].
#[derive(Clone, Debug, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// The error a cancelled operation returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("cancelled")
    }
}

impl std::error::Error for Cancelled {}

/// The error a timed-out operation returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimedOut(pub String);

impl std::fmt::Display for TimedOut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} timed out", self.0)
    }
}

impl std::error::Error for TimedOut {}

thread_local! {
    /// The soonest deadline a pending future asked to be polled at.
    static NEXT_DEADLINE: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// Asks the executor to poll again no later than `at`.
pub fn poll_at(at: Instant) {
    NEXT_DEADLINE.with(|d| d.set(Some(d.get().map_or(at, |cur| cur.min(at)))));
}

/// Longest the executor waits for an event before polling anyway.
const MAX_WAIT: Duration = Duration::from_millis(50);

/// Runs `fut` to completion on this thread. Between polls, `wait(deadline)`
/// processes events until the deadline (or sooner).
pub fn block_on<T>(
    cancel: &CancelToken,
    mut wait: impl FnMut(Instant),
    fut: impl Future<Output = Result<T>>,
) -> Result<T> {
    let mut fut = std::pin::pin!(fut);
    let mut cx = Context::from_waker(Waker::noop());
    loop {
        if cancel.is_cancelled() {
            return Err(Cancelled.into());
        }
        NEXT_DEADLINE.with(|d| d.set(None));
        if let Poll::Ready(v) = fut.as_mut().poll(&mut cx) {
            return v;
        }
        let max = Instant::now() + MAX_WAIT;
        let until = NEXT_DEADLINE.with(|d| d.get()).map_or(max, |d| d.min(max));
        wait(until);
    }
}

/// Resolves after `dur`.
pub fn sleep(dur: Duration) -> Sleep {
    Sleep {
        at: Instant::now() + dur,
    }
}

pub struct Sleep {
    at: Instant,
}

impl Future for Sleep {
    type Output = ();
    fn poll(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<()> {
        if Instant::now() >= self.at {
            Poll::Ready(())
        } else {
            poll_at(self.at);
            Poll::Pending
        }
    }
}

/// `fut`, failing with [`TimedOut`] after `dur`.
pub async fn timeout<T>(
    what: impl Into<String>,
    dur: Duration,
    fut: impl Future<Output = Result<T>>,
) -> Result<T> {
    let at = Instant::now() + dur;
    let mut fut = std::pin::pin!(fut);
    let what = what.into();
    std::future::poll_fn(move |cx| {
        if let Poll::Ready(v) = fut.as_mut().poll(cx) {
            return Poll::Ready(v);
        }
        if Instant::now() >= at {
            return Poll::Ready(Err(TimedOut(what.clone()).into()));
        }
        poll_at(at);
        Poll::Pending
    })
    .await
}

/// Runs the futures together; the first error drops the rest.
pub async fn try_join_all<'a, T>(futs: Vec<LocalBoxFuture<'a, Result<T>>>) -> Result<Vec<T>> {
    let mut futs: Vec<Option<LocalBoxFuture<'a, Result<T>>>> = futs.into_iter().map(Some).collect();
    let mut out: Vec<Option<T>> = futs.iter().map(|_| None).collect();
    std::future::poll_fn(move |cx| {
        let mut pending = false;
        for (i, slot) in futs.iter_mut().enumerate() {
            let Some(f) = slot else { continue };
            match f.as_mut().poll(cx) {
                Poll::Ready(Ok(v)) => {
                    out[i] = Some(v);
                    *slot = None;
                }
                Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
                Poll::Pending => pending = true,
            }
        }
        if pending {
            Poll::Pending
        } else {
            Poll::Ready(Ok(out.iter_mut().map(|v| v.take().unwrap()).collect()))
        }
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run<T>(fut: impl Future<Output = Result<T>>) -> Result<T> {
        block_on(
            &CancelToken::new(),
            |until| std::thread::sleep(until.saturating_duration_since(Instant::now())),
            fut,
        )
    }

    #[test]
    fn sleep_and_join() {
        let t0 = Instant::now();
        let v = run(try_join_all(vec![
            Box::pin(async {
                sleep(Duration::from_millis(30)).await;
                Ok(1)
            }),
            Box::pin(async {
                sleep(Duration::from_millis(10)).await;
                Ok(2)
            }),
        ]))
        .unwrap();
        assert_eq!(v, vec![1, 2]);
        assert!(t0.elapsed() >= Duration::from_millis(30));
        assert!(t0.elapsed() < Duration::from_millis(500));
    }

    #[test]
    fn join_stops_at_first_error() {
        let err = run(try_join_all::<()>(vec![
            Box::pin(async {
                sleep(Duration::from_secs(10)).await;
                Ok(())
            }),
            Box::pin(async { Err(anyhow::anyhow!("boom")) }),
        ]))
        .unwrap_err();
        assert_eq!(err.to_string(), "boom");
    }

    #[test]
    fn timeouts() {
        let err = run(timeout("seek", Duration::from_millis(20), async {
            sleep(Duration::from_secs(10)).await;
            Ok(())
        }))
        .unwrap_err();
        assert!(err.downcast_ref::<TimedOut>().is_some());
        assert_eq!(err.to_string(), "seek timed out");
        assert_eq!(
            run(timeout("x", Duration::from_secs(1), async { Ok(5) })).unwrap(),
            5
        );
    }

    #[test]
    fn cancellation() {
        let cancel = CancelToken::new();
        let c2 = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            c2.cancel();
        });
        let err = block_on(
            &cancel,
            |until| std::thread::sleep(until.saturating_duration_since(Instant::now())),
            async {
                sleep(Duration::from_secs(10)).await;
                Ok(())
            },
        )
        .unwrap_err();
        assert!(err.downcast_ref::<Cancelled>().is_some());
    }
}
