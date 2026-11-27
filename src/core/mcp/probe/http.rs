use super::{Incoming, MAX_FRAME, ProbeResult, TIMEOUT, Transport, exchange, incoming};
use futures_util::StreamExt;
use http_body_util::{BodyExt, LengthLimitError, Limited};
use reqwest::{
    Client, Method, RequestBuilder, Response, StatusCode,
    header::{ACCEPT, CONTENT_TYPE, HeaderValue},
};
use serde_json::{Value, json};
use std::{io, time::Duration};
use tokio::{
    signal::unix::{SignalKind, signal},
    time::{Instant, sleep, timeout_at},
};

const SESSION: &str = "mcp-session-id";
const VERSION: &str = "mcp-protocol-version";
const ACCEPT_BOTH: &str = "application/json, text/event-stream";

pub(super) async fn connect(url: &str) -> ProbeResult<Vec<String>> {
    let deadline = Instant::now() + TIMEOUT;
    let mut interrupt = signal(SignalKind::interrupt()).map_err(|_| "runtime_error")?;
    let mut terminate = signal(SignalKind::terminate()).map_err(|_| "runtime_error")?;
    let client = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .build()
        .map_err(|_| "runtime_error")?;
    let mut rpc = HttpConnection {
        client,
        url,
        session: None,
        version: None,
    };
    let check = async {
        let first = exchange(&mut rpc).await;
        if first == Err("session_expired") {
            // The server discarded the session. Start over without its ID, within the same deadline.
            rpc.session = None;
            rpc.version = None;
            return exchange(&mut rpc).await;
        }
        first
    };
    let result = tokio::select! {
        result = timeout_at(deadline, check) => result.unwrap_or(Err("timeout")),
        _ = interrupt.recv() => Err("cancelled"),
        _ = terminate.recv() => Err("cancelled"),
    };
    if rpc.session.is_some() && Instant::now() < deadline {
        // Termination is best effort. A server may decline DELETE or leave the response open.
        let until = deadline.min(Instant::now() + Duration::from_millis(250));
        let _ = timeout_at(until, rpc.request_to_endpoint(Method::DELETE).send()).await;
    }
    result
}

struct HttpConnection<'a> {
    client: Client,
    url: &'a str,
    session: Option<HeaderValue>,
    version: Option<HeaderValue>,
}

impl HttpConnection<'_> {
    fn request_to_endpoint(&self, method: Method) -> RequestBuilder {
        let mut request = self.client.request(method, self.url);
        if let Some(id) = &self.session {
            request = request.header(SESSION, id);
        }
        if let Some(version) = &self.version {
            request = request.header(VERSION, version);
        }
        request
    }

    async fn send(&self, request: RequestBuilder) -> ProbeResult<Response> {
        let response = request.send().await.map_err(|_| "connection_failed")?;
        match response.status() {
            StatusCode::UNAUTHORIZED => Err("authentication_required"),
            StatusCode::FORBIDDEN => Err("access_denied"),
            StatusCode::NOT_FOUND if self.session.is_some() => Err("session_expired"),
            status if status.is_redirection() => Err("redirect_refused"),
            status if status.is_success() => Ok(response),
            _ => Err("http_error"),
        }
    }

    async fn post(&self, message: &Value) -> ProbeResult<Response> {
        self.send(
            self.request_to_endpoint(Method::POST)
                .header(ACCEPT, ACCEPT_BOTH)
                .json(message),
        )
        .await
    }

    async fn acknowledge(&self, message: &Value) -> ProbeResult<()> {
        let mut response = self.post(message).await?;
        if response.status() != StatusCode::ACCEPTED {
            return Err("protocol_error");
        }
        while let Some(bytes) = response.chunk().await.map_err(|_| "connection_closed")? {
            if !bytes.is_empty() {
                return Err("protocol_error");
            }
        }
        Ok(())
    }

    async fn stream_result(&self, mut response: Response, id: u32) -> ProbeResult<Value> {
        let mut last_id = None;
        let mut delay = Duration::from_millis(250);
        loop {
            if !media_type(&response).eq_ignore_ascii_case("text/event-stream") {
                return Err("unexpected_content_type");
            }
            let body = Limited::new(reqwest::Body::from(response), MAX_FRAME as usize)
                .map_err(io::Error::other);
            let mut events = sse_stream::SseStream::new(body);
            while let Some(event) = events.next().await {
                let event = match event {
                    Ok(event) => event,
                    Err(sse_stream::Error::Body(e)) => {
                        if e.downcast_ref::<io::Error>()
                            .and_then(io::Error::get_ref)
                            .is_some_and(|e| e.is::<LengthLimitError>())
                        {
                            return Err("response_too_large");
                        }
                        break;
                    }
                    Err(_) => return Err("protocol_error"),
                };
                if let Some(id) = event.id {
                    last_id = if id.is_empty() {
                        None
                    } else {
                        Some(HeaderValue::from_str(&id).map_err(|_| "protocol_error")?)
                    };
                }
                if let Some(retry) = event.retry {
                    delay = Duration::from_millis(retry).min(TIMEOUT);
                }
                let Some(data) = event.data.filter(|d| !d.is_empty()) else {
                    continue;
                };
                if event
                    .event
                    .as_deref()
                    .is_some_and(|name| !name.is_empty() && name != "message")
                {
                    continue;
                }
                match incoming(
                    serde_json::from_str(&data).map_err(|_| "protocol_error")?,
                    id,
                )? {
                    Incoming::Result(result) => return Ok(result),
                    Incoming::Reply(reply) => self.acknowledge(&reply).await?,
                    Incoming::Notification => {}
                }
            }
            let cursor = last_id.as_ref().ok_or("connection_closed")?;
            sleep(delay).await;
            response = self
                .send(
                    self.request_to_endpoint(Method::GET)
                        .header(ACCEPT, "text/event-stream")
                        .header("last-event-id", cursor),
                )
                .await?;
        }
    }
}

fn media_type(response: &Response) -> &str {
    response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
}

impl Transport for HttpConnection<'_> {
    async fn request(&mut self, id: u32, method: &str, params: Value) -> ProbeResult<Value> {
        let response = self
            .post(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .await?;
        if matches!(
            response.status(),
            StatusCode::ACCEPTED | StatusCode::NO_CONTENT
        ) {
            return Err("protocol_error");
        }
        if method == "initialize"
            && let Some(session) = response.headers().get(SESSION)
        {
            if session.is_empty() || !session.as_bytes().iter().all(u8::is_ascii_graphic) {
                return Err("protocol_error");
            }
            let mut secret = session.clone();
            secret.set_sensitive(true);
            self.session = Some(secret);
        }
        if media_type(&response).eq_ignore_ascii_case("text/event-stream") {
            return self.stream_result(response, id).await;
        }
        if !media_type(&response).eq_ignore_ascii_case("application/json") {
            return Err("unexpected_content_type");
        }
        let bytes = Limited::new(reqwest::Body::from(response), MAX_FRAME as usize)
            .collect()
            .await
            .map_err(|err| {
                if err.is::<LengthLimitError>() {
                    "response_too_large"
                } else {
                    "connection_closed"
                }
            })?
            .to_bytes();
        match incoming(
            serde_json::from_slice(&bytes).map_err(|_| "protocol_error")?,
            id,
        )? {
            Incoming::Result(result) => Ok(result),
            _ => Err("protocol_error"),
        }
    }

    async fn initialized(&mut self, version: &str) -> ProbeResult<()> {
        // The 2024 revision predates Streamable HTTP.
        if version == "2024-11-05" {
            return Err("unsupported_protocol");
        }
        self.version = Some(HeaderValue::from_str(version).map_err(|_| "unsupported_protocol")?);
        self.acknowledge(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
            .await
    }

    fn sensitive(&self, name: &str) -> bool {
        self.session
            .as_ref()
            .and_then(|id| id.to_str().ok())
            .is_some_and(|id| name.contains(id))
    }
}
