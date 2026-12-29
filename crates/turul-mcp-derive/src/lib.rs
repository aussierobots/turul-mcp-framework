//! Procedural macros that turn Rust functions and structs into MCP tools, resources
//! and prompts. The JSON schema and the method names are derived from your types.
//!
//! Most users get these macros through [`turul-mcp-server`](https://docs.rs/turul-mcp-server),
//! which re-exports them in its prelude, and do not need to depend on this crate.
//!
//! # Example
//!
//! ```toml
//! [dependencies]
//! turul-mcp-server = "0.4"
//! turul-rt = { version = "0.3", features = ["tokio"] }
//! ```
//!
//! ```rust,no_run
//! use turul_mcp_server::prelude::*;
//!
//! #[mcp_tool(name = "add", description = "Add two numbers")]
//! async fn add(a: f64, b: f64) -> McpResult<f64> {
//!     Ok(a + b)
//! }
//!
//! #[turul_rt::main(backend = "tokio")]
//! async fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     let listener = turul_rt::net::TcpListener::bind("127.0.0.1:8000".parse()?).await?;
//!     let server = McpServer::builder().name("calculator").tool_fn(add).build()?;
//!     let mut running = server.serve(listener).await?;
//!     Err(running.failed().await.into())
//! }
//! ```
//!
//! For a tool that carries state or configuration, derive it on a struct:
//!
//! ```rust,no_run
//! use turul_mcp_server::prelude::*;
//!
//! #[derive(McpTool, Default)]
//! #[tool(name = "greet", description = "Greet someone")]
//! struct Greet {
//!     #[param(description = "Who to greet")]
//!     name: String,
//! }
//!
//! impl Greet {
//!     async fn execute(&self, _session: Option<SessionContext>) -> McpResult<String> {
//!         Ok(format!("Hello, {}!", self.name))
//!     }
//! }
//!
//! # fn build() -> McpResult<()> {
//! let server = McpServer::builder().name("greeter").tool(Greet::default()).build()?;
//! # Ok(())
//! # }
//! ```
//!
//! # Macros
//!
//! | Macro | Defines |
//! |---|---|
//! | `#[mcp_tool]`, `#[derive(McpTool)]`, `tool!` | Tools |
//! | `#[mcp_resource]`, `#[derive(McpResource)]`, `resource!` | Resources |
//! | `#[derive(McpPrompt)]`, `prompt!` | Prompts |
//! | `#[derive(McpCompletion)]`, `completion!` | Completion providers |
//! | `#[derive(McpRoot)]`, `roots!` | Roots |
//! | `#[derive(McpNotification)]`, `notification!` | Notifications |
//! | `schema_for!` | A tool input schema from a type |
//! | `#[derive(McpElicitation)]`, `#[derive(McpSampling)]`, `#[derive(McpLogger)]`, `elicitation!`, `sampling!`, `logging!` | MCP 2025-11-25 only: build with `--no-default-features --features protocol-2025-11-25` |
//!
//! # Where next
//!
//! - [`turul-mcp-server`](https://docs.rs/turul-mcp-server) for the server these macros target
//! - [`turul-mcp-builders`](https://docs.rs/turul-mcp-builders) for tools defined at runtime
//! - [Examples](https://github.com/aussierobots/turul-mcp-framework/tree/main/examples)

use proc_macro::TokenStream;
use syn::{DeriveInput, ItemFn, Meta, Token, parse_macro_input, punctuated::Punctuated};

mod completion_derive;
mod elicitation_derive;
mod logging_derive;
mod macros;
mod notification_derive;
mod prompt_derive;
mod resource_attr;
mod resource_derive;
mod roots_derive;
mod sampling_derive;
mod tool_attr;
mod tool_derive;
mod utils;

#[cfg(test)]
mod tests;

/// Derives `McpTool` for a struct.
///
/// This macro generates a complete McpTool implementation from a struct definition.
///
/// # Attributes
///
/// - `#[tool(name = "...", description = "...", output = Type)]` - Tool metadata and output type
/// - `#[param(description = "...", ...)]` - Parameter descriptions and validation
///
/// # Output Schema Generation
///
/// The framework automatically generates detailed output schemas:
/// - **Primitives** (f64, String, bool): Simple wrapped schemas without requiring JsonSchema
/// - **Self-returning tools**: Automatic struct introspection for detailed schemas
/// - **External structs**: **MUST** have `#[derive(schemars::JsonSchema)]` for detailed schemas
///
/// ## JsonSchema Requirement for Custom Output Types
///
/// When using custom output types (structs/enums), you **MUST** derive `JsonSchema`:
///
/// ```rust,no_run
/// use schemars::JsonSchema;
/// use serde::{Serialize, Deserialize};
/// use turul_mcp_derive::McpTool;
/// use turul_mcp_protocol::McpResult;
///
/// #[derive(Serialize, Deserialize, JsonSchema)]  // ← JsonSchema required!
/// struct MyOutput {
///     field1: String,
///     field2: i32,
///
///     // Optional fields: use skip_serializing_if to omit when None
///     #[serde(skip_serializing_if = "Option::is_none")]
///     field3: Option<String>,
/// }
///
/// #[derive(McpTool, Clone)]
/// #[tool(name = "my_tool", description = "Example", output = MyOutput)]
/// struct MyTool {}
///
/// impl MyTool {
///     async fn execute(&self, _session: Option<turul_mcp_server::SessionContext>) -> McpResult<MyOutput> {
///         Ok(MyOutput { field1: "test".to_string(), field2: 42, field3: None })
///     }
/// }
/// ```
///
/// **Without JsonSchema**, you'll get a compile error:
/// ```text
/// error[E0277]: the trait `schemars::JsonSchema` is not implemented for `MyOutput`
/// ```
///
/// **Solution**: Add `#[derive(schemars::JsonSchema)]` to your output type.
///
/// ## Optional Fields Best Practice
///
/// For `Option<T>` fields, use `#[serde(skip_serializing_if = "Option::is_none")]` to omit
/// the field when None instead of serializing as `null`. This prevents MCP validation errors:
///
/// ```rust,no_run
/// use schemars::JsonSchema;
/// use serde::{Serialize, Deserialize};
///
/// #[derive(Serialize, Deserialize, JsonSchema)]
/// struct Output {
///     required_field: String,
///
///     // ✅ CORRECT: Omit when None
///     #[serde(skip_serializing_if = "Option::is_none")]
///     optional_field: Option<String>,
///
///     // ❌ WRONG: Serializes as null, fails validation
///     // optional_field: Option<String>,
/// }
/// ```
///
/// **Why?** The schema converter extracts type as `"string"` (not nullable) from schemars'
/// `"type": ["string", "null"]`. When the value is `None`, omitting the field passes validation,
/// but serializing as `null` fails because the schema expects a string.
///
/// **Note**: Primitive types (`String`, `i32`, `f64`, `bool`, `Vec<T>`) don't need JsonSchema
///
/// # Example
///
/// ```rust,no_run
/// use turul_mcp_derive::McpTool;
/// use turul_mcp_protocol::McpResult;
/// use turul_mcp_server::SessionContext;
///
/// #[derive(McpTool, Clone)]
/// #[tool(name = "add", description = "Add two numbers")]
/// struct AddTool {
///     #[param(description = "First number")]
///     a: f64,
///     #[param(description = "Second number")]
///     b: f64,
/// }
///
/// impl AddTool {
///     async fn execute(&self, _session: Option<SessionContext>) -> McpResult<f64> {
///         Ok(self.a + self.b)
///     }
/// }
/// ```
#[proc_macro_derive(McpTool, attributes(tool, param))]
pub fn derive_mcp_tool(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    tool_derive::derive_mcp_tool_impl(input)
        .unwrap_or_else(|err| err.to_compile_error())
        .into()
}

/// Turns an async function into an MCP tool definition.
///
/// This macro converts a regular async function into an MCP tool with automatic
/// parameter extraction and schema generation.
///
/// # Example
///
/// ```rust,no_run
/// use turul_mcp_derive::mcp_tool;
/// use turul_mcp_protocol::McpResult;
///
/// #[mcp_tool(name = "multiply", description = "Multiply two numbers")]
/// async fn multiply(
///     #[param(description = "First number")] a: f64,
///     #[param(description = "Second number")] b: f64,
/// ) -> McpResult<String> {
///     Ok(format!("{} × {} = {}", a, b, a * b))
/// }
/// ```
#[proc_macro_attribute]
pub fn mcp_tool(args: TokenStream, input: TokenStream) -> TokenStream {
    let args = parse_macro_input!(args with Punctuated::<Meta, Token![,]>::parse_terminated);
    let input = parse_macro_input!(input as ItemFn);
    tool_attr::mcp_tool_impl(args, input)
        .unwrap_or_else(|err| err.to_compile_error())
        .into()
}

/// Marks parameter metadata inside a function annotated with `#[mcp_tool]`.
///
/// This attribute is consumed by the `#[mcp_tool]` macro and has no effect when used alone.
/// It provides parameter descriptions and constraints for function parameters.
///
/// Must be used within functions annotated with `#[mcp_tool]` to have any effect.
#[proc_macro_attribute]
pub fn param(_args: TokenStream, input: TokenStream) -> TokenStream {
    // This attribute is only processed by the #[mcp_tool] macro
    // When used alone, it just passes through the input unchanged
    input
}

/// Turns an async function into an MCP resource definition.
///
/// This macro automatically generates an MCP resource implementation from an async function.
/// It supports both static and template resources based on the URI pattern.
///
/// # Example
///
/// ```rust,no_run
/// use turul_mcp_derive::mcp_resource;
/// use turul_mcp_protocol::resources::ResourceContent;
/// use turul_mcp_server::McpResult;
///
/// #[mcp_resource(uri = "file:///asx/timeline/{ticker}.json", description = "Timeline for ticker")]
/// async fn ticker_timeline(ticker: String) -> McpResult<Vec<ResourceContent>> {
///     // Implementation
///     Ok(vec![ResourceContent::text(
///         &format!("file:///asx/timeline/{}.json", ticker),
///         &format!("Timeline data for {}", ticker)
///     )])
/// }
/// ```
#[proc_macro_attribute]
pub fn mcp_resource(args: TokenStream, input: TokenStream) -> TokenStream {
    let args = parse_macro_input!(args with Punctuated::<Meta, Token![,]>::parse_terminated);
    let input = parse_macro_input!(input as ItemFn);
    resource_attr::mcp_resource_impl(args, input)
        .unwrap_or_else(|err| err.to_compile_error())
        .into()
}

/// Derives the resource metadata traits for a struct.
///
/// This macro generates the metadata traits only; it does not implement the `McpResource`
/// trait, so the struct must implement `McpResource` (and its `read` method) by hand.
/// The `#[content]` and `#[content_type]` field attributes are accepted but do not generate content.
///
/// # Example
///
/// ```rust,no_run
/// use turul_mcp_derive::McpResource;
/// use async_trait::async_trait;
/// use serde::{Deserialize, Serialize};
/// use turul_mcp_server::{McpResource, McpResult, SessionContext};
/// use turul_mcp_protocol::resources::ResourceContent;
/// use turul_mcp_builders::prelude::HasResourceUri;
/// use serde_json::Value;
///
/// #[derive(McpResource, Clone)]
/// #[resource(name = "config", uri = "file://config.json", description = "Application configuration file")]
/// struct ConfigResource {
///     #[content]
///     #[content_type = "application/json"]
///     data: String,
/// }
///
/// // McpResource trait is automatically implemented with session-aware signature:
/// // async fn read(&self, params: Option<Value>, session: Option<&SessionContext>) -> McpResult<Vec<ResourceContent>>
/// ```
#[proc_macro_derive(
    McpResource,
    attributes(resource, uri, name, description, content, content_type)
)]
pub fn derive_mcp_resource(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    resource_derive::derive_mcp_resource_impl(input)
        .unwrap_or_else(|err| err.to_compile_error())
        .into()
}

/// Creates simple resources with declarative syntax.
///
/// This provides a concise syntax for resource creation.
///
/// # Example
///
/// ```rust,no_run
/// use turul_mcp_derive::resource;
///
/// let config_resource = resource! {
///     uri: "file://config.json",
///     name: "Configuration",
///     description: "Application configuration file",
///     content: |_, _| async {
///         let config = serde_json::json!({
///             "app_name": "Test App",
///             "version": "1.0.0"
///         });
///         Ok(vec![turul_mcp_protocol::resources::ResourceContent::blob(
///             "file://config.json".to_string(),
///             serde_json::to_string_pretty(&config).unwrap(),
///             "application/json".to_string()
///         )])
///     }
/// };
/// ```
#[proc_macro]
pub fn resource(input: TokenStream) -> TokenStream {
    match macros::resource_declarative_impl(input) {
        Ok(tokens) => tokens,
        Err(err) => err.to_compile_error().into(),
    }
}

/// Generates a JSON schema for a Rust type.
///
/// This macro generates a JSON schema definition for any Rust type that implements
/// Serialize. It analyzes the type structure and creates appropriate schema constraints.
///
/// # Example
///
/// ```rust,no_run
/// use turul_mcp_derive::schema_for;
/// use serde::{Serialize, Deserialize};
///
/// #[derive(Serialize, Deserialize)]
/// struct Point {
///     x: f64,
///     y: f64,
/// }
///
/// let schema = schema_for!(Point);
/// ```
#[proc_macro]
pub fn schema_for(input: TokenStream) -> TokenStream {
    match macros::schema_for_impl(input) {
        Ok(tokens) => tokens,
        Err(err) => err.to_compile_error().into(),
    }
}

/// Derives `McpElicitation` for a struct.
///
/// Elicitation is a 2025-11-25 feature; the generated code references types the
/// stateless 2026-07-28 core removes, so the example only compiles under 2025-11-25.
///
/// # Example
///
#[cfg_attr(feature = "protocol-2025-11-25", doc = "```rust")]
#[cfg_attr(not(feature = "protocol-2025-11-25"), doc = "```rust,ignore")]
/// use turul_mcp_derive::McpElicitation;
///
/// #[derive(McpElicitation)]
/// #[elicitation(message = "Please enter your details")]
/// struct UserDetailsElicitation {
///     name: String,
///     email: String,
/// }
/// ```
#[proc_macro_derive(McpElicitation, attributes(elicitation, field))]
pub fn derive_mcp_elicitation(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    elicitation_derive::derive_mcp_elicitation_impl(input)
        .unwrap_or_else(|err| err.to_compile_error())
        .into()
}

/// Derives the prompt metadata traits for a struct.
///
/// This macro does not implement the `McpPrompt` trait; the struct must implement it by hand.
///
/// # Example
///
/// ```rust,no_run
/// use turul_mcp_derive::McpPrompt;
///
/// #[derive(McpPrompt)]
/// #[prompt(name = "code_review", description = "Review code")]
/// struct CodeReviewPrompt {
///     code: String,
///     language: String,
/// }
/// ```
#[proc_macro_derive(McpPrompt, attributes(prompt, argument))]
pub fn derive_mcp_prompt(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    prompt_derive::derive_mcp_prompt_impl(input)
        .unwrap_or_else(|err| err.to_compile_error())
        .into()
}

/// Derives `McpSampling` for a struct.
///
/// Sampling is a 2025-11-25 feature; the generated code references types the
/// stateless 2026-07-28 core removes, so the example only compiles under 2025-11-25.
///
/// # Example
///
#[cfg_attr(feature = "protocol-2025-11-25", doc = "```rust")]
#[cfg_attr(not(feature = "protocol-2025-11-25"), doc = "```rust,ignore")]
/// use turul_mcp_derive::McpSampling;
/// use turul_mcp_protocol::prelude::*;
///
/// #[derive(McpSampling)]
/// #[sampling(model = "claude-3-haiku", temperature = 0.7)]
/// struct TextGenerationSampling {
///     prompt: String,
///     max_tokens: u32,
/// }
/// ```
#[proc_macro_derive(McpSampling, attributes(sampling, config))]
pub fn derive_mcp_sampling(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    sampling_derive::derive_mcp_sampling_impl(input)
        .unwrap_or_else(|err| err.to_compile_error())
        .into()
}

/// Derives `McpCompletion` for a struct.
///
/// # Example
///
/// ```rust,no_run
/// use turul_mcp_derive::McpCompletion;
/// use turul_mcp_builders::prelude::{CompletionDefinition, HasCompletionHandling};
///
/// #[derive(McpCompletion)]
/// #[completion(reference = "prompt://code_assist")]
/// struct CodeCompletionProvider {
///     context: String,
///     cursor_position: usize,
/// }
/// ```
#[proc_macro_derive(McpCompletion, attributes(completion, reference))]
pub fn derive_mcp_completion(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    completion_derive::derive_mcp_completion_impl(input)
        .unwrap_or_else(|err| err.to_compile_error())
        .into()
}

/// Derives `McpLogger` for a struct.
///
/// Logging is a 2025-11-25 feature; the generated code references types the
/// stateless 2026-07-28 core removes, so the example only compiles under 2025-11-25.
///
/// # Example
///
#[cfg_attr(feature = "protocol-2025-11-25", doc = "```rust")]
#[cfg_attr(not(feature = "protocol-2025-11-25"), doc = "```rust,ignore")]
/// use turul_mcp_derive::McpLogger;
/// use turul_mcp_builders::prelude::{HasLoggingMetadata, LoggerDefinition, HasLogLevel};
///
/// #[derive(McpLogger)]
/// #[logger(name = "app_logger", level = "info")]
/// struct ApplicationLogger {
///     format: String,
///     output_path: Option<String>,
/// }
/// ```
#[proc_macro_derive(McpLogger, attributes(logger, level))]
pub fn derive_mcp_logger(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    logging_derive::derive_mcp_logger_impl(input)
        .unwrap_or_else(|err| err.to_compile_error())
        .into()
}

/// Derives `McpRoot` for a struct.
///
/// # Example
///
/// ```rust,no_run
/// use turul_mcp_derive::McpRoot;
/// use turul_mcp_builders::prelude::{HasRootFiltering, HasRootPermissions, RootDefinition, HasRootMetadata};
///
/// #[derive(McpRoot)]
/// #[root(uri = "file:///home/user/project", name = "Project Root")]
/// struct ProjectRoot;
/// ```
#[proc_macro_derive(McpRoot, attributes(root, permission))]
pub fn derive_mcp_root(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    roots_derive::derive_mcp_root_impl(input)
        .unwrap_or_else(|err| err.to_compile_error())
        .into()
}

/// Derives `McpNotification` for a struct.
///
/// ZERO CONFIGURATION - Framework auto-determines method from struct name for MCP spec notifications:
/// - `ProgressNotification` → `"notifications/progress"`
/// - `LoggingMessageNotification` → `"notifications/logging/message"`
/// - `ResourceUpdatedNotification` → `"notifications/resources/updated"`
/// - `ResourceListChangedNotification` → `"notifications/resources/list_changed"`
/// - `ToolListChangedNotification` → `"notifications/tools/list_changed"`
///
/// # Example
///
/// ```rust,no_run
/// use turul_mcp_derive::McpNotification;
///
/// #[derive(McpNotification, Default)]
/// struct ProgressNotification {
///     progress_token: String,
///     progress: u64,
///     total: Option<u64>,
///     message: Option<String>,
/// }
/// ```
#[proc_macro_derive(McpNotification, attributes(notification, payload))]
pub fn derive_mcp_notification(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    notification_derive::derive_mcp_notification_impl(input)
        .unwrap_or_else(|err| err.to_compile_error())
        .into()
}

/// Creates simple tools with declarative syntax.
///
/// This provides the most concise syntax for tool creation.
///
/// # Example
///
/// ```rust,no_run
/// use turul_mcp_derive::tool;
/// use turul_mcp_protocol::prelude::*;
/// use turul_mcp_builders::prelude::*;
///
/// let divide_tool = tool! {
///     name: "divide",
///     description: "Divide two numbers with validation",
///     read_only: false,
///     destructive: false,
///     idempotent: true,
///     params: {
///         a: f64 => "Dividend (first number)",
///         b: f64 => "Divisor (second number)",
///     },
///     execute: |a: f64, b: f64| async move {
///         if b == 0.0 {
///             Err("Division by zero")
///         } else {
///             Ok(format!("{} ÷ {} = {}", a, b, a / b))
///         }
///     }
/// };
/// ```
#[proc_macro]
pub fn tool(input: TokenStream) -> TokenStream {
    match macros::tool_declarative_impl(input) {
        Ok(tokens) => tokens,
        Err(err) => err.to_compile_error().into(),
    }
}

/// Creates simple prompts with declarative syntax.
///
/// This provides a concise syntax for prompt creation.
///
/// # Example
///
/// ```rust,no_run
/// use turul_mcp_derive::prompt;
/// use turul_mcp_protocol::prelude::*;
/// use std::collections::HashMap;
///
/// let code_review_prompt = prompt! {
///     name: "code_review",
///     description: "Review code for quality and best practices",
///     arguments: {
///         code: String => "Code to review",
///         language: String => "Programming language", required,
///     },
///     template: |args: Option<HashMap<String, Value>>| async move {
///         let args = args.unwrap_or_default();
///         let code = args.get("code").and_then(|v| v.as_str()).unwrap_or("");
///         let lang = args.get("language").and_then(|v| v.as_str()).unwrap_or("text");
///
///         Ok::<Vec<PromptMessage>, McpError>(vec![
///             PromptMessage::user_text(format!(
///                 "Please review this {} code for quality, security, and best practices:\n\n```{}\n{}\n```",
///                 lang, lang, code
///             ))
///         ])
///     }
/// };
/// ```
#[proc_macro]
pub fn prompt(input: TokenStream) -> TokenStream {
    match macros::prompt_declarative_impl(input) {
        Ok(tokens) => tokens,
        Err(err) => err.to_compile_error().into(),
    }
}

/// Creates sampling configurations with declarative syntax.
///
/// This provides a concise syntax for sampling configuration.
///
/// Sampling is a 2025-11-25 feature; the generated code references types the
/// stateless 2026-07-28 core removes, so the example only compiles under 2025-11-25.
///
/// # Example
///
#[cfg_attr(feature = "protocol-2025-11-25", doc = "```rust")]
#[cfg_attr(not(feature = "protocol-2025-11-25"), doc = "```rust,ignore")]
/// use turul_mcp_derive::sampling;
/// use turul_mcp_protocol::prelude::*;
///
/// let text_generator = sampling! {
///     max_tokens: 1000,
///     temperature: 0.7,
///     system_prompt: "You are a helpful AI assistant",
///     handler: |request| async move {
///         // Implementation would call actual model API
///         let response_text = "Generated response based on the input";
///         Ok(CreateMessageResult::new(
///             Role::Assistant,
///             ContentBlock::Text {
///                 text: response_text.to_string(),
///                 annotations: None,
///                 meta: None,
///             },
///             "claude-3-haiku"
///         ))
///     }
/// };
/// ```
#[proc_macro]
pub fn sampling(input: TokenStream) -> TokenStream {
    match macros::sampling_declarative_impl(input) {
        Ok(tokens) => tokens,
        Err(err) => err.to_compile_error().into(),
    }
}

/// Creates MCP notifications with concise syntax.
///
/// Supports zero-configuration method generation based on struct name.
///
/// # Example
///
/// ```rust,no_run
/// use turul_mcp_derive::notification;
///
/// notification! {
///     progress {
///         message: String = "Progress message",
///         percent: u32 = "Completion percentage"
///     }
/// };
/// ```
#[proc_macro]
pub fn notification(input: TokenStream) -> TokenStream {
    match macros::notification_declarative_impl(input) {
        Ok(tokens) => tokens,
        Err(err) => err.to_compile_error().into(),
    }
}

/// Creates MCP completion handlers with concise syntax.
///
/// # Example
///
/// ```rust,no_run
/// use turul_mcp_derive::completion;
/// use turul_mcp_builders::prelude::HasCompletionHandling;
///
/// completion! {
///     text_editor {
///         context: String = "Editor context",
///         cursor_position: u32 = "Cursor position"
///     }
/// };
/// ```
#[proc_macro]
pub fn completion(input: TokenStream) -> TokenStream {
    match macros::completion_declarative_impl(input) {
        Ok(tokens) => tokens,
        Err(err) => err.to_compile_error().into(),
    }
}

/// Creates MCP elicitation handlers with concise syntax.
///
/// Elicitation is a 2025-11-25 feature; the generated code references types the
/// stateless 2026-07-28 core removes, so the example only compiles under 2025-11-25.
///
/// # Example
///
#[cfg_attr(feature = "protocol-2025-11-25", doc = "```rust")]
#[cfg_attr(not(feature = "protocol-2025-11-25"), doc = "```rust,ignore")]
/// use turul_mcp_derive::elicitation;
///
/// elicitation! {
///     user_details, "Please provide your information" {
///         name: String = "Full name",
///         email: String = "Email address"
///     }
/// };
/// ```
#[proc_macro]
pub fn elicitation(input: TokenStream) -> TokenStream {
    match macros::elicitation_declarative_impl(input) {
        Ok(tokens) => tokens,
        Err(err) => err.to_compile_error().into(),
    }
}

/// Creates MCP root handlers with concise syntax.
///
/// # Example
///
/// ```rust,no_run
/// use turul_mcp_derive::roots;
/// use turul_mcp_builders::prelude::{RootDefinition, HasRootMetadata, HasRootFiltering, HasRootPermissions};
///
/// roots! {
///     project, "/path/to/project", name = "Project Files", read_only = false
/// };
/// ```
#[proc_macro]
pub fn roots(input: TokenStream) -> TokenStream {
    match macros::roots_declarative_impl(input) {
        Ok(tokens) => tokens,
        Err(err) => err.to_compile_error().into(),
    }
}

/// Creates MCP logging handlers with concise syntax.
///
/// Logging is a 2025-11-25 feature; the generated code references types the
/// stateless 2026-07-28 core removes, so the example only compiles under 2025-11-25.
///
/// # Example
///
#[cfg_attr(feature = "protocol-2025-11-25", doc = "```rust")]
#[cfg_attr(not(feature = "protocol-2025-11-25"), doc = "```rust,ignore")]
/// use turul_mcp_derive::logging;
/// use turul_mcp_protocol::prelude::*;
/// use turul_mcp_builders::prelude::*;
///
/// logging! {
///     file_logger {
///         log_level: String = "Logging level",
///         file_path: String = "Log file path"
///     }
/// };
/// ```
#[proc_macro]
pub fn logging(input: TokenStream) -> TokenStream {
    match macros::logging_declarative_impl(input) {
        Ok(tokens) => tokens,
        Err(err) => err.to_compile_error().into(),
    }
}
