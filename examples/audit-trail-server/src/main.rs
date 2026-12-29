//! # Audit Trail Server Example
//!
//! This example demonstrates a compliance-focused audit trail system using SQLite for persistence.
//! It shows how to log immutable audit events, search audit logs, and generate compliance reports.
//!
//! Attribution is actor-centric: callers pass an explicit `actor`, and each row also
//! records the per-request correlation id. On the 2026-07-28 stateless core there is no
//! client-visible session, so nothing here keys on cross-request session identity.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Row, SqlitePool};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use turul_mcp_derive::McpTool;
use turul_mcp_protocol::{McpError, McpResult};
use turul_mcp_server::{McpServer, SessionContext};
use uuid::Uuid;

/// Global database pool shared by all tools
static DB_POOL: OnceLock<Arc<SqlitePool>> = OnceLock::new();

fn get_db_pool() -> McpResult<&'static Arc<SqlitePool>> {
    DB_POOL
        .get()
        .ok_or_else(|| McpError::tool_execution("Database pool not initialized"))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AuditEvent {
    id: String,
    timestamp: DateTime<Utc>,
    request_id: String,
    event_type: String,
    actor: Option<String>,
    resource: Option<String>,
    action: String,
    result: String,
    metadata: serde_json::Value,
}

/// Initialize SQLite database with audit trail schema
async fn init_database(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        CREATE TABLE IF NOT EXISTS audit_logs (
            id TEXT PRIMARY KEY,
            timestamp TEXT NOT NULL,
            request_id TEXT NOT NULL,
            event_type TEXT NOT NULL,
            actor TEXT,
            resource TEXT,
            action TEXT NOT NULL,
            result TEXT NOT NULL,
            metadata TEXT NOT NULL
        );

        CREATE INDEX IF NOT EXISTS idx_audit_timestamp ON audit_logs(timestamp);
        CREATE INDEX IF NOT EXISTS idx_audit_request ON audit_logs(request_id);
        CREATE INDEX IF NOT EXISTS idx_audit_event_type ON audit_logs(event_type);
        CREATE INDEX IF NOT EXISTS idx_audit_actor ON audit_logs(actor);
        "#,
    )
    .execute(pool)
    .await?;

    Ok(())
}

/// Log an immutable audit event to the database
#[derive(McpTool, Clone, Default, Deserialize)]
#[tool(
    name = "log_audit_event",
    description = "Log an immutable audit event for compliance tracking"
)]
pub struct LogAuditEventTool {
    #[param(
        description = "Type of audit event (ACCESS, MODIFICATION, DELETION, AUTHENTICATION, AUTHORIZATION, SYSTEM)"
    )]
    pub event_type: String,

    #[param(description = "Specific action performed")]
    pub action: String,

    #[param(description = "Result of the action (SUCCESS, FAILURE, PARTIAL)")]
    pub result: String,

    #[param(description = "Optional actor who performed the action", optional)]
    pub actor: Option<String>,

    #[param(description = "Optional resource that was acted upon", optional)]
    pub resource: Option<String>,

    #[param(description = "Optional additional metadata", optional)]
    pub metadata: Option<Value>,
}

impl LogAuditEventTool {
    async fn execute(&self, session: Option<SessionContext>) -> McpResult<Value> {
        let db_pool = get_db_pool()?;
        // Correlation id for this request: the framework's per-request internal
        // context id when present, otherwise a fresh UUID.
        let request_id = session
            .as_ref()
            .map(|s| s.session_id.clone())
            .unwrap_or_else(|| Uuid::now_v7().as_simple().to_string());

        let metadata = self.metadata.clone().unwrap_or(json!({}));

        // Create audit event
        let audit_event = AuditEvent {
            id: Uuid::now_v7().as_simple().to_string(),
            timestamp: Utc::now(),
            request_id,
            event_type: self.event_type.clone(),
            actor: self.actor.clone(),
            resource: self.resource.clone(),
            action: self.action.clone(),
            result: self.result.clone(),
            metadata,
        };

        // Store in database (immutable)
        let db_result = sqlx::query(
            r#"
            INSERT INTO audit_logs (id, timestamp, request_id, event_type, actor, resource, action, result, metadata)
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(&audit_event.id)
        .bind(audit_event.timestamp.to_rfc3339())
        .bind(&audit_event.request_id)
        .bind(&audit_event.event_type)
        .bind(&audit_event.actor)
        .bind(&audit_event.resource)
        .bind(&audit_event.action)
        .bind(&audit_event.result)
        .bind(serde_json::to_string(&audit_event.metadata).unwrap_or_default())
        .execute(&**db_pool)
        .await;

        match db_result {
            Ok(_) => {
                // Request-scoped progress: no-op unless the caller sent a progressToken
                if let Some(session) = &session {
                    session.notify_request_progress(1.0, Some(1.0)).await;
                }

                Ok(json!({
                    "logged": true,
                    "audit_id": audit_event.id,
                    "timestamp": audit_event.timestamp,
                    "event_type": audit_event.event_type,
                    "action": audit_event.action,
                    "result": audit_event.result,
                    "immutable": true,
                    "compliance": "LOGGED"
                }))
            }
            Err(e) => Err(McpError::tool_execution(&format!(
                "Failed to log audit event: {}",
                e
            ))),
        }
    }
}

/// Search audit trail with filters and pagination
#[derive(McpTool, Clone, Default, Deserialize)]
#[tool(
    name = "search_audit_trail",
    description = "Search audit trail with filters and pagination"
)]
pub struct SearchAuditTrailTool {
    #[param(description = "Start time filter (ISO 8601)", optional)]
    pub start_time: Option<String>,

    #[param(description = "End time filter (ISO 8601)", optional)]
    pub end_time: Option<String>,

    #[param(description = "Filter by event type", optional)]
    pub event_type: Option<String>,

    #[param(description = "Filter by actor", optional)]
    pub actor: Option<String>,

    #[param(description = "Filter by resource", optional)]
    pub resource: Option<String>,

    #[param(description = "Maximum results (default: 50, max: 1000)", optional)]
    pub limit: Option<i64>,

    #[param(description = "Results offset for pagination (default: 0)", optional)]
    pub offset: Option<i64>,
}

impl SearchAuditTrailTool {
    async fn execute(&self, _session: Option<SessionContext>) -> McpResult<Value> {
        let db_pool = get_db_pool()?;
        let limit = self.limit.unwrap_or(50).min(1000) as i32;
        let offset = self.offset.unwrap_or(0) as i32;

        // Build dynamic query, binding all user-supplied values as parameters
        let mut query = "SELECT * FROM audit_logs WHERE 1=1".to_string();
        let mut binds: Vec<&str> = Vec::new();

        if let Some(ref start_time) = self.start_time {
            query.push_str(" AND timestamp >= ?");
            binds.push(start_time);
        }
        if let Some(ref end_time) = self.end_time {
            query.push_str(" AND timestamp <= ?");
            binds.push(end_time);
        }
        if let Some(ref event_type) = self.event_type {
            query.push_str(" AND event_type = ?");
            binds.push(event_type);
        }
        if let Some(ref actor) = self.actor {
            query.push_str(" AND actor = ?");
            binds.push(actor);
        }
        if let Some(ref resource) = self.resource {
            query.push_str(" AND resource = ?");
            binds.push(resource);
        }
        query.push_str(" ORDER BY timestamp DESC LIMIT ? OFFSET ?");

        let mut q = sqlx::query(sqlx::AssertSqlSafe(query));
        for b in binds {
            q = q.bind(b);
        }
        let rows = q
            .bind(limit)
            .bind(offset)
            .fetch_all(&**db_pool)
            .await
            .map_err(|e| McpError::tool_execution(&format!("Database query failed: {}", e)))?;

        let audit_events: Vec<Value> = rows
            .iter()
            .map(|row| {
                let timestamp_str: String = row.get("timestamp");
                let metadata_str: String = row.get("metadata");

                json!({
                    "id": row.get::<String, _>("id"),
                    "timestamp": timestamp_str,
                    "request_id": row.get::<String, _>("request_id"),
                    "event_type": row.get::<String, _>("event_type"),
                    "actor": row.get::<Option<String>, _>("actor"),
                    "resource": row.get::<Option<String>, _>("resource"),
                    "action": row.get::<String, _>("action"),
                    "result": row.get::<String, _>("result"),
                    "metadata": serde_json::from_str::<Value>(&metadata_str).unwrap_or(json!({}))
                })
            })
            .collect();

        // Get total count for pagination
        let total_row = sqlx::query("SELECT COUNT(*) as total FROM audit_logs WHERE 1=1")
            .fetch_one(&**db_pool)
            .await
            .map_err(|e| McpError::tool_execution(&format!("Count query failed: {}", e)))?;
        let total: i32 = total_row.get("total");

        Ok(json!({
            "results": audit_events,
            "pagination": {
                "total": total,
                "limit": limit,
                "offset": offset,
                "has_more": offset + limit < total
            },
            "search_criteria": {
                "start_time": self.start_time,
                "end_time": self.end_time,
                "event_type": self.event_type,
                "actor": self.actor,
                "resource": self.resource,
                "limit": limit,
                "offset": offset
            }
        }))
    }
}

/// Generate compliance report with audit statistics
#[derive(McpTool, Clone, Default, Deserialize)]
#[tool(
    name = "generate_compliance_report",
    description = "Generate compliance report with audit trail statistics"
)]
pub struct GenerateComplianceReportTool {
    #[param(description = "Type of compliance report (SUMMARY, DETAILED, COMPLIANCE)")]
    pub report_type: String,

    #[param(description = "Start date for report (ISO 8601)", optional)]
    pub start_date: Option<String>,

    #[param(description = "End date for report (ISO 8601)", optional)]
    pub end_date: Option<String>,
}

impl GenerateComplianceReportTool {
    async fn execute(&self, _session: Option<SessionContext>) -> McpResult<Value> {
        let db_pool = get_db_pool()?;

        // Build time filter as bind placeholders (values never interpolated into SQL)
        let mut time_filter = String::new();
        let mut time_binds: Vec<&str> = Vec::new();
        if let Some(ref start_date) = self.start_date {
            time_filter.push_str(" AND timestamp >= ?");
            time_binds.push(start_date);
        }
        if let Some(ref end_date) = self.end_date {
            time_filter.push_str(" AND timestamp <= ?");
            time_binds.push(end_date);
        }

        // Get total event counts by type
        let event_counts_query = format!(
            "SELECT event_type, COUNT(*) as count FROM audit_logs WHERE 1=1 {} GROUP BY event_type",
            time_filter
        );
        let mut event_q = sqlx::query(sqlx::AssertSqlSafe(event_counts_query));
        for b in &time_binds {
            event_q = event_q.bind(*b);
        }
        let event_rows = event_q
            .fetch_all(&**db_pool)
            .await
            .map_err(|e| McpError::tool_execution(&format!("Event counts query failed: {}", e)))?;

        let event_counts: HashMap<String, i32> = event_rows
            .iter()
            .map(|row| {
                (
                    row.get::<String, _>("event_type"),
                    row.get::<i32, _>("count"),
                )
            })
            .collect();

        // Get result counts
        let result_counts_query = format!(
            "SELECT result, COUNT(*) as count FROM audit_logs WHERE 1=1 {} GROUP BY result",
            time_filter
        );
        let mut result_q = sqlx::query(sqlx::AssertSqlSafe(result_counts_query));
        for b in &time_binds {
            result_q = result_q.bind(*b);
        }
        let result_rows = result_q
            .fetch_all(&**db_pool)
            .await
            .map_err(|e| McpError::tool_execution(&format!("Result counts query failed: {}", e)))?;

        let result_counts: HashMap<String, i32> = result_rows
            .iter()
            .map(|row| (row.get::<String, _>("result"), row.get::<i32, _>("count")))
            .collect();

        // Actor-centric statistics (attribution comes from the explicit actor param)
        let actor_stats_query = format!(
            "SELECT COUNT(DISTINCT actor) as unique_actors, COUNT(*) as total_events FROM audit_logs WHERE 1=1 {}",
            time_filter
        );
        let mut stats_q = sqlx::query(sqlx::AssertSqlSafe(actor_stats_query));
        for b in &time_binds {
            stats_q = stats_q.bind(*b);
        }
        let stats_row = stats_q
            .fetch_one(&**db_pool)
            .await
            .map_err(|e| McpError::tool_execution(&format!("Actor stats query failed: {}", e)))?;

        let unique_actors: i32 = stats_row.get("unique_actors");
        let total_events: i32 = stats_row.get("total_events");

        let report = match self.report_type.as_str() {
            "SUMMARY" => json!({
                "report_type": "SUMMARY",
                "generated_at": Utc::now(),
                "period": {
                    "start_date": self.start_date,
                    "end_date": self.end_date
                },
                "summary": {
                    "total_events": total_events,
                    "unique_actors": unique_actors,
                    "events_per_actor": if unique_actors > 0 { total_events as f64 / unique_actors as f64 } else { 0.0 },
                    "success_rate": *result_counts.get("SUCCESS").unwrap_or(&0) as f64 / total_events.max(1) as f64 * 100.0
                }
            }),
            "DETAILED" => json!({
                "report_type": "DETAILED",
                "generated_at": Utc::now(),
                "period": {
                    "start_date": self.start_date,
                    "end_date": self.end_date
                },
                "statistics": {
                    "total_events": total_events,
                    "unique_actors": unique_actors,
                    "event_types": event_counts,
                    "results": result_counts
                }
            }),
            "COMPLIANCE" => json!({
                "report_type": "COMPLIANCE",
                "generated_at": Utc::now(),
                "period": {
                    "start_date": self.start_date,
                    "end_date": self.end_date
                },
                "compliance_status": {
                    "audit_logging_enabled": true,
                    "immutable_records": true,
                    "retention_policy": "Indefinite",
                    "total_audit_events": total_events,
                    "failed_operations_logged": result_counts.contains_key("FAILURE"),
                    "success_rate_percent": *result_counts.get("SUCCESS").unwrap_or(&0) as f64 / total_events.max(1) as f64 * 100.0
                },
                "recommendations": if result_counts.get("FAILURE").unwrap_or(&0) > &0 {
                    vec!["Review failed operations for security concerns"]
                } else {
                    vec!["Audit trail is healthy"]
                }
            }),
            _ => {
                return Err(McpError::invalid_param_type(
                    "report_type",
                    "SUMMARY|DETAILED|COMPLIANCE",
                    &self.report_type,
                ));
            }
        };

        Ok(report)
    }
}

#[turul_rt::main(backend = "tokio")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .init();

    println!("Starting Audit Trail MCP Server with SQLite persistence");

    // Initialize SQLite database with create mode
    let db_url = "sqlite://audit_trail.db?mode=rwc";
    let pool = SqlitePool::connect(db_url).await.map_err(|e| {
        eprintln!("Failed to connect to SQLite database: {}", e);
        e
    })?;
    init_database(&pool).await?;
    let db_pool = Arc::new(pool);

    // Set global database pool
    DB_POOL.set(db_pool).expect("DB_POOL already initialized");

    let server = McpServer::builder()
        .name("audit-trail-server")
        .version(env!("CARGO_PKG_VERSION"))
        .title("Audit Trail Server")
        .instructions(
            "This server provides compliance-focused audit trail logging with SQLite persistence.",
        )
        .tool(LogAuditEventTool::default())
        .tool(SearchAuditTrailTool::default())
        .tool(GenerateComplianceReportTool::default())
        .build()?;

    println!("Audit trail server running at: http://127.0.0.1:8009/mcp");
    println!("SQLite database: audit_trail.db");
    println!("\nAvailable tools:");
    println!("  - log_audit_event: Log immutable compliance audit events");
    println!("  - search_audit_trail: Search audit logs with filters");
    println!("  - generate_compliance_report: Generate compliance reports");
    println!("\nExample usage:");
    println!(
        "  1. log_audit_event(event_type='ACCESS', action='login', result='SUCCESS', actor='user123')"
    );
    println!("  2. search_audit_trail(event_type='ACCESS', limit=10)");
    println!("  3. generate_compliance_report(report_type='SUMMARY')");

    let mut running = server
        .serve(turul_rt::net::TcpListener::bind("127.0.0.1:8009".parse()?).await?)
        .await?;
    Err(running.failed().await.into())
}
