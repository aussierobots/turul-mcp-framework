//! Measures what a fixed-rate HTTP load generator cannot. Prints one JSON object.
//!
//! - `bench-load cancel URL COUNT`: from closing a response stream until its handler is dropped.
//! - `bench-load listen URL LISTENERS COUNT`: from sending a notification until each listener reads it.
//! - `bench-load client URL WORKERS RATE SECONDS`: `turul-mcp-client` calling `echo` at a fixed rate.
//!
//! Any wrong reply ends the run with an error.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use futures::StreamExt;
use futures::future::try_join_all;
use reqwest::Response;
use serde_json::{Value, json};
use tokio::time::Instant;
use turul_mcp_bench::wall_us;

type Outcome<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

fn percentiles(mut times: Vec<u64>) -> Value {
    times.sort_unstable();
    let at = |q: f64| times[((times.len() - 1) as f64 * q).round() as usize];
    json!({ "count": times.len(), "p50_us": at(0.5), "p99_us": at(0.99) })
}

async fn post(http: &reqwest::Client, url: &str, method: &str, params: Value) -> Outcome<Response> {
    let mut params = params;
    params["_meta"]["io.modelcontextprotocol/protocolVersion"] = json!("2026-07-28");
    params["_meta"]["io.modelcontextprotocol/clientInfo"] =
        json!({ "name": "bench-load", "version": "0" });
    params["_meta"]["io.modelcontextprotocol/clientCapabilities"] = json!({});
    let mut request = http
        .post(url)
        .header("Accept", "application/json, text/event-stream")
        .header("MCP-Protocol-Version", "2026-07-28")
        .header("Mcp-Method", method);
    if let Some(name) = params["name"].as_str() {
        request = request.header("Mcp-Name", name);
    }
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
    Ok(request.json(&body).send().await?.error_for_status()?)
}

/// The messages of one server-sent event stream.
struct Events {
    response: Response,
    buffer: Vec<u8>,
}

impl Events {
    fn new(response: Response) -> Self {
        Self {
            response,
            buffer: Vec::new(),
        }
    }

    async fn next(&mut self) -> Outcome<Value> {
        loop {
            if let Some(end) = self.buffer.windows(2).position(|w| w == b"\n\n") {
                let event: Vec<u8> = self.buffer.drain(..end + 2).collect();
                let data = std::str::from_utf8(&event)?
                    .lines()
                    .find_map(|line| line.strip_prefix("data:"));
                if let Some(data) = data {
                    return Ok(serde_json::from_str(data)?);
                }
                continue;
            }
            let chunk = self.response.chunk().await?.ok_or("the stream ended")?;
            self.buffer.extend_from_slice(&chunk);
        }
    }
}

async fn cancel(url: &str, count: usize) -> Outcome<Value> {
    let mut closed = Vec::with_capacity(count);
    for i in 0..count {
        // A client of its own, so that dropping the response closes the connection.
        let http = reqwest::Client::new();
        let nonce = format!("n-{i}");
        let params = json!({ "name": "wait", "arguments": { "nonce": nonce },
                             "_meta": { "progressToken": nonce } });
        let mut events = Events::new(post(&http, url, "tools/call", params).await?);
        let running = events.next().await?;
        if running["method"] != "notifications/progress" {
            return Err(format!("wanted progress, found {running}").into());
        }
        closed.push((nonce, wall_us()));
        drop(events);
        drop(http);
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    let params = json!({ "name": "dropped", "arguments": {} });
    let reply: Value = post(&reqwest::Client::new(), url, "tools/call", params)
        .await?
        .json()
        .await?;
    let text = reply["result"]["content"][0]["text"]
        .as_str()
        .ok_or_else(|| format!("no drop times: {reply}"))?;
    let dropped: Value = serde_json::from_str(text)?;
    let times = closed
        .iter()
        .map(|(nonce, at)| {
            dropped[nonce]
                .as_u64()
                .map(|then| then.saturating_sub(*at))
                .ok_or_else(|| format!("{nonce} was never cancelled").into())
        })
        .collect::<Outcome<Vec<u64>>>()?;
    Ok(percentiles(times))
}

async fn listen(url: &str, listeners: usize, count: usize) -> Outcome<Value> {
    let http = reqwest::Client::new();
    let streams = try_join_all((0..listeners).map(|_| {
        let http = http.clone();
        async move {
            let params = json!({ "notifications": { "toolsListChanged": true } });
            let mut events = Events::new(post(&http, url, "subscriptions/listen", params).await?);
            let first = events.next().await?;
            if first["method"] != "notifications/subscriptions/acknowledged" {
                return Err(format!("wanted the acknowledgement, found {first}").into());
            }
            Outcome::Ok(events)
        }
    }))
    .await?;
    let readers = streams.into_iter().map(|mut events| {
        tokio::spawn(async move {
            let mut times = Vec::with_capacity(count);
            while times.len() < count {
                let event = events.next().await?;
                let sent = event["params"]["sentUs"]
                    .as_u64()
                    .ok_or_else(|| format!("an unstamped event: {event}"))?;
                times.push(wall_us().saturating_sub(sent));
            }
            Outcome::Ok(times)
        })
    });
    let readers: Vec<_> = readers.collect();
    for _ in 0..count {
        let params = json!({ "name": "broadcast", "arguments": {} });
        post(&http, url, "tools/call", params)
            .await?
            .bytes()
            .await?;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let mut times = Vec::with_capacity(listeners * count);
    for reader in readers {
        times.extend(tokio::time::timeout(Duration::from_secs(5), reader).await???);
    }
    Ok(percentiles(times))
}

/// User and system time of this process, in microseconds. A tick is 10 ms on Linux.
fn own_cpu_us() -> Outcome<u64> {
    let stat = std::fs::read_to_string("/proc/self/stat")?;
    let fields = stat.rsplit(')').next().unwrap_or_default();
    let ticks: u64 = fields
        .split_whitespace()
        .skip(11)
        .take(2)
        .map(str::parse::<u64>)
        .sum::<Result<_, _>>()?;
    Ok(ticks * 10_000)
}

async fn client(url: &str, workers: usize, rate: f64, seconds: f64) -> Outcome<Value> {
    let clients = try_join_all((0..workers).map(|_| async move {
        let transport = Box::new(turul_mcp_client::transport::HttpTransport::new(url)?);
        let client = turul_mcp_client::McpClient::new(transport, Default::default());
        client.connect().await?;
        for _ in 0..50 {
            client.call_tool("echo", json!({ "text": "warm" })).await?;
        }
        Outcome::Ok(client)
    }))
    .await?;
    let total = (rate * seconds) as u64;
    let next = Arc::new(AtomicU64::new(0));
    let cpu_before = own_cpu_us()?;
    let began = Instant::now();
    let calls: Vec<_> = clients
        .into_iter()
        .map(|client| {
            let next = Arc::clone(&next);
            tokio::spawn(async move {
                let mut times = Vec::new();
                loop {
                    let call = next.fetch_add(1, Ordering::Relaxed);
                    if call >= total {
                        return Outcome::Ok(times);
                    }
                    // A call that starts late is timed from when it was due, so that a stall
                    // counts against every call it delays. One that is early sleeps first,
                    // and the timer's own lateness is not counted.
                    let mut start = began + Duration::from_secs_f64(call as f64 / rate);
                    if start > Instant::now() {
                        tokio::time::sleep_until(start).await;
                        start = Instant::now();
                    }
                    let text = format!("t-{call}");
                    let result = client.call_tool("echo", json!({ "text": text })).await?;
                    let reply = serde_json::to_value(&result)?;
                    if !reply["content"][0]["text"]
                        .as_str()
                        .is_some_and(|t| t.contains(&text))
                    {
                        return Err(format!("wanted {text}, found {reply}").into());
                    }
                    times.push(start.elapsed().as_micros() as u64);
                }
            })
        })
        .collect();
    let mut times = Vec::with_capacity(total as usize);
    let mut calls = futures::stream::iter(calls).buffer_unordered(workers);
    while let Some(done) = calls.next().await {
        times.extend(done??);
    }
    let elapsed = began.elapsed().as_secs_f64();
    let cpu = own_cpu_us()? - cpu_before;
    let mut row = percentiles(times);
    row["achieved_per_s"] = json!(total as f64 / elapsed);
    row["cpu_us_per_op"] = json!(cpu as f64 / total as f64);
    Ok(row)
}

#[tokio::main]
async fn main() -> Outcome<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let row = match args[..] {
        ["cancel", url, count] => cancel(url, count.parse()?).await?,
        ["listen", url, listeners, count] => {
            listen(url, listeners.parse()?, count.parse()?).await?
        }
        ["client", url, workers, rate, seconds] => {
            client(url, workers.parse()?, rate.parse()?, seconds.parse()?).await?
        }
        _ => return Err("usage: bench-load cancel|listen|client URL ...".into()),
    };
    println!("{row}");
    Ok(())
}
