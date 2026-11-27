// A check only negotiates the connection and reads the paginated tool catalog.
mod http;

use super::{Definition, StdioDefinition};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    path::Path,
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{ChildStdin, ChildStdout, Command},
    signal::unix::{SignalKind, signal},
    time::timeout,
};

const TIMEOUT: Duration = Duration::from_secs(10);
const MAX_FRAME: u64 = 4 * 1024 * 1024;
const PROTOCOLS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
type ProbeResult<T> = std::result::Result<T, &'static str>;

#[derive(Serialize, Deserialize)]
pub struct Observation {
    pub outcome: String,
    pub authentication: String,
    pub tools: Vec<String>,
}

pub type Environment = BTreeMap<String, OsString>;

pub fn environment(def: &Definition) -> Environment {
    let names: &[&str] = match def {
        Definition::Stdio(_) => &["PATH", "HOME", "LANG", "TMPDIR"],
        Definition::Http(_) => &[
            "HTTP_PROXY",
            "http_proxy",
            "HTTPS_PROXY",
            "https_proxy",
            "ALL_PROXY",
            "all_proxy",
            "NO_PROXY",
            "no_proxy",
            "REQUEST_METHOD",
        ],
    };
    names
        .iter()
        .copied()
        .chain(
            def.stdio()
                .into_iter()
                .flat_map(|s| s.env_vars.iter().map(String::as_str)),
        )
        .filter_map(|name| std::env::var_os(name).map(|value| (name.to_owned(), value)))
        .collect()
}

pub fn run(project: &Path, def: &Definition, env: &Environment) -> Observation {
    let result = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "runtime_error")
        .and_then(|rt| {
            let outcome = rt.block_on(async {
                match def {
                    Definition::Stdio(stdio) => connect(project, stdio, env).await,
                    Definition::Http(http) => http::connect(&http.url).await,
                }
            });
            // A blocking OS DNS lookup may outlive a cancelled HTTP request.
            rt.shutdown_background();
            outcome
        });
    let (outcome, authentication, tools) = match result {
        Ok(names) => ("success", "tool_list_accessible", names),
        Err("authentication_required") => (
            "authentication_required",
            "authentication_required",
            Vec::new(),
        ),
        Err("access_denied") => ("access_denied", "access_denied", Vec::new()),
        Err(reason) => (reason, "not_established", Vec::new()),
    };
    Observation {
        outcome: outcome.into(),
        authentication: authentication.into(),
        tools,
    }
}

async fn connect(
    project: &Path,
    def: &StdioDefinition,
    env: &Environment,
) -> ProbeResult<Vec<String>> {
    if def.env_vars.iter().any(|name| !env.contains_key(name)) {
        return Err("missing_environment_variable");
    }
    let mut interrupt = signal(SignalKind::interrupt()).map_err(|_| "runtime_error")?;
    let mut terminate = signal(SignalKind::terminate()).map_err(|_| "runtime_error")?;
    let mut child = Command::new(&def.command)
        .args(&def.args)
        .current_dir(project)
        .env_clear()
        .envs(env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| "could_not_start")?;
    let pid = child.id().expect("spawned MCP server");
    let input = child.stdin.take().expect("piped MCP stdin");
    let output = child.stdout.take().expect("piped MCP stdout");
    let mut rpc = StdioConnection {
        input,
        output: BufReader::new(output),
        def,
        env,
    };
    let result = tokio::select! {
        result = timeout(TIMEOUT, exchange(&mut rpc)) => result.unwrap_or(Err("timeout")),
        _ = interrupt.recv() => Err("cancelled"),
        _ = terminate.recv() => Err("cancelled"),
    };
    drop(rpc);
    // The exchange has closed stdin. The child has not been reaped, so its process
    // group id cannot be reused while we terminate any helpers it left behind.
    if result.is_ok() {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    unsafe {
        libc::kill(-(pid as i32), libc::SIGKILL);
    }
    child.wait().await.map_err(|_| "shutdown_failed")?;
    result
}

trait Transport {
    async fn request(&mut self, id: u32, method: &str, params: Value) -> ProbeResult<Value>;
    async fn initialized(&mut self, version: &str) -> ProbeResult<()>;
    fn sensitive(&self, name: &str) -> bool;
}

struct StdioConnection<'a> {
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    def: &'a StdioDefinition,
    env: &'a Environment,
}

impl StdioConnection<'_> {
    async fn send(&mut self, message: Value) -> ProbeResult<()> {
        let mut frame = serde_json::to_vec(&message).map_err(|_| "protocol_error")?;
        frame.push(b'\n');
        self.input
            .write_all(&frame)
            .await
            .map_err(|_| "connection_closed")
    }
}

impl Transport for StdioConnection<'_> {
    async fn initialized(&mut self, _: &str) -> ProbeResult<()> {
        self.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
            .await
    }

    fn sensitive(&self, name: &str) -> bool {
        self.def
            .env_vars
            .iter()
            .filter_map(|key| self.env.get(key)?.to_str())
            .any(|value| !value.is_empty() && name.contains(value))
    }

    async fn request(&mut self, id: u32, method: &str, params: Value) -> ProbeResult<Value> {
        self.send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .await?;
        // Use a bounded line reader even for malformed output with no newline.
        loop {
            let mut frame = Vec::new();
            (&mut self.output)
                .take(MAX_FRAME + 1)
                .read_until(b'\n', &mut frame)
                .await
                .map_err(|_| "connection_closed")?;
            if frame.is_empty() {
                return Err("connection_closed");
            }
            if frame.len() as u64 > MAX_FRAME {
                return Err("response_too_large");
            }
            let msg: Value = serde_json::from_slice(&frame).map_err(|_| "protocol_error")?;
            match incoming(msg, id)? {
                Incoming::Result(result) => return Ok(result),
                Incoming::Reply(reply) => self.send(reply).await?,
                Incoming::Notification => {}
            }
        }
    }
}

enum Incoming {
    Result(Value),
    Reply(Value),
    Notification,
}

fn incoming(mut msg: Value, id: u32) -> ProbeResult<Incoming> {
    if msg["jsonrpc"] != "2.0" {
        return Err("protocol_error");
    }
    if let Some(method) = msg.get("method") {
        let method = method.as_str().ok_or("protocol_error")?;
        if msg.get("result").is_some() || msg.get("error").is_some() {
            return Err("protocol_error");
        }
        let Some(peer_id) = msg.get("id") else {
            return Ok(Incoming::Notification);
        };
        if !peer_id.is_string() && !peer_id.is_number() {
            return Err("protocol_error");
        }
        let reply = if method == "ping" {
            json!({"jsonrpc":"2.0","id":peer_id,"result":{}})
        } else {
            json!({"jsonrpc":"2.0","id":peer_id,"error":{"code":-32601,"message":"Method not found"}})
        };
        return Ok(Incoming::Reply(reply));
    }
    if msg["id"] != id {
        return Err("protocol_error");
    }
    if let Some(error) = msg.get("error") {
        // URL elicitation can serve purposes besides authentication.
        return Err(if error["code"] == -32042 {
            "url_elicitation_required"
        } else {
            "server_error"
        });
    }
    Ok(Incoming::Result(
        msg.get_mut("result").ok_or("protocol_error")?.take(),
    ))
}

async fn exchange(rpc: &mut impl Transport) -> ProbeResult<Vec<String>> {
    let hello = rpc
        .request(
            1,
            "initialize",
            json!({
                "protocolVersion": PROTOCOLS[0], "capabilities": {},
                "clientInfo": {"name":"hat","version":env!("CARGO_PKG_VERSION")}
            }),
        )
        .await?;
    let version = hello["protocolVersion"]
        .as_str()
        .filter(|v| PROTOCOLS.contains(v))
        .ok_or("unsupported_protocol")?;
    if !hello["serverInfo"]["name"].is_string() || !hello["serverInfo"]["version"].is_string() {
        return Err("protocol_error");
    }
    rpc.initialized(version).await?;
    if !hello["capabilities"]["tools"].is_object() {
        return Err("tools_not_supported");
    }
    let mut tools = Vec::new();
    let mut cursors = BTreeSet::new();
    let mut params = json!({});
    for id in 2..258 {
        let page = rpc.request(id, "tools/list", params).await?;
        for tool in page["tools"].as_array().ok_or("protocol_error")? {
            let name = tool["name"].as_str().ok_or("protocol_error")?;
            if name.is_empty()
                || name.len() > 128
                || name.chars().any(char::is_control)
                || !tool["inputSchema"].is_object()
                || tools.len() >= 8192
            {
                return Err("invalid_tool_list");
            }
            // Never copy a referenced credential echoed by a server into the record.
            tools.push(
                if rpc.sensitive(name) {
                    "[redacted]"
                } else {
                    name
                }
                .to_owned(),
            );
        }
        let Some(cursor) = page.get("nextCursor") else {
            return Ok(tools);
        };
        let cursor = cursor
            .as_str()
            .filter(|s| s.len() <= 8192)
            .ok_or("protocol_error")?;
        if !cursors.insert(cursor.to_owned()) {
            return Err("invalid_pagination");
        }
        params = json!({"cursor":cursor});
    }
    Err("too_many_pages")
}
