use super::{rpc, schema::MAX_FRAME, *};
use bytes::Bytes;
use http::{Method, Request, Response, StatusCode, header};
use http_body_util::{BodyExt, Full, Limited, StreamBody, combinators::UnsyncBoxBody};
use hyper::{
    body::{Frame, Incoming},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use std::{convert::Infallible, io, net::SocketAddr};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpListener,
    sync::{Semaphore, mpsc},
};

type Body = UnsyncBoxBody<Bytes, Infallible>;
fn response(status: StatusCode, body: Body, content: &'static str) -> Response<Body> {
    let mut r = Response::new(body);
    *r.status_mut() = status;
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        content
            .parse()
            .unwrap_or(header::HeaderValue::from_static("application/json")),
    );
    r.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    r
}
fn plain(status: StatusCode, payload: Value) -> Response<Body> {
    response(
        status,
        Full::new(Bytes::from(payload.to_string())).boxed_unsync(),
        "application/json",
    )
}
fn header_is_single<'a>(req: &'a Request<Incoming>, name: &str) -> Option<&'a str> {
    let mut values = req.headers().get_all(name).iter();
    let value = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(value)
}
fn accept_both(req: &Request<Incoming>) -> bool {
    let mut json = false;
    let mut stream = false;
    for value in req.headers().get_all(header::ACCEPT) {
        if let Ok(s) = value.to_str() {
            for kind in s.split(',').map(str::trim) {
                match kind {
                    "application/json" => json = true,
                    "text/event-stream" => stream = true,
                    _ => {}
                }
            }
        }
    }
    json && stream
}
fn tool_header(s: &str) -> Option<String> {
    if let Some(payload) = s
        .strip_prefix("=?base64?")
        .and_then(|s| s.strip_suffix("?="))
    {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(payload)
            .ok()?;
        String::from_utf8(bytes).ok()
    } else {
        Some(s.to_owned())
    }
}
struct HttpState {
    service: Arc<DecisionService>,
    caller: Caller,
    token: blake3::Hash,
    address: SocketAddr,
    requests: Arc<Semaphore>,
}
struct CancelGuard(Option<CallCancel>);
impl Drop for CancelGuard {
    fn drop(&mut self) {
        if let Some(token) = &self.0 {
            token.cancel()
        }
    }
}

async fn handle(req: Request<Incoming>, state: Arc<HttpState>) -> Response<Body> {
    if req.uri().path() != "/mcp" || req.uri().query().is_some() {
        return plain(StatusCode::NOT_FOUND, Value::Null);
    }
    if req.method() != Method::POST {
        return plain(StatusCode::METHOD_NOT_ALLOWED, Value::Null);
    }
    let allowed = [
        state.address.to_string(),
        format!("localhost:{}", state.address.port()),
    ];
    if !header_is_single(&req, "host").is_some_and(|host| allowed.iter().any(|a| a == host))
        || (req.headers().contains_key(header::ORIGIN)
            && !header_is_single(&req, "origin")
                .is_some_and(|origin| allowed.iter().any(|a| origin == format!("http://{a}"))))
    {
        return plain(StatusCode::FORBIDDEN, Value::Null);
    }
    if !header_is_single(&req, "authorization")
        .and_then(|s| s.strip_prefix("Bearer "))
        .is_some_and(|secret| blake3::hash(secret.as_bytes()) == state.token)
    {
        let mut r = plain(StatusCode::UNAUTHORIZED, Value::Null);
        r.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            header::HeaderValue::from_static("Bearer"),
        );
        return r;
    }
    if !header_is_single(&req, "content-type").is_some_and(|v| {
        v.split(';')
            .next()
            .is_some_and(|s| s.trim().eq_ignore_ascii_case("application/json"))
    }) {
        return plain(StatusCode::UNSUPPORTED_MEDIA_TYPE, Value::Null);
    }
    if !accept_both(&req) {
        return plain(StatusCode::NOT_ACCEPTABLE, Value::Null);
    }
    let Ok(permit) = state.requests.clone().try_acquire_owned() else {
        return plain(StatusCode::TOO_MANY_REQUESTS, Value::Null);
    };
    let version = header_is_single(&req, "mcp-protocol-version").map(str::to_owned);
    let method = header_is_single(&req, "mcp-method").map(str::to_owned);
    let name = header_is_single(&req, "mcp-name").and_then(tool_header);
    let body = match tokio::time::timeout(
        REQUEST_TIMEOUT,
        Limited::new(req.into_body(), MAX_FRAME).collect(),
    )
    .await
    {
        Ok(Ok(data)) => data.to_bytes(),
        Ok(Err(_)) => return plain(StatusCode::PAYLOAD_TOO_LARGE, Value::Null),
        Err(_) => return plain(StatusCode::REQUEST_TIMEOUT, Value::Null),
    };
    let msg = match rpc::parse(&body) {
        Ok(v) => v,
        Err(e) => return plain(StatusCode::BAD_REQUEST, e),
    };
    let id = &msg["id"];
    let called = msg["method"].as_str();
    if version.is_none()
        || method.is_none()
        || version.as_deref() != rpc::version(&msg)
        || method.as_deref() != called
        || (called == Some("tools/call")
            && (name.is_none() || name.as_deref() != msg["params"]["name"].as_str()))
    {
        return plain(
            StatusCode::BAD_REQUEST,
            rpc::error(id, -32020, "header mismatch"),
        );
    }
    if rpc::request_id(&msg).is_none() {
        return plain(
            StatusCode::BAD_REQUEST,
            rpc::error(&Value::Null, -32600, "expected request"),
        );
    }
    if let Some(e) = rpc::metadata_error(&msg) {
        return plain(StatusCode::BAD_REQUEST, e);
    }
    if !matches!(
        called,
        Some(
            "server/discover"
                | "tools/list"
                | "tools/call"
                | "resources/list"
                | "resources/templates/list"
                | "resources/read"
                | "ontobase/extract"
                | "ontobase/archive"
                | "ontobase/memory"
                | "ontobase/w3c"
        )
    ) {
        return plain(
            StatusCode::NOT_FOUND,
            rpc::error(id, -32601, "method not found"),
        );
    }
    let cancel = CallCancel::default();
    if !matches!(
        called,
        Some(
            "tools/call"
                | "ontobase/extract"
                | "ontobase/archive"
                | "ontobase/memory"
                | "ontobase/w3c"
        )
    ) {
        return plain(
            StatusCode::OK,
            rpc::dispatch(&state.service, &state.caller, &msg, &cancel).await,
        );
    }
    let guard = CancelGuard(Some(cancel.clone()));
    // Keep an admitted commit alive after the response stream closes; cancellation
    // is checked under the storage writer lock and an accepted receipt is durable.
    let task = tokio::spawn(async move {
        let _permit = permit;
        rpc::dispatch(&state.service, &state.caller, &msg, &cancel).await
    });
    let output = futures_util::stream::once(async move {
        let mut guard = guard;
        let value = task
            .await
            .unwrap_or_else(|_| rpc::error(&Value::Null, -32603, "tool unavailable"));
        guard.0 = None;
        Ok::<_, Infallible>(Frame::data(Bytes::from(format!(
            "event: message\ndata: {value}\n\n"
        ))))
    });
    response(
        StatusCode::OK,
        BodyExt::boxed_unsync(StreamBody::new(output)),
        "text/event-stream",
    )
}
/// Local bearer-authenticated transport. A remote deployment terminates TLS and
/// authenticates its principal before using the shared dispatcher.
pub async fn serve_http(
    listener: TcpListener,
    service: Arc<DecisionService>,
    caller: Caller,
    secret: &str,
) -> io::Result<()> {
    let caller = caller.transport();
    let address = listener.local_addr()?;
    if !address.ip().is_loopback() || secret.len() < 24 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a loopback address and at least 24 token bytes are required",
        ));
    }
    let state = Arc::new(HttpState {
        service,
        caller,
        token: blake3::hash(secret.as_bytes()),
        address,
        requests: Arc::new(Semaphore::new(64)),
    });
    let connections = Arc::new(Semaphore::new(128));
    loop {
        let (socket, _) = listener.accept().await?;
        let Ok(permit) = connections.clone().try_acquire_owned() else {
            continue;
        };
        let state = state.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let _ = http1::Builder::new()
                .max_buf_size(32 << 10)
                .serve_connection(
                    TokioIo::new(socket),
                    service_fn(move |req| {
                        let state = state.clone();
                        async move { Ok::<_, Infallible>(handle(req, state).await) }
                    }),
                )
                .await;
        });
    }
}
enum FrameInput {
    Call(String, Value, CallCancel),
    Error(Value),
}
pub async fn serve_stdio<R: AsyncBufRead + Unpin, W: AsyncWrite + Unpin + Send + 'static>(
    mut input: R,
    mut output: W,
    service: Arc<DecisionService>,
    caller: Caller,
) -> io::Result<()> {
    let caller = caller.transport();
    let live = Arc::new(Mutex::new(BTreeMap::<String, CallCancel>::new()));
    let worker_live = live.clone();
    let (send, mut recv) = mpsc::channel::<FrameInput>(64);
    let worker = tokio::spawn(async move {
        while let Some(item) = recv.recv().await {
            let reply = match item {
                FrameInput::Error(e) => e,
                FrameInput::Call(id, msg, cancel) => {
                    let result = rpc::dispatch(&service, &caller, &msg, &cancel).await;
                    worker_live.lock().await.remove(&id);
                    if cancel.is_cancelled() {
                        continue;
                    }
                    result
                }
            };
            output.write_all(reply.to_string().as_bytes()).await?;
            output.write_all(b"\n").await?;
            output.flush().await?;
        }
        Ok::<_, io::Error>(())
    });
    let read_result = async {
        let mut line = Vec::new();
        loop {
            line.clear();
            let n = (&mut input)
                .take(MAX_FRAME as u64 + 2)
                .read_until(b'\n', &mut line)
                .await?;
            if n == 0 {
                break;
            }
            if n > MAX_FRAME + 1 || line.last() != Some(&b'\n') {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid stdio frame",
                ));
            }
            line.pop();
            let msg = match rpc::parse(&line) {
                Ok(v) => v,
                Err(e) => {
                    send.send(FrameInput::Error(e))
                        .await
                        .map_err(io::Error::other)?;
                    continue;
                }
            };
            if msg["method"] == "notifications/cancelled" && msg.get("id").is_none() {
                if msg["jsonrpc"] == "2.0"
                    && rpc::version(&msg) == Some(VERSION)
                    && let Some(id) = msg["params"].get("requestId")
                    && let Some(cancel) = live.lock().await.get(&id.to_string())
                {
                    cancel.cancel();
                }
                continue;
            }
            let Some(id) = rpc::request_id(&msg) else {
                send.send(FrameInput::Error(rpc::error(
                    &Value::Null,
                    -32600,
                    "invalid request ID",
                )))
                .await
                .map_err(io::Error::other)?;
                continue;
            };
            let mut active = live.lock().await;
            if active.contains_key(&id) || active.len() >= 64 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "duplicate ID or in-flight request budget exceeded",
                ));
            }
            let cancel = CallCancel::default();
            active.insert(id.clone(), cancel.clone());
            drop(active);
            send.send(FrameInput::Call(id, msg, cancel))
                .await
                .map_err(io::Error::other)?;
        }
        Ok(())
    }
    .await;
    for cancel in live.lock().await.values() {
        cancel.cancel();
    }
    drop(send);
    worker.await.map_err(io::Error::other)??;
    read_result
}
