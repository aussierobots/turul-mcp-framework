//! The `turul_rt` class each piece of work runs as.
//!
//! The protocol's own traffic is `Control`, a tool's execution has the tool's class, and
//! everything else is `User`. Work runs on another executor only where the backend treats its
//! class apart; otherwise it runs where it was called from.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;
use tracing::Instrument;
use turul_rpc::RequestParams;
use turul_rpc::r#async::{JsonRpcHandler, SessionContext};
use turul_rt_core::{RuntimeHandle, TaskClass};

use crate::McpResult;
use turul_mcp_protocol::McpError;

/// The methods that are `Control` when the framework's own handler serves them.
const CONTROL_METHODS: [&str; 8] = [
    "server/discover",
    "tools/list",
    "resources/list",
    "resources/templates/list",
    "prompts/list",
    "tasks/get",
    "tasks/update",
    "tasks/cancel",
];

/// What decides the class of a method and of a tool.
#[derive(Clone, Default)]
pub(crate) struct Classes {
    /// Methods the application registered a handler of its own for.
    pub(crate) application: HashSet<String>,
    /// The tools given a class by name.
    pub(crate) tools: HashMap<String, TaskClass>,
    /// The class of every other tool.
    pub(crate) default_tool: TaskClass,
}

impl Classes {
    /// Returns the class of `method`; `tool` is the tool a `tools/call` names.
    pub(crate) fn of(&self, method: &str, tool: Option<&str>) -> TaskClass {
        if self.application.contains(method) {
            return TaskClass::User;
        }
        match tool {
            Some(name) if method == "tools/call" => self.tool(name),
            _ if CONTROL_METHODS.contains(&method) => TaskClass::Control,
            _ => TaskClass::User,
        }
    }

    /// Returns the class the named tool executes as.
    pub(crate) fn tool(&self, name: &str) -> TaskClass {
        self.tools.get(name).copied().unwrap_or(self.default_tool)
    }
}

/// Runs `work` as a task of `class` where the backend treats that class apart, and in the
/// caller otherwise. Dropping the returned future cancels the work either way.
pub(crate) async fn run_as<T: Send + 'static>(
    class: TaskClass,
    work: impl Future<Output = T> + Send + 'static,
) -> McpResult<T> {
    let Some(runtime) = RuntimeHandle::try_current().filter(|r| r.schedules(class)) else {
        return Ok(work.await);
    };
    // Held while the caller waits, so dropping the caller's future cancels the work.
    let scope = runtime.scope();
    let moved = scope
        .task()
        .class(class)
        .spawn(work.instrument(tracing::Span::current()));
    match moved.await {
        Ok(value) => Ok(value),
        // As it would have unwound had the work stayed here.
        Err(e) if e.is_panic() => std::panic::resume_unwind(e.into_panic()),
        Err(e) => Err(McpError::JsonRpcError {
            code: -32603,
            message: e.to_string(),
            data: None,
        }),
    }
}

/// A method's handler, run as the method's class.
pub(crate) struct Classed<H> {
    pub(crate) class: TaskClass,
    pub(crate) inner: Arc<H>,
}

#[async_trait]
impl<H> JsonRpcHandler for Classed<H>
where
    H: JsonRpcHandler<Error = McpError> + 'static,
{
    type Error = McpError;

    async fn handle(
        &self,
        method: &str,
        params: Option<RequestParams>,
        session: Option<SessionContext>,
    ) -> Result<Value, McpError> {
        if self.class == TaskClass::User {
            return self.inner.handle(method, params, session).await;
        }
        let inner = Arc::clone(&self.inner);
        let method = method.to_string();
        run_as(self.class, async move {
            inner.handle(&method, params, session).await
        })
        .await?
    }

    async fn handle_notification(
        &self,
        method: &str,
        params: Option<RequestParams>,
        session: Option<SessionContext>,
    ) -> Result<(), McpError> {
        self.inner
            .handle_notification(method, params, session)
            .await
    }

    fn supported_methods(&self) -> Vec<String> {
        self.inner.supported_methods()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Answers with the name of the thread it handled the request on.
    struct Where;

    #[async_trait]
    impl JsonRpcHandler for Where {
        type Error = McpError;

        async fn handle(
            &self,
            _method: &str,
            _params: Option<RequestParams>,
            _session: Option<SessionContext>,
        ) -> Result<Value, McpError> {
            let thread = std::thread::current()
                .name()
                .unwrap_or_default()
                .to_string();
            Ok(thread.into())
        }
    }

    #[test]
    fn a_control_method_is_handled_on_a_control_worker() {
        let options = turul_rt_native::Options::new().control_workers(1);
        let runtime = turul_rt_native::Runtime::multi_thread_with(options, 1).unwrap();
        let handled_on = |class| {
            let handler = Classed {
                class,
                inner: Arc::new(Where),
            };
            runtime
                .block_on(async move { handler.handle("tools/list", None, None).await })
                .unwrap()
                .to_string()
        };
        assert!(handled_on(TaskClass::Control).contains("native-control"));
        assert!(!handled_on(TaskClass::User).contains("native-control"));
    }

    #[test]
    #[should_panic(expected = "the tool's own panic")]
    fn a_panic_in_moved_work_reaches_the_caller() {
        let options = turul_rt_native::Options::new().compute_workers(1);
        let runtime = turul_rt_native::Runtime::multi_thread_with(options, 1).unwrap();
        let _ = runtime.block_on(run_as::<()>(TaskClass::Cpu, async {
            panic!("the tool's own panic")
        }));
    }
}
