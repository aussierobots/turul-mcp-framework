//! Server-side runtime for the Tasks extension (`io.modelcontextprotocol/tasks`,
//! SEP-2663) on the 2026-07-28 stateless lane.
//!
//! Architecture follows the upstream overview: the **Task Store** (durable
//! state, `turul_mcp_ext_tasks::TaskStore`) is written before the
//! `CreateTaskResult` is answered; the **Worker** (the spawned tool
//! execution) updates the store as it progresses and writes the final
//! result or error.
//!
//! MRTR bridge: a task-augmented tool that returns
//! [`McpError::InputRequired`] parks its task in `input_required`;
//! `tasks/update` collects the responses and, once every outstanding request
//! is answered, the worker resumes with the responses injected through the
//! SAME session-extension keys the synchronous MRTR retry leg uses — tool
//! code is identical under both execution models.
//!
//! Task ids are state handles (Security Best Practices "State Handle
//! Hijacking"): a task is bound at creation to the caller's authenticated
//! principal (the verified `sub` claim the OAuth middleware leaves at
//! `__turul_internal.auth_claims`, read via `owner_from_session`), and
//! `tasks/get`/`tasks/update`/`tasks/cancel` reject a task id presented by
//! any other principal, indistinguishably from an unknown id. When a
//! deployment has no authentication configured, no request carries a
//! principal, every task is created with no owner, and no cross-caller
//! isolation applies. An operator who needs isolation between
//! mutually-untrusting callers must configure OAuth.

use std::collections::{BTreeSet, HashMap};
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use turul_rt_core::{JoinHandle, ScopeHandle};

use async_trait::async_trait;
use futures::StreamExt;
use futures::future::{BoxFuture, FutureExt};
use futures::stream::FuturesUnordered;
use serde_json::Value;
use tracing::{debug, warn};
use turul_mcp_ext_tasks::v2026_07_28::lifecycle::{
    CancelTaskParams, GetTaskParams, METHOD_NOTIFICATIONS_TASKS, UpdateTaskParams,
};
use turul_mcp_ext_tasks::v2026_07_28::traits::{TaskState, TaskStore, TaskStoreError};
use turul_mcp_ext_tasks::v2026_07_28::types::{
    CreateTaskResult, Nullable, RESULT_TYPE_TASK, Task, TaskFields, TaskStatus,
};
use turul_mcp_protocol::McpError;
use turul_mcp_protocol::input_required::InputResponses;
use turul_mcp_protocol::result_type::ResultType;

use crate::McpResult;
use crate::classes::{Classes, run_as};
use crate::handlers::McpHandler;
use crate::session::SessionContext;
use crate::tool::McpTool;

/// Suggested polling interval handed to clients on every task.
const POLL_INTERVAL_MS: f64 = 500.0;

/// How a registered tool participates in task election.
///
/// Election is a registration-time decision, not a property of the tool type:
/// the same tool may be elected on one server and run synchronously on
/// another. SEP-2663 makes the server the sole decider precisely because the
/// client cannot signal which flow it wants — "the client is unaware that the
/// server will create a task ahead of time".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ExtTaskElection {
    /// Reject calls from clients that did not declare the extension with
    /// `-32021` instead of falling back to synchronous execution.
    pub required: bool,
    /// Withhold election until the request carries `inputResponses`, so this
    /// tool's MRTR round resolves synchronously and the first call answers
    /// `InputRequiredResult` with no `taskId`.
    ///
    /// SEP-2663 §Composition with Multi Round-Trip Requests: a server that
    /// needs client input *before* returning a `CreateTaskResult` "SHOULD
    /// resolve all MRTR exchanges _synchronously_" and does so via the MRTR
    /// flow on the original request; a server needing input *during*
    /// execution uses `inputRequests`/`tasks/update` instead. Both are
    /// legitimate — this flag picks the first. The default (`false`) picks the
    /// second.
    ///
    /// Setting this on a tool that never returns [`McpError::InputRequired`]
    /// means the tool simply runs synchronously and no task is ever minted;
    /// the mismatch is logged, not rejected, because it is a mis-registration
    /// rather than a wire violation.
    pub mrtr_first: bool,
}

impl ExtTaskElection {
    /// Returns an election that is elected when the client declared the extension and synchronous otherwise.
    pub fn optional() -> Self {
        Self::default()
    }

    /// Returns an election that is elected when the client declared the extension; calls
    /// without the declaration are refused with `-32021`.
    pub fn required() -> Self {
        Self {
            required: true,
            ..Self::default()
        }
    }

    /// Sets `mrtr_first`, resolving the MRTR round synchronously before minting the task.
    pub fn with_mrtr_first(mut self) -> Self {
        self.mrtr_first = true;
        self
    }
}

/// Returns the caller's authenticated principal for this request, or `None` when
/// the request carries no verified identity (no OAuth configured, or the
/// claim is absent/empty).
///
/// Reads the same `__turul_internal.auth_claims`
/// extension `OAuthResourceMiddleware` populates from a validated Bearer
/// token's `sub` claim.
fn owner_from_session(session: &Option<SessionContext>) -> Option<String> {
    session
        .as_ref()
        .and_then(|s| {
            s.get_typed_extension::<turul_mcp_oauth::TokenClaims>("__turul_internal.auth_claims")
        })
        .map(|claims| claims.sub)
        .filter(|sub| !sub.is_empty())
}

/// A task's worker on this instance.
/// Runs a future where it is awaited, and on `scope` if the caller is dropped before
/// it finishes. A spawn and a join for every call would cost as much as the call's own
/// work, and only a caller that leaves needs one. The future must not panic.
struct FinishIfDropped<T: Send + 'static> {
    future: Option<BoxFuture<'static, T>>,
    scope: ScopeHandle,
}

impl<T: Send + 'static> Future for FinishIfDropped<T> {
    type Output = T;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<T> {
        let Some(future) = self.future.as_mut() else {
            return Poll::Pending;
        };
        let out = ready!(future.as_mut().poll(cx));
        self.future = None;
        Poll::Ready(out)
    }
}

impl<T: Send + 'static> Drop for FinishIfDropped<T> {
    fn drop(&mut self) {
        if let Some(future) = self.future.take() {
            drop(self.scope.spawn(async move {
                future.await;
            }));
        }
    }
}

struct Worker {
    handle: JoinHandle<()>,
    /// Who may read the task.
    owner: Option<String>,
    /// Set while the outcome is being written; such a worker is not cancelled.
    finishing: bool,
}

/// Whether a refused terminal write leaves nothing to settle: the task is terminal already, or
/// is gone. Any other error means the store did not take the write.
fn already_settled(error: &TaskStoreError) -> bool {
    matches!(
        error,
        TaskStoreError::InvalidStatus { .. } | TaskStoreError::NotFound(_)
    )
}

/// Held by a worker. A worker that ends, by returning or by panicking, while it is still
/// recorded has not settled its task, which `shutdown` then does.
struct Ending {
    runtime: Arc<ExtTasksRuntime>,
    task_id: String,
}

impl Drop for Ending {
    fn drop(&mut self) {
        let runtime = &self.runtime;
        let mut workers = runtime
            .workers
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if workers.remove(&self.task_id).is_some() {
            let mut unsettled = runtime
                .unsettled
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            unsettled.push(std::mem::take(&mut self.task_id));
        }
    }
}

/// Counts an admitted creation until its worker is recorded.
struct Admitted<'a>(&'a AtomicUsize);

impl Drop for Admitted<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// How long cancelled workers have to stop, and how long their tasks then have to be settled.
const CANCEL_WAIT: Duration = Duration::from_secs(1);
const SETTLE_WAIT: Duration = Duration::from_secs(5);
/// How long after the store refused to mark a task `failed` it is asked again.
const SETTLE_RETRY: Duration = Duration::from_millis(500);
/// How often `shutdown` looks at the workers that are left.
const SHUTDOWN_POLL: Duration = Duration::from_millis(50);

/// Runtime pairing the durable [`TaskStore`] with in-process workers.
///
/// Deliberately holds NO channel for input resumption. A parked worker
/// learns its round completed by reading the store, so the `tasks/update`
/// that answers it may arrive on any instance — which is the point of a
/// shared Postgres or DynamoDB store. The only in-process state is abort
/// handles, a local fast path for cancel.
pub struct ExtTasksRuntime {
    store: Arc<dyn TaskStore>,
    /// Running workers, for cooperative cancel, best-effort and instance-local:
    /// a cancel arriving on another instance still flips the stored status,
    /// which the worker observes on its next poll. This only makes the local
    /// case immediate.
    workers: Mutex<HashMap<String, Worker>>,
    /// Tasks whose worker here ended without their outcome being stored.
    unsettled: Mutex<Vec<String>>,
    /// Set when the server shuts down; no task is created after.
    closed: AtomicBool,
    /// Creations that were admitted and have not recorded their worker yet.
    creating: AtomicUsize,
    /// The running server's scope, which owns every creation and every worker.
    scope: OnceLock<ScopeHandle>,
    /// The class each tool executes as, given with the scope.
    classes: OnceLock<Classes>,
}

impl ExtTasksRuntime {
    /// Creates a runtime that persists tasks in `store`.
    pub fn new(store: Arc<dyn TaskStore>) -> Self {
        Self {
            store,
            workers: Mutex::new(HashMap::new()),
            unsettled: Mutex::new(Vec::new()),
            closed: AtomicBool::new(false),
            creating: AtomicUsize::new(0),
            scope: OnceLock::new(),
            classes: OnceLock::new(),
        }
    }

    /// Gives the workers the scope they run on. The server that starts calls it once.
    pub(crate) fn run_on(&self, scope: ScopeHandle, classes: Classes) {
        let _ = self.classes.set(classes);
        let _ = self.scope.set(scope);
    }

    /// Sweeps the store every `interval`, the first time one interval from now.
    pub(crate) async fn sweep(
        self: Arc<Self>,
        policy: turul_mcp_ext_tasks::RetentionPolicy,
        interval: Duration,
    ) {
        loop {
            crate::rt::sleep(interval).await;
            match self.store.sweep(chrono::Utc::now(), &policy).await {
                Ok(report) if report.failed.is_empty() && report.deleted.is_empty() => {}
                Ok(report) => tracing::info!(
                    failed = report.failed.len(),
                    deleted = report.deleted.len(),
                    "ext-tasks retention sweep"
                ),
                Err(e) => warn!(error = %e, "ext-tasks retention sweep failed"),
            }
        }
    }

    /// Refuses every task from here on.
    pub(crate) fn close_admission(&self) {
        self.closed.store(true, Ordering::SeqCst);
    }

    /// Gives the workers `grace` to finish, cancels those that wait for input or are left after
    /// it, and marks their tasks `failed`.
    pub(crate) async fn finish_workers(&self, grace: Duration) {
        let runtime = turul_rt_core::RuntimeHandle::current();
        let mut cancelled = Vec::new();
        let in_grace = async {
            while self.creating.load(Ordering::SeqCst) > 0 || !self.worker_ids().is_empty() {
                for (id, owner) in self.running_workers() {
                    // Waiting for a person would only use up the grace.
                    if let Ok(Some(task)) = self.store.get(&id, owner.as_deref()).await
                        && task.status == TaskStatus::InputRequired
                    {
                        cancelled.extend(self.cancel_worker(&id));
                    }
                }
                crate::rt::sleep(SHUTDOWN_POLL).await;
            }
        };
        let _ = runtime.timeout(grace, in_grace).await;
        cancelled.extend(
            self.worker_ids()
                .iter()
                .filter_map(|id| self.cancel_worker(id)),
        );

        let (ids, handles): (Vec<String>, Vec<JoinHandle<()>>) = cancelled.into_iter().unzip();
        // A worker stops when its work next yields.
        let _ = runtime
            .timeout(CANCEL_WAIT, futures::future::join_all(handles))
            .await;

        let mut unsettled: BTreeSet<String> = ids.into_iter().collect();
        let settle = async {
            let mut writes: FuturesUnordered<_> = unsettled
                .iter()
                .cloned()
                .map(|id| self.mark_failed(id))
                .collect();
            loop {
                // Workers recorded late, by a creation that was still running, and those that
                // ended without their outcome being stored.
                let mut late: Vec<String> = self
                    .worker_ids()
                    .iter()
                    .filter_map(|id| self.cancel_worker(id))
                    .map(|(id, _)| id)
                    .collect();
                late.append(&mut self.unsettled.lock().expect("unsettled lock"));
                for id in late {
                    unsettled.insert(id.clone());
                    writes.push(self.mark_failed(id));
                }
                // A worker still recorded is writing its outcome.
                if writes.is_empty()
                    && self.creating.load(Ordering::SeqCst) == 0
                    && self.worker_ids().is_empty()
                {
                    break;
                }
                match runtime.timeout(SHUTDOWN_POLL, writes.next()).await {
                    Ok(Some(id)) => {
                        unsettled.remove(&id);
                    }
                    Ok(None) => crate::rt::sleep(SHUTDOWN_POLL).await,
                    Err(_) => {}
                }
            }
        };
        if runtime.timeout(SETTLE_WAIT, settle).await.is_err() {
            unsettled.extend(self.worker_ids());
            unsettled.extend(self.unsettled.lock().expect("unsettled lock").drain(..));
            for id in unsettled {
                warn!(
                    task_id = id,
                    "task not settled at shutdown; its store may still show it running"
                );
            }
            let creating = self.creating.load(Ordering::SeqCst);
            if creating > 0 {
                warn!(creating, "task creations still running at shutdown");
            }
        }
    }

    /// Marks a task the shutdown stopped as `failed`, asking again for as long as the store
    /// does not take the write. Returns the id once nothing is left to settle.
    async fn mark_failed(&self, task_id: String) -> String {
        loop {
            let error = serde_json::json!({ "code": -32603, "message": "server shut down" });
            match self.store.fail(&task_id, error).await {
                Ok(_) => return task_id,
                // A result or a `tasks/cancel` that came first stays.
                Err(e) if already_settled(&e) => return task_id,
                Err(e) => warn!(task_id, error = %e, "task store did not take the failure"),
            }
            crate::rt::sleep(SETTLE_RETRY).await;
        }
    }

    fn worker_ids(&self) -> Vec<String> {
        let workers = self.workers.lock().expect("workers lock");
        workers.keys().cloned().collect()
    }

    /// The workers that are not writing their outcome, with each task's owner.
    fn running_workers(&self) -> Vec<(String, Option<String>)> {
        let workers = self.workers.lock().expect("workers lock");
        workers
            .iter()
            .filter(|(_, w)| !w.finishing)
            .map(|(id, w)| (id.clone(), w.owner.clone()))
            .collect()
    }

    /// Cancels a worker that is not writing its outcome, and forgets it.
    fn cancel_worker(&self, task_id: &str) -> Option<(String, JoinHandle<()>)> {
        let worker = {
            let mut workers = self.workers.lock().expect("workers lock");
            if workers.get(task_id).is_none_or(|w| w.finishing) {
                return None;
            }
            workers.remove(task_id)?
        };
        worker.handle.abort();
        Some((task_id.to_string(), worker.handle))
    }

    /// Returns the task store backing this runtime.
    pub fn store(&self) -> &Arc<dyn TaskStore> {
        &self.store
    }

    /// Creates the task durably, spawns the worker, and returns the
    /// `CreateTaskResult` for the originating `tools/call`.
    ///
    /// Dropping the returned future, as a client that disconnects does, does not stop the
    /// creation: a task that was written always gets its worker.
    ///
    /// # Errors
    ///
    /// Returns `McpError::ToolExecutionError` when the task store rejects the create.
    ///
    /// # Panics
    ///
    /// Panics if the internal worker mutex is poisoned.
    pub async fn create_and_spawn(
        self: &Arc<Self>,
        tool: Arc<dyn McpTool>,
        args: Value,
        session: Option<SessionContext>,
    ) -> McpResult<CreateTaskResult> {
        let runtime = Arc::clone(self);
        let scope = self
            .scope
            .get()
            .ok_or_else(|| McpError::configuration("tasks run once the server has started"))?;
        let create = AssertUnwindSafe(runtime.create(tool, args, session))
            .catch_unwind()
            .map(|created| {
                created.unwrap_or_else(|_| {
                    Err(McpError::ToolExecutionError(
                        "task creation panicked".to_string(),
                    ))
                })
            });
        FinishIfDropped {
            future: Some(create.boxed()),
            scope: scope.clone(),
        }
        .await
    }

    async fn create(
        self: Arc<Self>,
        tool: Arc<dyn McpTool>,
        args: Value,
        session: Option<SessionContext>,
    ) -> McpResult<CreateTaskResult> {
        // Bearer-token-grade id (upstream §Security: unguessable, no
        // enumeration) — v4's 122 random bits, not the timestamp-prefixed v7.
        let task_id = uuid::Uuid::new_v4().as_simple().to_string();
        let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let fields = TaskFields {
            task_id: task_id.clone(),
            status_message: Some("executing tool".to_string()),
            created_at: now.clone(),
            last_updated_at: now,
            ttl_ms: Nullable(None),
            poll_interval_ms: Some(POLL_INTERVAL_MS),
        };
        let owner = owner_from_session(&session);

        // Counted before the check, so that `shutdown` waits for every creation it let in.
        self.creating.fetch_add(1, Ordering::SeqCst);
        let _admitted = Admitted(&self.creating);
        if self.closed.load(Ordering::SeqCst) {
            return Err(McpError::JsonRpcError {
                code: -32603,
                message: turul_http_mcp_server::SHUTTING_DOWN.to_string(),
                data: None,
            });
        }

        // Durably created BEFORE the response is sent (upstream overview:
        // "A CreateTaskResult is not returned until the task is findable").
        self.store
            .create(TaskState {
                fields: fields.clone(),
                status: TaskStatus::Working,
                owner: owner.clone(),
                input_requests: None,
                collected_responses: InputResponses::new(),
                request_state: None,
                result: None,
                error: None,
            })
            .await
            .map_err(|e| McpError::ToolExecutionError(format!("task store: {e}")))?;

        let runtime = Arc::clone(&self);
        let worker_task_id = task_id.clone();
        // Held across the spawn, so that a worker which finishes at once removes its handle
        // after it was inserted.
        let mut workers = self.workers.lock().expect("workers lock");
        let worker = self
            .scope
            .get()
            .expect("a creation runs on it")
            .spawn(async move {
                let _ending = Ending {
                    runtime: Arc::clone(&runtime),
                    task_id: worker_task_id.clone(),
                };
                runtime.worker(worker_task_id, tool, args, session).await;
            });
        workers.insert(
            task_id,
            Worker {
                handle: worker,
                owner,
                finishing: false,
            },
        );
        drop(workers);

        Ok(CreateTaskResult::new(Task {
            status: TaskStatus::Working,
            fields,
        }))
    }

    /// Runs the worker loop: runs the tool; `InputRequired` parks the task until
    /// `tasks/update` completes the round, then re-invokes the tool with the
    /// responses; any other outcome is terminal.
    async fn worker(
        self: Arc<Self>,
        task_id: String,
        tool: Arc<dyn McpTool>,
        args: Value,
        session: Option<SessionContext>,
    ) {
        let mut responses: Option<InputResponses> = None;
        let mut request_state: Option<String> = None;
        loop {
            // Inject this round's MRTR inputs exactly as the sync retry leg
            // does, so the tool sees input_responses()/mrtr_request_state().
            let ctx = session.clone().map(|mut s| {
                if let Some(ref r) = responses
                    && let Ok(v) = serde_json::to_value(r)
                {
                    s.extensions
                        .insert("mcp:mrtr:inputResponses".to_string(), v);
                }
                if let Some(ref st) = request_state {
                    s.extensions.insert(
                        "mcp:mrtr:requestState".to_string(),
                        Value::String(st.clone()),
                    );
                }
                s
            });

            let class = self
                .classes
                .get()
                .map_or_else(Default::default, |c| c.tool(tool.name()));
            let call = {
                let (tool, args) = (Arc::clone(&tool), args.clone());
                async move { tool.call(args, ctx).await }
            };
            match run_as(class, call).await.and_then(std::convert::identity) {
                Ok(result) => {
                    match serde_json::to_value(&result) {
                        Ok(v) => self.finish(&task_id, Ok(v), &session).await,
                        Err(e) => {
                            self.finish(
                                &task_id,
                                Err(serde_json::json!({
                                    "code": -32603,
                                    "message": format!("result serialization: {e}"),
                                })),
                                &session,
                            )
                            .await
                        }
                    }
                    return;
                }
                Err(McpError::InputRequired {
                    input_requests,
                    request_state: rs,
                }) => {
                    let Some(requests) = input_requests.filter(|r| !r.is_empty()) else {
                        // Neither-field InputRequired is a server bug on the
                        // sync path too — surface as a failed task.
                        self.finish(
                            &task_id,
                            Err(serde_json::json!({
                                "code": -32603,
                                "message": "tool demanded input without inputRequests",
                            })),
                            &session,
                        )
                        .await;
                        return;
                    };
                    match self
                        .store
                        .require_input(&task_id, requests, rs.clone())
                        .await
                    {
                        Ok(state) => self.notify(&session, &state).await,
                        Err(e) if already_settled(&e) => {
                            debug!(task_id, error = %e, "task was settled before it could ask");
                            self.forget(&task_id);
                            return;
                        }
                        Err(e) => {
                            warn!(task_id, error = %e, "input request not stored");
                            return;
                        }
                    }

                    // Wait for the round by WATCHING THE STORE, not an
                    // in-process channel. The `tasks/update` that answers this
                    // round may land on a different instance entirely — with a
                    // shared Postgres or DynamoDB store that is the normal
                    // deployment — and a oneshot only ever reaches the process
                    // that created it. Polling is also how `SessionStorage`
                    // already moves SSE events between instances, so this is
                    // the established shape rather than a new mechanism.
                    let owner = owner_from_session(&session);
                    let resumed = loop {
                        match self.store.get(&task_id, owner.as_deref()).await {
                            // The round completed: `provide_input` flipped the
                            // task back to `working` and left the answers in
                            // place for exactly this read.
                            Ok(Some(s)) if s.status == TaskStatus::Working => break Some(s),
                            // Cancelled or failed elsewhere — including by the
                            // retention sweep. Cooperative cancel across
                            // instances falls out of this for free.
                            Ok(Some(s)) if s.status.is_terminal() => {
                                debug!(task_id, status = ?s.status, "task reached a terminal status while parked");
                                self.forget(&task_id);
                                break None;
                            }
                            // Still `input_required`; keep waiting.
                            Ok(Some(_)) => {}
                            Ok(None) => {
                                debug!(task_id, "task disappeared while parked (deleted or swept)");
                                self.forget(&task_id);
                                break None;
                            }
                            Err(e) => {
                                warn!(task_id, error = %e, "task store unreadable while parked");
                                break None;
                            }
                        }
                        crate::rt::sleep(std::time::Duration::from_millis(POLL_INTERVAL_MS as u64))
                            .await;
                    };

                    let Some(state) = resumed else { return };
                    responses = Some(state.collected_responses.clone());
                    request_state = state.request_state.clone();
                    continue;
                }
                Err(e) => {
                    let obj = e.to_error_object();
                    self.finish(
                        &task_id,
                        Err(serde_json::json!({
                            "code": obj.code,
                            "message": obj.message,
                            "data": obj.data,
                        })),
                        &session,
                    )
                    .await;
                    return;
                }
            }
        }
    }

    async fn finish(
        &self,
        task_id: &str,
        outcome: Result<Value, Value>,
        session: &Option<SessionContext>,
    ) {
        if let Some(worker) = self.workers.lock().expect("workers lock").get_mut(task_id) {
            worker.finishing = true;
        }
        let stored = match outcome {
            Ok(result) => self.store.complete(task_id, result).await,
            Err(error) => self.store.fail(task_id, error).await,
        };
        match stored {
            Ok(state) => {
                self.forget(task_id);
                debug!(task_id, "task reached terminal status");
                self.notify(session, &state).await;
            }
            Err(e) if already_settled(&e) => {
                self.forget(task_id);
                debug!(task_id, error = %e, "task was already settled");
            }
            // The worker stays recorded, so `shutdown` marks the task failed.
            Err(e) => warn!(task_id, error = %e, "task outcome not stored"),
        }
    }

    /// Forgets a worker whose task has nothing left to settle.
    fn forget(&self, task_id: &str) {
        self.workers.lock().expect("workers lock").remove(task_id);
    }

    /// Delivers `tasks/update` responses to the store, which the parked worker
    /// observes on its next poll. `owner` must match the task's bound owner (see
    /// [`TaskStore::provide_input`]) or the store reports the task unknown.
    pub async fn deliver_input(
        &self,
        task_id: &str,
        owner: Option<&str>,
        responses: HashMap<String, Value>,
    ) -> Result<(), TaskStoreError> {
        // No in-process signalling: the store IS the signal. Whichever
        // instance runs the worker sees the transition on its next poll,
        // including when that is not this one.
        self.store.provide_input(task_id, owner, responses).await?;
        Ok(())
    }

    /// Cancels cooperatively: flips non-terminal tasks to `cancelled` and aborts a
    /// local running worker. Terminal tasks are left
    /// untouched (callers ack regardless). `owner` must match the task's
    /// bound owner (see [`TaskStore::cancel`]) or the store reports the task
    /// unknown.
    pub async fn cancel(
        &self,
        task_id: &str,
        owner: Option<&str>,
    ) -> Result<Option<TaskState>, TaskStoreError> {
        let cancelled = self.store.cancel(task_id, owner).await?;
        if cancelled.is_some() {
            // Local fast path only. The store now carries `cancelled`, so a
            // worker on any instance — including one parked waiting for input
            // — sees it on its next poll and stops. Aborting here just makes
            // the same-instance case immediate.
            // Bound first: a dropped worker takes the lock too.
            let worker = self.workers.lock().expect("workers lock").remove(task_id);
            if let Some(worker) = worker {
                worker.handle.abort();
            }
        }
        Ok(cancelled)
    }

    /// Pushes a best-effort `notifications/tasks` (wire-complete JSON-RPC
    /// notification), delivered to `subscriptions/listen` streams whose
    /// honored `taskIds` filter matches.
    async fn notify(&self, session: &Option<SessionContext>, state: &TaskState) {
        let Some(any) = session.as_ref().and_then(|s| s.broadcaster.clone()) else {
            return;
        };
        let Some(broadcaster) = any
            .downcast_ref::<turul_http_mcp_server::notification_bridge::SharedNotificationBroadcaster>()
        else {
            return;
        };
        let Ok(Value::Object(params)) = serde_json::to_value(state.to_detailed()) else {
            return;
        };
        let notification = turul_rpc::JsonRpcNotification::new_with_object_params(
            METHOD_NOTIFICATIONS_TASKS.to_string(),
            params.into_iter().collect(),
        );
        if let Err(e) = broadcaster.broadcast_to_all_sessions(notification).await {
            debug!(error = %e, "notifications/tasks broadcast skipped");
        }
    }
}

/// `tasks/get` — poll the store; the get itself always completes
/// (`resultType: "complete"`), whatever state the task inside is in.
pub struct ExtTasksGetHandler {
    runtime: Arc<ExtTasksRuntime>,
}

impl ExtTasksGetHandler {
    /// Creates the handler over the shared tasks runtime.
    pub fn new(runtime: Arc<ExtTasksRuntime>) -> Self {
        Self { runtime }
    }
}

impl ExtTasksGetHandler {
    async fn get(&self, params: Option<Value>, owner: Option<&str>) -> McpResult<Value> {
        require_declared(&params)?;
        let params: GetTaskParams = parse_params(params)?;
        let state = self
            .runtime
            .store()
            .get(&params.task_id, owner)
            .await
            .map_err(|e| McpError::ToolExecutionError(format!("task store: {e}")))?
            .ok_or_else(|| {
                McpError::InvalidParameters(format!("unknown task {:?}", params.task_id))
            })?;
        let mut v =
            serde_json::to_value(state.to_detailed()).map_err(McpError::SerializationError)?;
        if let Some(obj) = v.as_object_mut() {
            obj.insert(
                "resultType".to_string(),
                Value::String(ResultType::Complete.as_str().to_string()),
            );
        }
        Ok(v)
    }
}

#[async_trait]
impl McpHandler for ExtTasksGetHandler {
    async fn handle(&self, params: Option<Value>) -> McpResult<Value> {
        self.get(params, None).await
    }

    async fn handle_with_session(
        &self,
        params: Option<Value>,
        session: Option<SessionContext>,
    ) -> McpResult<Value> {
        let owner = owner_from_session(&session);
        self.get(params, owner.as_deref()).await
    }

    fn supported_methods(&self) -> Vec<String> {
        vec!["tasks/get".to_string()]
    }
}

/// `tasks/update` — deliver input responses to an `input_required` task.
pub struct ExtTasksUpdateHandler {
    runtime: Arc<ExtTasksRuntime>,
}

impl ExtTasksUpdateHandler {
    /// Creates the handler over the shared tasks runtime.
    pub fn new(runtime: Arc<ExtTasksRuntime>) -> Self {
        Self { runtime }
    }
}

impl ExtTasksUpdateHandler {
    async fn update(&self, params: Option<Value>, owner: Option<&str>) -> McpResult<Value> {
        require_declared(&params)?;
        let params: UpdateTaskParams = parse_params(params)?;
        self.runtime
            .deliver_input(&params.task_id, owner, params.input_responses)
            .await
            .map_err(|e| match e {
                TaskStoreError::NotFound(id) => {
                    McpError::InvalidParameters(format!("unknown task {id:?}"))
                }
                TaskStoreError::InvalidInputResponse { key, detail } => {
                    McpError::InvalidParameters(format!(
                        "input response for {key:?} is not a valid InputResponse: {detail}"
                    ))
                }
                TaskStoreError::InvalidStatus { status, .. } => McpError::InvalidParameters(
                    format!("task is {status}; tasks/update requires input_required"),
                ),
                other => McpError::ToolExecutionError(format!("task store: {other}")),
            })?;
        Ok(serde_json::json!({ "resultType": "complete" }))
    }
}

#[async_trait]
impl McpHandler for ExtTasksUpdateHandler {
    async fn handle(&self, params: Option<Value>) -> McpResult<Value> {
        self.update(params, None).await
    }

    async fn handle_with_session(
        &self,
        params: Option<Value>,
        session: Option<SessionContext>,
    ) -> McpResult<Value> {
        let owner = owner_from_session(&session);
        self.update(params, owner.as_deref()).await
    }

    fn supported_methods(&self) -> Vec<String> {
        vec!["tasks/update".to_string()]
    }
}

/// `tasks/cancel` — cooperative, eventually consistent; always an empty ack.
pub struct ExtTasksCancelHandler {
    runtime: Arc<ExtTasksRuntime>,
}

impl ExtTasksCancelHandler {
    /// Creates the handler over the shared tasks runtime.
    pub fn new(runtime: Arc<ExtTasksRuntime>) -> Self {
        Self { runtime }
    }
}

impl ExtTasksCancelHandler {
    async fn cancel(&self, params: Option<Value>, owner: Option<&str>) -> McpResult<Value> {
        require_declared(&params)?;
        let params: CancelTaskParams = parse_params(params)?;
        match self.runtime.cancel(&params.task_id, owner).await {
            Ok(_) => Ok(serde_json::json!({ "resultType": "complete" })),
            Err(TaskStoreError::NotFound(id)) => {
                Err(McpError::InvalidParameters(format!("unknown task {id:?}")))
            }
            Err(e) => Err(McpError::ToolExecutionError(format!("task store: {e}"))),
        }
    }
}

#[async_trait]
impl McpHandler for ExtTasksCancelHandler {
    async fn handle(&self, params: Option<Value>) -> McpResult<Value> {
        self.cancel(params, None).await
    }

    async fn handle_with_session(
        &self,
        params: Option<Value>,
        session: Option<SessionContext>,
    ) -> McpResult<Value> {
        let owner = owner_from_session(&session);
        self.cancel(params, owner.as_deref()).await
    }

    fn supported_methods(&self) -> Vec<String> {
        vec!["tasks/cancel".to_string()]
    }
}

/// Returns whether the request's declared capabilities activate the extension.
pub fn declared(caps: &turul_mcp_protocol::initialize::ClientCapabilities) -> bool {
    turul_mcp_ext_tasks::declared_by_client(caps)
}

fn parse_params<T: serde::de::DeserializeOwned>(params: Option<Value>) -> McpResult<T> {
    serde_json::from_value(params.unwrap_or(Value::Null))
        .map_err(|e| McpError::InvalidParameters(format!("invalid task params: {e}")))
}

/// Refuses `tasks/*` from a client that never declared the extension.
///
/// SEP-2663: the task methods exist only for a client that opted in, so
/// calling one without the declaration is a missing-capability error
/// (`-32021`), not invalid params. Checked before param parsing so a
/// malformed body cannot mask it.
///
/// # Errors
///
/// Returns the error from `turul_mcp_ext_tasks::missing_capability_error` when the
/// request's `_meta` client capabilities do not declare the extension.
fn require_declared(params: &Option<Value>) -> McpResult<()> {
    let caps = params
        .as_ref()
        .and_then(|p| p.get("_meta"))
        .and_then(|m| m.get(turul_mcp_protocol::meta::META_KEY_CLIENT_CAPABILITIES))
        .cloned()
        .map(serde_json::from_value::<turul_mcp_protocol::initialize::ClientCapabilities>)
        .and_then(Result::ok)
        .unwrap_or_default();
    if declared(&caps) {
        Ok(())
    } else {
        Err(turul_mcp_ext_tasks::missing_capability_error())
    }
}

// Keep the wire literal in one place for tests.
const _: () = assert!(!RESULT_TYPE_TASK.is_empty());
