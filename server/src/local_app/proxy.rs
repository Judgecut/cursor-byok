//! Configures the local application proxy.
use std::{net::SocketAddr, sync::Arc};

use hudsucker::{
    certificate_authority::RcgenAuthority,
    hyper::{header, Method, Request, Response, StatusCode, Uri},
    rustls::crypto::aws_lc_rs,
    Body, ConnectEvent, HttpContext, HttpHandler, Proxy, RequestOrResponse, WebSocketHandshake,
};
use tokio::{net::TcpListener, sync::oneshot, task::JoinHandle};

use http_body_util::BodyExt;
use hudsucker::hyper::body::Body as _;
use parking_lot::RwLock;

use crate::{
    api::cursor::proxy::UPSTREAM_URL_HEADER,
    cursor::services::tab::is_tab_path,
    cursor_request_log::{
        observe_proxy_body, observe_proxy_upload, scheme_port, CursorRequestLogs, Tracker,
        LINK_HEADER,
    },
    egress::{MeteredBody, UploadGuard},
    store::TabMode,
    Error, Result,
};

use super::ca::LoadedCa;

#[derive(Default)]
pub struct ProxyRuntime {
    url: Option<String>,
    port: Option<u16>,
    stop: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
    upload_guard: Option<UploadGuard>,
}

impl ProxyRuntime {
    pub(crate) fn with_upload_guard(upload_guard: Option<UploadGuard>) -> Self {
        Self {
            upload_guard,
            ..Self::default()
        }
    }
    pub fn running(&self) -> bool {
        self.task.as_ref().is_some_and(|task| !task.is_finished())
    }
    pub fn url(&self) -> Option<String> {
        self.running().then(|| self.url.clone()).flatten()
    }
    pub fn port(&self) -> Option<u16> {
        if self.running() {
            self.port
        } else {
            None
        }
    }

    pub(crate) async fn start(
        &mut self,
        backend: SocketAddr,
        ca: LoadedCa,
        requested_port: u16,
        tab_mode: Arc<RwLock<TabMode>>,
        logs: CursorRequestLogs,
    ) -> Result<(String, u16)> {
        if let Some(url) = self.url() {
            return Ok((url, self.port.unwrap_or_default()));
        }
        let listener = bind_proxy_listener(requested_port).await?;
        let address = listener.local_addr()?;
        let (stop, done) = oneshot::channel();
        let authority = RcgenAuthority::new(ca.issuer, 1_000, aws_lc_rs::default_provider());
        let proxy = Proxy::builder()
            .with_listener(listener)
            .with_ca(authority)
            .with_rustls_connector(aws_lc_rs::default_provider())
            .with_http_handler(CursorRelay {
                backend,
                tab_mode,
                logs,
                request: None,
                head_request: false,
                upload_guard: self.upload_guard.clone(),
            })
            .with_graceful_shutdown(async move {
                let _ = done.await;
            })
            .build()
            .map_err(|error| Error::Store(format!("build Cursor proxy: {error}")))?;
        self.stop = Some(stop);
        self.url = Some(format!("http://{address}"));
        self.port = Some(address.port());
        self.task = Some(tokio::spawn(async move {
            if let Err(error) = proxy.start().await {
                tracing::error!(%error, "Cursor proxy stopped unexpectedly");
            }
        }));
        Ok((self.url.clone().unwrap(), address.port()))
    }

    pub async fn stop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(mut task) = self.task.take() {
            if tokio::time::timeout(std::time::Duration::from_secs(5), &mut task)
                .await
                .is_err()
            {
                task.abort();
            }
        }
        self.url = None;
        self.port = None;
    }
}

async fn bind_proxy_listener(requested_port: u16) -> Result<TcpListener> {
    let requested = SocketAddr::from(([127, 0, 0, 1], requested_port));
    match TcpListener::bind(requested).await {
        Ok(listener) => Ok(listener),
        Err(error) if requested_port != 0 => {
            tracing::warn!(%requested, %error, "configured proxy port unavailable; selecting a random port");
            Ok(TcpListener::bind("127.0.0.1:0").await?)
        }
        Err(error) => Err(error.into()),
    }
}

struct CursorRelay {
    backend: SocketAddr,
    tab_mode: Arc<RwLock<TabMode>>,
    logs: CursorRequestLogs,
    request: Option<Tracker>,
    head_request: bool,
    upload_guard: Option<UploadGuard>,
}

impl Clone for CursorRelay {
    fn clone(&self) -> Self {
        Self {
            backend: self.backend,
            tab_mode: self.tab_mode.clone(),
            logs: self.logs.clone(),
            request: None,
            head_request: false,
            upload_guard: self.upload_guard.clone(),
        }
    }
}

impl HttpHandler for CursorRelay {
    async fn handle_request(
        &mut self,
        _ctx: &HttpContext,
        mut request: Request<Body>,
    ) -> RequestOrResponse {
        let original = request.uri().clone();
        let locally_routed = should_route_locally(original.path(), *self.tab_mode.read());
        let local = is_cursor_host(original.host().unwrap_or_default()) && locally_routed;
        let kind = if request.method() == Method::CONNECT {
            "connect"
        } else if hudsucker::is_websocket_upgrade(&request) {
            "websocket"
        } else {
            "http"
        };
        request.headers_mut().remove(LINK_HEADER);
        self.head_request = request.method() == Method::HEAD;
        let target = if original.host().is_none() && kind != "connect" {
            request
                .headers()
                .get(header::HOST)
                .and_then(|host| host.to_str().ok())
                .and_then(|host| host.parse::<axum::http::uri::Authority>().ok())
                .and_then(|authority| {
                    Uri::builder()
                        .scheme("http")
                        .authority(authority)
                        .path_and_query(original.path())
                        .build()
                        .ok()
                })
        } else {
            None
        };
        let target = target.as_ref().unwrap_or(&original);
        let source = if local { "proxy_local" } else { "proxy_direct" };
        self.request = self.logs.begin(
            source,
            kind,
            None,
            request.method(),
            target,
            scheme_port(target),
        );
        if !local
            && (kind == "websocket"
                || (kind == "connect" && !is_cursor_host(target.host().unwrap_or_default()))
                || !request.body().is_end_stream())
        {
            if let Some(meter) = target.host().and_then(|host| self.upload_meter(host)) {
                if !meter(0) {
                    return self.upload_limited().into();
                }
                if kind == "http" {
                    request = request.map(|body| {
                        Body::from(
                            MeteredBody::new(body, meter)
                                .map_err(|error| {
                                    hudsucker::Error::from(std::io::Error::other(error))
                                })
                                .boxed(),
                        )
                    });
                }
            }
        }
        if local {
            if let Ok(value) = original.to_string().parse() {
                request.headers_mut().insert(UPSTREAM_URL_HEADER, value);
            }
            let path = original
                .path_and_query()
                .map(|value| value.as_str())
                .unwrap_or("/");
            if let Ok(uri) = format!("http://{}{}", self.backend, path).parse::<Uri>() {
                *request.uri_mut() = uri;
                if let Some(tracker) = &self.request {
                    request
                        .headers_mut()
                        .insert(LINK_HEADER, tracker.link_header());
                }
            }
        }
        if let Some(tracker) = &self.request {
            if kind == "http" {
                return request
                    .map(|body| observe_proxy_upload(body, tracker.clone()))
                    .into();
            }
        }
        request.into()
    }

    async fn handle_response(
        &mut self,
        _ctx: &HttpContext,
        response: Response<Body>,
    ) -> Response<Body> {
        let Some(tracker) = self.request.take() else {
            return response;
        };
        tracker.headers(response.status().as_u16());
        if self.head_request
            || matches!(
                response.status(),
                StatusCode::NO_CONTENT | StatusCode::NOT_MODIFIED
            )
        {
            tracker.finish(None, None, None);
            return response;
        }
        let fixed_length = matches!(
            response.version(),
            hudsucker::hyper::Version::HTTP_10 | hudsucker::hyper::Version::HTTP_11
        );
        response.map(|body| observe_proxy_body(body, tracker, fixed_length))
    }

    async fn handle_error(
        &mut self,
        _ctx: &HttpContext,
        error: hudsucker::hyper_util::client::legacy::Error,
    ) -> Response<Body> {
        if crate::egress::was_limited(&error) {
            return self.upload_limited();
        }
        let category = if error.is_connect() {
            "connect"
        } else {
            "transport"
        };
        if let Some(tracker) = self.request.take() {
            tracker.finish(Some(category), None, None);
        }
        tracing::debug!(category, "Cursor proxy request failed");
        Response::builder()
            .status(StatusCode::BAD_GATEWAY)
            .body(Body::empty())
            .expect("valid response")
    }

    fn on_connect_event(&mut self, _ctx: &HttpContext, event: ConnectEvent) {
        let Some(tracker) = &self.request else {
            return;
        };
        match event {
            ConnectEvent::InvalidTarget => tracker.finish(Some("invalid_target"), None, None),
            ConnectEvent::UploadLimited {
                uploaded,
                downloaded,
            } => tracker.finish(Some("upload_limit"), None, Some((uploaded, downloaded))),
            ConnectEvent::ClientUpgradeFailed => tracker.finish(Some("client_upgrade"), None, None),
            ConnectEvent::ClientReadFailed => tracker.finish(Some("client_read"), None, None),
            ConnectEvent::ClientHelloFailed | ConnectEvent::TlsHandshakeFailed => {
                tracker.finish(Some("tls"), None, None)
            }
            ConnectEvent::Intercepted => tracker.intercepted(),
            ConnectEvent::InterceptEnded { failed } => {
                tracker.finish(failed.then_some("transport"), None, None)
            }
            ConnectEvent::DialFailed(error) => {
                tracker.finish(Some(tunnel_dial_category(error)), None, None)
            }
            ConnectEvent::Connected => tracker.connected(),
            ConnectEvent::Traffic {
                uploaded,
                downloaded,
            } => tracker.tunnel_traffic(uploaded, downloaded),
            ConnectEvent::Closed {
                uploaded,
                downloaded,
            } => tracker.finish(None, None, Some((uploaded, downloaded))),
            ConnectEvent::RelayFailed {
                uploaded,
                downloaded,
            } => tracker.finish(Some("tunnel_transfer"), None, Some((uploaded, downloaded))),
        }
    }

    fn upload_meter(&self, host: &str) -> Option<hudsucker::UploadMeter> {
        self.upload_guard
            .as_ref()
            .and_then(|guard| guard.meter(host))
    }

    fn on_websocket_handshake(&mut self, _ctx: &HttpContext, event: WebSocketHandshake) {
        let Some(tracker) = self.request.take() else {
            return;
        };
        match event {
            WebSocketHandshake::UpstreamAccepted(status) => {
                tracker.finish(None, Some(status), None)
            }
            WebSocketHandshake::UpstreamFailed(status) => {
                tracker.finish(Some("websocket_handshake"), status, None)
            }
            WebSocketHandshake::ClientUpgradeFailed => {
                tracker.finish(Some("client_upgrade"), None, None)
            }
        }
    }

    async fn should_intercept_connect(
        &mut self,
        _ctx: &HttpContext,
        request: &Request<Body>,
    ) -> bool {
        request
            .uri()
            .authority()
            .is_some_and(|authority| is_cursor_host(authority.host()))
    }

    async fn should_intercept_tls(
        &mut self,
        _ctx: &HttpContext,
        hello: hudsucker::rustls::server::ClientHello<'_>,
    ) -> bool {
        hello.server_name().is_some_and(is_cursor_host)
    }
}

impl CursorRelay {
    fn upload_limited(&mut self) -> Response<Body> {
        if let Some(tracker) = self.request.take() {
            tracker.finish(Some("upload_limit"), Some(429), None);
        }
        Response::builder()
            .status(StatusCode::TOO_MANY_REQUESTS)
            .body(Body::from("upload threshold exceeded"))
            .expect("valid upload-limit response")
    }
}

fn tunnel_dial_category(error: std::io::ErrorKind) -> &'static str {
    match error {
        std::io::ErrorKind::ConnectionRefused => "connection_refused",
        std::io::ErrorKind::TimedOut => "timeout",
        _ => "connect",
    }
}

pub fn is_cursor_host(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    matches!(host.as_str(), "api2.cursor.sh" | "api3.cursor.sh") || host.ends_with(".cursor.sh")
}

fn is_local_path(path: &str) -> bool {
    matches!(
        path,
        "/agent.v1.AgentService/RunSSE"
            | "/aiserver.v1.InferenceService/RunInferenceSSE"
            | "/aiserver.v1.BidiService/BidiAppend"
            | "/aiserver.v1.AiService/AvailableDocs"
            | "/aiserver.v1.DashboardService/GetEffectiveUserPlugins"
            | "/aiserver.v1.DashboardService/GetUserPrivacyMode"
            | "/agent.v1.AgentService/UpdateConversationMetadata"
            | "/aiserver.v1.AiService/GetServerConfig"
            | "/aiserver.v1.ServerConfigService/GetServerConfig"
            | "/aiserver.v1.AiService/AvailableModels"
            | "/agent.v1.AgentService/GetUsableModels"
            | "/aiserver.v1.AiService/GetUsableModels"
            | "/agent.v1.AgentService/GetDefaultModelForCli"
            | "/aiserver.v1.AiService/GetDefaultModelForCli"
            | "/aiserver.v1.AiService/GetDefaultModel"
            | "/aiserver.v1.AiService/GetDefaultModelNudgeData"
            | "/aiserver.v1.AuthService/GetEmail"
            | "/aiserver.v1.AuthService/GetUserMeta"
            | "/aiserver.v1.DashboardService/GetMe"
            | "/aiserver.v1.DashboardService/GetTeams"
            | "/aiserver.v1.DashboardService/GetUserProfile"
            | "/aiserver.v1.DashboardService/GetCurrentPeriodUsage"
            | "/aiserver.v1.DashboardService/GetUsageLimitStatusAndActiveGrants"
            | "/aiserver.v1.AiService/KnowledgeBaseAdd"
            | "/aiserver.v1.AiService/KnowledgeBaseList"
            | "/aiserver.v1.AiService/KnowledgeBaseUpdate"
            | "/aiserver.v1.AiService/KnowledgeBaseRemove"
            | "/aiserver.v1.AiService/WriteGitCommitMessage"
            | "/aiserver.v1.NetworkService/IsConnected"
            | "/aiserver.v1.AnalyticsService/BootstrapStatsig"
            | "/auth/full_stripe_profile"
            | "/auth/stripe_profile"
    )
}

fn should_route_locally(path: &str, tab_mode: TabMode) -> bool {
    is_local_path(path) || (is_tab_path(path) && tab_mode != TabMode::Direct)
}

pub(super) fn known_cursor_request_path(path: &str) -> bool {
    is_local_path(path) || is_tab_path(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{cursor_requests::RequestLogFilter, Store};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn proxy_uploads_trip_the_breaker_and_continue_in_monitor_mode() {
        let store = Store::connect("sqlite::memory:").await.unwrap();
        let guard = UploadGuard::load(store).await.unwrap();
        guard
            .save_limits(crate::store::UploadLimits {
                enabled: true,
                threshold_mib: 1,
            })
            .await
            .unwrap();
        let mut alerts = guard.subscribe();
        let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let address = upstream.local_addr().unwrap();
        let upstream_task = tokio::spawn(async move {
            let app = axum::Router::new().route(
                "/upload",
                axum::routing::post(|_: axum::body::Bytes| async { StatusCode::NO_CONTENT }),
            );
            axum::serve(upstream, app).await.unwrap();
        });
        let ca = LoadedCa {
            issuer: rcgen::Issuer::new(
                rcgen::CertificateParams::default(),
                rcgen::KeyPair::generate().unwrap(),
            ),
        };
        let mut proxy = ProxyRuntime::with_upload_guard(Some(guard.clone()));
        let (url, _) = proxy
            .start(
                address,
                ca,
                0,
                Arc::new(RwLock::new(TabMode::default())),
                CursorRequestLogs::default(),
            )
            .await
            .unwrap();
        let client = reqwest::Client::builder()
            .proxy(reqwest::Proxy::all(url).unwrap())
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .unwrap();
        let upload = || {
            client
                .post(format!("http://{address}/upload"))
                .body(vec![0u8; 600 * 1024])
                .send()
        };
        assert_eq!(upload().await.unwrap().status(), StatusCode::NO_CONTENT);
        assert_eq!(
            upload().await.unwrap().status(),
            StatusCode::TOO_MANY_REQUESTS
        );
        assert!(alerts.recv().await.unwrap().blocked);
        guard
            .save_limits(crate::store::UploadLimits {
                enabled: false,
                threshold_mib: 1,
            })
            .await
            .unwrap();
        assert_eq!(upload().await.unwrap().status(), StatusCode::NO_CONTENT);
        assert!(!alerts.recv().await.unwrap().blocked);
        proxy.stop().await;
        upstream_task.abort();
    }

    #[tokio::test]
    async fn opaque_tunnel_uploads_trip_the_same_breaker() {
        let store = Store::connect("sqlite::memory:").await.unwrap();
        let guard = UploadGuard::load(store).await.unwrap();
        guard
            .save_limits(crate::store::UploadLimits {
                enabled: true,
                threshold_mib: 1,
            })
            .await
            .unwrap();
        let mut alerts = guard.subscribe();
        let upstream = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let address = upstream.local_addr().unwrap();
        let upstream_task = tokio::spawn(async move {
            let (mut socket, _) = upstream.accept().await.unwrap();
            let mut bytes = Vec::new();
            socket.read_to_end(&mut bytes).await.unwrap();
            bytes.len()
        });
        let ca = LoadedCa {
            issuer: rcgen::Issuer::new(
                rcgen::CertificateParams::default(),
                rcgen::KeyPair::generate().unwrap(),
            ),
        };
        let mut proxy = ProxyRuntime::with_upload_guard(Some(guard));
        let (_, port) = proxy
            .start(
                address,
                ca,
                0,
                Arc::new(RwLock::new(TabMode::default())),
                CursorRequestLogs::default(),
            )
            .await
            .unwrap();
        let mut connection = tcp_connect(port, address).await;
        let _ = connection.write_all(&vec![0u8; 2 * 1024 * 1024]).await;
        let event = tokio::time::timeout(std::time::Duration::from_secs(5), alerts.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(event.blocked && event.attempted_bytes > 1024 * 1024);
        let received = upstream_task.await.unwrap();
        assert!(received > 1024 * 1024 && received < 2 * 1024 * 1024);
        proxy.stop().await;
    }

    async fn https_fixture(listener: TcpListener) {
        use hudsucker::rustls::{
            pki_types::PrivatePkcs8KeyDer, ServerConfig, ServerConnection, StreamOwned,
        };
        use std::io::{BufRead, BufReader, Write};
        let socket = listener.accept().await.unwrap().0.into_std().unwrap();
        socket.set_nonblocking(false).unwrap();
        socket
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        tokio::task::spawn_blocking(move || {
            let key = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
            let config =
                ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
                    .with_safe_default_protocol_versions()
                    .unwrap()
                    .with_no_client_auth()
                    .with_single_cert(
                        vec![key.cert.der().clone()],
                        PrivatePkcs8KeyDer::from(key.signing_key.serialize_der()).into(),
                    )
                    .unwrap();
            let mut tls =
                StreamOwned::new(ServerConnection::new(Arc::new(config)).unwrap(), socket);
            let mut request = BufReader::new(&mut tls);
            loop {
                let mut line = String::new();
                assert!(request.read_line(&mut line).unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
            }
            tls.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .unwrap();
            tls.conn.send_close_notify();
            tls.flush().unwrap();
        })
        .await
        .unwrap();
    }

    async fn tcp_connect(proxy_port: u16, target: SocketAddr) -> tokio::net::TcpStream {
        let mut socket = tokio::net::TcpStream::connect(("127.0.0.1", proxy_port))
            .await
            .unwrap();
        socket
            .write_all(format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n").as_bytes())
            .await
            .unwrap();
        let mut reply = Vec::new();
        while !reply.ends_with(b"\r\n\r\n") {
            reply.push(socket.read_u8().await.unwrap());
        }
        assert!(reply.starts_with(b"HTTP/1.1 200"));
        socket
    }

    #[tokio::test]
    async fn request_logs_record_http2_and_tunnel_dial_results() {
        use http_body_util::{BodyExt, Full};
        use hudsucker::{
            hyper::body::Bytes,
            hyper_util::rt::{TokioExecutor, TokioIo},
        };

        let directory = tempfile::tempdir().unwrap();
        let store = Store::connect(&format!(
            "sqlite://{}",
            directory.path().join("test.db").display()
        ))
        .await
        .unwrap();
        let logs = CursorRequestLogs::default();
        let writer = logs.start(store.clone());
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let backend = listener.local_addr().unwrap();
        let backend_task = tokio::spawn(async move {
            let app = axum::Router::new()
                .route(
                    "/aiserver.v1.NetworkService/IsConnected",
                    axum::routing::get(|| async { StatusCode::NO_CONTENT }),
                )
                .route(
                    "/private-path",
                    axum::routing::post(|body: Bytes| async move {
                        assert_eq!(body, "direct");
                        "ordinary response"
                    }),
                )
                .route(
                    "/socket",
                    axum::routing::get(|| async { StatusCode::FORBIDDEN }),
                );
            axum::serve(listener, app).await.unwrap();
        });
        let mut runtime = ProxyRuntime::default();
        let ca = LoadedCa {
            issuer: rcgen::Issuer::new(
                rcgen::CertificateParams::default(),
                rcgen::KeyPair::generate().unwrap(),
            ),
        };
        let (_, port) = runtime
            .start(
                backend,
                ca,
                0,
                Arc::new(RwLock::new(TabMode::default())),
                logs.clone(),
            )
            .await
            .unwrap();
        let socket = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        let (mut http, connection) = hudsucker::hyper::client::conn::http2::handshake(
            TokioExecutor::new(),
            TokioIo::new(socket),
        )
        .await
        .unwrap();
        let http_task = tokio::spawn(connection);
        let local = Request::get("http://api2.cursor.sh/aiserver.v1.NetworkService/IsConnected")
            .body(Full::new(Bytes::new()))
            .unwrap();
        let direct = Request::post(format!("http://{backend}/private-path?secret=test-value"))
            .body(Full::new(Bytes::from_static(b"direct")))
            .unwrap();
        let (local, direct) = tokio::join!(http.send_request(local), http.send_request(direct));
        assert_eq!(local.unwrap().status(), StatusCode::NO_CONTENT);
        assert_eq!(
            direct
                .unwrap()
                .into_body()
                .collect()
                .await
                .unwrap()
                .to_bytes(),
            "ordinary response"
        );
        drop(http);
        http_task.abort();

        let mut websocket = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        websocket.write_all(format!("GET http://{backend}/socket HTTP/1.1\r\nHost: {backend}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n").as_bytes()).await.unwrap();
        let mut reply = Vec::new();
        websocket.read_to_end(&mut reply).await.unwrap();
        assert!(reply.starts_with(b"HTTP/1.1 101"));

        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let https_address = listener.local_addr().unwrap();
        let tls = tokio::spawn(https_fixture(listener));
        let https_client = reqwest::Client::builder()
            .proxy(reqwest::Proxy::all(format!("http://127.0.0.1:{port}")).unwrap())
            .danger_accept_invalid_certs(true)
            .timeout(std::time::Duration::from_secs(8))
            .build()
            .unwrap();
        let https = https_client
            .get(format!("https://{https_address}/private?token=test-value"))
            .send()
            .await
            .unwrap();
        assert_eq!(https.status(), 200);
        assert_eq!(https.text().await.unwrap(), "ok");
        drop(https_client);
        tls.await.unwrap();

        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let target = listener.local_addr().unwrap();
        let echo = tokio::spawn(async move {
            let (mut upstream, _) = listener.accept().await.unwrap();
            let mut upload = [0; 4];
            upstream.read_exact(&mut upload).await.unwrap();
            assert_eq!(&upload, b"ping");
            upstream.write_all(b"pong").await.unwrap();
            let mut rest = Vec::new();
            upstream.read_to_end(&mut rest).await.unwrap();
        });
        let mut tunnel = tcp_connect(port, target).await;
        tunnel.write_all(b"ping").await.unwrap();
        let mut download = [0; 4];
        tunnel.read_exact(&mut download).await.unwrap();
        assert_eq!(&download, b"pong");
        tokio::time::timeout(std::time::Duration::from_secs(4), async {
            loop {
                let tunnels = store
                    .cursor_request_logs(RequestLogFilter {
                        start_ms: 0,
                        end_ms: i64::MAX,
                        host: None,
                        kind: Some("connect".into()),
                        outcome: Some("in_progress".into()),
                        before: None,
                        limit: 20,
                    })
                    .await
                    .unwrap();
                if tunnels.iter().any(|row| {
                    row.port == Some(i64::from(target.port()))
                        && row.uploaded_bytes == Some(4)
                        && row.downloaded_bytes == Some(4)
                }) {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap();
        tunnel.shutdown().await.unwrap();
        assert_eq!(tunnel.read(&mut download).await.unwrap(), 0);
        echo.await.unwrap();

        let mut refused = tcp_connect(port, target).await;
        refused.write_all(b"ping").await.unwrap();
        let _ = refused.read(&mut download).await;
        runtime.stop().await;
        backend_task.abort();
        writer.stop().await;
        let rows = store
            .cursor_request_logs(RequestLogFilter {
                start_ms: 0,
                end_ms: i64::MAX,
                host: None,
                kind: None,
                outcome: None,
                before: None,
                limit: 20,
            })
            .await
            .unwrap();
        assert_eq!(rows.len(), 6);
        assert!(rows.iter().any(|row| row.kind == "websocket"
            && row.status == Some(403)
            && row.outcome == "failed"));
        assert!(rows.iter().any(|row| row.kind == "connect"
            && row.port == Some(i64::from(https_address.port()))
            && row.status.is_none()
            && row.connected_ms.is_some()));
        assert!(rows
            .iter()
            .any(|row| row.host.as_deref() == Some("api2.cursor.sh")
                && row.status == Some(204)
                && row.source == "proxy_local"));
        assert!(rows.iter().any(|row| row.source == "proxy_direct"
            && row.status == Some(200)
            && row.route.is_none()
            && row.uploaded_bytes == Some(6)
            && row.downloaded_bytes == Some(17)));
        assert!(rows.iter().any(|row| row.kind == "connect"
            && row.status.is_none()
            && row.connected_ms.is_some()
            && row.uploaded_bytes == Some(4)
            && row.downloaded_bytes == Some(4)));
        assert!(rows.iter().any(|row| row.kind == "connect"
            && row.status.is_none()
            && row.connected_ms.is_none()
            && row.error_category.as_deref() == Some("connection_refused")));
        let serialized = serde_json::to_string(&rows).unwrap();
        assert!(!serialized.contains("private-path"));
        assert!(!serialized.contains("test-value"));

        let second_page = store
            .cursor_request_logs(RequestLogFilter {
                start_ms: 0,
                end_ms: i64::MAX,
                host: None,
                kind: None,
                outcome: None,
                before: Some((rows[0].started_at_ms, rows[0].id.clone())),
                limit: 20,
            })
            .await
            .unwrap();
        assert_eq!(second_page[0].id, rows[1].id);
        assert_eq!(second_page.len(), rows.len() - 1);
        let cutoff = store
            .prune_cursor_request_logs(crate::store::now_ms(), &rows[0].session_id)
            .await
            .unwrap();
        assert_eq!(cutoff, Some(rows[0].started_at_ms));
        assert!(store
            .cursor_request_log(&rows[0].id)
            .await
            .unwrap()
            .is_none());
    }

    #[test]
    fn cursor_cli_transport_and_model_metadata_routes_stay_local() {
        for path in [
            "/aiserver.v1.AiService/GetServerConfig",
            "/aiserver.v1.ServerConfigService/GetServerConfig",
            "/agent.v1.AgentService/GetDefaultModelForCli",
            "/aiserver.v1.AiService/GetDefaultModelForCli",
            "/aiserver.v1.AiService/GetDefaultModel",
            "/aiserver.v1.AiService/GetDefaultModelNudgeData",
            "/aiserver.v1.AiService/AvailableDocs",
            "/aiserver.v1.DashboardService/GetEffectiveUserPlugins",
            "/aiserver.v1.DashboardService/GetUserPrivacyMode",
            "/aiserver.v1.AuthService/GetUserMeta",
            "/agent.v1.AgentService/UpdateConversationMetadata",
            "/auth/full_stripe_profile",
            "/auth/stripe_profile",
        ] {
            assert!(is_local_path(path), "{path} must not reach Cursor upstream");
        }
    }

    #[tokio::test]
    #[ignore = "requires public Cursor and example.com HTTPS endpoints"]
    async fn request_logs_record_live_cursor_version_check_and_opaque_https() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::connect(&format!(
            "sqlite://{}",
            directory.path().join("test.db").display()
        ))
        .await
        .unwrap();
        let logs = CursorRequestLogs::default();
        let writer = logs.start(store.clone());
        let mut params = rcgen::CertificateParams::default();
        params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let key = rcgen::KeyPair::generate().unwrap();
        let root =
            reqwest::Certificate::from_pem(params.self_signed(&key).unwrap().pem().as_bytes())
                .unwrap();
        let ca = LoadedCa {
            issuer: rcgen::Issuer::new(params, key),
        };
        let mut runtime = ProxyRuntime::default();
        let (url, _) = runtime
            .start(
                SocketAddr::from(([127, 0, 0, 1], 1)),
                ca,
                0,
                Arc::new(RwLock::new(TabMode::default())),
                logs,
            )
            .await
            .unwrap();
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(12))
            .add_root_certificate(root)
            .proxy(reqwest::Proxy::all(&url).unwrap())
            .build()
            .unwrap();
        let update = client
            .get("https://api2.cursor.sh/updates/api/update/darwin/cursor/9999.0.0/stable")
            .send()
            .await
            .unwrap();
        assert_eq!(update.status(), StatusCode::NO_CONTENT);
        let other = client.get("https://example.com/").send().await.unwrap();
        assert_eq!(other.status(), StatusCode::OK);
        other.bytes().await.unwrap();
        drop(update);
        drop(client);
        runtime.stop().await;
        writer.stop().await;
        let rows = store
            .cursor_request_logs(RequestLogFilter {
                start_ms: 0,
                end_ms: i64::MAX,
                host: None,
                kind: None,
                outcome: None,
                before: None,
                limit: 20,
            })
            .await
            .unwrap();
        assert!(rows
            .iter()
            .any(|row| row.host.as_deref() == Some("api2.cursor.sh")
                && row.kind == "http"
                && row.status == Some(204)));
        assert!(rows
            .iter()
            .any(|row| row.host.as_deref() == Some("example.com")
                && row.kind == "connect"
                && row.status.is_none()
                && row.connected_ms.is_some()));
    }
}
