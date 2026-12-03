//! Selects local handling or the configured official Cursor upstream.
use axum::{
    body::{to_bytes, Body, Bytes},
    extract::Extension,
    http::{header, Request, Response},
};
use http_body::Body as _;
use std::error::Error as _;

use crate::{
    cursor_request_log::{
        observe_backend_body, observe_backend_upload, observe_buffered_upload, scheme_port,
        RequestLogContext, Tracker, TrafficDirection,
    },
    Result,
};

const CURSOR_UPSTREAM: &str = "https://api2.cursor.sh";
pub const UPSTREAM_URL_HEADER: &str = "x-server-upstream-url";
const MAX_BUFFERED_BODY_BYTES: usize = 32 * 1024 * 1024;

#[derive(Clone)]
pub struct CursorProxy {
    clients: crate::network::NetworkClients,
    upstream: String,
}

pub struct BufferedResponse {
    pub status: axum::http::StatusCode,
    pub headers: axum::http::HeaderMap,
    pub body: Bytes,
}

impl BufferedResponse {
    pub fn into_response(self) -> Response<Body> {
        let body = self.body.clone();
        self.with_body(body)
    }

    pub fn with_body(mut self, body: Bytes) -> Response<Body> {
        self.headers.insert(
            header::CONTENT_LENGTH,
            body.len()
                .to_string()
                .parse()
                .expect("body length is always a valid header value"),
        );
        let mut response = Response::new(Body::from(body));
        *response.status_mut() = self.status;
        *response.headers_mut() = self.headers;
        response
    }
}

impl CursorProxy {
    pub fn cursor(clients: crate::network::NetworkClients) -> Self {
        Self {
            clients,
            upstream: CURSOR_UPSTREAM.into(),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_upstream(
        clients: crate::network::NetworkClients,
        upstream: impl Into<String>,
    ) -> Self {
        Self {
            clients,
            upstream: upstream.into(),
        }
    }

    async fn client(&self) -> Result<reqwest::Client> {
        self.clients.cursor_client().await
    }
}

pub async fn forward(
    Extension(proxy): Extension<CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    forward_request(&proxy, request, None).await
}

pub(crate) async fn forward_to_service(
    proxy: &CursorProxy,
    request: Request<Body>,
    service_url: &str,
) -> Result<Response<Body>> {
    forward_request(proxy, request, Some(service_url)).await
}

async fn forward_request(
    proxy: &CursorProxy,
    request: Request<Body>,
    service_url: Option<&str>,
) -> Result<Response<Body>> {
    let (parts, body) = request.into_parts();
    let path = parts
        .uri
        .path_and_query()
        .map_or("/", |value| value.as_str())
        .to_owned();
    let url = match service_url {
        Some(service_url) => format!("{}{}", service_url.trim_end_matches('/'), path),
        None => upstream_url(&parts.headers, &proxy.upstream, &path)?,
    };
    let tracker = forward_tracker(&parts, &url);
    let mut headers = parts.headers;
    headers.remove(UPSTREAM_URL_HEADER);
    headers.remove(header::HOST);
    remove_hop_by_hop_headers(&mut headers);

    let client = observed_client(proxy, &tracker).await?;
    let mut request = client.request(parts.method.clone(), url).headers(headers);
    if !body.is_end_stream() {
        let body = if proxy.clients.upload_guard().is_none() {
            observe_backend_upload(body, &tracker)
        } else {
            body
        };
        request = request.body(reqwest::Body::wrap_stream(body.into_data_stream()));
    }
    let upstream = send_forward(proxy, client, request.build()?, tracker.as_ref()).await;

    let upstream = match upstream {
        Ok(response) => response,
        Err(error) => {
            return Err(error);
        }
    };

    let status = upstream.status();
    let content_length = upstream.content_length();
    let mut response_headers = upstream.headers().clone();
    remove_hop_by_hop_headers(&mut response_headers);
    let mut body = Body::from_stream(upstream.bytes_stream());
    if let Some(tracker) = tracker {
        tracker.headers(status.as_u16());
        if parts.method == axum::http::Method::HEAD
            || matches!(
                status,
                axum::http::StatusCode::NO_CONTENT | axum::http::StatusCode::NOT_MODIFIED
            )
        {
            tracker.finish(None, None, None);
        } else {
            body = observe_backend_body(body, tracker, content_length);
        }
    }
    let mut response = Response::new(body);
    *response.status_mut() = status;
    *response.headers_mut() = response_headers;

    Ok(response)
}

pub async fn forward_buffered(
    proxy: &CursorProxy,
    request: Request<Body>,
) -> Result<BufferedResponse> {
    let (parts, body) = request.into_parts();
    let path = parts
        .uri
        .path_and_query()
        .map_or("/", |value| value.as_str());
    let url = upstream_url(&parts.headers, &proxy.upstream, path)?;
    let tracker = forward_tracker(&parts, &url);
    let mut headers = parts.headers;
    headers.remove(UPSTREAM_URL_HEADER);
    headers.remove(header::HOST);
    remove_hop_by_hop_headers(&mut headers);
    headers.insert(
        "connect-accept-encoding",
        axum::http::HeaderValue::from_static("identity"),
    );
    headers.insert(
        header::ACCEPT_ENCODING,
        axum::http::HeaderValue::from_static("identity"),
    );
    let body = match read_request_body(body).await {
        Ok(body) => body,
        Err(error) => {
            if let Some(tracker) = &tracker {
                tracker.finish(Some("request_body"), None, None);
            }
            return Err(error);
        }
    };
    let client = observed_client(proxy, &tracker).await?;
    let body = if proxy.clients.upload_guard().is_none() {
        observe_buffered_upload(body, tracker.as_ref())
    } else {
        body.into()
    };
    let request = client
        .request(parts.method, url)
        .headers(headers)
        .body(body)
        .build()?;
    let mut upstream = send_forward(proxy, client, request, tracker.as_ref()).await?;
    let status = upstream.status();
    if let Some(tracker) = &tracker {
        tracker.headers(status.as_u16());
    }
    let mut headers = upstream.headers().clone();
    remove_hop_by_hop_headers(&mut headers);
    let mut bytes = bytes::BytesMut::new();
    while let Some(chunk) = upstream
        .chunk()
        .await
        .inspect_err(|error| record_forward_error(tracker.as_ref(), error, "response_body"))?
    {
        if let Some(tracker) = &tracker {
            tracker.count_bytes(TrafficDirection::Download, chunk.len());
        }
        if chunk.len() > MAX_BUFFERED_BODY_BYTES - bytes.len() {
            if let Some(tracker) = &tracker {
                tracker.finish(Some("response_body_limit"), None, None);
            }
            return Err(crate::Error::Provider(format!(
                "Cursor upstream response body exceeds {MAX_BUFFERED_BODY_BYTES} bytes"
            )));
        }
        bytes.extend_from_slice(&chunk);
    }
    if let Some(tracker) = tracker {
        tracker.finish(None, None, None);
    }
    Ok(BufferedResponse {
        status,
        headers,
        body: bytes.freeze(),
    })
}

pub(crate) async fn read_request_body(body: Body) -> Result<Bytes> {
    to_bytes(body, MAX_BUFFERED_BODY_BYTES)
        .await
        .map_err(|error| {
            if error
                .source()
                .is_some_and(|source| source.is::<http_body_util::LengthLimitError>())
            {
                crate::Error::CursorBodyTooLarge {
                    limit: MAX_BUFFERED_BODY_BYTES,
                }
            } else {
                crate::Error::Protocol(format!("cannot read request body: {error}"))
            }
        })
}

fn forward_tracker(parts: &axum::http::request::Parts, url: &str) -> Option<Tracker> {
    let context = parts.extensions.get::<RequestLogContext>()?;
    let uri = url.parse().ok()?;
    context.begin_forward(&parts.method, &uri, scheme_port(&uri))
}

async fn send_forward(
    proxy: &CursorProxy,
    client: reqwest::Client,
    mut request: reqwest::Request,
    tracker: Option<&Tracker>,
) -> Result<reqwest::Response> {
    if let Some(guard) = proxy.clients.upload_guard() {
        if let Err(error) = guard.prepare_forward(&mut request, tracker) {
            if let Some(tracker) = tracker {
                tracker.finish(Some("upload_limit"), Some(429), None);
            }
            return Err(error);
        }
    }
    match client.execute(request).await {
        Ok(response) => Ok(response),
        Err(error) if crate::egress::was_limited(&error) => {
            if let Some(tracker) = tracker {
                tracker.finish(Some("upload_limit"), Some(429), None);
            }
            Err(crate::egress::upload_denied())
        }
        Err(error) => {
            record_forward_error(tracker, &error, "transport");
            Err(error.into())
        }
    }
}

async fn observed_client(
    proxy: &CursorProxy,
    tracker: &Option<Tracker>,
) -> Result<reqwest::Client> {
    proxy.client().await.inspect_err(|_| {
        if let Some(tracker) = tracker {
            tracker.finish(Some("upstream_configuration"), None, None);
        }
    })
}

fn record_forward_error(tracker: Option<&Tracker>, error: &reqwest::Error, fallback: &'static str) {
    let category = if error.is_timeout() {
        "timeout"
    } else if error.is_connect() {
        "connect"
    } else {
        fallback
    };
    if let Some(tracker) = tracker {
        tracker.finish(Some(category), None, None);
    }
    tracing::debug!(category, "Cursor backend forwarding failed");
}

fn upstream_url(headers: &axum::http::HeaderMap, fallback: &str, path: &str) -> Result<String> {
    let Some(value) = headers.get(UPSTREAM_URL_HEADER) else {
        return Ok(format!("{fallback}{path}"));
    };
    let value = value
        .to_str()
        .map_err(|error| crate::Error::Protocol(format!("invalid upstream URL header: {error}")))?;
    let url = reqwest::Url::parse(value)
        .map_err(|error| crate::Error::Protocol(format!("invalid upstream URL: {error}")))?;
    let host = url.host_str().unwrap_or_default();
    if url.scheme() != "https" || !crate::local_app::proxy_host_allowed(host) {
        return Err(crate::Error::Protocol(
            "upstream URL must target a Cursor HTTPS host".into(),
        ));
    }
    Ok(url.into())
}

fn remove_hop_by_hop_headers(headers: &mut axum::http::HeaderMap) {
    let connection_headers = headers
        .get(header::CONNECTION)
        .and_then(|value| value.to_str().ok())
        .map(|value| {
            value
                .split(',')
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    for name in connection_headers {
        headers.remove(name);
    }
    for name in [
        header::CONNECTION,
        header::PROXY_AUTHENTICATE,
        header::PROXY_AUTHORIZATION,
        header::TE,
        header::TRAILER,
        header::TRANSFER_ENCODING,
        header::UPGRADE,
    ] {
        headers.remove(name);
    }
    headers.remove("keep-alive");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn buffered_request_limit_applies_to_streamed_bodies() {
        let chunk = Bytes::from(vec![0; 1024 * 1024]);
        let chunks = futures_util::stream::iter(
            (0..33).map(move |_| Ok::<_, std::convert::Infallible>(chunk.clone())),
        );
        let body = Body::from_stream(chunks);
        assert!(matches!(
            read_request_body(body).await,
            Err(crate::Error::CursorBodyTooLarge {
                limit: MAX_BUFFERED_BODY_BYTES
            })
        ));
    }
    use crate::{
        cursor_request_log::{receive_link, CursorRequestLogs, LINK_HEADER},
        store::{cursor_requests::RequestLogFilter, Store},
    };
    use axum::{http::Method, middleware, routing::post, Router};
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn buffered_response_has_a_limit_but_the_streaming_path_forwards_all_chunks() {
        let store = Store::connect("sqlite::memory:").await.unwrap();
        let upstream = Router::new().route(
            "/chunks",
            post(|| async {
                let chunk = Bytes::from(vec![0; 1024 * 1024]);
                Body::from_stream(futures_util::stream::iter(
                    (0..33).map(move |_| Ok::<_, std::convert::Infallible>(chunk.clone())),
                ))
            }),
        );
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
        let proxy = CursorProxy::with_upstream(
            crate::network::NetworkClients::new(store),
            format!("http://{address}"),
        );
        let request = || Request::post("/chunks").body(Body::empty()).unwrap();
        assert!(
            matches!(forward_buffered(&proxy, request()).await, Err(crate::Error::Provider(message)) if message.contains("upstream response body exceeds"))
        );

        let mut body = forward(Extension(proxy), request())
            .await
            .unwrap()
            .into_body();
        let mut bytes = 0;
        while let Some(frame) = http_body_util::BodyExt::frame(&mut body).await {
            bytes += frame.unwrap().into_data().unwrap().len();
        }
        assert_eq!(bytes, 33 * 1024 * 1024);
        server.abort();
    }

    #[tokio::test]
    async fn cursor_request_logs_link_multiple_backend_forwards_and_reject_replays() {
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
        let address = listener.local_addr().unwrap();
        let upstream = tokio::spawn(async move {
            let router = Router::new()
                .route(
                    "/buffered",
                    post(|request: Request<Body>| async move {
                        assert!(!request.headers().contains_key(LINK_HEADER));
                        assert_eq!(request.headers()[header::CONTENT_LENGTH], "8");
                        assert_eq!(to_bytes(request.into_body(), 32).await.unwrap(), "buffered");
                        axum::http::StatusCode::NO_CONTENT
                    }),
                )
                .route(
                    "/stream",
                    post(|data: Bytes| async move {
                        assert_eq!(data, "stream");
                        (
                            [(header::CONTENT_TYPE, "text/event-stream")],
                            "data: one\n\ndata: two\n\n",
                        )
                    }),
                );
            axum::serve(listener, router).await.unwrap();
        });

        let relay = CursorProxy::with_upstream(
            crate::network::NetworkClients::new(store.clone()),
            format!("http://{address}"),
        );
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let backend_address = listener.local_addr().unwrap();
        let router = Router::new()
            .route(
                "/stream",
                post(move |request: Request<Body>| {
                    let relay = relay.clone();
                    async move {
                        let mut buffered = Request::post("/buffered")
                            .body(Body::from("buffered"))
                            .unwrap();
                        *buffered.extensions_mut() = request.extensions().clone();
                        assert_eq!(
                            forward_buffered(&relay, buffered).await.unwrap().status,
                            204
                        );
                        forward(Extension(relay), request).await
                    }
                }),
            )
            .layer(middleware::from_fn_with_state(logs.clone(), receive_link));
        let backend = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });

        let uri = "https://api2.cursor.sh/aiserver.v1.NetworkService/IsConnected"
            .parse()
            .unwrap();
        let parent = logs
            .begin("proxy_local", "http", None, &Method::GET, &uri, Some(443))
            .unwrap();
        let token = parent.link_header();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        for _ in 0..2 {
            let payload = client
                .post(format!(
                    "http://{backend_address}/stream?token=do-not-collect"
                ))
                .header(LINK_HEADER, token.clone())
                .body("stream")
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap();
            assert_eq!(payload, "data: one\n\ndata: two\n\n");
        }
        parent.count_bytes(TrafficDirection::Upload, 100);
        parent.count_bytes(TrafficDirection::Download, 100);
        parent.finish(None, Some(200), None);
        writer.stop().await;
        backend.abort();
        upstream.abort();
        let entries = store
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
        let parent = entries
            .iter()
            .find(|row| row.source == "proxy_local")
            .unwrap();
        let children = store.cursor_request_log_children(&parent.id).await.unwrap();
        assert_eq!(children.len(), 2);
        assert!(children.iter().all(|row| row.source == "backend_forward"
            && row.outcome == "completed"
            && row.route.is_none()));
        assert!(children.iter().any(|row| row.status == Some(204)
            && row.uploaded_bytes == Some(8)
            && row.downloaded_bytes == Some(0)));
        assert!(children.iter().any(|row| row.status == Some(200)
            && row.uploaded_bytes == Some(6)
            && row.downloaded_bytes == Some(22)));
        let totals = store
            .cursor_request_log_traffic(&RequestLogFilter {
                start_ms: 0,
                end_ms: i64::MAX,
                host: None,
                kind: Some("http".into()),
                outcome: None,
                before: Some((0, String::new())),
                limit: 1,
            })
            .await
            .unwrap();
        assert_eq!(totals.uploaded_bytes, 28);
        assert_eq!(totals.downloaded_bytes, 44);
        assert_eq!(totals.unmeasured_requests, 0);
        assert_eq!(
            entries
                .iter()
                .filter(|row| row.source == "backend_direct" && row.parent_id.is_none())
                .count(),
            2
        );
        assert!(!serde_json::to_string(&entries)
            .unwrap()
            .contains("do-not-collect"));
    }
}
