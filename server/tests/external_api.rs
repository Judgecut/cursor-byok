#[path = "support/fake_provider.rs"]
mod fake_provider;
#[path = "support/fixtures.rs"]
mod fixtures;

use std::{collections::HashSet, sync::Arc, time::Duration};

use axum::{
    body::{to_bytes, Body},
    http::{header, HeaderMap, Request, StatusCode},
    response::IntoResponse,
    routing::post,
    Json, Router,
};
use cursor_server::{
    api::byok,
    control,
    model::{ModelConfigInput, ProjectedContent, ProviderConfigInput, RequestFormat, Usage},
    network::NetworkClients,
    plugin::{PluginRegistry, PluginRuntime},
    provider::{FinishReason, ModelEvent, ProviderRouter},
    store::{ExternalApiSettings, LlmCallFilter},
};
use serde_json::{json, Value};
use tower::ServiceExt;

fn provider_input(name: &str, base_url: &str) -> ProviderConfigInput {
    ProviderConfigInput {
        icon: None,
        sort_order: 0,
        name: name.into(),
        base_url: base_url.into(),
        api_key: "upstream".into(),
        custom_headers_enabled: false,
        custom_headers: json!({}),
    }
}

fn model_input(provider_id: &str) -> ModelConfigInput {
    ModelConfigInput {
        provider_id: provider_id.into(),
        request_format: RequestFormat::OpenAiChat,
        request_url_override: None,
        extra_params_enabled: false,
        extra_params: serde_json::json!({}),
        sort_order: 0,
        display_name: "Example".into(),
        tooltip_data: "test".into(),
        model_id: "qwen/model".into(),
        reasoning_effort: None,
        context_window_tokens: None,
        max_output_tokens: None,
        anthropic_thinking_effort: None,
        thinking_budget_tokens: None,
    }
}

async fn setup() -> (
    axum::Router,
    fake_provider::FakeProvider,
    cursor_server::store::Store,
    tempfile::TempDir,
) {
    let (directory, store) = fixtures::temp_store().await;
    let default_provider = store
        .create_provider(&provider_input("work", "https://example.com/v1"))
        .await
        .unwrap();
    store
        .create_model(&model_input(&default_provider.provider_id))
        .await
        .unwrap();
    let runtime = PluginRuntime::managed().unwrap();
    let plugins = PluginRegistry::managed(store.clone(), runtime.clone(), "0.1.0".into()).unwrap();
    let provider = fake_provider::FakeProvider::default();
    let shared_provider = Arc::new(provider.clone());
    let control = control::ControlService::new(
        store.clone(),
        shared_provider.clone(),
        runtime,
        plugins.clone(),
        NetworkClients::new(store.clone()),
        "0.1.0".into(),
    )
    .unwrap();
    let router = byok::router(store.clone(), plugins, shared_provider, None)
        .merge(control::api_router(control));
    (router, provider, store, directory)
}

#[tokio::test]
async fn management_settings_enable_the_external_route_without_restart() {
    let (router, _provider, _store, _directory) = setup().await;
    let (status, body) = send(
        router.clone(),
        "GET",
        "/__byok-api__/api/settings/external-api",
        None,
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["enabled"],
        false
    );
    let (status, _) = send(
        router.clone(),
        "PUT",
        "/__byok-api__/api/settings/external-api",
        None,
        json!({"enabled":true,"api_key":"changed-key"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        send(
            router,
            "GET",
            "/byok/v1/models",
            Some("changed-key"),
            json!({})
        )
        .await
        .0,
        StatusCode::OK
    );
}

async fn send(
    router: axum::Router,
    method: &str,
    path: &str,
    key: Option<&str>,
    body: Value,
) -> (StatusCode, String) {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(key) = key {
        request = request.header(header::AUTHORIZATION, format!("Bearer {key}"));
    }
    let response = router
        .oneshot(request.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

#[tokio::test]
async fn disabled_and_unauthorized_requests_cannot_list_models() {
    let (router, _provider, store, _directory) = setup().await;
    assert_eq!(
        send(
            router.clone(),
            "GET",
            "/byok/v1/models",
            Some("secret"),
            json!({})
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    store
        .set_external_api_settings(ExternalApiSettings {
            enabled: true,
            api_key: "secret".into(),
        })
        .await
        .unwrap();
    assert_eq!(
        send(router.clone(), "GET", "/byok/v1/models", None, json!({}))
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        send(
            router.clone(),
            "GET",
            "/byok/v1/models",
            Some("wrong"),
            json!({})
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );
    let (status, body) = send(router, "GET", "/byok/v1/models", Some("secret"), json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["data"][0]["id"],
        "work/qwen/model"
    );
}

#[tokio::test]
async fn duplicate_public_model_ids_use_the_first_configured_model() {
    let (router, provider, store, _directory) = setup().await;
    let first = store.models().await.unwrap().remove(0);
    let backup_provider = store
        .create_provider(&provider_input("work", "https://backup.example.com/v1"))
        .await
        .unwrap();
    let mut duplicate = model_input(&backup_provider.provider_id);
    duplicate.sort_order = 1;
    duplicate.display_name = "Backup".into();
    store.create_model(&duplicate).await.unwrap();
    let mut distinct = model_input(&first.provider_id);
    distinct.sort_order = 2;
    distinct.model_id = "qwen/other".into();
    store.create_model(&distinct).await.unwrap();
    store
        .set_external_api_settings(ExternalApiSettings {
            enabled: true,
            api_key: "secret".into(),
        })
        .await
        .unwrap();

    let (status, body) = send(
        router.clone(),
        "GET",
        "/byok/v1/models",
        Some("secret"),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let models = serde_json::from_str::<Value>(&body).unwrap();
    let ids = models["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|model| model["id"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(ids, ["work/qwen/model", "work/qwen/other"]);

    provider.push(vec![
        ModelEvent::TextDelta("ok".into()),
        ModelEvent::Done(FinishReason::Stop),
    ]);
    let (status, body) = send(
        router,
        "POST",
        "/byok/v1/chat/completions",
        Some("secret"),
        json!({"model":"work/qwen/model","messages":[{"role":"user","content":"hello"}]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(provider.requests()[0].model.model_id, first.model_hash);
}

#[tokio::test]
async fn control_reorder_routes_and_external_api_follow_provider_first_order() {
    let (router, provider, store, _directory) = setup().await;
    store
        .set_external_api_settings(ExternalApiSettings {
            enabled: true,
            api_key: "secret".into(),
        })
        .await
        .unwrap();

    let first_model = store.models().await.unwrap().remove(0);
    let p1_id = first_model.provider_id.clone();

    let p2 = store
        .create_provider(&provider_input("work", "https://backup.example.com/v1"))
        .await
        .unwrap();
    let mut p2_first = model_input(&p2.provider_id);
    p2_first.sort_order = 1;
    p2_first.display_name = "Backup First".into();
    let p2_first = store.create_model(&p2_first).await.unwrap();

    let mut p2_second = model_input(&p2.provider_id);
    p2_second.sort_order = 2;
    p2_second.display_name = "Backup Second".into();
    p2_second.model_id = "qwen/extra".into();
    let p2_second = store.create_model(&p2_second).await.unwrap();

    // Give p1's model a higher model sort_order than p2's models to prove
    // provider sort_order takes precedence over model sort_order.
    let mut p1_second = model_input(&p1_id);
    p1_second.sort_order = 10;
    p1_second.display_name = "Primary Second".into();
    p1_second.model_id = "qwen/primary-two".into();
    let p1_second = store.create_model(&p1_second).await.unwrap();

    // Obsolete global /models/order route must be removed: Axum routes it
    // to /models/{model_hash} ("order"), which rejects the ModelOrder body.
    let (legacy_status, _) = send(
        router.clone(),
        "PUT",
        "/__byok-api__/api/models/order",
        None,
        json!({"model_hashes": []}),
    )
    .await;
    assert_eq!(legacy_status, StatusCode::UNPROCESSABLE_ENTITY);

    // Reorder providers via HTTP so p2 comes first.
    let (status, body) = send(
        router.clone(),
        "PUT",
        "/__byok-api__/api/providers/order",
        None,
        json!({"provider_ids": [p2.provider_id, p1_id]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let reordered_providers: Vec<Value> = serde_json::from_str(&body).unwrap();
    assert_eq!(reordered_providers[0]["provider_id"], p2.provider_id);
    assert_eq!(reordered_providers[0]["sort_order"], 1);
    assert_eq!(reordered_providers[1]["provider_id"], p1_id);
    assert_eq!(reordered_providers[1]["sort_order"], 2);

    // Reorder p2's models via per-provider HTTP route.
    let (status, body) = send(
        router.clone(),
        "PUT",
        &format!(
            "/__byok-api__/api/providers/{}/models/order",
            p2.provider_id
        ),
        None,
        json!({"model_hashes": [p2_second.model_hash, p2_first.model_hash]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let all_models: Vec<Value> = serde_json::from_str(&body).unwrap();
    assert_eq!(
        all_models
            .iter()
            .map(|m| m["model_hash"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec![
            p2_second.model_hash.as_str(),
            p2_first.model_hash.as_str(),
            first_model.model_hash.as_str(),
            p1_second.model_hash.as_str(),
        ]
    );

    // Mismatch / unknown provider checks on HTTP routes.
    let (bad_provider_order, _) = send(
        router.clone(),
        "PUT",
        "/__byok-api__/api/providers/order",
        None,
        json!({"provider_ids": [p2.provider_id]}),
    )
    .await;
    assert_eq!(bad_provider_order, StatusCode::BAD_REQUEST);

    let (missing_provider, _) = send(
        router.clone(),
        "PUT",
        "/__byok-api__/api/providers/nonexistent/models/order",
        None,
        json!({"model_hashes": []}),
    )
    .await;
    assert_eq!(missing_provider, StatusCode::NOT_FOUND);

    let (cross_provider_model, _) = send(
        router.clone(),
        "PUT",
        &format!(
            "/__byok-api__/api/providers/{}/models/order",
            p2.provider_id
        ),
        None,
        json!({"model_hashes": [p2_second.model_hash, first_model.model_hash]}),
    )
    .await;
    assert_eq!(cross_provider_model, StatusCode::BAD_REQUEST);

    // /byok/v1/models reflects provider-first order, and duplicate work/qwen/model
    // now resolves to p2_first (because p2 is now provider #1).
    let (status, body) = send(
        router.clone(),
        "GET",
        "/byok/v1/models",
        Some("secret"),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let listed = serde_json::from_str::<Value>(&body).unwrap();
    let ids = listed["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|model| model["id"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        ids,
        [
            "work/qwen/extra",
            "work/qwen/model",
            "work/qwen/primary-two"
        ]
    );

    provider.push(vec![
        ModelEvent::TextDelta("ok".into()),
        ModelEvent::Done(FinishReason::Stop),
    ]);
    let (status, body) = send(
        router,
        "POST",
        "/byok/v1/chat/completions",
        Some("secret"),
        json!({"model":"work/qwen/model","messages":[{"role":"user","content":"hello"}]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(provider.requests()[0].model.model_id, p2_first.model_hash);
}

#[tokio::test]
async fn all_three_protocols_use_the_public_model_id() {
    let (router, provider, store, _directory) = setup().await;
    store
        .set_external_api_settings(ExternalApiSettings {
            enabled: true,
            api_key: "secret".into(),
        })
        .await
        .unwrap();
    for (path, body) in [
        (
            "/byok/v1/chat/completions",
            json!({"model":"work/qwen/model","messages":[{"role":"user","content":"hello"}]}),
        ),
        (
            "/byok/v1/responses",
            json!({"model":"work/qwen/model","input":"hello"}),
        ),
        (
            "/byok/v1/messages",
            json!({"model":"work/qwen/model","max_tokens":100,"messages":[{"role":"user","content":"hello"}]}),
        ),
    ] {
        provider.push(vec![
            ModelEvent::TextStart,
            ModelEvent::TextDelta("world".into()),
            ModelEvent::TextEnd,
            ModelEvent::Done(FinishReason::Stop),
        ]);
        let (status, response) = send(router.clone(), "POST", path, Some("secret"), body).await;
        assert_eq!(status, StatusCode::OK, "{path}: {response}");
        assert!(response.contains("world"), "{path}: {response}");
    }
    assert_eq!(provider.requests().len(), 3);
    assert!(provider
        .requests()
        .iter()
        .all(|request| request.model.model_id != "work/qwen/model"));
}

#[tokio::test]
async fn streaming_chat_returns_incremental_sse_and_tool_calls() {
    let (router, provider, store, _directory) = setup().await;
    store
        .set_external_api_settings(ExternalApiSettings {
            enabled: true,
            api_key: "secret".into(),
        })
        .await
        .unwrap();
    provider.push(vec![
        ModelEvent::TextStart,
        ModelEvent::TextDelta("hello".into()),
        ModelEvent::TextEnd,
        ModelEvent::ToolCallStart {
            index: 0,
            call_id: "call_1".into(),
            name: "lookup".into(),
        },
        ModelEvent::ToolCallArgumentsDelta {
            index: 0,
            delta: "{\"q\":1}".into(),
        },
        ModelEvent::ToolCallEnd { index: 0 },
        ModelEvent::Done(FinishReason::ToolUse),
    ]);
    let (status, body) = send(router, "POST", "/byok/v1/chat/completions", Some("secret"),
        json!({"model":"work/qwen/model","stream":true,"messages":[{"role":"user","content":"hello"}]})).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("chat.completion.chunk"));
    assert!(body.contains("lookup"));
    assert!(body.contains("tool_calls"));
    assert!(body.contains("[DONE]"));
}

#[tokio::test]
async fn chat_tool_result_keeps_the_assistant_function_name() {
    let (router, provider, store, _directory) = setup().await;
    store
        .set_external_api_settings(ExternalApiSettings {
            enabled: true,
            api_key: "secret".into(),
        })
        .await
        .unwrap();
    provider.push(vec![
        ModelEvent::TextDelta("done".into()),
        ModelEvent::Done(FinishReason::Stop),
    ]);
    let body = json!({"model":"work/qwen/model","messages":[
        {"role":"user","content":"find it"},
        {"role":"assistant","tool_calls":[{"id":"call_1","type":"function","function":{"name":"lookup","arguments":"{\"q\":1}"}}]},
        {"role":"tool","tool_call_id":"call_1","content":"found"}
    ]});
    assert_eq!(
        send(
            router,
            "POST",
            "/byok/v1/chat/completions",
            Some("secret"),
            body
        )
        .await
        .0,
        StatusCode::OK
    );
    let requests = provider.requests();
    let ProjectedContent::ToolResult(result) = &requests[0].history[2].content else {
        panic!("expected tool result");
    };
    assert_eq!(result.name, "lookup");
}

#[tokio::test]
async fn responses_and_messages_stream_with_protocol_end_events() {
    let (router, provider, store, _directory) = setup().await;
    store
        .set_external_api_settings(ExternalApiSettings {
            enabled: true,
            api_key: "secret".into(),
        })
        .await
        .unwrap();
    for (path, request, terminal) in [
        (
            "/byok/v1/responses",
            json!({"model":"work/qwen/model","input":"hello","stream":true}),
            "response.completed",
        ),
        (
            "/byok/v1/messages",
            json!({"model":"work/qwen/model","max_tokens":100,"messages":[{"role":"user","content":"hello"}],"stream":true}),
            "message_stop",
        ),
    ] {
        provider.push(vec![
            ModelEvent::TextDelta("world".into()),
            ModelEvent::Done(FinishReason::Stop),
        ]);
        let (status, body) = send(router.clone(), "POST", path, Some("secret"), request).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains(terminal), "{path}: {body}");
    }
}

#[tokio::test]
async fn responses_stream_emits_complete_text_and_tool_item_lifecycles() {
    let (router, provider, store, _directory) = setup().await;
    store
        .set_external_api_settings(ExternalApiSettings {
            enabled: true,
            api_key: "secret".into(),
        })
        .await
        .unwrap();
    provider.push(vec![
        ModelEvent::TextStart,
        ModelEvent::TextDelta("hello".into()),
        ModelEvent::TextEnd,
        ModelEvent::ToolCallStart {
            index: 0,
            call_id: "call_1".into(),
            name: "lookup".into(),
        },
        ModelEvent::ToolCallArgumentsDelta {
            index: 0,
            delta: "{\"q\":1}".into(),
        },
        ModelEvent::ToolCallEnd { index: 0 },
        ModelEvent::Done(FinishReason::ToolUse),
    ]);
    let (status, body) = send(
        router,
        "POST",
        "/byok/v1/responses",
        Some("secret"),
        json!({"model":"work/qwen/model","input":"hello","stream":true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let events = body
        .lines()
        .filter_map(|line| line.strip_prefix("event: "))
        .collect::<Vec<_>>();
    assert_eq!(
        events,
        [
            "response.created",
            "response.in_progress",
            "response.output_item.added",
            "response.content_part.added",
            "response.output_text.delta",
            "response.output_text.done",
            "response.content_part.done",
            "response.output_item.done",
            "response.output_item.added",
            "response.function_call_arguments.delta",
            "response.function_call_arguments.done",
            "response.output_item.done",
            "response.completed",
        ]
    );
    assert!(body.contains("\"output_index\":1"), "{body}");
}

#[tokio::test]
async fn messages_stream_closes_each_content_block_before_stopping() {
    let (router, provider, store, _directory) = setup().await;
    store
        .set_external_api_settings(ExternalApiSettings {
            enabled: true,
            api_key: "secret".into(),
        })
        .await
        .unwrap();
    provider.push(vec![
        ModelEvent::TextStart,
        ModelEvent::TextDelta("hello".into()),
        ModelEvent::TextEnd,
        ModelEvent::ToolCallStart {
            index: 0,
            call_id: "call_1".into(),
            name: "lookup".into(),
        },
        ModelEvent::ToolCallArgumentsDelta {
            index: 0,
            delta: "{\"q\":1}".into(),
        },
        ModelEvent::ToolCallEnd { index: 0 },
        ModelEvent::Done(FinishReason::ToolUse),
    ]);
    let (status, body) = send(router, "POST", "/byok/v1/messages", Some("secret"),
        json!({"model":"work/qwen/model","max_tokens":100,"messages":[{"role":"user","content":"hello"}],"stream":true})).await;
    assert_eq!(status, StatusCode::OK);
    let events = body
        .lines()
        .filter_map(|line| line.strip_prefix("event: "))
        .collect::<Vec<_>>();
    assert_eq!(
        events,
        [
            "message_start",
            "content_block_start",
            "content_block_delta",
            "content_block_stop",
            "content_block_start",
            "content_block_delta",
            "content_block_stop",
            "message_delta",
            "message_stop",
        ]
    );
    assert!(body.contains("\"index\":1"), "{body}");
}

#[tokio::test]
async fn all_protocols_preserve_cached_usage_in_streaming_and_complete_responses() {
    let (router, provider, store, _directory) = setup().await;
    store
        .set_external_api_settings(ExternalApiSettings {
            enabled: true,
            api_key: "secret".into(),
        })
        .await
        .unwrap();
    let usage = Usage {
        input_tokens: Some(1_000),
        context_input_tokens: Some(1_000),
        output_tokens: Some(50),
        total_tokens: Some(1_050),
        cache_read_tokens: Some(800),
        cache_write_tokens: Some(20),
        reasoning_tokens: Some(10),
    };
    for (path, request, usage_pointer, cached_pointer, expected_input) in [
        (
            "/byok/v1/chat/completions",
            json!({"model":"work/qwen/model","messages":[{"role":"user","content":"hello"}]}),
            "/usage",
            "/prompt_tokens_details/cached_tokens",
            1_000,
        ),
        (
            "/byok/v1/responses",
            json!({"model":"work/qwen/model","input":"hello"}),
            "/response/usage",
            "/input_tokens_details/cached_tokens",
            1_000,
        ),
        (
            "/byok/v1/messages",
            json!({"model":"work/qwen/model","max_tokens":100,"messages":[{"role":"user","content":"hello"}]}),
            "/usage",
            "/cache_read_input_tokens",
            180,
        ),
    ] {
        for stream in [false, true] {
            provider.push(vec![
                ModelEvent::TextDelta("world".into()),
                ModelEvent::Usage(usage),
                ModelEvent::Done(FinishReason::Stop),
            ]);
            let mut request = request.clone();
            request["stream"] = json!(stream);
            let (status, body) = send(router.clone(), "POST", path, Some("secret"), request).await;
            assert_eq!(status, StatusCode::OK, "{path}: {body}");
            let response = if stream {
                body.lines()
                    .filter_map(|line| line.strip_prefix("data: "))
                    .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                    .find(|event| match path {
                        "/byok/v1/chat/completions" => event.get("usage").is_some(),
                        "/byok/v1/responses" => event["type"] == "response.completed",
                        _ => event["type"] == "message_delta",
                    })
                    .unwrap_or_else(|| panic!("missing usage event in {path}: {body}"))
            } else {
                serde_json::from_str::<Value>(&body).unwrap()
            };
            let usage = response
                .pointer(if stream { usage_pointer } else { "/usage" })
                .unwrap();
            assert_eq!(
                usage.pointer(cached_pointer),
                Some(&json!(800)),
                "{path} stream={stream}: {body}"
            );
            let input_field = if path == "/byok/v1/chat/completions" {
                "prompt_tokens"
            } else {
                "input_tokens"
            };
            assert_eq!(
                usage[input_field], expected_input,
                "{path} stream={stream}: {body}"
            );
            if path == "/byok/v1/messages" {
                assert_eq!(usage["cache_creation_input_tokens"], 20, "{body}");
            }
            if stream && path == "/byok/v1/chat/completions" {
                let finished = body.find("\"finish_reason\":\"stop\"").unwrap();
                let usage_position = body.find("\"cached_tokens\":800").unwrap();
                let done = body.find("[DONE]").unwrap();
                assert!(finished < usage_position && usage_position < done, "{body}");
            }
        }
    }
}

#[tokio::test]
async fn all_entry_and_upstream_protocol_pairs_preserve_cache_usage() {
    let (_directory, store) = fixtures::temp_store().await;
    let default_provider = store
        .create_provider(&provider_input("work", "https://example.com/v1"))
        .await
        .unwrap();
    store
        .create_model(&model_input(&default_provider.provider_id))
        .await
        .unwrap();
    store
        .set_external_api_settings(ExternalApiSettings {
            enabled: true,
            api_key: "secret".into(),
        })
        .await
        .unwrap();
    let runtime = PluginRuntime::managed().unwrap();
    let plugins = PluginRegistry::managed(store.clone(), runtime, "0.1.0".into()).unwrap();
    let fake = fake_provider::FakeProvider::default();
    let inner = byok::router(store.clone(), plugins.clone(), Arc::new(fake.clone()), None);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move { axum::serve(listener, inner).await.unwrap() });

    for (order, group, request_format) in [
        (1, "bridge-chat", RequestFormat::OpenAiChat),
        (2, "bridge-responses", RequestFormat::OpenAiResponses),
        (3, "bridge-messages", RequestFormat::Anthropic),
    ] {
        let mut provider_cfg = provider_input(group, &format!("http://127.0.0.1:{port}/byok/v1"));
        provider_cfg.sort_order = order;
        provider_cfg.api_key = "secret".into();
        let created_provider = store.create_provider(&provider_cfg).await.unwrap();
        let mut model = model_input(&created_provider.provider_id);
        model.request_format = request_format;
        model.sort_order = order;
        model.display_name = format!("Bridge {group}");
        model.model_id = "work/qwen/model".into();
        store.create_model(&model).await.unwrap();
    }
    let provider = ProviderRouter::new(
        store.clone(),
        plugins.clone(),
        NetworkClients::new(store.clone()),
        Duration::from_secs(10),
        Duration::from_secs(10),
    );
    let outer = byok::router(
        store.clone(),
        plugins,
        Arc::new(provider),
        Some(byok::NativeForwarder::new(
            store.clone(),
            NetworkClients::new(store.clone()),
            Duration::from_secs(10),
            Duration::from_secs(10),
        )),
    );
    for (path, request) in [
        (
            "/byok/v1/chat/completions",
            json!({"messages":[{"role":"user","content":"hello"}],
                "tools":[{"type":"function","function":{"name":"lookup","description":"Look up a value","parameters":{"type":"object","properties":{"q":{"type":"string"}}}}}]}),
        ),
        (
            "/byok/v1/responses",
            json!({"input":"hello",
            "tools":[{"type":"function","name":"lookup","description":"Look up a value","parameters":{"type":"object","properties":{"q":{"type":"string"}}}}]}),
        ),
        (
            "/byok/v1/messages",
            json!({"max_tokens":100,"messages":[{"role":"user","content":"hello"}],
                "tools":[{"name":"lookup","description":"Look up a value","input_schema":{"type":"object","properties":{"q":{"type":"string"}}}}]}),
        ),
    ] {
        for group in ["bridge-chat", "bridge-responses", "bridge-messages"] {
            for stream in [false, true] {
                let prior_calls: HashSet<_> = store
                    .llm_calls(&LlmCallFilter::with_limit(100))
                    .await
                    .unwrap()
                    .into_iter()
                    .map(|call| call.call_id)
                    .collect();
                fake.push(vec![
                    ModelEvent::TextStart,
                    ModelEvent::TextDelta("world".into()),
                    ModelEvent::TextEnd,
                    ModelEvent::ToolCallStart {
                        index: 0,
                        call_id: "call_1".into(),
                        name: "lookup".into(),
                    },
                    ModelEvent::ToolCallArgumentsDelta {
                        index: 0,
                        delta: "{\"q\":\"x\"}".into(),
                    },
                    ModelEvent::ToolCallEnd { index: 0 },
                    ModelEvent::Usage(Usage {
                        input_tokens: Some(1_000),
                        context_input_tokens: Some(1_000),
                        output_tokens: Some(50),
                        total_tokens: Some(1_050),
                        cache_read_tokens: Some(800),
                        ..Usage::default()
                    }),
                    ModelEvent::Done(FinishReason::ToolUse),
                ]);
                let mut request = request.clone();
                request["model"] = json!(format!("{group}/work/qwen/model"));
                request["stream"] = json!(stream);
                let (status, body) =
                    send(outer.clone(), "POST", path, Some("secret"), request).await;
                assert_eq!(
                    status,
                    StatusCode::OK,
                    "{path} -> {group} stream={stream}: {body}"
                );
                assert!(
                    body.contains("world"),
                    "{path} -> {group} stream={stream}: {body}"
                );
                assert!(
                    body.contains("lookup") && body.contains("call_1"),
                    "{path} -> {group} stream={stream}: {body}"
                );
                let requests = fake.requests();
                let forwarded = requests.last().unwrap();
                assert_eq!(
                    forwarded.prompt.tools.len(),
                    1,
                    "{path} -> {group} stream={stream}"
                );
                assert_eq!(
                    forwarded.prompt.tools[0].name, "lookup",
                    "{path} -> {group} stream={stream}"
                );
                let calls = store
                    .llm_calls(&LlmCallFilter::with_limit(100))
                    .await
                    .unwrap();
                let call = calls
                    .iter()
                    .find(|call| {
                        call.display_name == format!("Bridge {group}")
                            && !prior_calls.contains(&call.call_id)
                    })
                    .unwrap();
                assert_eq!(
                    call.cache_read_tokens,
                    Some(800),
                    "{path} -> {group} stream={stream}"
                );
            }
        }
    }
    assert_eq!(fake.requests().len(), 18);
    server.abort();
}

#[tokio::test]
async fn matching_http_protocols_forward_native_requests_and_responses() {
    let (directory, store) = fixtures::temp_store().await;
    store
        .set_external_api_settings(ExternalApiSettings {
            enabled: true,
            api_key: "secret".into(),
        })
        .await
        .unwrap();
    let runtime = PluginRuntime::managed().unwrap();
    let plugins = PluginRegistry::managed(store.clone(), runtime, "0.1.0".into()).unwrap();
    let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel::<(HeaderMap, Value)>();
    let upstream = Router::new().route(
        "/{*path}",
        post(move |headers: HeaderMap, Json(body): Json<Value>| {
            let sender = sender.clone();
            async move {
                sender.send((headers, body.clone())).unwrap();
                if body["native_error"] == true {
                    return (
                        StatusCode::TOO_MANY_REQUESTS,
                        Json(json!({"error":"native-rate-limit"})),
                    )
                        .into_response();
                }
                if body["stream"] == true {
                    (
                        [(header::CONTENT_TYPE, "text/event-stream")],
                        "data: {\"native_marker\":\"untouched-stream\"}\n\n",
                    )
                        .into_response()
                } else {
                    Json(json!({"native_marker":"untouched-complete","echo":body})).into_response()
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    for (order, group, request_format, path, request) in [
        (
            1,
            "chat",
            RequestFormat::OpenAiChat,
            "/byok/v1/chat/completions",
            json!({"messages":[{"role":"user","content":"hi"}],"native_extension":{"keep":1}}),
        ),
        (
            2,
            "responses",
            RequestFormat::OpenAiResponses,
            "/byok/v1/responses",
            json!({"input":[{"type":"native_unsupported","value":1}],"native_extension":{"keep":2}}),
        ),
        (
            3,
            "messages",
            RequestFormat::Anthropic,
            "/byok/v1/messages",
            json!({"max_tokens":100,"messages":[{"role":"user","content":[{"type":"document","source":{"type":"url","url":"https://example.com"}}]}],"native_extension":{"keep":3}}),
        ),
    ] {
        let mut provider_cfg = provider_input(group, &format!("http://127.0.0.1:{port}/byok/v1"));
        provider_cfg.sort_order = order;
        let created_provider = store.create_provider(&provider_cfg).await.unwrap();
        let mut model = model_input(&created_provider.provider_id);
        model.request_format = request_format;
        model.sort_order = order;
        model.model_id = "native-model".into();
        store.create_model(&model).await.unwrap();
        for stream in [false, true] {
            let mut request = request.clone();
            request["model"] = json!(format!("{group}/native-model"));
            request["stream"] = json!(stream);
            let (status, body) = send(
                byok::router(
                    store.clone(),
                    plugins.clone(),
                    Arc::new(fake_provider::FakeProvider::default()),
                    Some(byok::NativeForwarder::new(
                        store.clone(),
                        NetworkClients::new(store.clone()),
                        Duration::from_secs(10),
                        Duration::from_secs(10),
                    )),
                ),
                "POST",
                path,
                Some("secret"),
                request.clone(),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{path} stream={stream}: {body}");
            if stream {
                assert_eq!(body, "data: {\"native_marker\":\"untouched-stream\"}\n\n");
            } else {
                assert_eq!(
                    serde_json::from_str::<Value>(&body).unwrap()["native_marker"],
                    "untouched-complete"
                );
            }
            let (upstream_headers, forwarded) = receiver.recv().await.unwrap();
            request["model"] = json!("native-model");
            assert_eq!(forwarded, request);
            if request_format == RequestFormat::Anthropic {
                assert_eq!(upstream_headers["x-api-key"], "upstream");
                assert_eq!(upstream_headers["anthropic-version"], "2023-06-01");
                assert!(!upstream_headers.contains_key(header::AUTHORIZATION));
            } else {
                assert_eq!(upstream_headers[header::AUTHORIZATION], "Bearer upstream");
                assert!(!upstream_headers.contains_key("x-api-key"));
            }
        }
    }
    let mut error_request = json!({"model":"chat/native-model","messages":[],"native_error":true});
    let (status, body) = send(
        byok::router(
            store.clone(),
            plugins,
            Arc::new(fake_provider::FakeProvider::default()),
            Some(byok::NativeForwarder::new(
                store.clone(),
                NetworkClients::new(store.clone()),
                Duration::from_secs(10),
                Duration::from_secs(10),
            )),
        ),
        "POST",
        "/byok/v1/chat/completions",
        Some("secret"),
        error_request.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["error"],
        "native-rate-limit"
    );
    error_request["model"] = json!("native-model");
    assert_eq!(receiver.recv().await.unwrap().1, error_request);
    server.abort();
    drop(directory);
}

#[tokio::test]
async fn streaming_upstream_handshake_error_preserves_http_status() {
    let (router, provider, store, _directory) = setup().await;
    store
        .set_external_api_settings(ExternalApiSettings {
            enabled: true,
            api_key: "secret".into(),
        })
        .await
        .unwrap();
    provider.push_error(cursor_server::Error::Upstream {
        status: Some(429),
        code: Some("rate_limit".into()),
        message: "rate limited".into(),
    });
    let (status, body) = send(
        router,
        "POST",
        "/byok/v1/responses",
        Some("secret"),
        json!({"model":"work/qwen/model","input":"hello","stream":true}),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert!(body.contains("rate limited"), "{body}");
}

#[tokio::test]
async fn cross_protocol_forwards_thinking_and_reindexes_nonzero_tools() {
    let (router, provider, store, _directory) = setup().await;
    store
        .set_external_api_settings(ExternalApiSettings {
            enabled: true,
            api_key: "secret".into(),
        })
        .await
        .unwrap();
    provider.push(vec![
        ModelEvent::ThinkingStart,
        ModelEvent::ThinkingDelta("reasoning step".into()),
        ModelEvent::ThinkingEnd,
        ModelEvent::TextStart,
        ModelEvent::TextDelta("answer".into()),
        ModelEvent::TextEnd,
        ModelEvent::ToolCallStart {
            index: 2,
            call_id: "call_2".into(),
            name: "lookup".into(),
        },
        ModelEvent::ToolCallArgumentsDelta {
            index: 2,
            delta: "{\"q\":1}".into(),
        },
        ModelEvent::ToolCallEnd { index: 2 },
        ModelEvent::Done(FinishReason::ToolUse),
    ]);
    let (status, body) = send(
        router,
        "POST",
        "/byok/v1/messages",
        Some("secret"),
        json!({
            "model": "work/qwen/model",
            "max_tokens": 100,
            "stream": true,
            "messages": [{"role":"user","content":"hello"}]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("reasoning step"), "{body}");
    assert!(body.contains("\"index\":2"), "{body}");
    assert!(body.contains("lookup"), "{body}");
}

#[tokio::test]
async fn native_passthrough_custom_headers_override_default_auth() {
    let (_directory, store) = fixtures::temp_store().await;
    store
        .set_external_api_settings(ExternalApiSettings {
            enabled: true,
            api_key: "secret".into(),
        })
        .await
        .unwrap();
    let runtime = PluginRuntime::managed().unwrap();
    let plugins = PluginRegistry::managed(store.clone(), runtime, "0.1.0".into()).unwrap();
    let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel::<HeaderMap>();
    let upstream = Router::new().route(
        "/{*path}",
        post(move |headers: HeaderMap| {
            let sender = sender.clone();
            async move {
                sender.send(headers).unwrap();
                Json(json!({"id":"ok","object":"chat.completion","choices":[]})).into_response()
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });

    let mut provider_cfg = provider_input("custom", &format!("http://127.0.0.1:{port}/byok/v1"));
    provider_cfg.custom_headers_enabled = true;
    provider_cfg.custom_headers = json!({"authorization": "Bearer custom-override"});
    let created_provider = store.create_provider(&provider_cfg).await.unwrap();
    let mut model = model_input(&created_provider.provider_id);
    model.model_id = "native-model".into();
    store.create_model(&model).await.unwrap();

    let router = byok::router(
        store.clone(),
        plugins,
        Arc::new(fake_provider::FakeProvider::default()),
        Some(byok::NativeForwarder::new(
            store.clone(),
            NetworkClients::new(store),
            Duration::from_secs(10),
            Duration::from_secs(10),
        )),
    );
    let (status, body) = send(
        router,
        "POST",
        "/byok/v1/chat/completions",
        Some("secret"),
        json!({"model":"custom/native-model","messages":[{"role":"user","content":"hi"}]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let headers = receiver.recv().await.unwrap();
    assert_eq!(headers[header::AUTHORIZATION], "Bearer custom-override");
    server.abort();
}

#[tokio::test]
async fn responses_parallel_tool_calls_and_reasoning_bridge_to_single_assistant_turn() {
    let (router, provider, store, _directory) = setup().await;
    store
        .set_external_api_settings(ExternalApiSettings {
            enabled: true,
            api_key: "secret".into(),
        })
        .await
        .unwrap();
    provider.push(vec![
        ModelEvent::TextDelta("done".into()),
        ModelEvent::Done(FinishReason::Stop),
    ]);
    let (status, body) = send(
        router,
        "POST",
        "/byok/v1/responses",
        Some("secret"),
        json!({
            "model": "work/qwen/model",
            "input": [
                {"role": "developer", "content": [{"type": "input_text", "text": "Be brief"}]},
                {"role": "user", "content": [{"type": "input_text", "text": "run tools"}]},
                {"type": "reasoning", "id": "rs_1", "summary": []},
                {"type": "function_call", "call_id": "c1", "name": "lookup", "arguments": "{\"a\":1}"},
                {"type": "function_call", "call_id": "c2", "name": "lookup", "arguments": "{\"b\":2}"},
                {"type": "function_call_output", "call_id": "c1", "output": "r1"},
                {"type": "function_call_output", "call_id": "c2", "output": "r2"}
            ]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let req = &provider.requests()[0];
    assert_eq!(req.prompt.instructions, "Be brief");
    assert_eq!(req.history.len(), 4);
    let ProjectedContent::Assistant { calls, .. } = &req.history[1].content else {
        panic!("expected merged assistant turn");
    };
    assert_eq!(calls.len(), 2);
}

#[tokio::test]
async fn cross_protocol_strips_conflicting_anthropic_sampling_and_matches_responses_item_ids() {
    let (_directory, store) = fixtures::temp_store().await;
    store
        .set_external_api_settings(ExternalApiSettings {
            enabled: true,
            api_key: "secret".into(),
        })
        .await
        .unwrap();
    let runtime = PluginRuntime::managed().unwrap();
    let plugins = PluginRegistry::managed(store.clone(), runtime, "0.1.0".into()).unwrap();

    let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel::<Value>();
    let upstream = Router::new().route(
        "/v1/messages",
        post(move |Json(body): Json<Value>| {
            let sender = sender.clone();
            async move {
                sender.send(body).unwrap();
                let sse = concat!(
                    "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":10,\"output_tokens\":0}}}\n\n",
                    "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
                    "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"ok\"}}\n\n",
                    "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
                    "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":2}}\n\n",
                    "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
                );
                ([(header::CONTENT_TYPE, "text/event-stream")], sse)
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });

    let provider_cfg = store
        .create_provider(&provider_input("anth", &format!("http://127.0.0.1:{port}")))
        .await
        .unwrap();
    let mut model = model_input(&provider_cfg.provider_id);
    model.request_format = RequestFormat::Anthropic;
    model.model_id = "claude-sonnet".into();
    model.anthropic_thinking_effort = Some("high".into());
    store.create_model(&model).await.unwrap();

    let router = byok::router(
        store.clone(),
        plugins.clone(),
        Arc::new(ProviderRouter::new(
            store.clone(),
            plugins,
            NetworkClients::new(store),
            Duration::from_secs(10),
            Duration::from_secs(10),
        )),
        None,
    );
    let (status, body) = send(
        router,
        "POST",
        "/byok/v1/responses",
        Some("secret"),
        json!({
            "model": "anth/claude-sonnet",
            "stream": true,
            "temperature": 0.7,
            "top_p": 0.9,
            "input": "hello"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let upstream_body = receiver.recv().await.unwrap();
    assert!(
        upstream_body.get("temperature").is_none(),
        "{upstream_body}"
    );
    assert!(upstream_body.get("top_p").is_none(), "{upstream_body}");

    let mut delta_item_id = None;
    let mut completed_item_id = None;
    for line in body.lines() {
        if let Some(data) = line.strip_prefix("data: ") {
            if let Ok(event) = serde_json::from_str::<Value>(data) {
                if event["type"] == "response.output_text.delta" {
                    delta_item_id = event["item_id"].as_str().map(str::to_owned);
                } else if event["type"] == "response.completed" {
                    completed_item_id = event["response"]["output"][0]["id"]
                        .as_str()
                        .map(str::to_owned);
                }
            }
        }
    }
    assert!(delta_item_id.is_some(), "{body}");
    assert_eq!(delta_item_id, completed_item_id, "{body}");
    server.abort();
}

#[tokio::test]
async fn cross_protocol_gemini_merges_users_appends_continue_and_overrides_key() {
    let (_directory, store) = fixtures::temp_store().await;
    store
        .set_external_api_settings(ExternalApiSettings {
            enabled: true,
            api_key: "secret".into(),
        })
        .await
        .unwrap();
    let runtime = PluginRuntime::managed().unwrap();
    let plugins = PluginRegistry::managed(store.clone(), runtime, "0.1.0".into()).unwrap();

    let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel::<(HeaderMap, Value)>();
    let upstream = Router::new().route(
        "/v1beta/models/{method}",
        post(move |headers: HeaderMap, Json(body): Json<Value>| {
            let sender = sender.clone();
            async move {
                sender.send((headers, body)).unwrap();
                let sse = "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"resumed\"}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":10,\"candidatesTokenCount\":1,\"totalTokenCount\":11}}\n\n";
                ([(header::CONTENT_TYPE, "text/event-stream")], sse)
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });

    let mut provider_cfg = provider_input("gem", &format!("http://127.0.0.1:{port}"));
    provider_cfg.custom_headers_enabled = true;
    provider_cfg.custom_headers = json!({"x-goog-api-key": "override-key"});
    let created_provider = store.create_provider(&provider_cfg).await.unwrap();
    let mut model = model_input(&created_provider.provider_id);
    model.request_format = RequestFormat::Gemini;
    model.model_id = "gemini-4-neon".into();
    store.create_model(&model).await.unwrap();

    let router = byok::router(
        store.clone(),
        plugins.clone(),
        Arc::new(ProviderRouter::new(
            store.clone(),
            plugins,
            NetworkClients::new(store),
            Duration::from_secs(10),
            Duration::from_secs(10),
        )),
        None,
    );
    let (status, body) = send(
        router,
        "POST",
        "/byok/v1/chat/completions",
        Some("secret"),
        json!({
            "model": "gem/gemini-4-neon",
            "messages": [
                {"role": "user", "content": "first"},
                {"role": "system", "content": "reminder"},
                {"role": "assistant", "content": "incomplete answer"}
            ]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (headers, forwarded) = receiver.recv().await.unwrap();
    let keys: Vec<_> = headers.get_all("x-goog-api-key").iter().collect();
    assert_eq!(keys.len(), 1);
    assert_eq!(keys[0], "override-key");
    let contents = forwarded["contents"].as_array().unwrap();
    assert_eq!(contents.len(), 3);
    assert_eq!(contents[0]["role"], "user");
    assert_eq!(contents[0]["parts"].as_array().unwrap().len(), 2);
    assert_eq!(contents[1]["role"], "model");
    assert_eq!(
        contents[2],
        json!({"role":"user","parts":[{"text":"Continue."}]})
    );
    server.abort();
}

#[tokio::test]
async fn native_passthrough_renders_session_header_from_prompt_cache_key() {
    let (_directory, store) = fixtures::temp_store().await;
    store
        .set_external_api_settings(ExternalApiSettings {
            enabled: true,
            api_key: "secret".into(),
        })
        .await
        .unwrap();
    let runtime = PluginRuntime::managed().unwrap();
    let plugins = PluginRegistry::managed(store.clone(), runtime, "0.1.0".into()).unwrap();
    let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel::<HeaderMap>();
    let upstream = Router::new().route(
        "/{*path}",
        post(move |headers: HeaderMap| {
            let sender = sender.clone();
            async move {
                sender.send(headers).unwrap();
                Json(json!({"id":"ok","object":"chat.completion","choices":[]})).into_response()
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });

    let mut provider_cfg = provider_input("sess", &format!("http://127.0.0.1:{port}/byok/v1"));
    provider_cfg.custom_headers_enabled = true;
    provider_cfg.custom_headers = json!({"x-session": "{{SessionId}}"});
    let created_provider = store.create_provider(&provider_cfg).await.unwrap();
    let mut model = model_input(&created_provider.provider_id);
    model.model_id = "native-model".into();
    store.create_model(&model).await.unwrap();

    let router = byok::router(
        store.clone(),
        plugins,
        Arc::new(fake_provider::FakeProvider::default()),
        Some(byok::NativeForwarder::new(
            store.clone(),
            NetworkClients::new(store),
            Duration::from_secs(10),
            Duration::from_secs(10),
        )),
    );
    let (status, body) = send(
        router,
        "POST",
        "/byok/v1/chat/completions",
        Some("secret"),
        json!({
            "model": "sess/native-model",
            "prompt_cache_key": "stable-session-1",
            "messages": [{"role":"user","content":"hi"}]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let headers = receiver.recv().await.unwrap();
    assert_eq!(headers["x-session"], "stable-session-1");
    server.abort();
}

#[tokio::test]
async fn auth_runs_before_body_decompression_and_enforces_decompressed_limit() {
    use std::io::Write;

    let (router, provider, store, _directory) = setup().await;
    store
        .set_external_api_settings(ExternalApiSettings {
            enabled: true,
            api_key: "secret".into(),
        })
        .await
        .unwrap();

    // 1. Unauthorized invalid gzip + invalid JSON fails auth BEFORE decompression/Json parsing.
    let unauth_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/byok/v1/chat/completions")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::CONTENT_ENCODING, "gzip")
                .body(Body::from(b"not-valid-gzip-or-json".as_slice()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauth_resp.status(), StatusCode::UNAUTHORIZED);

    // 2. Authorized request > 2 MiB default (3 MiB) succeeds.
    provider.push(vec![
        ModelEvent::TextDelta("large ok".into()),
        ModelEvent::Done(FinishReason::Stop),
    ]);
    let medium_text = "a".repeat(3 * 1024 * 1024);
    let medium_body = json!({
        "model": "work/qwen/model",
        "messages": [{"role": "user", "content": medium_text}]
    })
    .to_string();
    let medium_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/byok/v1/chat/completions")
                .header(header::AUTHORIZATION, "Bearer secret")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(medium_body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(medium_resp.status(), StatusCode::OK);

    // 3. Authorized small gzip payload expanding beyond 32 MiB is rejected with 413.
    let oversized_text = "b".repeat(33 * 1024 * 1024);
    let oversized_json = format!(
        "{{\"model\":\"work/qwen/model\",\"messages\":[{{\"role\":\"user\",\"content\":\"{oversized_text}\"}}]}}"
    );
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(oversized_json.as_bytes()).unwrap();
    let compressed = encoder.finish().unwrap();
    assert!(compressed.len() < 1024 * 1024);

    let oversized_resp = router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/byok/v1/chat/completions")
                .header(header::AUTHORIZATION, "Bearer secret")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::CONTENT_ENCODING, "gzip")
                .body(Body::from(compressed))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(oversized_resp.status(), StatusCode::PAYLOAD_TOO_LARGE);
}
