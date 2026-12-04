//! The engine's operations as a [`tower::Service`].

use std::fmt;
use std::future::{Future, ready};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use basemind_engine::api::{CallControl, EngineError, ErrorKind, Request, Response, Workspace};
use basemind_engine::workspace_id::WorkspaceId;
use tower::Service;
use tower::layer::Layer;

/// One operation for one workspace.
#[derive(Debug)]
pub struct EngineCall {
    /// The workspace the host's lookup resolves.
    pub workspace: WorkspaceId,
    /// The operation and its parameters.
    pub request: Request,
    /// When the call must stop, if it must: checked before the operation starts and by a running one
    /// at its cancellation points. A [`DeadlineLayer`] sets it.
    pub deadline: Option<Instant>,
}

impl EngineCall {
    /// A call with no deadline.
    pub fn new(workspace: WorkspaceId, request: Request) -> Self {
        Self {
            workspace,
            request,
            deadline: None,
        }
    }

    /// This call, stopping at `deadline` if that is sooner than the one it has.
    #[must_use]
    pub fn with_deadline(mut self, deadline: Instant) -> Self {
        self.deadline = Some(self.deadline.map_or(deadline, |own| own.min(deadline)));
        self
    }
}

/// Why an [`EngineService`] call failed.
#[derive(Debug)]
#[non_exhaustive]
pub enum EngineServiceError {
    /// The host's lookup knows no such workspace.
    UnknownWorkspace(WorkspaceId),
    /// The operation failed.
    Engine(EngineError),
    /// The blocking thread running the operation panicked or was shut down.
    Aborted(String),
}

impl EngineServiceError {
    /// What the caller can do about the failure, with [`EngineError::kind`]'s classification for an
    /// operation's own error.
    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::UnknownWorkspace(_) => ErrorKind::Unavailable,
            Self::Engine(error) => error.kind(),
            Self::Aborted(_) => ErrorKind::Internal,
        }
    }
}

impl fmt::Display for EngineServiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownWorkspace(id) => write!(f, "no workspace {id} is open"),
            Self::Engine(error) => write!(f, "{error}"),
            Self::Aborted(reason) => write!(f, "the operation was aborted: {reason}"),
        }
    }
}

impl std::error::Error for EngineServiceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Engine(error) => Some(error),
            _ => None,
        }
    }
}

/// The boxed future of an [`EngineService`] call.
pub type EngineFuture = Pin<Box<dyn Future<Output = Result<Response, EngineServiceError>> + Send>>;

type Lookup = dyn Fn(&WorkspaceId) -> Option<Arc<Workspace>> + Send + Sync;

/// A [`tower::Service`] that runs [`Workspace::call`] on a blocking thread of the current runtime.
///
/// The host supplies the lookup from a [`WorkspaceId`] to an open workspace. Dropping the call's
/// future, which a timeout layer does when it fires, trips the call's cancellation flag, so the
/// operation stops at its next check instead of running on for nobody. Wrap it in a
/// [`DeadlineLayer`] to give every call a deadline the operation sees as well.
#[derive(Clone)]
pub struct EngineService {
    lookup: Arc<Lookup>,
}

impl EngineService {
    /// A service resolving workspaces with `lookup`.
    pub fn new(lookup: impl Fn(&WorkspaceId) -> Option<Arc<Workspace>> + Send + Sync + 'static) -> Self {
        Self {
            lookup: Arc::new(lookup),
        }
    }
}

impl fmt::Debug for EngineService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EngineService").finish_non_exhaustive()
    }
}

impl Service<EngineCall> for EngineService {
    type Response = Response;
    type Error = EngineServiceError;
    type Future = EngineFuture;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, call: EngineCall) -> Self::Future {
        let EngineCall {
            workspace,
            request,
            deadline,
        } = call;
        let Some(open) = (self.lookup)(&workspace) else {
            return Box::pin(ready(Err(EngineServiceError::UnknownWorkspace(workspace))));
        };
        Box::pin(run_cancellable(deadline, move |cancelled| {
            open.call(request, &CallControl::with_cancel(cancelled))
                .map_err(EngineServiceError::Engine)
        }))
    }
}

/// Trips the flag when dropped while armed: the future of a call that its caller gave up on.
struct CancelOnDrop {
    flag: Arc<AtomicBool>,
    armed: bool,
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if self.armed {
            self.flag.store(true, Ordering::Release);
        }
    }
}

/// Run `work` on a blocking thread, handing it a check that answers `true` once the returned future
/// is dropped before it finished or `deadline` has passed.
///
/// Must be polled inside a tokio runtime.
pub(crate) async fn run_cancellable<T, F>(deadline: Option<Instant>, work: F) -> Result<T, EngineServiceError>
where
    T: Send + 'static,
    F: FnOnce(&(dyn Fn() -> bool + Sync)) -> Result<T, EngineServiceError> + Send + 'static,
{
    let flag = Arc::new(AtomicBool::new(false));
    let mut guard = CancelOnDrop {
        flag: Arc::clone(&flag),
        armed: true,
    };
    let joined = tokio::task::spawn_blocking(move || {
        let cancelled = move || flag.load(Ordering::Acquire) || deadline.is_some_and(|at| Instant::now() >= at);
        work(&cancelled)
    })
    .await;
    guard.armed = false;
    joined.map_err(|error| EngineServiceError::Aborted(error.to_string()))?
}

/// A [`Layer`] that gives every call a deadline `timeout` from when it enters the service, unless it
/// already has a sooner one. Put it inside a `tower` timeout layer of the same length so the
/// operation stops by itself when the future is dropped, or on its own to bound a call that a
/// caller keeps waiting for.
#[derive(Debug, Clone, Copy)]
pub struct DeadlineLayer {
    timeout: Duration,
}

impl DeadlineLayer {
    /// A layer setting deadlines `timeout` ahead.
    pub fn new(timeout: Duration) -> Self {
        Self { timeout }
    }
}

impl<S> Layer<S> for DeadlineLayer {
    type Service = Deadline<S>;

    fn layer(&self, inner: S) -> Self::Service {
        Deadline {
            inner,
            timeout: self.timeout,
        }
    }
}

/// The service a [`DeadlineLayer`] makes.
#[derive(Debug, Clone)]
pub struct Deadline<S> {
    inner: S,
    timeout: Duration,
}

impl<S> Service<EngineCall> for Deadline<S>
where
    S: Service<EngineCall>,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = S::Future;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, call: EngineCall) -> Self::Future {
        let call = match Instant::now().checked_add(self.timeout) {
            Some(deadline) => call.with_deadline(deadline),
            None => call,
        };
        self.inner.call(call)
    }
}

#[cfg(test)]
#[path = "service_tests.rs"]
mod tests;
