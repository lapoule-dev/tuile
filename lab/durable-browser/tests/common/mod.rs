// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright lapoule.dev

//! One orchestration, the same on every target: a durable timer, then an
//! activity, its result written to the history and read back by a client.

use duroxide::providers::Provider;
use duroxide::runtime::registry::ActivityRegistry;
use duroxide::runtime::{OrchestrationStatus, Runtime};
use duroxide::{ActivityContext, Client, OrchestrationContext, OrchestrationRegistry};
use std::sync::Arc;
use std::time::Duration;
use tuile_durable_browser_lab::MemoryProvider;

pub async fn a_timer_then_an_activity_complete() {
    let store = Arc::new(MemoryProvider::new());
    let activities = ActivityRegistry::builder()
        .register("Greet", |_ctx: ActivityContext, name: String| async move {
            Ok(format!("Hello, {name}!"))
        })
        .build();
    let orchestrations = OrchestrationRegistry::builder()
        .register(
            "Hello",
            |ctx: OrchestrationContext, name: String| async move {
                ctx.schedule_timer(Duration::from_millis(50)).await;
                ctx.schedule_activity("Greet", name).await
            },
        )
        .build();
    let runtime = Runtime::start_with_store(store.clone(), activities, orchestrations).await;

    let client = Client::new(store.clone());
    client
        .start_orchestration("hello-1", "Hello", "browser")
        .await
        .unwrap();
    let status = client
        .wait_for_orchestration("hello-1", Duration::from_secs(20))
        .await
        .unwrap();
    runtime.shutdown(None).await;

    match status {
        OrchestrationStatus::Completed { output, .. } => assert_eq!(output, "Hello, browser!"),
        other => panic!("the orchestration did not complete: {other:?}"),
    }
    let history = store.read_with_execution("hello-1", 1).await.unwrap();
    assert!(
        history.len() >= 5,
        "a start, a timer, an activity and a completion: {history:?}"
    );
}
