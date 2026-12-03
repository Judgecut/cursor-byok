//! Implements Cursor HTTP endpoints outside the Agent Run stream.
use axum::{
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, Extension, State},
    http::{header, HeaderMap, HeaderValue, Request, Response, StatusCode},
    routing::{get, post},
    Router,
};
use futures_util::StreamExt;
use std::{future::Future, sync::Arc, time::Duration};
use tower_http::decompression::RequestDecompressionLayer;

use crate::{
    api::cursor::{
        bidi,
        proxy::{self, CursorProxy},
        run_sse,
    },
    cursor::{
        inference::{decode_append, starts_run_inference, InferenceRoute, InferenceService},
        protocol::{
            connect,
            proto::{agent::v1 as agent, aiserver::v1 as ai, inference},
        },
        services::{
            account, analytics, commit_message, compatibility, entitlement::FreeEntitlementCache,
            knowledge, model_catalog, server_config, tab,
        },
        transport::{OutputSubscription, TransportParent, TransportRegistry},
    },
    cursor_request_log::associate_model,
    Error, Result,
};

const ROUTE_WAIT_TIMEOUT: Duration = Duration::from_secs(15);

async fn wait_for_route<T>(route: impl Future<Output = T>, timeout: Duration) -> Result<T> {
    tokio::time::timeout(timeout, route)
        .await
        .map_err(|_| Error::CursorRouteTimeout)
}

pub fn router(
    registry: TransportRegistry,
    clients: crate::network::NetworkClients,
) -> Result<Router> {
    let proxy = CursorProxy::cursor(clients);
    let knowledge = knowledge::KnowledgeService::managed()?;
    Ok(router_with_proxy(registry, proxy, knowledge))
}

fn router_with_proxy(
    registry: TransportRegistry,
    proxy: CursorProxy,
    knowledge_service: knowledge::KnowledgeService,
) -> Router {
    let web_cache = registry.web_cache().router();
    let free_entitlements = FreeEntitlementCache::default();
    let inference_service = InferenceService::new(registry.clone());
    Router::new()
        .route("/__byok-api__/healthz", get(health))
        .route("/agent.v1.AgentService/RunSSE", post(run_sse_handler))
        .route(
            "/aiserver.v1.InferenceService/RunInferenceSSE",
            post(run_inference_sse_handler),
        )
        .route("/aiserver.v1.BidiService/BidiAppend", post(bidi_handler))
        .route(
            "/aiserver.v1.AiService/AvailableDocs",
            post(compatibility::available_docs),
        )
        .route(
            "/aiserver.v1.DashboardService/GetEffectiveUserPlugins",
            post(compatibility::effective_user_plugins),
        )
        .route(
            "/aiserver.v1.DashboardService/GetUserPrivacyMode",
            post(compatibility::user_privacy_mode),
        )
        .route(
            "/agent.v1.AgentService/UpdateConversationMetadata",
            post(compatibility::update_conversation_metadata),
        )
        .route(
            "/aiserver.v1.AiService/GetServerConfig",
            post(server_config::get),
        )
        .route(
            "/aiserver.v1.ServerConfigService/GetServerConfig",
            post(server_config::get),
        )
        .route(
            "/aiserver.v1.AiService/AvailableModels",
            post(model_catalog::available_models),
        )
        .route(
            "/agent.v1.AgentService/GetUsableModels",
            post(model_catalog::usable_models),
        )
        .route(
            "/aiserver.v1.AiService/GetUsableModels",
            post(model_catalog::usable_models),
        )
        .route(
            "/aiserver.v1.AiService/WriteGitCommitMessage",
            post(commit_message::write_git_commit_message),
        )
        .route(
            "/aiserver.v1.NetworkService/IsConnected",
            post(is_connected),
        )
        .route(
            "/agent.v1.AgentService/GetDefaultModelForCli",
            post(model_catalog::default_model_for_cli),
        )
        .route(
            "/aiserver.v1.AiService/GetDefaultModelForCli",
            post(model_catalog::default_model_for_cli),
        )
        .route(
            "/aiserver.v1.AiService/GetDefaultModel",
            post(model_catalog::default_model),
        )
        .route(
            "/aiserver.v1.AiService/GetDefaultModelNudgeData",
            post(model_catalog::default_model_nudge),
        )
        .route(
            "/aiserver.v1.AuthService/GetEmail",
            post(account::get_email),
        )
        .route(
            "/aiserver.v1.AuthService/GetUserMeta",
            post(account::get_user_meta),
        )
        .route("/aiserver.v1.DashboardService/GetMe", post(account::get_me))
        .route(
            "/aiserver.v1.DashboardService/GetTeams",
            post(account::get_teams),
        )
        .route(
            "/aiserver.v1.DashboardService/GetUserProfile",
            post(account::get_user_profile),
        )
        .route(
            "/aiserver.v1.DashboardService/GetCurrentPeriodUsage",
            post(account::current_period_usage),
        )
        .route(
            "/aiserver.v1.DashboardService/GetUsageLimitStatusAndActiveGrants",
            post(account::usage_limit_status),
        )
        .route(
            "/aiserver.v1.AiService/KnowledgeBaseAdd",
            post(knowledge::add),
        )
        .route(
            "/aiserver.v1.AiService/KnowledgeBaseList",
            post(knowledge::list),
        )
        .route(
            "/aiserver.v1.AiService/KnowledgeBaseUpdate",
            post(knowledge::update),
        )
        .route(
            "/aiserver.v1.AiService/KnowledgeBaseRemove",
            post(knowledge::remove),
        )
        .route(
            analytics::BOOTSTRAP_STATSIG_PATH,
            post(analytics::bootstrap_statsig),
        )
        .route("/auth/full_stripe_profile", get(account::stripe_profile))
        .route("/auth/stripe_profile", get(account::stripe_profile))
        .merge(tab::router())
        .route_layer(DefaultBodyLimit::disable())
        .route_layer(RequestDecompressionLayer::new())
        .fallback(proxy::forward)
        .method_not_allowed_fallback(proxy::forward)
        .layer(Extension(proxy))
        .layer(Extension(knowledge_service))
        .layer(Extension(free_entitlements))
        .layer(Extension(inference_service))
        .with_state(registry)
        .merge(web_cache)
}

async fn health() -> StatusCode {
    StatusCode::NO_CONTENT
}

/// `NetworkService/IsConnected` probe. Cursor's always-local extension checks
/// connectivity roughly 10s after any slow request starts; a 404/error here is
/// treated as "network disconnected" and aborts in-flight work (e.g. commit
/// message generation) even while the model is still streaming. Always answer
/// connected with an empty `IsConnectedResponse` so local BYOK generation is
/// never cancelled by this probe.
async fn is_connected() -> Result<Response<Body>> {
    let payload = connect::encode_message(&ai::IsConnectedResponse {})?;
    let mut response = Response::new(Body::from(payload));
    *response.status_mut() = StatusCode::OK;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/proto"),
    );
    Ok(response)
}

async fn run_sse_handler(
    State(registry): State<TransportRegistry>,
    Extension(proxy): Extension<CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let (parts, body) = buffered(request).await?;
    let request: agent::BidiRequestId = connect::decode_unary(&body)?;
    associate_model(&parts.extensions, &request.request_id, "cursor_request");
    let route =
        wait_for_route(registry.wait_route(&request.request_id), ROUTE_WAIT_TIMEOUT).await?;
    let trace = registry.trace(&request.request_id);
    trace.resume();
    trace.request(
        "run_sse_request",
        body.clone(),
        serde_json::json!({"request_id": request.request_id}),
    );
    match route {
        crate::cursor::transport::TransportRoute::Local => {
            run_sse::stream(&registry, &request.request_id).await
        }
        crate::cursor::transport::TransportRoute::Upstream(generation) => {
            let response = proxy::forward(
                Extension(proxy),
                Request::from_parts(parts, Body::from(body)),
            )
            .await?;
            Ok(run_sse::upstream(
                registry,
                request.request_id,
                generation,
                response,
                Some(trace),
            )
            .await)
        }
    }
}

async fn run_inference_sse_handler(
    Extension(inference_service): Extension<InferenceService>,
    Extension(proxy): Extension<CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let (parts, body) = buffered(request).await?;
    let request: agent::BidiRequestId = connect::decode_unary(&body)?;
    let request_id = request.request_id;
    associate_model(&parts.extensions, &request_id, "cursor_request");
    let route = wait_for_route(
        inference_service.wait_route(&request_id),
        ROUTE_WAIT_TIMEOUT,
    )
    .await?;
    let cleanup = InferenceCleanup(inference_service, request_id, route.clone());
    match route.as_ref() {
        InferenceRoute::Upstream => {
            let response = proxy::forward(
                Extension(proxy),
                Request::from_parts(parts, Body::from(body)),
            )
            .await?;
            let (parts, body) = response.into_parts();
            let stream = async_stream::stream! {
                let _cleanup = cleanup;
                let mut body = body.into_data_stream();
                while let Some(chunk) = body.next().await {
                    yield chunk;
                }
            };
            Ok(Response::from_parts(parts, Body::from_stream(stream)))
        }
        InferenceRoute::Local(run) => {
            let receiver = run.subscribe();
            let stream =
                run_inference_stream(receiver, Some(cleanup), RUN_INFERENCE_HEARTBEAT_INTERVAL);
            let mut response = Response::new(Body::from_stream(stream));
            response.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/event-stream"),
            );
            response
                .headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
            response
                .headers_mut()
                .insert("connect-protocol-version", HeaderValue::from_static("1"));
            Ok(response)
        }
    }
}

const RUN_INFERENCE_HEARTBEAT_INTERVAL: std::time::Duration = std::time::Duration::from_secs(15);

fn run_inference_heartbeat_frame() -> Bytes {
    let message = inference::RunInferenceServerMessage {
        message: Some(inference::run_inference_server_message::Message::Heartbeat(
            inference::RunInferenceHeartbeat {
                accepts_speculative_invocations: false,
            },
        )),
    };
    connect::encode_message(&message).expect("heartbeat frame encodes cleanly")
}

fn run_inference_stream(
    mut receiver: OutputSubscription,
    cleanup: Option<InferenceCleanup>,
    heartbeat_interval: std::time::Duration,
) -> impl futures_util::Stream<Item = std::result::Result<Bytes, std::convert::Infallible>> {
    let heartbeat = run_inference_heartbeat_frame();
    async_stream::stream! {
        let _cleanup = cleanup;
        loop {
            let next = tokio::select! {
                biased;
                frame = receiver.recv() => Some(frame),
                () = tokio::time::sleep(heartbeat_interval) => None,
            };
            match next {
                Some(Some(frame)) => {
                    let complete = frame
                        .first()
                        .is_some_and(|flag| flag & connect::END_STREAM_FLAG != 0);
                    yield Ok::<Bytes, std::convert::Infallible>(frame);
                    if complete {
                        return;
                    }
                }
                Some(None) => return,
                None => yield Ok::<Bytes, std::convert::Infallible>(heartbeat.clone()),
            }
        }
    }
}

struct InferenceCleanup(InferenceService, String, Arc<InferenceRoute>);

impl Drop for InferenceCleanup {
    fn drop(&mut self) {
        self.0.release_stream(&self.1, &self.2);
    }
}

async fn bidi_handler(
    State(registry): State<TransportRegistry>,
    Extension(proxy): Extension<CursorProxy>,
    Extension(inference_service): Extension<InferenceService>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let (parts, body) = buffered(request).await?;
    let request: ai::BidiAppendRequest = connect::decode_unary(&body)?;
    let (request_id, payload) = bidi::extract_payload(&request)?;
    associate_model(&parts.extensions, request_id, "cursor_request");
    if let Some(route) = inference_service.route(request_id) {
        let message = decode_append(&payload)?;
        return dispatch_inference(
            route,
            &inference_service,
            proxy,
            parts,
            body,
            request_id,
            request.append_seqno,
            message,
        )
        .await;
    }
    let active_local = registry
        .local(request_id)
        .await
        .is_some_and(|handle| handle.accepting_appends());
    let active_upstream = registry.upstream(request_id).await;
    if !active_local && !active_upstream && starts_run_inference(&payload) {
        let message = decode_append(&payload)?;
        let route = inference_service
            .begin(request_id, &message, &parts.headers)
            .await?;
        return dispatch_inference(
            route,
            &inference_service,
            proxy,
            parts,
            body,
            request_id,
            request.append_seqno,
            message,
        )
        .await;
    }
    let mut decoded = match bidi::decode_payload(request_id, request.append_seqno, &payload) {
        Ok(decoded) => decoded,
        Err(_) if active_upstream => {
            let trace = registry.trace(request_id);
            trace.resume();
            let metadata = serde_json::json!({
                "append_seqno": request.append_seqno,
                "message_type": "opaque_upstream",
            });
            trace.request(
                "bidi_request",
                body.clone(),
                trace_outcome(metadata, true, "upstream", None),
            );
            return proxy::forward(
                Extension(proxy),
                Request::from_parts(parts, Body::from(body)),
            )
            .await;
        }
        Err(error) => return Err(error),
    };
    let first_model = decoded.model_id().map(str::to_owned);
    let conversation_id = decoded.conversation_id().map(str::to_owned);
    let trace_metadata = decoded.trace_metadata();
    let trace = registry.trace(&decoded.request_id);
    let local = if let Some(model_id) = first_model.as_deref() {
        let resolved = crate::cursor::variant::resolve_cursor_model(&registry, model_id).await?;
        if resolved.variant.is_some() {
            if let Some(agent::agent_client_message::Message::RunRequest(run_request)) =
                decoded.message.message.as_mut()
            {
                crate::cursor::variant::apply_to_agent_run_request(run_request, &resolved);
            }
        }
        if resolved.local {
            tracing::info!(
                request_id = decoded.request_id,
                model_id = %resolved.base_model_id,
                "routing Cursor Run to BYOK provider"
            );
            true
        } else {
            tracing::info!(
                request_id = decoded.request_id,
                model_id,
                "routing Cursor Run to Cursor upstream"
            );
            false
        }
    } else if registry.local(&decoded.request_id).await.is_some() {
        true
    } else if registry.upstream(&decoded.request_id).await {
        false
    } else {
        trace.resume();
        trace.request(
            "bidi_request",
            body.clone(),
            trace_outcome(trace_metadata, false, "missing_transport", None),
        );
        return Err(crate::Error::Protocol(
            "first BidiAppend message must select a model".into(),
        ));
    };
    if first_model.is_some() {
        trace.begin(
            conversation_id.as_deref(),
            if local {
                "local_byok"
            } else {
                "cursor_official"
            },
            first_model.as_deref(),
        );
    } else {
        trace.resume();
    }
    if !local {
        if first_model.is_some() {
            registry.mark_upstream(&decoded.request_id).await;
        }
        trace.request(
            "bidi_request",
            body.clone(),
            trace_outcome(trace_metadata, true, "upstream", None),
        );
        return proxy::forward(
            Extension(proxy),
            Request::from_parts(parts, Body::from(body)),
        )
        .await;
    }
    let parent = match parent_headers(&parts.headers) {
        Ok(parent) => parent,
        Err(error) => {
            trace.request(
                "bidi_request",
                body,
                trace_outcome(
                    trace_metadata,
                    false,
                    "invalid_parent",
                    Some(error.to_string()),
                ),
            );
            return Err(error);
        }
    };
    match bidi::append(&registry, decoded, parent).await {
        Ok(_) => trace.request(
            "bidi_request",
            body,
            trace_outcome(trace_metadata, true, "local", None),
        ),
        Err(error) => {
            trace.request(
                "bidi_request",
                body,
                trace_outcome(
                    trace_metadata,
                    false,
                    "command_rejected",
                    Some(error.to_string()),
                ),
            );
            return Err(error);
        }
    }
    let mut response = Response::new(axum::body::Body::empty());
    *response.status_mut() = StatusCode::OK;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/proto"),
    );
    Ok(response)
}

#[allow(clippy::too_many_arguments)]
async fn dispatch_inference(
    route: Arc<InferenceRoute>,
    inference_service: &InferenceService,
    proxy: CursorProxy,
    parts: axum::http::request::Parts,
    body: Bytes,
    request_id: &str,
    seqno: i64,
    message: inference::RunInferenceClientMessage,
) -> Result<Response<Body>> {
    match route.as_ref() {
        InferenceRoute::Local(run) => {
            run.append(seqno, message).await?;
            let mut response = Response::new(Body::empty());
            response.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/proto"),
            );
            Ok(response)
        }
        InferenceRoute::Upstream => {
            let opening = matches!(
                message.message,
                Some(inference::run_inference_client_message::Message::RunRequest(_))
            );
            let finished = matches!(
                message.message,
                Some(inference::run_inference_client_message::Message::FinishRun(
                    _
                ))
            );
            let response = proxy::forward(
                Extension(proxy),
                Request::from_parts(parts, Body::from(body)),
            )
            .await;
            let rejected_open = opening
                && response
                    .as_ref()
                    .map_or(true, |response| !response.status().is_success());
            if finished || rejected_open {
                inference_service.finish(request_id, &route);
            }
            response
        }
    }
}

fn trace_outcome(
    mut metadata: serde_json::Value,
    accepted: bool,
    route_outcome: &str,
    error: Option<String>,
) -> serde_json::Value {
    if let Some(metadata) = metadata.as_object_mut() {
        metadata.insert("accepted".into(), accepted.into());
        metadata.insert("route_outcome".into(), route_outcome.into());
        if let Some(error) = error {
            metadata.insert("error".into(), error.into());
        }
    }
    metadata
}

#[cfg(test)]
#[path = "handlers/run_inference_tests.rs"]
mod run_inference_tests;

async fn buffered(request: Request<Body>) -> Result<(axum::http::request::Parts, Bytes)> {
    let (parts, body) = request.into_parts();
    let body = proxy::read_request_body(body).await?;
    Ok((parts, body))
}

fn parent_headers(headers: &HeaderMap) -> Result<Option<TransportParent>> {
    Ok(header_text(headers, "x-parent-agent-tool-call-id")?
        .filter(|value| !value.is_empty())
        .map(|tool_call_id| TransportParent {
            tool_call_id: tool_call_id.into(),
        }))
}

fn header_text<'a>(headers: &'a HeaderMap, name: &str) -> Result<Option<&'a str>> {
    headers
        .get(name)
        .map(|value| value.to_str())
        .transpose()
        .map_err(|error| crate::Error::Protocol(format!("invalid {name} header: {error}")))
}

#[cfg(test)]
mod parent_header_tests {
    use super::*;

    fn headers(request_id: Option<&str>, tool_call_id: Option<&str>) -> HeaderMap {
        let mut headers = HeaderMap::new();
        if let Some(value) = request_id {
            headers.insert("x-parent-request-id", value.parse().unwrap());
        }
        if let Some(value) = tool_call_id {
            headers.insert("x-parent-agent-tool-call-id", value.parse().unwrap());
        }
        headers
    }

    fn parent(tool_call_id: &str) -> TransportParent {
        TransportParent {
            tool_call_id: tool_call_id.into(),
        }
    }

    #[test]
    fn both_headers_preserve_the_parent_tool_call() {
        assert_eq!(
            parent_headers(&headers(Some("req"), Some("tool"))).unwrap(),
            Some(parent("tool"))
        );
    }

    #[test]
    fn missing_request_id_keeps_the_parent_tool_call() {
        assert_eq!(
            parent_headers(&headers(None, Some("tool"))).unwrap(),
            Some(parent("tool"))
        );
    }

    #[test]
    fn missing_tool_call_id_means_no_parent() {
        assert_eq!(parent_headers(&headers(Some("req"), None)).unwrap(), None);
    }

    #[test]
    fn no_headers_or_empty_headers_mean_no_parent() {
        assert_eq!(parent_headers(&headers(None, None)).unwrap(), None);
        assert_eq!(parent_headers(&headers(Some(""), Some(""))).unwrap(), None);
        assert_eq!(
            parent_headers(&headers(Some(""), Some("tool"))).unwrap(),
            Some(parent("tool"))
        );
    }
}
