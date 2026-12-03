//! Exercises the client-owned Agent inference handshake and model stream.
use std::sync::{Arc, Mutex};

use super::{router_with_proxy, CursorProxy};
use crate::{
    cursor::{
        prompting::{PromptAssets, PromptCompiler},
        protocol::{
            connect,
            proto::{agent::v1 as agent, aiserver::v1 as ai, inference as pb},
        },
        services::knowledge::KnowledgeService,
        transport::TransportRegistry,
    },
    model::{
        ModelConfigInput, ModelInvocation, ModelRequest, ProjectedContent, ProviderConfigInput,
        RequestFormat, Usage,
    },
    network::NetworkClients,
    provider::{FinishReason, ModelEvent, Provider, ProviderStream},
    store::Store,
};
use axum::{
    body::{Body, Bytes},
    http::{header, Request, StatusCode},
};
use futures_util::{stream, StreamExt};
use prost::Message;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

#[path = "run_inference_inheritance_tests.rs"]
mod inheritance;

#[tokio::test]
async fn missing_inference_route_reports_a_deadline_error() {
    use crate::cursor::inference::InferenceService;
    use axum::response::IntoResponse;
    use std::time::Duration;

    let (_directory, store) = temp_store().await;
    let compiler = PromptCompiler::new(PromptAssets::embedded().unwrap());
    let inference = InferenceService::new(TransportRegistry::new(
        store,
        Arc::new(FakeProvider::default()),
        compiler,
    ));
    let error = super::wait_for_route(inference.wait_route("missing"), Duration::from_millis(10))
        .await
        .err()
        .unwrap();
    assert_eq!(error.into_response().status(), StatusCode::GATEWAY_TIMEOUT);
}

#[tokio::test]
async fn dropped_official_inference_response_releases_its_route() {
    use crate::cursor::inference::InferenceService;
    use axum::{extract::Extension, routing::post, Router};

    let (directory, store) = temp_store().await;
    let assets = PromptAssets::load(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("prompt/cursor")
            .as_path(),
    )
    .unwrap();
    let inference = InferenceService::new(TransportRegistry::new(
        store.clone(),
        Arc::new(FakeProvider::default()),
        PromptCompiler::new(assets),
    ));
    let request_id = "upstream-inference-drop";
    let run = pb::RunInferenceClientMessage {
        message: Some(pb::run_inference_client_message::Message::RunRequest(
            pb::RunInferenceRunRequest {
                conversation_id: "official-conversation".into(),
                requested_model: Some(pb::InferenceRequestedModel {
                    model_id: "official-test-model".into(),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )),
    };
    inference
        .begin(request_id, &run, &Default::default())
        .await
        .unwrap();
    let upstream = Router::new().fallback(post(|| async {
        Body::from_stream(stream::pending::<Result<Bytes, std::io::Error>>())
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    let request = Request::post("/aiserver.v1.InferenceService/RunInferenceSSE")
        .body(Body::from(
            connect::encode_message(&agent::BidiRequestId {
                request_id: request_id.into(),
            })
            .unwrap(),
        ))
        .unwrap();
    let response = super::run_inference_sse_handler(
        Extension(inference.clone()),
        Extension(CursorProxy::with_upstream(
            NetworkClients::new(store),
            format!("http://{address}"),
        )),
        request,
    )
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    drop(response);
    assert!(inference.route(request_id).is_none());

    let old = inference
        .begin(request_id, &run, &Default::default())
        .await
        .unwrap();
    let subscription = inference.wait_route(request_id).await;
    let second_subscription = inference.wait_route(request_id).await;
    inference.release_stream(request_id, &second_subscription);
    assert!(inference.route(request_id).is_some());
    inference.finish(request_id, &old);
    let replacement = inference
        .begin(request_id, &run, &Default::default())
        .await
        .unwrap();
    inference.release_stream(request_id, &subscription);
    assert!(Arc::ptr_eq(
        &inference.route(request_id).unwrap(),
        &replacement
    ));
    inference.finish(request_id, &replacement);
    server.abort();
    drop(directory);
}

#[tokio::test]
async fn client_loop_receives_ready_text_tool_call_and_completion() {
    let (_directory, store) = temp_store().await;
    let provider_cfg = store.create_provider(&provider_input()).await.unwrap();
    let model = store
        .create_model(&model_input(&provider_cfg.provider_id))
        .await
        .unwrap();
    let provider = FakeProvider::default();
    provider.push(vec![
        ModelEvent::Start {
            model_call_id: "invoke-1".into(),
        },
        ModelEvent::ThinkingStart,
        ModelEvent::ThinkingDelta("Checking the file".into()),
        ModelEvent::ThinkingEnd,
        ModelEvent::ThinkingSignature("signature-1".into()),
        ModelEvent::TextStart,
        ModelEvent::TextDelta("Let me check".into()),
        ModelEvent::TextEnd,
        ModelEvent::ToolCallStart {
            index: 0,
            call_id: "call-1".into(),
            name: "Read".into(),
        },
        ModelEvent::ToolCallArgumentsDelta {
            index: 0,
            delta: "{\"path\":\"a.rs\"}".into(),
        },
        ModelEvent::ToolCallEnd { index: 0 },
        ModelEvent::Done(FinishReason::ToolUse),
    ]);
    let (_router_directory, router) = router(store, provider.clone());
    let request_id = "inference-test";
    append(
        &router,
        request_id,
        0,
        pb::RunInferenceClientMessage {
            message: Some(pb::run_inference_client_message::Message::RunRequest(
                pb::RunInferenceRunRequest {
                    conversation_id: "conversation-test".into(),
                    requested_model: Some(pb::InferenceRequestedModel {
                        model_id: model.model_hash.clone(),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )),
        },
    )
    .await;
    let response = router
        .clone()
        .oneshot(
            Request::post("/aiserver.v1.InferenceService/RunInferenceSSE")
                .header(header::CONTENT_TYPE, "application/proto")
                .body(Body::from(
                    connect::encode_message(&agent::BidiRequestId {
                        request_id: request_id.into(),
                    })
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut stream = response.into_body().into_data_stream();
    let ready = next_message(&mut stream).await;
    let Some(pb::run_inference_server_message::Message::RunReady(ready)) = ready.message else {
        panic!("expected run_ready");
    };
    assert_eq!(ready.resolved_model.unwrap().model_id, model.model_hash);
    let metadata = ready.prompt_model_metadata.unwrap();
    assert!(!metadata.is_gpt5);
    assert_mode_metadata(&metadata);

    append(
        &router,
        request_id,
        1,
        pb::RunInferenceClientMessage {
            message: Some(pb::run_inference_client_message::Message::InvokeModel(
                pb::RunInferenceInvokeModel {
                    invocation_id: "invoke-1".into(),
                    request: Some(pb::InferenceStreamRequest {
                        messages: vec![pb::InferenceCoreMessage {
                            role: 1,
                            content: Some(pb::inference_core_message::Content::Text(
                                "Read a.rs".into(),
                            )),
                            ..Default::default()
                        }],
                        tools: vec![pb::InferenceAgentTool {
                            name: "Read".into(),
                            description: "Read a file".into(),
                            ..Default::default()
                        }],
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )),
        },
    )
    .await;

    let mut text = String::new();
    let mut tool = String::new();
    let mut completed_tool = None;
    let mut signature = None;
    let mut invocation_id = None;
    loop {
        let message = next_message(&mut stream).await;
        match message.message.unwrap() {
            pb::run_inference_server_message::Message::InvocationResponse(response) => {
                match response.response.unwrap().response.unwrap() {
                    pb::inference_stream_response::Response::TextPart(part) => {
                        text.push_str(&part.text)
                    }
                    pb::inference_stream_response::Response::ToolCallPart(part) => {
                        if part.is_complete {
                            completed_tool = Some(part.args);
                        } else if part.tool_name.is_empty() {
                            tool.push_str(&part.args);
                        }
                    }
                    pb::inference_stream_response::Response::ThinkingPart(part) => {
                        signature = signature.or(part.signature);
                    }
                    pb::inference_stream_response::Response::InvocationId(info) => {
                        invocation_id = Some(info.invocation_id);
                    }
                    _ => {}
                }
            }
            pb::run_inference_server_message::Message::InvocationEnd(end) => {
                assert_eq!(end.invocation_id, "invoke-1");
                assert!(end.error.is_none());
                break;
            }
            _ => {}
        }
    }
    assert_eq!(text, "Let me check");
    assert_eq!(tool, "{\"path\":\"a.rs\"}");
    assert_eq!(completed_tool.as_deref(), Some(tool.as_str()));
    assert_eq!(signature.as_deref(), Some("signature-1"));
    assert_eq!(invocation_id.as_deref(), Some("invoke-1"));
    let requests = provider.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].history.len(), 1);
    assert_eq!(requests[0].prompt.tools[0].name, "Read");
    assert!(matches!(
        &requests[0].history[0].content,
        ProjectedContent::Parts(_)
    ));

    append(
        &router,
        request_id,
        2,
        pb::RunInferenceClientMessage {
            message: Some(pb::run_inference_client_message::Message::FinishRun(
                pb::RunInferenceFinishRun { aborted: false },
            )),
        },
    )
    .await;
    let end = tokio::time::timeout(std::time::Duration::from_secs(3), stream.next())
        .await
        .expect("end frame timed out")
        .expect("inference stream ended before its end frame")
        .unwrap();
    assert_eq!(
        connect::decode_frames(&end).unwrap()[0].0,
        connect::END_STREAM_FLAG
    );
}

#[tokio::test]
async fn client_loop_inherits_model_selection_and_returns_context_usage() {
    let (_directory, store) = temp_store().await;
    let provider_cfg = store.create_provider(&provider_input()).await.unwrap();
    let mut input = model_input(&provider_cfg.provider_id);
    input.context_window_tokens = Some(258_000);
    let model = store.create_model(&input).await.unwrap();
    let provider = FakeProvider::default();
    let (_router_directory, router) = router(store, provider.clone());
    for (run_effort, run_context, expected_context) in
        [("high", Some("1m"), 1_000_000), ("xhigh", None, 258_000)]
    {
        let request_id = format!("reasoning-{run_effort}");
        let mut parameters = vec![pb::InferenceModelParameterValue {
            id: "reasoning".into(),
            value: run_effort.into(),
        }];
        if let Some(context) = run_context {
            parameters.push(pb::InferenceModelParameterValue {
                id: "context".into(),
                value: context.into(),
            });
        }
        append(
            &router,
            &request_id,
            0,
            pb::RunInferenceClientMessage {
                message: Some(pb::run_inference_client_message::Message::RunRequest(
                    pb::RunInferenceRunRequest {
                        conversation_id: "reasoning-conversation".into(),
                        requested_model: Some(pb::InferenceRequestedModel {
                            model_id: model.model_hash.clone(),
                            parameters,
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                )),
            },
        )
        .await;
        let response = router
            .clone()
            .oneshot(
                Request::post("/aiserver.v1.InferenceService/RunInferenceSSE")
                    .header(header::CONTENT_TYPE, "application/proto")
                    .body(Body::from(
                        connect::encode_message(&agent::BidiRequestId {
                            request_id: request_id.clone(),
                        })
                        .unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        let mut stream = response.into_body().into_data_stream();
        let ready = next_message(&mut stream).await;
        let Some(pb::run_inference_server_message::Message::RunReady(ready)) = ready.message else {
            panic!("expected run_ready");
        };
        assert_eq!(
            ready.resolved_model.unwrap().parameters[0].value,
            run_effort
        );
        for (index, (requested_model, expected, context_limit)) in [
            (None, run_effort, expected_context),
            (
                Some(pb::InferenceRequestedModel {
                    parameters: vec![
                        pb::InferenceModelParameterValue {
                            id: "effort".into(),
                            value: "low".into(),
                        },
                        pb::InferenceModelParameterValue {
                            id: "context".into(),
                            value: "128k".into(),
                        },
                    ],
                    ..Default::default()
                }),
                "low",
                128_000,
            ),
            (
                Some(pb::InferenceRequestedModel::default()),
                run_effort,
                expected_context,
            ),
            (None, run_effort, expected_context),
        ]
        .into_iter()
        .enumerate()
        {
            provider.push(vec![
                ModelEvent::TextStart,
                ModelEvent::TextDelta("ok".into()),
                ModelEvent::TextEnd,
                ModelEvent::Usage(Usage {
                    input_tokens: Some(3),
                    context_input_tokens: Some(103_000),
                    output_tokens: Some(7_000),
                    cache_read_tokens: Some(100_000),
                    cache_write_tokens: Some(2_997),
                    ..Default::default()
                }),
                ModelEvent::Done(FinishReason::Stop),
            ]);
            let invocation_id = format!("{request_id}-{index}");
            append(
                &router,
                &request_id,
                index as i64 + 1,
                pb::RunInferenceClientMessage {
                    message: Some(pb::run_inference_client_message::Message::InvokeModel(
                        pb::RunInferenceInvokeModel {
                            invocation_id: invocation_id.clone(),
                            request: Some(pb::InferenceStreamRequest {
                                requested_model,
                                ..Default::default()
                            }),
                            ..Default::default()
                        },
                    )),
                },
            )
            .await;
            let mut reported_usage = None;
            let mut basic_usage = None;
            loop {
                let message = next_message(&mut stream).await;
                if let Some(pb::run_inference_server_message::Message::InvocationResponse(
                    response,
                )) = &message.message
                {
                    if let Some(pb::inference_stream_response::Response::ExtendedUsage(usage)) =
                        response
                            .response
                            .as_ref()
                            .and_then(|response| response.response.as_ref())
                    {
                        reported_usage = Some(*usage);
                    }
                    if let Some(pb::inference_stream_response::Response::Usage(usage)) = response
                        .response
                        .as_ref()
                        .and_then(|response| response.response.as_ref())
                    {
                        basic_usage = Some(*usage);
                    }
                }
                if let Some(pb::run_inference_server_message::Message::InvocationEnd(end)) =
                    message.message
                {
                    assert_eq!(end.invocation_id, invocation_id);
                    assert!(end.error.is_none());
                    break;
                }
            }
            let usage = reported_usage.expect("context usage was not returned");
            assert_eq!(usage.max_tokens, context_limit);
            assert_eq!(usage.input_tokens, 103_000);
            assert_eq!(usage.output_tokens, 7_000);
            assert_eq!(usage.cache_read_tokens, 100_000);
            assert_eq!(usage.cache_write_tokens, 2_997);
            let basic = basic_usage
                .expect("Cursor requires an independent usage event for the context ring");
            assert_eq!(basic.prompt_tokens, 103_000);
            assert_eq!(basic.completion_tokens, 7_000);
            assert_eq!(basic.total_tokens, Some(110_000));
            // Mirror Cursor's calculation from usage.total_tokens and extended_usage.max_tokens.
            let percent = f64::from(basic.total_tokens.unwrap().min(usage.max_tokens))
                / f64::from(usage.max_tokens)
                * 100.0;
            assert!((percent - 110_000.0 / f64::from(context_limit) * 100.0).abs() < 1e-9);
            assert!(percent.round() > 0.0);
            let requests = provider.requests();
            let request = requests.last().unwrap();
            assert_eq!(request.model.reasoning.effort.as_deref(), Some(expected));
            assert!(request.model.reasoning.enabled);
            assert_eq!(
                request.model.context_window_tokens,
                Some(context_limit as u64)
            );
        }
        append(
            &router,
            &request_id,
            5,
            pb::RunInferenceClientMessage {
                message: Some(pb::run_inference_client_message::Message::FinishRun(
                    pb::RunInferenceFinishRun { aborted: false },
                )),
            },
        )
        .await;
        let end = stream.next().await.unwrap().unwrap();
        assert_eq!(
            connect::decode_frames(&end).unwrap()[0].0,
            connect::END_STREAM_FLAG
        );
    }
}

#[tokio::test]
async fn run_inference_accepts_binary_append_and_arbitrary_non_uuid_conversation_ids() {
    let (_directory, store) = temp_store().await;
    let provider_cfg = store.create_provider(&provider_input()).await.unwrap();
    let model = store
        .create_model(&model_input(&provider_cfg.provider_id))
        .await
        .unwrap();
    for conversation_id in ["conv-1", "conversation-non-uuid", "PA"] {
        let provider = FakeProvider::default();
        provider.push(vec![
            ModelEvent::Start {
                model_call_id: "invoke-bin".into(),
            },
            ModelEvent::TextStart,
            ModelEvent::TextDelta(format!("ok:{conversation_id}")),
            ModelEvent::TextEnd,
            ModelEvent::Done(FinishReason::Stop),
        ]);
        let (_router_directory, router) = router(store.clone(), provider);
        let request_id = format!("inf-bin-{conversation_id}");
        let mut run_payload = pb::RunInferenceClientMessage {
            message: Some(pb::run_inference_client_message::Message::RunRequest(
                pb::RunInferenceRunRequest {
                    conversation_id: conversation_id.into(),
                    requested_model: Some(pb::InferenceRequestedModel {
                        model_id: model.model_hash.clone(),
                        ..Default::default()
                    }),
                    agent_mode: Some("plan".into()),
                },
            )),
        }
        .encode_to_vec();
        if conversation_id == "conv-1" {
            // Simulate Cursor 3.29 RunInferenceRunRequest bool capability fields (tags 17, 18, 25)
            // embedded inside the top-level field 1 RunRequest bytes by re-encoding with tag 1 length.
            let inner_plus_flags = {
                let mut inner = pb::RunInferenceRunRequest {
                    conversation_id: conversation_id.into(),
                    requested_model: Some(pb::InferenceRequestedModel {
                        model_id: model.model_hash.clone(),
                        ..Default::default()
                    }),
                    agent_mode: Some("plan".into()),
                }
                .encode_to_vec();
                // tag 17 varint = 1, tag 18 varint = 1, tag 25 varint = 1
                inner.extend_from_slice(&[0x88, 0x01, 0x01, 0x90, 0x01, 0x01, 0xc8, 0x01, 0x01]);
                let mut wrapped = Vec::new();
                prost::encoding::bytes::encode(1, &inner, &mut wrapped);
                wrapped
            };
            run_payload = inner_plus_flags;
        }
        append_binary(&router, &request_id, 0, run_payload).await;

        let response = router
            .clone()
            .oneshot(
                Request::post("/aiserver.v1.InferenceService/RunInferenceSSE")
                    .header(header::CONTENT_TYPE, "application/proto")
                    .body(Body::from(
                        connect::encode_message(&agent::BidiRequestId {
                            request_id: request_id.clone(),
                        })
                        .unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let mut stream = response.into_body().into_data_stream();
        let ready = next_message(&mut stream).await;
        let Some(pb::run_inference_server_message::Message::RunReady(ready)) = ready.message else {
            panic!("expected run_ready for {conversation_id}");
        };
        assert_mode_metadata(&ready.prompt_model_metadata.unwrap());

        append_binary(
            &router,
            &request_id,
            1,
            pb::RunInferenceClientMessage {
                message: Some(pb::run_inference_client_message::Message::InvokeModel(
                    pb::RunInferenceInvokeModel {
                        invocation_id: "invoke-bin".into(),
                        request: Some(pb::InferenceStreamRequest {
                            messages: vec![pb::InferenceCoreMessage {
                                role: 1,
                                content: Some(pb::inference_core_message::Content::Text(
                                    "hello".into(),
                                )),
                                ..Default::default()
                            }],
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                )),
            }
            .encode_to_vec(),
        )
        .await;

        let mut text = String::new();
        loop {
            let message = next_message(&mut stream).await;
            match message.message.unwrap() {
                pb::run_inference_server_message::Message::InvocationResponse(resp) => {
                    if let Some(pb::inference_stream_response::Response::TextPart(part)) =
                        resp.response.unwrap().response
                    {
                        text.push_str(&part.text);
                    }
                }
                pb::run_inference_server_message::Message::InvocationEnd(end) => {
                    assert!(end.error.is_none());
                    break;
                }
                _ => {}
            }
        }
        assert_eq!(text, format!("ok:{conversation_id}"));

        append_binary(
            &router,
            &request_id,
            2,
            pb::RunInferenceClientMessage {
                message: Some(pb::run_inference_client_message::Message::FinishRun(
                    pb::RunInferenceFinishRun { aborted: false },
                )),
            }
            .encode_to_vec(),
        )
        .await;
        let end = tokio::time::timeout(std::time::Duration::from_secs(3), stream.next())
            .await
            .expect("end frame timed out")
            .unwrap()
            .unwrap();
        assert_eq!(
            connect::decode_frames(&end).unwrap()[0].0,
            connect::END_STREAM_FLAG
        );
    }
}

#[tokio::test]
async fn confusing_minimal_agent_run_requests_are_not_misrouted_to_inference() {
    let (_directory, store) = temp_store().await;
    let provider_cfg = store.create_provider(&provider_input()).await.unwrap();
    let model = store
        .create_model(&model_input(&provider_cfg.provider_id))
        .await
        .unwrap();

    let agent_with_action = minimal_agent_run(&model.model_hash, true);
    let agent_state_only = minimal_agent_run(&model.model_hash, false);
    let agent_printable_state = agent::AgentClientMessage {
        message: Some(agent::agent_client_message::Message::RunRequest(
            agent::AgentRunRequest {
                conversation_state: Some(agent::ConversationStateStructure {
                    previous_workspace_uris: vec!["x".repeat(32)],
                    ..Default::default()
                }),
                model_details: Some(agent::ModelDetails {
                    model_id: model.model_hash.clone(),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )),
    };

    for (label, message, use_binary) in [
        ("action-hex", agent_with_action.clone(), false),
        ("action-bin", agent_with_action, true),
        ("state-only-hex", agent_state_only.clone(), false),
        ("state-only-bin", agent_state_only, true),
        ("printable-state-bin", agent_printable_state, true),
    ] {
        let provider = FakeProvider::default();
        provider.push(vec![
            ModelEvent::Start {
                model_call_id: format!("call-{label}"),
            },
            ModelEvent::TextStart,
            ModelEvent::TextDelta(format!("agent:{label}")),
            ModelEvent::TextEnd,
            ModelEvent::Done(FinishReason::Stop),
        ]);
        let (_router_directory, router) = router(store.clone(), provider.clone());
        let request_id = format!("agent-min-{label}");
        let raw = message.encode_to_vec();
        if use_binary {
            append_binary(&router, &request_id, 0, raw).await;
        } else {
            append_raw(&router, &request_id, 0, raw).await;
        }

        let sse = router
            .clone()
            .oneshot(
                Request::post("/agent.v1.AgentService/RunSSE")
                    .header(header::CONTENT_TYPE, "application/proto")
                    .body(Body::from(
                        connect::encode_message(&agent::BidiRequestId {
                            request_id: request_id.clone(),
                        })
                        .unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            sse.status(),
            StatusCode::OK,
            "case {label} must route to AgentService"
        );
        let text = collect_agent_text(&router, &request_id, 1, use_binary, sse).await;
        assert_eq!(text, format!("agent:{label}"), "case {label}");
        assert_eq!(provider.requests().len(), 1, "case {label}");
    }
}

#[tokio::test]
async fn existing_routes_honor_followup_frames_and_reject_empty_payload() {
    let (_directory, store) = temp_store().await;
    let provider_cfg = store.create_provider(&provider_input()).await.unwrap();
    let model = store
        .create_model(&model_input(&provider_cfg.provider_id))
        .await
        .unwrap();

    // 1. Existing RunInference route rejects empty payload explicitly and rejects non-inference bytes
    //    without falling back to AgentService; follow-ups work across mixed binary & hex frames.
    {
        let provider = FakeProvider::default();
        provider.push(vec![
            ModelEvent::Start {
                model_call_id: "invoke-mix".into(),
            },
            ModelEvent::TextStart,
            ModelEvent::TextDelta("mixed-ok".into()),
            ModelEvent::TextEnd,
            ModelEvent::Done(FinishReason::Stop),
        ]);
        let (_router_directory, router) = router(store.clone(), provider);
        let request_id = "inf-existing-route";
        append_binary(
            &router,
            request_id,
            0,
            pb::RunInferenceClientMessage {
                message: Some(pb::run_inference_client_message::Message::RunRequest(
                    pb::RunInferenceRunRequest {
                        conversation_id: "conv-existing".into(),
                        requested_model: Some(pb::InferenceRequestedModel {
                            model_id: model.model_hash.clone(),
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                )),
            }
            .encode_to_vec(),
        )
        .await;

        let empty = post_bidi_append(
            &router,
            ai::BidiAppendRequest {
                request_id: Some(ai::BidiRequestId {
                    request_id: request_id.into(),
                }),
                append_seqno: 1,
                ..Default::default()
            },
        )
        .await;
        assert_eq!(empty.status(), StatusCode::BAD_REQUEST);
        let empty_body = axum::body::to_bytes(empty.into_body(), 4096).await.unwrap();
        let empty_text = std::str::from_utf8(&empty_body).unwrap();
        assert!(empty_text.contains("BidiAppend contains no AgentClientMessage"));
        assert!(!empty_text.contains("protobuf decode error"));

        let response = router
            .clone()
            .oneshot(
                Request::post("/aiserver.v1.InferenceService/RunInferenceSSE")
                    .header(header::CONTENT_TYPE, "application/proto")
                    .body(Body::from(
                        connect::encode_message(&agent::BidiRequestId {
                            request_id: request_id.into(),
                        })
                        .unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        let mut stream = response.into_body().into_data_stream();
        let _ready = next_message(&mut stream).await;

        append(
            &router,
            request_id,
            1,
            pb::RunInferenceClientMessage {
                message: Some(pb::run_inference_client_message::Message::InvokeModel(
                    pb::RunInferenceInvokeModel {
                        invocation_id: "invoke-mix".into(),
                        request: Some(pb::InferenceStreamRequest {
                            messages: vec![pb::InferenceCoreMessage {
                                role: 1,
                                content: Some(pb::inference_core_message::Content::Text(
                                    "hi".into(),
                                )),
                                ..Default::default()
                            }],
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                )),
            },
        )
        .await;
        loop {
            let msg = next_message(&mut stream).await;
            if matches!(
                msg.message,
                Some(pb::run_inference_server_message::Message::InvocationEnd(_))
            ) {
                break;
            }
        }
        append_binary(
            &router,
            request_id,
            2,
            pb::RunInferenceClientMessage {
                message: Some(pb::run_inference_client_message::Message::FinishRun(
                    pb::RunInferenceFinishRun { aborted: false },
                )),
            }
            .encode_to_vec(),
        )
        .await;
        let _ = next_message_raw(&mut stream).await;
    }

    // 2. Active local AgentService route keeps follow-up frames on AgentService even if the
    //    follow-up payload decodes as a RunInferenceRunRequest (tested in both hex and binary).
    for use_binary in [false, true] {
        let provider = FakeProvider::default();
        provider.push(vec![
            ModelEvent::Start {
                model_call_id: "call-active-agent".into(),
            },
            ModelEvent::TextStart,
            ModelEvent::TextDelta("agent-kept-route".into()),
            ModelEvent::TextEnd,
            ModelEvent::Done(FinishReason::Stop),
        ]);
        let (_router_directory, router) = router(store.clone(), provider);
        let request_id = format!("active-agent-{use_binary}");
        let start = minimal_agent_run(&model.model_hash, true);
        if use_binary {
            append_binary(&router, &request_id, 0, start.encode_to_vec()).await;
        } else {
            append_raw(&router, &request_id, 0, start.encode_to_vec()).await;
        }
        let sse = router
            .clone()
            .oneshot(
                Request::post("/agent.v1.AgentService/RunSSE")
                    .header(header::CONTENT_TYPE, "application/proto")
                    .body(Body::from(
                        connect::encode_message(&agent::BidiRequestId {
                            request_id: request_id.clone(),
                        })
                        .unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(sse.status(), StatusCode::OK);

        // Send a valid Agent heartbeat in binary while active, then a deceptive RunInferenceRunRequest
        // payload (seqno 2) which fails AgentClientMessage::decode with invalid wire data (not
        // hijacked into starting InferenceService!).
        append_binary(
            &router,
            &request_id,
            1,
            agent::AgentClientMessage {
                message: Some(agent::agent_client_message::Message::ClientHeartbeat(
                    agent::ClientHeartbeat {},
                )),
            }
            .encode_to_vec(),
        )
        .await;

        let deceptive = pb::RunInferenceClientMessage {
            message: Some(pb::run_inference_client_message::Message::RunRequest(
                pb::RunInferenceRunRequest {
                    conversation_id: "conv-hijack-attempt".into(),
                    requested_model: Some(pb::InferenceRequestedModel {
                        model_id: model.model_hash.clone(),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )),
        }
        .encode_to_vec();
        assert!(
            crate::cursor::inference::starts_run_inference(&deceptive),
            "deceptive payload would start RunInference if the route were not active"
        );
        let req = ai::BidiAppendRequest {
            request_id: Some(ai::BidiRequestId {
                request_id: request_id.clone(),
            }),
            data: if use_binary {
                String::new()
            } else {
                hex::encode(&deceptive)
            },
            data_binary: if use_binary { deceptive } else { Vec::new() },
            append_seqno: 2,
        };
        let hijack_resp = post_bidi_append(&router, req).await;
        assert_eq!(
            hijack_resp.status(),
            StatusCode::BAD_REQUEST,
            "active AgentService route must decode follow-ups as AgentClientMessage, not start RunInference"
        );

        // Also test a payload that satisfies BOTH AgentClientMessage::decode and starts_run_inference:
        // active AgentService route must route it to bidi::append (catching conflicting conversation_id)
        // instead of creating a RunInference route.
        let dual_decodable = pb::RunInferenceClientMessage {
            message: Some(pb::run_inference_client_message::Message::RunRequest(
                pb::RunInferenceRunRequest {
                    conversation_id: "PA".into(),
                    requested_model: Some(pb::InferenceRequestedModel {
                        model_id: model.model_hash.clone(),
                        ..Default::default()
                    }),
                    agent_mode: Some("plan".into()),
                },
            )),
        }
        .encode_to_vec();
        assert!(agent::AgentClientMessage::decode(dual_decodable.as_slice()).is_ok());
        assert!(crate::cursor::inference::starts_run_inference(
            &dual_decodable
        ));
        let dual_req = ai::BidiAppendRequest {
            request_id: Some(ai::BidiRequestId {
                request_id: request_id.clone(),
            }),
            data: if use_binary {
                String::new()
            } else {
                hex::encode(&dual_decodable)
            },
            data_binary: if use_binary {
                dual_decodable
            } else {
                Vec::new()
            },
            append_seqno: 2,
        };
        let dual_resp = post_bidi_append(&router, dual_req).await;
        assert_eq!(dual_resp.status(), StatusCode::BAD_REQUEST);
        let dual_body = axum::body::to_bytes(dual_resp.into_body(), 4096)
            .await
            .unwrap();
        assert!(
            std::str::from_utf8(&dual_body)
                .unwrap()
                .contains("conflicting conversation ids"),
            "dual-decodable follow-up must stay on active AgentService transport"
        );

        let text = collect_agent_text(&router, &request_id, 2, use_binary, sse).await;
        assert_eq!(text, "agent-kept-route");
    }

    // 3. Active upstream AgentService route forwards deceptive RunInference-looking follow-up to
    //    upstream without starting a local RunInference route.
    {
        let upstream_calls = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
        let recorded = upstream_calls.clone();
        let mock_upstream = axum::Router::new().route(
            "/aiserver.v1.BidiService/BidiAppend",
            axum::routing::post(move |body: Bytes| {
                let recorded = recorded.clone();
                async move {
                    recorded.lock().unwrap().push(body.to_vec());
                    StatusCode::OK
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, mock_upstream).await;
        });

        let directory = tempfile::tempdir().unwrap();
        let assets = PromptAssets::load(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("prompt/cursor")
                .as_path(),
        )
        .unwrap();
        let clients = NetworkClients::new(store.clone());
        let registry = TransportRegistry::new(
            store.clone(),
            Arc::new(FakeProvider::default()),
            PromptCompiler::new(assets),
        );
        let proxy = CursorProxy::with_upstream(clients, format!("http://{addr}"));
        let knowledge = KnowledgeService::with_root(directory.path().join("rules")).unwrap();
        let router = router_with_proxy(registry.clone(), proxy, knowledge);

        let request_id = "upstream-agent-1";
        let initial = agent::AgentClientMessage {
            message: Some(agent::agent_client_message::Message::RunRequest(
                agent::AgentRunRequest {
                    conversation_state: Some(agent::ConversationStateStructure {
                        mode: Some(agent::AgentMode::Agent as i32),
                        ..Default::default()
                    }),
                    model_details: Some(agent::ModelDetails {
                        model_id: "cursor-official-model".into(),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )),
        }
        .encode_to_vec();
        append_binary(&router, request_id, 0, initial).await;
        assert!(registry.upstream(request_id).await);

        let dual_followup = pb::RunInferenceClientMessage {
            message: Some(pb::run_inference_client_message::Message::RunRequest(
                pb::RunInferenceRunRequest {
                    conversation_id: "PA".into(),
                    requested_model: Some(pb::InferenceRequestedModel {
                        model_id: "cursor-official-model".into(),
                        ..Default::default()
                    }),
                    agent_mode: Some("plan".into()),
                },
            )),
        }
        .encode_to_vec();
        assert!(agent::AgentClientMessage::decode(dual_followup.as_slice()).is_ok());
        assert!(
            crate::cursor::inference::starts_run_inference(&dual_followup),
            "dual-decodable payload would start RunInference if upstream route were not active"
        );
        append_binary(&router, request_id, 1, dual_followup).await;
        assert_eq!(upstream_calls.lock().unwrap().len(), 2);

        let deceptive_followup = pb::RunInferenceClientMessage {
            message: Some(pb::run_inference_client_message::Message::RunRequest(
                pb::RunInferenceRunRequest {
                    conversation_id: "conv-upstream-followup".into(),
                    requested_model: Some(pb::InferenceRequestedModel {
                        model_id: model.model_hash.clone(),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )),
        }
        .encode_to_vec();
        assert!(agent::AgentClientMessage::decode(deceptive_followup.as_slice()).is_err());
        assert!(
            crate::cursor::inference::starts_run_inference(&deceptive_followup),
            "deceptive payload would start RunInference if upstream route were not active"
        );
        append_binary(&router, request_id, 2, deceptive_followup).await;
        assert_eq!(upstream_calls.lock().unwrap().len(), 3);

        server.abort();
    }
}

fn assert_mode_metadata(metadata: &pb::RunInferencePromptModelMetadata) {
    assert_eq!(metadata.use_new_plan_mode_prompts, Some(true));
    assert_eq!(
        metadata.ask_question_config,
        Some(pb::RunInferenceAskQuestionConfig {
            tool_name: "AskQuestion".into(),
            auto_reject_first: false,
        })
    );
    assert_eq!(
        metadata.agent_mode_configs,
        vec![
            pb::RunInferenceAgentModeConfig {
                mode_id: "agent".into(),
                enable_ask_question_tool: true,
                switch_mode_tool_config: Some(pb::RunInferenceSwitchModeToolConfig {
                    target_modes: vec!["plan".into(), "debug".into()],
                }),
            },
            pb::RunInferenceAgentModeConfig {
                mode_id: "chat".into(),
                enable_ask_question_tool: true,
                switch_mode_tool_config: None,
            },
            pb::RunInferenceAgentModeConfig {
                mode_id: "plan".into(),
                enable_ask_question_tool: true,
                switch_mode_tool_config: Some(pb::RunInferenceSwitchModeToolConfig {
                    target_modes: vec!["agent".into()],
                }),
            },
            pb::RunInferenceAgentModeConfig {
                mode_id: "debug".into(),
                enable_ask_question_tool: true,
                switch_mode_tool_config: Some(pb::RunInferenceSwitchModeToolConfig {
                    target_modes: vec!["agent".into(), "plan".into()],
                }),
            },
            pb::RunInferenceAgentModeConfig {
                mode_id: "triage".into(),
                enable_ask_question_tool: true,
                switch_mode_tool_config: None,
            },
            pb::RunInferenceAgentModeConfig {
                mode_id: "multitask".into(),
                enable_ask_question_tool: true,
                switch_mode_tool_config: Some(pb::RunInferenceSwitchModeToolConfig {
                    target_modes: vec!["agent".into(), "plan".into(), "debug".into()],
                }),
            },
        ]
    );
}

fn minimal_agent_run(model_id: &str, with_action: bool) -> agent::AgentClientMessage {
    agent::AgentClientMessage {
        message: Some(agent::agent_client_message::Message::RunRequest(
            agent::AgentRunRequest {
                conversation_state: Some(agent::ConversationStateStructure {
                    mode: Some(agent::AgentMode::Agent as i32),
                    ..Default::default()
                }),
                action: with_action.then(|| agent::ConversationAction {
                    action: Some(agent::conversation_action::Action::UserMessageAction(
                        agent::UserMessageAction {
                            user_message: Some(agent::UserMessage {
                                text: "hello".into(),
                                message_id: "msg-min".into(),
                                mode: agent::AgentMode::Agent as i32,
                                ..Default::default()
                            }),
                            ..Default::default()
                        },
                    )),
                    ..Default::default()
                }),
                model_details: Some(agent::ModelDetails {
                    model_id: model_id.into(),
                    ..Default::default()
                }),
                conversation_id: with_action.then(|| "conv-agent".into()),
                ..Default::default()
            },
        )),
    }
}

async fn append_binary(router: &axum::Router, request_id: &str, seqno: i64, bytes: Vec<u8>) {
    let response = post_bidi_append(
        router,
        ai::BidiAppendRequest {
            request_id: Some(ai::BidiRequestId {
                request_id: request_id.into(),
            }),
            data_binary: bytes,
            append_seqno: seqno,
            ..Default::default()
        },
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
}

async fn append_raw(router: &axum::Router, request_id: &str, seqno: i64, bytes: Vec<u8>) {
    let response = post_bidi_append(
        router,
        ai::BidiAppendRequest {
            request_id: Some(ai::BidiRequestId {
                request_id: request_id.into(),
            }),
            data: hex::encode(bytes),
            append_seqno: seqno,
            ..Default::default()
        },
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
}

async fn post_bidi_append(
    router: &axum::Router,
    request: ai::BidiAppendRequest,
) -> axum::response::Response {
    router
        .clone()
        .oneshot(
            Request::post("/aiserver.v1.BidiService/BidiAppend")
                .header(header::CONTENT_TYPE, "application/proto")
                .body(Body::from(request.encode_to_vec()))
                .unwrap(),
        )
        .await
        .unwrap()
}

async fn collect_agent_text(
    router: &axum::Router,
    request_id: &str,
    mut next_seqno: i64,
    use_binary: bool,
    response: axum::response::Response,
) -> String {
    let mut stream = response.into_body().into_data_stream();
    let mut text = String::new();
    while let Some(chunk) = tokio::time::timeout(std::time::Duration::from_secs(5), stream.next())
        .await
        .expect("agent frame timed out")
    {
        let bytes = chunk.unwrap();
        for (flags, payload) in connect::decode_frames(&bytes).unwrap() {
            if flags & connect::END_STREAM_FLAG != 0 {
                return text;
            }
            let message = agent::AgentServerMessage::decode(payload).unwrap();
            match message.message {
                Some(agent::agent_server_message::Message::InteractionUpdate(update)) => {
                    if let Some(agent::interaction_update::Message::TextDelta(delta)) =
                        update.message
                    {
                        text.push_str(&delta.text);
                    }
                }
                Some(agent::agent_server_message::Message::KvServerMessage(kv)) => {
                    let reply = match kv.message {
                        Some(agent::kv_server_message::Message::GetBlobArgs(_)) => {
                            agent::kv_client_message::Message::GetBlobResult(agent::GetBlobResult {
                                blob_data: None,
                                error: None,
                            })
                        }
                        _ => {
                            agent::kv_client_message::Message::SetBlobResult(agent::SetBlobResult {
                                error: None,
                            })
                        }
                    };
                    let ack = agent::AgentClientMessage {
                        message: Some(agent::agent_client_message::Message::KvClientMessage(
                            agent::KvClientMessage {
                                id: kv.id,
                                message: Some(reply),
                            },
                        )),
                    }
                    .encode_to_vec();
                    if use_binary {
                        append_binary(router, request_id, next_seqno, ack).await;
                    } else {
                        append_raw(router, request_id, next_seqno, ack).await;
                    }
                    next_seqno += 1;
                }
                Some(agent::agent_server_message::Message::ExecServerMessage(exec)) => {
                    let close = agent::AgentClientMessage {
                        message: Some(
                            agent::agent_client_message::Message::ExecClientControlMessage(
                                agent::ExecClientControlMessage {
                                    message: Some(
                                        agent::exec_client_control_message::Message::StreamClose(
                                            agent::ExecClientStreamClose { id: exec.id },
                                        ),
                                    ),
                                },
                            ),
                        ),
                    }
                    .encode_to_vec();
                    let result = agent::AgentClientMessage {
                        message: Some(agent::agent_client_message::Message::ExecClientMessage(
                            agent::ExecClientMessage {
                                id: exec.id,
                                message: Some(
                                    agent::exec_client_message::Message::RequestContextResult(
                                        agent::RequestContextResult {
                                            result: Some(
                                                agent::request_context_result::Result::Success(
                                                    agent::RequestContextSuccess {
                                                        request_context: Some(
                                                            agent::RequestContext::default(),
                                                        ),
                                                        ..Default::default()
                                                    },
                                                ),
                                            ),
                                        },
                                    ),
                                ),
                                ..Default::default()
                            },
                        )),
                    }
                    .encode_to_vec();
                    for msg in [close, result] {
                        if use_binary {
                            append_binary(router, request_id, next_seqno, msg).await;
                        } else {
                            append_raw(router, request_id, next_seqno, msg).await;
                        }
                        next_seqno += 1;
                    }
                }
                _ => {}
            }
        }
    }
    text
}

async fn next_message_raw<S>(stream: &mut S) -> Bytes
where
    S: futures_util::Stream<Item = Result<Bytes, axum::Error>> + Unpin,
{
    tokio::time::timeout(std::time::Duration::from_secs(3), stream.next())
        .await
        .expect("end frame timed out")
        .expect("inference stream ended before its end frame")
        .unwrap()
}

async fn append(
    router: &axum::Router,
    request_id: &str,
    seqno: i64,
    message: pb::RunInferenceClientMessage,
) {
    let request = ai::BidiAppendRequest {
        request_id: Some(ai::BidiRequestId {
            request_id: request_id.into(),
        }),
        data: hex::encode(message.encode_to_vec()),
        append_seqno: seqno,
        ..Default::default()
    };
    let response = router
        .clone()
        .oneshot(
            Request::post("/aiserver.v1.BidiService/BidiAppend")
                .header(header::CONTENT_TYPE, "application/proto")
                .body(Body::from(request.encode_to_vec()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

async fn next_message<S>(stream: &mut S) -> pb::RunInferenceServerMessage
where
    S: futures_util::Stream<Item = Result<Bytes, axum::Error>> + Unpin,
{
    let frame = tokio::time::timeout(std::time::Duration::from_secs(3), stream.next())
        .await
        .expect("inference frame timed out")
        .expect("inference stream ended")
        .unwrap();
    let (flags, bytes) = connect::decode_frames(&frame).unwrap().pop().unwrap();
    assert_eq!(flags, 0);
    pb::RunInferenceServerMessage::decode(bytes).unwrap()
}

fn router(store: crate::store::Store, provider: FakeProvider) -> (tempfile::TempDir, axum::Router) {
    let directory = tempfile::tempdir().unwrap();
    let assets = PromptAssets::load(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("prompt/cursor")
            .as_path(),
    )
    .unwrap();
    let clients = NetworkClients::new(store.clone());
    let registry = TransportRegistry::new(store, Arc::new(provider), PromptCompiler::new(assets));
    let proxy = CursorProxy::cursor(clients);
    let knowledge = KnowledgeService::with_root(directory.path().join("rules")).unwrap();
    (directory, router_with_proxy(registry, proxy, knowledge))
}

async fn temp_store() -> (tempfile::TempDir, Store) {
    let directory = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}", directory.path().join("test.db").display());
    let store = Store::connect(&url).await.unwrap();
    (directory, store)
}

#[derive(Clone, Default)]
struct FakeProvider {
    requests: Arc<Mutex<Vec<ModelRequest>>>,
    events: Arc<Mutex<Vec<ModelEvent>>>,
}

impl FakeProvider {
    fn push(&self, events: Vec<ModelEvent>) {
        *self.events.lock().unwrap() = events;
    }

    fn requests(&self) -> Vec<ModelRequest> {
        self.requests.lock().unwrap().clone()
    }
}

impl Provider for FakeProvider {
    fn stream(
        &self,
        invocation: ModelInvocation,
        _cancellation: CancellationToken,
    ) -> ProviderStream {
        self.requests.lock().unwrap().push(invocation.request);
        let events = std::mem::take(&mut *self.events.lock().unwrap());
        Box::pin(stream::iter(events.into_iter().map(Ok)))
    }
}

fn provider_input() -> ProviderConfigInput {
    ProviderConfigInput {
        icon: None,
        sort_order: 1,
        name: "example.com".into(),
        base_url: "https://example.com/v1".into(),
        api_key: "test-key".into(),
        custom_headers_enabled: false,
        custom_headers: serde_json::json!({}),
    }
}

fn model_input(provider_id: &str) -> ModelConfigInput {
    ModelConfigInput {
        provider_id: provider_id.into(),
        request_format: RequestFormat::OpenAiChat,
        request_url_override: None,
        extra_params_enabled: false,
        extra_params: serde_json::json!({}),
        sort_order: 1,
        display_name: "Test model".into(),
        tooltip_data: "Test model".into(),
        model_id: "test-model".into(),
        reasoning_effort: None,
        context_window_tokens: None,
        max_output_tokens: None,
        anthropic_thinking_effort: None,
        thinking_budget_tokens: None,
    }
}

#[tokio::test]
async fn run_inference_stream_emits_heartbeat_while_idle_then_finishes() {
    let output = crate::cursor::transport::OutputHub::default();
    let stream = super::run_inference_stream(
        output.subscribe(),
        None,
        std::time::Duration::from_millis(20),
    );
    futures_util::pin_mut!(stream);

    let frame = tokio::time::timeout(std::time::Duration::from_secs(1), stream.next())
        .await
        .expect("heartbeat should fire while idle")
        .expect("stream yielded")
        .unwrap();
    let (flags, payload) = connect::decode_frames(&frame).unwrap().pop().unwrap();
    assert_eq!(flags, 0);
    let message = pb::RunInferenceServerMessage::decode(payload).unwrap();
    assert!(matches!(
        message.message,
        Some(pb::run_inference_server_message::Message::Heartbeat(
            pb::RunInferenceHeartbeat {
                accepts_speculative_invocations: false
            }
        ))
    ));

    output.emit(connect::encode_end_stream());
    let end = tokio::time::timeout(std::time::Duration::from_secs(1), stream.next())
        .await
        .expect("end stream should arrive")
        .expect("stream yielded")
        .unwrap();
    assert_eq!(end, connect::encode_end_stream());
    assert!(stream.next().await.is_none());
}

#[tokio::test]
async fn run_inference_stream_emits_heartbeats_during_slow_invocation_and_completes() {
    struct DelayedProvider;

    impl Provider for DelayedProvider {
        fn stream(&self, _: ModelInvocation, _: CancellationToken) -> ProviderStream {
            Box::pin(async_stream::try_stream! {
                tokio::time::sleep(std::time::Duration::from_millis(75)).await;
                yield ModelEvent::TextDelta("delayed response".into());
                yield ModelEvent::Done(FinishReason::Stop);
            })
        }
    }

    let output = Arc::new(crate::cursor::transport::OutputHub::default());
    let receiver = output.subscribe();
    let stream = super::run_inference_stream(receiver, None, std::time::Duration::from_millis(20));
    futures_util::pin_mut!(stream);

    let output_task = output.clone();
    tokio::spawn(async move {
        crate::cursor::inference::serve_invocation(
            Arc::new(DelayedProvider),
            output_task.clone(),
            Arc::new(parking_lot::Mutex::default()),
            CancellationToken::new(),
            ModelInvocation {
                call_id: "slow-call".into(),
                run_id: "slow-run".into(),
                conversation_id: "slow-conv".into(),
                provider_call_index: 0,
                origin: crate::model::CallOrigin::Run,
                request: ModelRequest {
                    model: crate::model::ModelSpec::new("gemini-4-neon"),
                    prompt: crate::model::PromptSpec {
                        instructions: String::new(),
                        tools: Vec::new(),
                    },
                    history: Vec::new(),
                },
            },
        )
        .await;
        output_task.emit(connect::encode_end_stream());
    });

    let mut heartbeats = 0usize;
    let mut saw_text = false;
    while let Some(chunk) = tokio::time::timeout(std::time::Duration::from_secs(2), stream.next())
        .await
        .expect("stream timed out")
    {
        let frame = chunk.unwrap();
        for (flags, bytes) in connect::decode_frames(&frame).unwrap() {
            if flags & connect::END_STREAM_FLAG != 0 {
                continue;
            }
            let msg = pb::RunInferenceServerMessage::decode(bytes).unwrap();
            match msg.message {
                Some(pb::run_inference_server_message::Message::Heartbeat(_)) => heartbeats += 1,
                Some(pb::run_inference_server_message::Message::InvocationResponse(resp)) => {
                    if let Some(pb::inference_stream_response::Response::TextPart(part)) =
                        resp.response.and_then(|r| r.response)
                    {
                        if part.text == "delayed response" {
                            saw_text = true;
                        }
                    }
                }
                _ => {}
            }
        }
    }
    assert!(
        heartbeats >= 1,
        "expected at least 1 heartbeat while paused"
    );
    assert!(saw_text, "expected delayed text to complete cleanly");
}

#[tokio::test]
async fn run_inference_restores_resume_continue_boundary_after_reopening_database() {
    let (directory, store) = temp_store().await;
    let provider_cfg = store.create_provider(&provider_input()).await.unwrap();
    let model = store
        .create_model(&model_input(&provider_cfg.provider_id))
        .await
        .unwrap();
    let provider = FakeProvider::default();
    drop(store);
    let database_url = format!("sqlite://{}", directory.path().join("test.db").display());

    let msg = |role: i32, text: &str| pb::InferenceCoreMessage {
        role,
        content: Some(pb::inference_core_message::Content::Text(text.into())),
        ..Default::default()
    };

    for (request_id, messages) in [
        ("resume-run-1", vec![msg(1, "old q"), msg(2, "old reply")]),
        (
            "resume-run-2",
            vec![
                msg(1, "old q"),
                msg(2, "old reply"),
                msg(1, "new human msg"),
            ],
        ),
    ] {
        let store = Store::connect(&database_url).await.unwrap();
        let (_router_directory, router) = router(store, provider.clone());
        provider.push(vec![
            ModelEvent::TextDelta("ok".into()),
            ModelEvent::Done(FinishReason::Stop),
        ]);
        append(
            &router,
            request_id,
            0,
            pb::RunInferenceClientMessage {
                message: Some(pb::run_inference_client_message::Message::RunRequest(
                    pb::RunInferenceRunRequest {
                        conversation_id: "resume-conv".into(),
                        requested_model: Some(pb::InferenceRequestedModel {
                            model_id: model.model_hash.clone(),
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                )),
            },
        )
        .await;
        let response = router
            .clone()
            .oneshot(
                Request::post("/aiserver.v1.InferenceService/RunInferenceSSE")
                    .header(header::CONTENT_TYPE, "application/proto")
                    .body(Body::from(
                        connect::encode_message(&agent::BidiRequestId {
                            request_id: request_id.into(),
                        })
                        .unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        let mut stream = response.into_body().into_data_stream();
        let _ready = next_message(&mut stream).await;

        append(
            &router,
            request_id,
            1,
            pb::RunInferenceClientMessage {
                message: Some(pb::run_inference_client_message::Message::InvokeModel(
                    pb::RunInferenceInvokeModel {
                        invocation_id: format!("inv-{request_id}"),
                        request: Some(pb::InferenceStreamRequest {
                            messages,
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                )),
            },
        )
        .await;
        append(
            &router,
            request_id,
            2,
            pb::RunInferenceClientMessage {
                message: Some(pb::run_inference_client_message::Message::FinishRun(
                    pb::RunInferenceFinishRun { aborted: false },
                )),
            },
        )
        .await;
        while stream.next().await.is_some() {}
    }

    let recorded = provider.requests();
    assert_eq!(recorded.len(), 2);
    assert_eq!(
        recorded[0].model.stream_idle_timeout,
        Some(std::time::Duration::from_secs(5 * 60))
    );
    assert_eq!(recorded[0].history.len(), 3);
    assert_eq!(recorded[1].history.len(), 4);
    assert_eq!(recorded[1].history[..3], recorded[0].history[..]);
}

#[tokio::test]
async fn run_inference_run_ready_advertises_generic_self_summary_and_background_thresholds() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let provider_cfg = store.create_provider(&provider_input()).await.unwrap();
    let mut input = model_input(&provider_cfg.provider_id);
    input.context_window_tokens = Some(1_000_000);
    let model = store.create_model(&input).await.unwrap();
    let provider = FakeProvider::default();
    let (_router_directory, router) = router(store, provider);
    let request_id = "run-ready-compaction";

    append(
        &router,
        request_id,
        0,
        pb::RunInferenceClientMessage {
            message: Some(pb::run_inference_client_message::Message::RunRequest(
                pb::RunInferenceRunRequest {
                    conversation_id: "compaction-handshake".into(),
                    requested_model: Some(pb::InferenceRequestedModel {
                        model_id: model.model_hash.clone(),
                        parameters: vec![
                            pb::InferenceModelParameterValue {
                                id: "context".into(),
                                value: "500k".into(),
                            },
                            pb::InferenceModelParameterValue {
                                id: "reasoning".into(),
                                value: "high".into(),
                            },
                            pb::InferenceModelParameterValue {
                                id: "fast".into(),
                                value: "true".into(),
                            },
                        ],
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )),
        },
    )
    .await;
    let response = router
        .clone()
        .oneshot(
            Request::post("/aiserver.v1.InferenceService/RunInferenceSSE")
                .header(header::CONTENT_TYPE, "application/proto")
                .body(Body::from(
                    connect::encode_message(&agent::BidiRequestId {
                        request_id: request_id.into(),
                    })
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut stream = response.into_body().into_data_stream();
    let ready = next_message(&mut stream).await;
    let Some(pb::run_inference_server_message::Message::RunReady(ready)) = ready.message else {
        panic!("expected run_ready");
    };

    assert!(ready.supports_self_summary);
    assert_eq!(ready.self_summary_flavor.as_deref(), Some("generic"));
    assert_eq!(
        ready
            .prompt_model_metadata
            .as_ref()
            .and_then(|meta| meta.agent_token_limit),
        Some(500_000)
    );
    let summarization = ready
        .summarization
        .expect("RunReady must include summarization config for background persistence");
    assert_eq!(summarization.model, ready.resolved_model);
    assert!(summarization.is_fallback_to_main_model);
    assert_eq!(summarization.max_prompt_chars, 0);
    let background = summarization
        .background
        .expect("summarization config must include background thresholds");
    assert_eq!(background.unused_tokens_threshold_to_start, None);
    assert_eq!(
        background.unused_percent_tokens_threshold_to_start,
        Some(0.10)
    );
    assert_eq!(background.unused_tokens_threshold_to_persist, None);
    assert_eq!(
        background.unused_percent_tokens_threshold_to_persist,
        Some(0.10)
    );
    assert!(!background.require_trigger_threshold_for_mid_loop_persist);
    assert!(background.discard_on_error);

    append(
        &router,
        request_id,
        1,
        pb::RunInferenceClientMessage {
            message: Some(pb::run_inference_client_message::Message::FinishRun(
                pb::RunInferenceFinishRun { aborted: false },
            )),
        },
    )
    .await;
    while stream.next().await.is_some() {}
}

#[tokio::test]
async fn run_inference_summarization_invocation_skips_resume_boundaries() {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let provider_cfg = store.create_provider(&provider_input()).await.unwrap();
    let model = store
        .create_model(&model_input(&provider_cfg.provider_id))
        .await
        .unwrap();
    let provider = FakeProvider::default();
    provider.push(vec![
        ModelEvent::TextStart,
        ModelEvent::TextDelta("concise summary".into()),
        ModelEvent::TextEnd,
        ModelEvent::Done(FinishReason::Stop),
    ]);
    let (_router_directory, router) = router(store.clone(), provider.clone());
    let request_id = "summary-purpose-run";
    let conversation_id = "summary-purpose-conv";

    append(
        &router,
        request_id,
        0,
        pb::RunInferenceClientMessage {
            message: Some(pb::run_inference_client_message::Message::RunRequest(
                pb::RunInferenceRunRequest {
                    conversation_id: conversation_id.into(),
                    requested_model: Some(pb::InferenceRequestedModel {
                        model_id: model.model_hash.clone(),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )),
        },
    )
    .await;
    let response = router
        .clone()
        .oneshot(
            Request::post("/aiserver.v1.InferenceService/RunInferenceSSE")
                .header(header::CONTENT_TYPE, "application/proto")
                .body(Body::from(
                    connect::encode_message(&agent::BidiRequestId {
                        request_id: request_id.into(),
                    })
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let mut stream = response.into_body().into_data_stream();
    let _ready = next_message(&mut stream).await;

    append(
        &router,
        request_id,
        1,
        pb::RunInferenceClientMessage {
            message: Some(pb::run_inference_client_message::Message::InvokeModel(
                pb::RunInferenceInvokeModel {
                    invocation_id: "summary-call".into(),
                    purpose: 1, // CONTEXT_SUMMARIZATION
                    request: Some(pb::InferenceStreamRequest {
                        messages: vec![
                            pb::InferenceCoreMessage {
                                role: 1,
                                content: Some(pb::inference_core_message::Content::Text(
                                    "Summarize the conversation".into(),
                                )),
                                ..Default::default()
                            },
                            pb::InferenceCoreMessage {
                                role: 2,
                                content: Some(pb::inference_core_message::Content::Text(
                                    "Partial assistant draft".into(),
                                )),
                                ..Default::default()
                            },
                        ],
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )),
        },
    )
    .await;
    append(
        &router,
        request_id,
        2,
        pb::RunInferenceClientMessage {
            message: Some(pb::run_inference_client_message::Message::FinishRun(
                pb::RunInferenceFinishRun { aborted: false },
            )),
        },
    )
    .await;
    while stream.next().await.is_some() {}

    let recorded = provider.requests();
    assert_eq!(recorded.len(), 1);
    assert_eq!(
        recorded[0].history.len(),
        2,
        "CONTEXT_SUMMARIZATION invocation must not inject a synthetic Continue. boundary"
    );
    assert!(store
        .inference_resume_hashes(conversation_id)
        .await
        .unwrap()
        .is_empty());
}
