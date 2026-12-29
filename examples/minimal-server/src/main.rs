//! # Truly Minimal MCP Server
//!
//! This is the simplest possible MCP server - just one function with the #[mcp_tool] attribute.
//! Perfect for getting started and understanding the basics.

use turul_mcp_derive::mcp_tool;
use turul_mcp_server::prelude::*;

/// The simplest possible MCP tool - just echo back the input text
#[mcp_tool(name = "echo", description = "Echo back the input text")]
async fn echo(#[param(description = "Text to echo back")] text: String) -> McpResult<String> {
    Ok(format!("Echo: {}", text))
}

#[turul_rt::main(backend = "tokio")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Initialize basic logging
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .init();

    // Parse optional --port flag (default: 8641)
    let mut port: u16 = 8641;
    let args: Vec<String> = std::env::args().collect();
    for i in 0..args.len() {
        if args[i] == "--port"
            && let Some(p) = args.get(i + 1)
        {
            port = p.parse()?;
        }
    }

    let listener = turul_rt::net::TcpListener::bind(([127, 0, 0, 1], port).into()).await?;
    let addr = listener.local_addr()?;
    println!("MCP_LISTEN_ADDR={addr}");

    println!("Starting Truly Minimal MCP Server");

    // Create the simplest possible MCP server - just name, version, and one function tool
    let server = McpServer::builder()
        .name("minimal-server") // Required: Server name
        .version(env!("CARGO_PKG_VERSION")) // Required: Server version
        .tool_fn(echo) // Use function name directly
        .build()?;

    println!("Minimal MCP server running at: http://{}/mcp", addr);
    println!("This server has ONE tool: echo");

    let mut running = server.serve(listener).await?;
    Err(running.failed().await.into())
}
