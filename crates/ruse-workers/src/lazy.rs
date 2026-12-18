//! The router cell behind [`App`](crate::App).
//!
//! An [`App`](crate::App) either wraps a router that was validated when it was
//! constructed, or a builder that produces one from the request's
//! [`worker::Env`]. Either way there is one router per isolate: every request
//! serves the same `Arc<Router>`, a build that is still running is awaited
//! rather than started again, and a failed build is remembered.

use std::{
    fmt,
    future::Future,
    sync::{Arc, OnceLock},
};

use futures_util::future::{BoxFuture, FutureExt, Shared};
use ruse::{Router, ValidationError};
use worker::{Env, send::SendFuture};

/// A router builder's future.
///
/// [`RouterCell::lazy`] accepts a builder whose future doesn't need to be `Send`,
/// because Workers isolates are single-threaded. The future is wrapped in
/// [`SendFuture`] before it is stored here.
pub(crate) type Build = BoxFuture<'static, Result<Router, ValidationError>>;

/// A builder that reads the request's [`Env`] and builds a router from it.
type Builder = Box<dyn Fn(Env) -> Build + Send + Sync>;

/// The build shared by every request.
///
/// [`Shared`] makes a request that arrives mid-build await the build already
/// in progress instead of starting another one, and caches its result.
type SharedBuild = Shared<BoxFuture<'static, Result<Arc<Router>, ValidationError>>>;

/// The router, or the single build producing it.
pub(crate) enum RouterCell {
    /// A router that was validated when the cell was created.
    Ready(Arc<Router>),
    /// A router built from the request's [`Env`] on first use.
    Lazy {
        /// The builder, run at most once.
        build: Builder,
        /// The build's result, once it has started.
        shared: OnceLock<SharedBuild>,
    },
}

impl RouterCell {
    /// A cell holding a router that is already validated.
    pub(crate) fn ready(router: Router) -> Self {
        Self::Ready(Arc::new(router))
    }

    /// A cell that builds its router on the first [`RouterCell::get`].
    pub(crate) fn lazy<F, Fut>(build: F) -> Self
    where
        F: Fn(Env) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Router> + 'static,
    {
        Self::Lazy {
            build: Box::new(move |env| {
                // The builder and everything it holds (bindings, D1 futures,
                // and so on) may be `!Send`. Wrapping the whole build once
                // makes the stored future `Send` without those bounds leaking
                // into `App::lazy`'s signature. Workers run an isolate on one
                // thread, which is what makes the wrapper sound.
                let future = build(env);
                Box::pin(SendFuture::new(async move { Ok(future.await) }))
            }),
            shared: OnceLock::new(),
        }
    }

    /// The cell's router, building and validating it on first use.
    ///
    /// An already [`RouterCell::Ready`] router ignores `env`.
    pub(crate) async fn get(&self, env: &Env) -> Result<Arc<Router>, ValidationError> {
        match self {
            Self::Ready(router) => Ok(Arc::clone(router)),
            Self::Lazy { build, shared } => once(shared, || build(env.clone())).await,
        }
    }
}

impl fmt::Debug for RouterCell {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ready(_) => f.write_str("Ready"),
            Self::Lazy { .. } => f.write_str("Lazy"),
        }
    }
}

/// Runs `build` at most once, validates its router and shares the result.
///
/// The first caller stores the build in `slot`; every caller awaits the same
/// shared future, so two requests arriving while the router is being built
/// share one build. The outcome, including a [`ValidationError`], is cached
/// and handed to every later caller instead of rebuilding.
async fn once<F>(slot: &OnceLock<SharedBuild>, build: F) -> Result<Arc<Router>, ValidationError>
where
    F: FnOnce() -> Build,
{
    let shared = slot
        .get_or_init(|| {
            let future = build();
            async move {
                let router = future.await?;
                router.validate()?;
                Ok(Arc::new(router))
            }
            .boxed()
            .shared()
        })
        .clone();

    shared.await
}

#[cfg(test)]
mod tests {
    //! The shared-build logic, tested through [`once`] because a native test
    //! can't construct a `worker::Env`.

    use std::{
        future::Future,
        pin::Pin,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        task::{Context, Poll, Waker},
    };

    use futures_util::future::join;
    use ruse::{Endpoint, Input, Request, Responses, Router, ValidationErrorKind};

    use super::{Build, once};

    async fn ok(_request: Request<Input>) -> ruse::Result<Responses<()>> {
        Ok(Responses::empty())
    }

    fn ping(id: &'static str, path: &'static str) -> ruse::ErasedEndpoint {
        Endpoint::<Input>::get(id, path).handle(ok)
    }

    /// Polls a future to completion on the current thread.
    ///
    /// The futures here only yield once (see [`YieldOnce`]), so polling again
    /// always makes progress; the budget turns an unexpected stall into a
    /// failure instead of a hang.
    fn block_on<F: Future>(future: F) -> F::Output {
        let mut future = std::pin::pin!(future);
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);
        for _ in 0..100 {
            if let Poll::Ready(output) = future.as_mut().poll(&mut cx) {
                return output;
            }
        }
        panic!("the future did not finish");
    }

    /// Yields once before completing, so a build can be observed in flight.
    struct YieldOnce(bool);

    impl Future for YieldOnce {
        type Output = ();

        fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
            let this = self.get_mut();
            if this.0 {
                Poll::Ready(())
            } else {
                this.0 = true;
                cx.waker().wake_by_ref();
                Poll::Pending
            }
        }
    }

    #[test]
    fn builds_the_router_once_and_shares_it() {
        let builds = AtomicUsize::new(0);
        let slot = super::OnceLock::new();
        let build = || -> Build {
            builds.fetch_add(1, Ordering::Relaxed);
            Box::pin(async { Ok(Router::new().with(ping("ping", "/ping"))) })
        };

        let first = block_on(once(&slot, build)).unwrap();
        let second = block_on(once(&slot, build)).unwrap();
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(builds.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn reports_an_invalid_router_once() {
        let builds = AtomicUsize::new(0);
        let slot = super::OnceLock::new();
        let build = || -> Build {
            builds.fetch_add(1, Ordering::Relaxed);
            Box::pin(async {
                Ok(Router::new()
                    .with(ping("first", "/same"))
                    .with(ping("second", "/same")))
            })
        };

        let error = block_on(once(&slot, build)).unwrap_err();
        assert_eq!(error.kind(), ValidationErrorKind::DuplicateRoute);
        // The invalid build is remembered rather than retried.
        assert!(block_on(once(&slot, build)).is_err());
        assert_eq!(builds.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn concurrent_callers_share_one_build() {
        let builds = AtomicUsize::new(0);
        let slot = super::OnceLock::new();
        let build = || -> Build {
            builds.fetch_add(1, Ordering::Relaxed);
            Box::pin(async {
                YieldOnce(false).await;
                Ok(Router::new().with(ping("ping", "/ping")))
            })
        };

        // `join` polls the first future to `Pending`, then the second, and
        // only then lets either finish, so both overlap the build.
        let (first, second) = block_on(join(once(&slot, build), once(&slot, build)));
        assert!(Arc::ptr_eq(&first.unwrap(), &second.unwrap()));
        assert_eq!(builds.load(Ordering::Relaxed), 1);
    }
}
