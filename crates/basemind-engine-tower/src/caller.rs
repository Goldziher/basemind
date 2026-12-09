//! The blocking call into a [`tower::Service`] that every adapter makes.

use std::sync::{Mutex, PoisonError};

use basemind_engine::scan_retrieval::RetrievalError;
use tokio::runtime::{Handle, RuntimeFlavor};
use tower::{Service, ServiceExt};

use crate::classify::{BoxError, classify};

/// A service and the runtime that drives it.
pub(crate) struct Caller<S> {
    service: Mutex<S>,
    runtime: Handle,
}

impl<S> Caller<S> {
    /// A caller over `service`, driven on `runtime`; `what` names the service in the refusal.
    pub(crate) fn new(what: &str, service: S, runtime: Handle) -> Result<Self, RetrievalError> {
        if runtime.runtime_flavor() == RuntimeFlavor::CurrentThread {
            return Err(RetrievalError::ModelUnavailable(format!(
                "the {what} service needs a multi-thread runtime: a current-thread runtime is not driven while a call blocks"
            )));
        }
        Ok(Self {
            service: Mutex::new(service),
            runtime,
        })
    }

    /// The service's answer to `request`, blocking this thread. Refused from inside an async
    /// runtime, where blocking panics. The service is cloned per call, so a layer's state is shared
    /// the way the layer shares it across clones.
    pub(crate) fn call<R>(&self, what: &str, request: R) -> Result<S::Response, RetrievalError>
    where
        S: Service<R> + Clone,
        S::Error: Into<BoxError>,
    {
        if Handle::try_current().is_ok() {
            return Err(RetrievalError::Runtime(format!(
                "the {what} service blocks the calling thread, so it must be called from outside any async runtime"
            )));
        }
        let service = self.service.lock().unwrap_or_else(PoisonError::into_inner).clone();
        self.runtime
            .block_on(service.oneshot(request))
            .map_err(|error| classify(what, error.into()))
    }
}
