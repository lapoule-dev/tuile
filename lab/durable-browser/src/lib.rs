// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright lapoule.dev

//! A history provider held in memory, for one process: enough of the engine's
//! `Provider` contract to run orchestrations with activities and timers, so
//! the engine can be proven on a target before a persistent store exists there.
//!
//! What it leaves out: sessions, capability filtering, key-value state and the
//! management interface. Nothing outlives the process.

use duroxide::providers::{
    DispatcherCapabilityFilter, ExecutionMetadata, OrchestrationItem, Provider, ProviderError,
    ScheduledActivityIdentifier, SessionFetchConfig, TagFilter, WorkItem,
};
use duroxide::{Event, EventKind, SystemStats};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

/// Milliseconds since the Unix epoch, on every target.
fn now_ms() -> u64 {
    web_time::SystemTime::now()
        .duration_since(web_time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn after(delay: Duration) -> u64 {
    now_ms().saturating_add(delay.as_millis() as u64)
}

/// The instance a message for the orchestrator belongs to.
fn instance_of(item: &WorkItem) -> &str {
    match item {
        WorkItem::StartOrchestration { instance, .. }
        | WorkItem::ActivityExecute { instance, .. }
        | WorkItem::ActivityCompleted { instance, .. }
        | WorkItem::ActivityFailed { instance, .. }
        | WorkItem::TimerFired { instance, .. }
        | WorkItem::ExternalRaised { instance, .. }
        | WorkItem::CancelInstance { instance, .. }
        | WorkItem::ContinueAsNew { instance, .. }
        | WorkItem::QueueMessage { instance, .. } => instance,
        WorkItem::SubOrchCompleted {
            parent_instance, ..
        }
        | WorkItem::SubOrchFailed {
            parent_instance, ..
        } => parent_instance,
    }
}

struct Queued {
    item: WorkItem,
    visible_at: u64,
    lock: Option<(String, u64)>,
    attempts: u32,
}

impl Queued {
    fn available(&self, now: u64) -> bool {
        self.visible_at <= now && self.lock.as_ref().is_none_or(|(_, until)| *until <= now)
    }
}

#[derive(Default)]
struct Instance {
    name: String,
    version: String,
    current_execution: u64,
    histories: HashMap<u64, Vec<Event>>,
    custom_status: Option<String>,
    custom_status_version: u64,
}

#[derive(Default)]
struct State {
    next_id: u64,
    instances: HashMap<String, Instance>,
    orchestrator: Vec<Queued>,
    worker: Vec<Queued>,
    /// instance -> (lock token, locked until)
    instance_locks: HashMap<String, (String, u64)>,
}

impl State {
    fn token(&mut self) -> String {
        self.next_id += 1;
        format!("lock-{}", self.next_id)
    }

    fn push(queue_is_worker: bool, state: &mut State, item: WorkItem, visible_at: u64) {
        let queued = Queued {
            item,
            visible_at,
            lock: None,
            attempts: 0,
        };
        if queue_is_worker {
            state.worker.push(queued);
        } else {
            state.orchestrator.push(queued);
        }
    }

    fn enqueue_orchestrator(&mut self, item: WorkItem, delay: Option<Duration>) {
        let visible_at = match &item {
            WorkItem::TimerFired { fire_at_ms, .. } => *fire_at_ms,
            _ => delay.map_or_else(now_ms, after),
        };
        Self::push(false, self, item, visible_at);
    }

    fn enqueue_worker(&mut self, item: WorkItem) {
        Self::push(true, self, item, now_ms());
    }

    fn locked_instance(&self, token: &str) -> Option<String> {
        self.instance_locks
            .iter()
            .find(|(_, (held, _))| held == token)
            .map(|(instance, _)| instance.clone())
    }
}

/// A history held in memory.
#[derive(Default)]
pub struct MemoryProvider {
    state: Mutex<State>,
}

impl MemoryProvider {
    pub fn new() -> Self {
        Self::default()
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

fn lost(operation: &str) -> ProviderError {
    ProviderError::permanent(operation, "lock token not found or expired")
}

#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
impl Provider for MemoryProvider {
    fn name(&self) -> &str {
        "memory"
    }

    fn version(&self) -> &str {
        "0.0.0"
    }

    async fn fetch_orchestration_item(
        &self,
        lock_timeout: Duration,
        _poll_timeout: Duration,
        _filter: Option<&DispatcherCapabilityFilter>,
    ) -> Result<Option<(OrchestrationItem, String, u32)>, ProviderError> {
        let now = now_ms();
        let mut state = self.state();
        let free = |state: &State, instance: &str| {
            state
                .instance_locks
                .get(instance)
                .is_none_or(|(_, until)| *until <= now)
        };
        let Some(instance) = state
            .orchestrator
            .iter()
            .filter(|q| q.available(now))
            .map(|q| instance_of(&q.item).to_string())
            .find(|instance| free(&state, instance))
        else {
            return Ok(None);
        };
        let token = state.token();
        let until = after(lock_timeout);
        let mut messages = Vec::new();
        let mut attempts = 0;
        for queued in state.orchestrator.iter_mut() {
            if instance_of(&queued.item) == instance && queued.available(now) {
                queued.lock = Some((token.clone(), until));
                queued.attempts += 1;
                attempts = attempts.max(queued.attempts);
                messages.push(queued.item.clone());
            }
        }
        let (name, version, execution_id, history) = match state.instances.get(&instance) {
            Some(known) => (
                known.name.clone(),
                known.version.clone(),
                known.current_execution,
                known
                    .histories
                    .get(&known.current_execution)
                    .cloned()
                    .unwrap_or_default(),
            ),
            None => {
                let start = messages.iter().find_map(|item| match item {
                    WorkItem::StartOrchestration {
                        orchestration,
                        version,
                        ..
                    }
                    | WorkItem::ContinueAsNew {
                        orchestration,
                        version,
                        ..
                    } => Some((orchestration.clone(), version.clone())),
                    _ => None,
                });
                let Some((name, version)) = start else {
                    // Messages ahead of their start: leave them for a later turn.
                    for queued in state.orchestrator.iter_mut() {
                        if queued.lock.as_ref().is_some_and(|(held, _)| *held == token) {
                            queued.lock = None;
                            queued.attempts -= 1;
                        }
                    }
                    return Ok(None);
                };
                (
                    name,
                    version.unwrap_or_else(|| "unknown".to_string()),
                    1,
                    Vec::new(),
                )
            }
        };
        state
            .instance_locks
            .insert(instance.clone(), (token.clone(), until));
        let item = OrchestrationItem {
            instance,
            orchestration_name: name,
            execution_id,
            version,
            history,
            messages,
            history_error: None,
            kv_snapshot: HashMap::new(),
        };
        Ok(Some((item, token, attempts)))
    }

    async fn ack_orchestration_item(
        &self,
        lock_token: &str,
        execution_id: u64,
        history_delta: Vec<Event>,
        worker_items: Vec<WorkItem>,
        orchestrator_items: Vec<WorkItem>,
        metadata: ExecutionMetadata,
        cancelled_activities: Vec<ScheduledActivityIdentifier>,
    ) -> Result<(), ProviderError> {
        let mut state = self.state();
        let instance = state
            .locked_instance(lock_token)
            .ok_or_else(|| lost("ack_orchestration_item"))?;
        state
            .orchestrator
            .retain(|q| q.lock.as_ref().is_none_or(|(held, _)| held != lock_token));
        let record = state.instances.entry(instance.clone()).or_default();
        if let Some(name) = metadata.orchestration_name {
            record.name = name;
        }
        if let Some(version) = metadata.orchestration_version {
            record.version = version;
        }
        record.current_execution = record.current_execution.max(execution_id);
        for event in &history_delta {
            if let EventKind::CustomStatusUpdated { status } = &event.kind {
                record.custom_status = status.clone();
                record.custom_status_version += 1;
            }
        }
        record
            .histories
            .entry(execution_id)
            .or_default()
            .extend(history_delta);
        state.worker.retain(|q| match &q.item {
            WorkItem::ActivityExecute {
                instance,
                execution_id,
                id,
                ..
            } => !cancelled_activities.iter().any(|c| {
                &c.instance == instance && c.execution_id == *execution_id && c.activity_id == *id
            }),
            _ => true,
        });
        for item in worker_items {
            state.enqueue_worker(item);
        }
        for item in orchestrator_items {
            state.enqueue_orchestrator(item, None);
        }
        state.instance_locks.remove(&instance);
        Ok(())
    }

    async fn abandon_orchestration_item(
        &self,
        lock_token: &str,
        delay: Option<Duration>,
        ignore_attempt: bool,
    ) -> Result<(), ProviderError> {
        let mut state = self.state();
        let instance = state
            .locked_instance(lock_token)
            .ok_or_else(|| lost("abandon_orchestration_item"))?;
        let visible_at = delay.map(after);
        for queued in state.orchestrator.iter_mut() {
            if queued
                .lock
                .as_ref()
                .is_some_and(|(held, _)| held == lock_token)
            {
                queued.lock = None;
                if ignore_attempt {
                    queued.attempts = queued.attempts.saturating_sub(1);
                }
                if let Some(visible_at) = visible_at {
                    queued.visible_at = visible_at;
                }
            }
        }
        state.instance_locks.remove(&instance);
        Ok(())
    }

    async fn read(&self, instance: &str) -> Result<Vec<Event>, ProviderError> {
        let state = self.state();
        Ok(state
            .instances
            .get(instance)
            .and_then(|known| known.histories.get(&known.current_execution).cloned())
            .unwrap_or_default())
    }

    async fn read_with_execution(
        &self,
        instance: &str,
        execution_id: u64,
    ) -> Result<Vec<Event>, ProviderError> {
        let state = self.state();
        Ok(state
            .instances
            .get(instance)
            .and_then(|known| known.histories.get(&execution_id).cloned())
            .unwrap_or_default())
    }

    async fn append_with_execution(
        &self,
        instance: &str,
        execution_id: u64,
        new_events: Vec<Event>,
    ) -> Result<(), ProviderError> {
        let mut state = self.state();
        let record = state.instances.entry(instance.to_string()).or_default();
        record.current_execution = record.current_execution.max(execution_id);
        record
            .histories
            .entry(execution_id)
            .or_default()
            .extend(new_events);
        Ok(())
    }

    async fn enqueue_for_worker(&self, item: WorkItem) -> Result<(), ProviderError> {
        self.state().enqueue_worker(item);
        Ok(())
    }

    async fn fetch_work_item(
        &self,
        lock_timeout: Duration,
        _poll_timeout: Duration,
        _session: Option<&SessionFetchConfig>,
        tag_filter: &TagFilter,
    ) -> Result<Option<(WorkItem, String, u32)>, ProviderError> {
        let now = now_ms();
        let mut state = self.state();
        let token = state.token();
        let Some(queued) = state.worker.iter_mut().find(|q| {
            let tag = match &q.item {
                WorkItem::ActivityExecute { tag, .. } => tag.as_deref(),
                _ => None,
            };
            q.available(now) && tag_filter.matches(tag)
        }) else {
            return Ok(None);
        };
        queued.lock = Some((token.clone(), after(lock_timeout)));
        queued.attempts += 1;
        Ok(Some((queued.item.clone(), token, queued.attempts)))
    }

    async fn ack_work_item(
        &self,
        token: &str,
        completion: Option<WorkItem>,
    ) -> Result<(), ProviderError> {
        let mut state = self.state();
        let position = state
            .worker
            .iter()
            .position(|q| q.lock.as_ref().is_some_and(|(held, _)| held == token))
            .ok_or_else(|| lost("ack_work_item"))?;
        state.worker.remove(position);
        if let Some(item) = completion {
            state.enqueue_orchestrator(item, None);
        }
        Ok(())
    }

    async fn renew_work_item_lock(
        &self,
        token: &str,
        extend_for: Duration,
    ) -> Result<(), ProviderError> {
        let now = now_ms();
        let mut state = self.state();
        let queued = state
            .worker
            .iter_mut()
            .find(|q| {
                q.lock
                    .as_ref()
                    .is_some_and(|(held, until)| held == token && *until > now)
            })
            .ok_or_else(|| lost("renew_work_item_lock"))?;
        queued.lock = Some((token.to_string(), after(extend_for)));
        Ok(())
    }

    async fn renew_session_lock(
        &self,
        _owner_ids: &[&str],
        _extend_for: Duration,
        _idle_timeout: Duration,
    ) -> Result<usize, ProviderError> {
        Ok(0)
    }

    async fn cleanup_orphaned_sessions(
        &self,
        _idle_timeout: Duration,
    ) -> Result<usize, ProviderError> {
        Ok(0)
    }

    async fn abandon_work_item(
        &self,
        token: &str,
        delay: Option<Duration>,
        ignore_attempt: bool,
    ) -> Result<(), ProviderError> {
        let mut state = self.state();
        let queued = state
            .worker
            .iter_mut()
            .find(|q| q.lock.as_ref().is_some_and(|(held, _)| held == token))
            .ok_or_else(|| lost("abandon_work_item"))?;
        queued.lock = None;
        if ignore_attempt {
            queued.attempts = queued.attempts.saturating_sub(1);
        }
        if let Some(delay) = delay {
            queued.visible_at = after(delay);
        }
        Ok(())
    }

    async fn renew_orchestration_item_lock(
        &self,
        token: &str,
        extend_for: Duration,
    ) -> Result<(), ProviderError> {
        let mut state = self.state();
        let instance = state
            .locked_instance(token)
            .ok_or_else(|| lost("renew_orchestration_item_lock"))?;
        let until = after(extend_for);
        state
            .instance_locks
            .insert(instance, (token.to_string(), until));
        for queued in state.orchestrator.iter_mut() {
            if let Some((held, locked_until)) = queued.lock.as_mut()
                && held == token
            {
                *locked_until = until;
            }
        }
        Ok(())
    }

    async fn enqueue_for_orchestrator(
        &self,
        item: WorkItem,
        delay: Option<Duration>,
    ) -> Result<(), ProviderError> {
        self.state().enqueue_orchestrator(item, delay);
        Ok(())
    }

    async fn get_custom_status(
        &self,
        instance: &str,
        last_seen_version: u64,
    ) -> Result<Option<(Option<String>, u64)>, ProviderError> {
        let state = self.state();
        Ok(state
            .instances
            .get(instance)
            .filter(|known| known.custom_status_version > last_seen_version)
            .map(|known| (known.custom_status.clone(), known.custom_status_version)))
    }

    async fn get_kv_value(
        &self,
        _instance: &str,
        _key: &str,
    ) -> Result<Option<String>, ProviderError> {
        Ok(None)
    }

    async fn get_kv_all_values(
        &self,
        _instance: &str,
    ) -> Result<HashMap<String, String>, ProviderError> {
        Ok(HashMap::new())
    }

    async fn get_instance_stats(
        &self,
        _instance: &str,
    ) -> Result<Option<SystemStats>, ProviderError> {
        Ok(None)
    }
}
