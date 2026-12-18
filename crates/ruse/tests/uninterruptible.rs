//! Uninterruptible endpoints keep running when the response future is dropped.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use ruse::{Body, Endpoint, Group, Input, Request, Responses, Router, Spawner};
use tokio::sync::Barrier;

fn spawner() -> Spawner {
    Spawner::new(|future| {
        tokio::spawn(future);
    })
}

async fn wait_for(flag: &AtomicBool) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !flag.load(Ordering::SeqCst) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the flag was set in time");
}

fn slow_endpoint(
    started: &Arc<AtomicBool>,
    finished: &Arc<AtomicBool>,
    barrier: &Arc<Barrier>,
) -> ruse::ErasedEndpoint {
    let (started, finished, barrier) = (
        Arc::clone(started),
        Arc::clone(finished),
        Arc::clone(barrier),
    );
    Endpoint::<Input>::get("slow", "/slow")
        .uninterruptible()
        .handle(move |_request: Request<Input>| {
            let (started, finished, barrier) = (
                Arc::clone(&started),
                Arc::clone(&finished),
                Arc::clone(&barrier),
            );
            async move {
                started.store(true, Ordering::SeqCst);
                barrier.wait().await;
                finished.store(true, Ordering::SeqCst);
                Ok(Responses::empty())
            }
        })
}

#[tokio::test]
async fn the_handler_finishes_after_the_response_future_is_dropped() {
    let started = Arc::new(AtomicBool::new(false));
    let finished = Arc::new(AtomicBool::new(false));
    let barrier = Arc::new(Barrier::new(2));

    let router = Arc::new(Router::new().with(slow_endpoint(&started, &finished, &barrier)));

    let mut request = http::Request::builder()
        .uri("/slow")
        .body(Body::empty())
        .unwrap();
    request.extensions_mut().insert(spawner());

    let response = tokio::spawn({
        let router = Arc::clone(&router);
        async move { router.handle(request).await }
    });

    // The handler starts, then blocks; dropping the response future is the
    // client disconnecting.
    wait_for(&started).await;
    response.abort();
    let _ = response.await;

    // Nothing is polling the router's future any more, but the spawned work
    // is still there.
    barrier.wait().await;
    wait_for(&finished).await;
    assert!(finished.load(Ordering::SeqCst));
}

#[tokio::test]
async fn without_a_spawner_the_endpoint_runs_inline() {
    let started = Arc::new(AtomicBool::new(false));
    let finished = Arc::new(AtomicBool::new(false));
    let barrier = Arc::new(Barrier::new(2));

    let router = Router::new().with(slow_endpoint(&started, &finished, &barrier));
    assert!(router.endpoints()[0].is_uninterruptible());

    let request = http::Request::builder()
        .uri("/slow")
        .body(Body::empty())
        .unwrap();
    let response = tokio::spawn(async move { router.handle(request).await });

    wait_for(&started).await;
    barrier.wait().await;
    wait_for(&finished).await;
    assert_eq!(response.await.unwrap().status(), 204);
}

#[tokio::test]
async fn a_group_marks_its_endpoints_uninterruptible() {
    struct Pings;
    impl ruse::GroupDef for Pings {
        const ID: &'static str = "group";
        type Api = ();
        type Middleware = ();
    }

    let router = Router::new().group(
        Group::<Pings>::new().uninterruptible(true).with(
            Endpoint::<Input, (), (), Pings>::get("ping", "/ping")
                .handle(|_request: Request<Input>| async { Ok(Responses::empty()) }),
        ),
    );

    assert!(router.endpoints()[0].is_uninterruptible());
}
