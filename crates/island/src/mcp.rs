//! 宿主的本机 MCP 入口。监听器与会话随入口一起销毁，插件消息泵独立运行。
mod budget;
mod rpc;
mod session;

use anyhow::{Context, Result, ensure};
use budget::{Charge, Packet};
use http_body_util::BodyExt;
use hyper::{
    Method, Request, Response, StatusCode,
    body::{Body, Bytes, Frame, Incoming, SizeHint},
    header::{self, HeaderMap, HeaderValue},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use island_script::{McpDeclaration, mcp::Hub};
use ring::digest::{SHA256, digest};
use session::{Book, Link};
use socket2::{Domain, Protocol, Socket, Type};
use std::{
    collections::BTreeSet,
    convert::Infallible,
    net::{Ipv4Addr, SocketAddrV4},
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context as TaskContext, Poll},
    thread::{self, JoinHandle},
};
use subtle::ConstantTimeEq;
use tokio::{
    net::TcpListener,
    runtime::Builder,
    sync::{Semaphore, oneshot},
};

const SESSION: &str = "mcp-session-id";
const VERSION: &str = "mcp-protocol-version";
const JUNE: &str = "2025-06-18";
const NOVEMBER: &str = "2025-11-25";
const CONNECTIONS: usize = 256;
type Reply = Response<Payload>;

// Windows 可一次接收远多于发送缓冲区的字节。按帧交给 HTTP 层，保留背压与中止机会。
const CHUNK: usize = 32 * 1024;

struct Payload(Bytes);

impl Body for Payload {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        _: &mut TaskContext<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        let n = self.0.len().min(CHUNK);
        Poll::Ready((n != 0).then(|| Ok(Frame::data(self.0.split_to(n)))))
    }

    fn is_end_stream(&self) -> bool {
        self.0.is_empty()
    }
    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.0.len() as u64)
    }
}

pub fn grant_key(plugin: &str, origin: &str, declaration: &McpDeclaration) -> String {
    format!(
        "{plugin}@{origin}/{}/{}",
        declaration.name,
        declaration.fingerprint()
    )
}

/// 本机预共享令牌使用 Bearer 的可打印字符集，等号只能用于末尾填充。
pub fn valid_token(token: &[u8]) -> bool {
    let end = token.iter().position(|&b| b == b'=').unwrap_or(token.len());
    end >= 32
        && token[..end]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~+/".contains(b))
        && token[end..].iter().all(|&b| b == b'=')
}

pub struct Server {
    shared: Arc<Shared>,
    stop: Option<oneshot::Sender<()>>,
    listener: Option<JoinHandle<()>>,
}

struct Shared {
    hub: Arc<Hub>,
    port: u16,
    host: String,
    token: ring::digest::Digest,
    book: Mutex<Book>,
    budget: Arc<budget::Budget>,
}

impl Server {
    /// 端口为零时由系统分配。返回前已独占绑定，调用方可安全记录实际端口。
    pub fn start(hub: Arc<Hub>, port: u16, token: Vec<u8>) -> Result<Self> {
        ensure!(valid_token(&token), "无效的 MCP 访问令牌");
        let token = digest(&SHA256, &token);
        let socket = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
        socket.set_exclusive_address(true)?;
        socket
            .bind(&SocketAddrV4::new(Ipv4Addr::LOCALHOST, port).into())
            .context("无法独占绑定 MCP 本机端口")?;
        socket.listen(128)?;
        socket.set_send_buffer_size(CHUNK)?;
        socket.set_nonblocking(true)?;
        let runtime = Builder::new_current_thread()
            .enable_io()
            .max_blocking_threads(4)
            .build()?;
        let listener = {
            let _guard = runtime.enter();
            TcpListener::from_std(socket.into())?
        };
        let addr = listener.local_addr()?;
        let shared = Arc::new(Shared {
            hub,
            port: addr.port(),
            host: addr.to_string(),
            token,
            book: Mutex::default(),
            budget: Arc::default(),
        });
        let (stop, stopped) = oneshot::channel();
        let state = shared.clone();
        let listener = thread::Builder::new()
            .name("island-mcp".into())
            .spawn(move || {
                runtime.block_on(serve(listener, state, stopped));
            })?;
        Ok(Self {
            shared,
            stop: Some(stop),
            listener: Some(listener),
        })
    }

    pub fn port(&self) -> u16 {
        self.shared.port
    }

    pub fn set_grants(&self, grants: BTreeSet<String>) {
        self.shared
            .book
            .lock()
            .expect("MCP sessions")
            .set_grants(grants);
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.shared.book.lock().expect("MCP sessions").shutdown();
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if self
            .listener
            .take()
            .is_some_and(|listener| listener.join().is_err())
        {
            tracing::error!("MCP 监听线程异常退出");
        }
    }
}

async fn serve(listener: TcpListener, shared: Arc<Shared>, mut stop: oneshot::Receiver<()>) {
    let connections = Arc::new(Semaphore::new(CONNECTIONS));
    loop {
        let incoming = tokio::select! {
            biased;
            _ = &mut stop => break,
            socket = listener.accept() => socket,
        };
        let (socket, _) = match incoming {
            Ok(socket) => socket,
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionAborted => continue,
            Err(e) => {
                tracing::error!(error = %e, "MCP 监听失败");
                break;
            }
        };
        let Ok(permit) = connections.clone().try_acquire_owned() else {
            continue;
        };
        let shared = shared.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let link = Arc::new(Link::default());
            // 一个连接只承载一个响应。可以直接中止尚未发完的 POST，会话跨连接保留。
            let handler = service_fn(|request| async {
                let mut reply = handle(&shared, &link, request).await.unwrap_or_else(empty);
                reply
                    .headers_mut()
                    .insert(header::CONNECTION, HeaderValue::from_static("close"));
                Ok::<_, Infallible>(reply)
            });
            tokio::select! {
                biased;
                () = link.interrupted() => (),
                _ = http1::Builder::new().serve_connection(TokioIo::new(socket), handler) => (),
            }
        });
    }
}

fn empty(status: StatusCode) -> Reply {
    let mut reply = Response::new(Payload(Bytes::new()));
    *reply.status_mut() = status;
    reply
}

fn response(data: impl Into<Bytes>) -> Reply {
    let mut reply = Response::new(Payload(data.into()));
    reply.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    reply
}

fn one<'a>(headers: &'a HeaderMap, key: &str) -> Result<Option<&'a str>, StatusCode> {
    let mut values = headers.get_all(key).iter();
    match (values.next(), values.next()) {
        (None, None) => Ok(None),
        (Some(value), None) => value
            .to_str()
            .map(Some)
            .map_err(|_| StatusCode::BAD_REQUEST),
        _ => Err(StatusCode::BAD_REQUEST),
    }
}

impl Shared {
    fn authorized(&self, headers: &HeaderMap) -> bool {
        let Some((scheme, value)) = one(headers, "authorization")
            .ok()
            .flatten()
            .and_then(|s| s.split_once(' '))
        else {
            return false;
        };
        scheme.eq_ignore_ascii_case("bearer")
            && bool::from(
                self.token
                    .as_ref()
                    .ct_eq(digest(&SHA256, value.trim_start_matches(' ').as_bytes()).as_ref()),
            )
    }
}

fn same_origin(bound: &str, host: Option<&str>, origin: Option<&str>) -> bool {
    // HTTP 客户端可在 Host 和 Origin 中省略默认端口 80。
    let matches = |value: &str| value == bound || (bound == "127.0.0.1:80" && value == "127.0.0.1");
    host.is_some_and(matches)
        && origin.is_none_or(|value| value.strip_prefix("http://").is_some_and(matches))
}

async fn handle(
    shared: &Arc<Shared>,
    link: &Arc<Link>,
    request: Request<Incoming>,
) -> Result<Reply, StatusCode> {
    use StatusCode as S;
    let (parts, mut body) = request.into_parts();
    let h = &parts.headers;
    if parts.uri != "/mcp" {
        return Err(S::NOT_FOUND);
    }
    if !same_origin(
        &shared.host,
        one(h, "host")?,
        one(h, "origin").map_err(|_| S::FORBIDDEN)?,
    ) {
        return Err(S::FORBIDDEN);
    }
    if !shared.authorized(h) {
        let mut reply = empty(S::UNAUTHORIZED);
        reply
            .headers_mut()
            .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        return Ok(reply);
    }
    let version = one(h, VERSION)?;
    if !matches!(version, None | Some(JUNE | NOVEMBER)) {
        return Err(S::BAD_REQUEST);
    }
    let session = one(h, SESSION)?;
    if !matches!(parts.method, Method::POST | Method::DELETE) {
        let mut reply = empty(S::METHOD_NOT_ALLOWED);
        reply
            .headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static("POST, DELETE"));
        return Ok(reply);
    }
    if let Some(id) = session {
        let mut book = shared.book.lock().expect("MCP sessions");
        book.check(id, version)?;
        if parts.method == Method::DELETE {
            book.end(id);
            return Err(S::OK);
        }
    } else if parts.method == Method::DELETE {
        return Err(S::BAD_REQUEST);
    }
    if !one(h, "content-type")?.is_some_and(|s| {
        s.split(';')
            .next()
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"))
    }) {
        return Err(S::UNSUPPORTED_MEDIA_TYPE);
    }
    let mut charge = Charge::new(&shared.budget);
    let mut data = Vec::new();
    while let Some(frame) = body.frame().await {
        if let Ok(bytes) = frame.map_err(|_| S::BAD_REQUEST)?.into_data() {
            if !charge.receive(bytes.len()) || data.try_reserve(bytes.len()).is_err() {
                return Err(S::SERVICE_UNAVAILABLE);
            }
            data.extend_from_slice(&bytes);
        }
    }
    let (parsed, charge) = tokio::task::spawn_blocking(move || {
        if !charge.prepare(&data) {
            return Err(S::SERVICE_UNAVAILABLE);
        }
        let parsed = serde_json::from_slice(&data);
        drop(data);
        if let Ok(message) = &parsed
            && !charge.parsed(message)
        {
            return Err(S::SERVICE_UNAVAILABLE);
        }
        Ok((parsed, charge))
    })
    .await
    .map_err(|_| S::INTERNAL_SERVER_ERROR)??;
    let Ok(message) = parsed else {
        return Ok(shared.simple(rpc::error(&serde_json::Value::Null, -32700, "Parse error")));
    };
    rpc::process(shared, link, session, message, charge).await
}

#[cfg(test)]
mod tests {
    use super::same_origin;

    #[test]
    fn only_http_port_80_may_be_omitted_by_clients() {
        let http = "127.0.0.1:80";
        let bare = Some("127.0.0.1");
        let custom = "127.0.0.1:38421";
        assert!(same_origin(http, bare, Some("http://127.0.0.1")));
        assert!(same_origin(http, Some(http), Some("http://127.0.0.1:80")));
        assert!(!same_origin(http, None, None));
        assert!(!same_origin(http, bare, Some("https://127.0.0.1")));
        assert!(!same_origin(http, bare, Some("http://localhost")));
        assert!(!same_origin(custom, bare, None));
        assert!(!same_origin(custom, Some(custom), Some("http://127.0.0.1")));
        assert!(same_origin(
            custom,
            Some(custom),
            Some("http://127.0.0.1:38421")
        ));
    }
}
