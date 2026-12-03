use std::{collections::VecDeque, sync::Arc, time::Duration};

use axum::{body::Body, extract::State, http::header, routing::post, Json, Router};
use tokio::sync::Mutex;

use crate::{
    config::ProviderKind,
    model::{CallOrigin, ModelSpec, PromptSpec, ToolCallContent, ToolResultContent},
};

use super::*;

fn request(model: &str) -> ModelRequest {
    ModelRequest {
        prompt: PromptSpec {
            instructions: "Test only".into(),
            tools: Vec::new(),
        },
        model: ModelSpec::new(model),
        history: Vec::new(),
    }
}

fn sse(frames: Vec<Value>) -> String {
    frames
        .into_iter()
        .map(|value| format!("data: {value}\n\n"))
        .collect()
}

#[derive(Clone)]
struct Exchange {
    replies: Arc<Mutex<VecDeque<Body>>>,
    requests: Arc<Mutex<Vec<Value>>>,
}

async fn exchange(responses: Vec<String>) -> (Vec<Result<ModelEvent>>, Vec<Value>) {
    exchange_bodies(responses.into_iter().map(Body::from).collect()).await
}

async fn exchange_bodies(responses: Vec<Body>) -> (Vec<Result<ModelEvent>>, Vec<Value>) {
    let replies = Arc::new(Mutex::new(VecDeque::from(responses)));
    let requests = Arc::new(Mutex::new(Vec::new()));
    let route = Router::new()
        .route(
            "/",
            post(
                |State(exchange): State<Exchange>, Json(body): Json<Value>| async move {
                    exchange.requests.lock().await.push(body);
                    let response = exchange
                        .replies
                        .lock()
                        .await
                        .pop_front()
                        .expect("unexpected Gemini request");
                    ([(header::CONTENT_TYPE, "text/event-stream")], response)
                },
            ),
        )
        .with_state(Exchange {
            replies,
            requests: requests.clone(),
        });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, route).await.unwrap() });
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let provider = GeminiProvider::new(
        client,
        ProviderConfig {
            kind: ProviderKind::Gemini,
            request_url: format!("http://{address}"),
            api_key: "synthetic-test-key".into(),
            custom_headers: Default::default(),
            max_output_tokens: None,
            request_timeout: Duration::from_secs(5),
            allowed_body_fields: None,
        },
    );
    let invocation = ModelInvocation {
        call_id: "synthetic-call".into(),
        run_id: "synthetic-run".into(),
        conversation_id: "synthetic-conversation".into(),
        provider_call_index: 0,
        origin: CallOrigin::Run,
        request: request("gemini-4-neon"),
    };
    let events = provider
        .stream(invocation, CancellationToken::new())
        .collect::<Vec<_>>()
        .await;
    server.abort();
    let bodies = std::mem::take(&mut *requests.lock().await);
    (events, bodies)
}

#[tokio::test]
async fn terminal_tool_call_finishes_while_connection_remains_open() {
    use futures_util::stream;

    let body = Body::from_stream(async_stream::stream! {
        yield Ok::<_, std::convert::Infallible>(sse(vec![json!({"candidates":[{"finishReason":"STOP","content":{"parts":[{"functionCall":{"name":"lookup","args":{}},"thoughtSignature":"signed"}]}}]})]));
        tokio::time::sleep(Duration::from_millis(30)).await;
        yield Ok(sse(vec![json!({"usageMetadata":{"promptTokenCount":8,"candidatesTokenCount":2,"totalTokenCount":10}})]));
        stream::pending::<()>().next().await;
    });
    let (events, requests) =
        tokio::time::timeout(Duration::from_secs(4), exchange_bodies(vec![body]))
            .await
            .expect("terminal response must not wait for EOF");
    let events = events.into_iter().collect::<Result<Vec<_>>>().unwrap();
    assert_eq!(requests.len(), 1);
    assert!(events
        .iter()
        .any(|event| matches!(event, ModelEvent::Usage(usage) if usage.total_tokens == Some(10))));
    assert!(events.iter().any(|event| matches!(event, ModelEvent::ProviderReplayState(state) if state.value["parts"][0]["thoughtSignature"] == "signed")));
    assert_eq!(
        events.last(),
        Some(&ModelEvent::Done(FinishReason::ToolUse))
    );
}

#[tokio::test]
async fn uncommitted_gemini_frames_stop_at_the_buffer_limit() {
    use bytes::Bytes;
    use futures_util::stream;
    use std::convert::Infallible;

    let checkpoint = Bytes::from(sse(vec![
        json!({"candidates":[{"content":{"parts":[{"text":"committed"}]},"continuationToken":"first"}]}),
    ]));
    let uncommitted = Bytes::from(sse(vec![
        json!({"candidates":[{"content":{"parts":[{"text":"x".repeat(1024 * 1024)}]}}]}),
    ]));
    let body = Body::from_stream(
        stream::iter([Ok::<_, Infallible>(checkpoint)])
            .chain(stream::iter((0..33).map(move |_| Ok(uncommitted.clone())))),
    );
    let (mut events, requests) = exchange_bodies(vec![body]).await;
    assert_eq!(requests.len(), 1);
    assert!(
        matches!(events.pop(), Some(Err(Error::Provider(message))) if message.contains("replay buffer limit"))
    );
    let output = events
        .into_iter()
        .filter_map(|event| match event {
            Ok(ModelEvent::TextDelta(text)) => Some(text),
            _ => None,
        })
        .collect::<String>();
    assert_eq!(output, "committed");
}

#[test]
fn maps_supported_reasoning_effort_independently_of_native_budget() {
    for (model, selected, expected) in [
        ("gemini-4-neon", "xhigh", "xhigh"),
        ("gemini-4-hydrogen", "low", "low"),
        ("gemini-4-argon", "xhigh", "high"),
    ] {
        let mut request = request(model);
        request.model.reasoning.enabled = true;
        request.model.reasoning.effort = Some(selected.into());
        request.model.extra_params = json!({"generationConfig":{"thinkingConfig":{"thinkingBudget":90,"includeThoughts":false}}});
        let body = request_body(&request, None).unwrap();
        assert_eq!(
            body["generationConfig"]["thinkingConfig"],
            json!({"thinkingLevel":expected,"includeThoughts":false})
        );
    }
    let mut request = request("gemini-2.5-flash");
    request.model.reasoning.effort = Some("high".into());
    request.model.extra_params =
        json!({"generationConfig":{"thinkingConfig":{"thinkingBudget":90}}});
    assert_eq!(
        request_body(&request, None).unwrap()["generationConfig"]["thinkingConfig"],
        json!({"thinkingBudget":90})
    );
}

#[test]
fn restores_signed_parallel_calls_by_id_even_when_cursor_reorders_them() {
    let parts = json!([
        {"functionCall":{"id":"native-a","name":"lookup","args":{"key":"a"}},"thoughtSignature":"sig"},
        {"text":"","thoughtSignature":"end"},
        {"functionCall":{"id":"native-b","name":"lookup","args":{"key":"b"}}}
    ]);
    let mut history = vec![ProjectedMessage {
        message_id: "assistant".into(),
        role: Role::Assistant,
        content: ProjectedContent::Assistant {
            text: String::new(),
            thinking: String::new(),
            replay_state: Some(ProviderReplayState {
                provider_kind: REPLAY_KIND.into(),
                value: json!({"parts":parts,"tool_call_ids":["a", "b"],"model_id":"gemini-4-neon"}),
            }),
            calls: ["b", "a"]
                .into_iter()
                .enumerate()
                .map(|(index, key)| ToolCallContent {
                    index,
                    call_id: key.into(),
                    name: "lookup".into(),
                    arguments: json!({"key":key}),
                })
                .collect(),
        },
    }];
    history.extend(["b", "a"].map(|key| ProjectedMessage {
        message_id: key.into(),
        role: Role::Tool,
        content: ProjectedContent::ToolResult(ToolResultContent {
            call_id: key.into(),
            name: "lookup".into(),
            content: key.into(),
            is_error: false,
            image: None,
            provider_parts: Vec::new(),
        }),
    }));
    let history = gemini_contents(&history, "gemini-4-neon").unwrap();
    assert_eq!(history[0]["parts"], parts);
    assert_eq!(
        history[1]["parts"],
        json!([
            {"functionResponse":{"id":"native-a","name":"lookup","response":{"output":"a"}}},
            {"functionResponse":{"id":"native-b","name":"lookup","response":{"output":"b"}}}
        ])
    );
}

#[tokio::test]
async fn takes_a_checkpoint_and_resumes_without_repeating_output_or_losing_usage() {
    let (events, requests) = exchange(vec![
        sse(vec![
            json!({"candidates":[{"content":{"parts":[{"text":"A"}]}}]}),
            json!({"candidates":[{"finishReason":"CONTINUATION","continuationToken":"one","content":{"parts":[{"text":"B"}]}}]}),
            json!({"usageMetadata":{"promptTokenCount":10,"candidatesTokenCount":2,"totalTokenCount":12}}),
        ]),
        sse(vec![
            json!({"candidates":[{"continuationToken":"two","content":{"parts":[{"text":"C"}]}}],"usageMetadata":{"promptTokenCount":12,"candidatesTokenCount":1,"totalTokenCount":13}}),
            json!({"candidates":[{"content":{"parts":[{"text":"discarded"}]}}]}),
        ]),
        sse(vec![
            json!({"candidates":[{"finishReason":"STOP","content":{"parts":[{"text":"D"}]}}],"usageMetadata":{"promptTokenCount":13,"candidatesTokenCount":1,"totalTokenCount":14}}),
        ]),
    ]).await;
    let events = events.into_iter().collect::<Result<Vec<_>>>().unwrap();
    let output = events
        .iter()
        .filter_map(|event| match event {
            ModelEvent::TextDelta(text) => Some(text.as_str()),
            _ => None,
        })
        .collect::<String>();
    assert_eq!(output, "ABCD");
    assert_eq!(events.last(), Some(&ModelEvent::Done(FinishReason::Stop)));
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, ModelEvent::Done(_)))
            .count(),
        1
    );
    assert!(events.contains(&ModelEvent::Usage(Usage {
        input_tokens: Some(35),
        context_input_tokens: Some(10),
        output_tokens: Some(4),
        total_tokens: Some(39),
        ..Default::default()
    })));
    for (mut body, token) in requests[1..].iter().cloned().zip(["one", "two"]) {
        assert_eq!(
            body.as_object_mut().unwrap().remove("continuationToken"),
            Some(json!(token))
        );
        assert_eq!(body, requests[0]);
    }
    assert_eq!(requests.len(), 3);
}

#[tokio::test]
async fn truncation_does_not_publish_either_complete_or_partial_tools() {
    let (events, _) = exchange(vec![sse(vec![
        json!({"candidates":[{"content":{"parts":[{"text":"partial answer"},{"functionCall":{"name":"lookup","args":{}}},{"functionCall":{"name":"lookup","willContinue":true}}]}}]}),
        json!({"candidates":[{"finishReason":"MAX_TOKENS","continuationToken":"unused"}]}),
    ])]).await;
    let events = events.into_iter().collect::<Result<Vec<_>>>().unwrap();
    assert!(events.contains(&ModelEvent::TextDelta("partial answer".into())));
    assert!(!events.iter().any(|event| matches!(
        event,
        ModelEvent::ToolCallStart { .. }
            | ModelEvent::ToolCallEnd { .. }
            | ModelEvent::ProviderReplayState(_)
    )));
    assert_eq!(events.last(), Some(&ModelEvent::Done(FinishReason::Length)));
}

#[tokio::test]
async fn completes_a_tool_only_after_its_final_continuation_segment() {
    let (events, _) = exchange(vec![
        sse(vec![json!({"candidates":[{"finishReason":"CONTINUATION","continuationToken":"one","content":{"parts":[{"functionCall":{"name":"lookup","id":"native","willContinue":true,"partialArgs":[{"jsonPath":"$.query","stringValue":"al","willContinue":true}]},"thoughtSignature":"original"}]}}]})]),
        sse(vec![
            json!({"candidates":[{"content":{"parts":[{"functionCall":{"partialArgs":[{"jsonPath":"$.query","stringValue":"pha"}]}}]}}]}),
            json!({"candidates":[{"finishReason":"STOP"}]}),
        ]),
    ]).await;
    let events = events.into_iter().collect::<Result<Vec<_>>>().unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, ModelEvent::ToolCallEnd { .. }))
            .count(),
        1
    );
    assert!(events.contains(&ModelEvent::ToolCallArgumentsDelta {
        index: 0,
        delta: json!({"query":"alpha"}).to_string()
    }));
    assert!(events.iter().any(|event| matches!(event, ModelEvent::ProviderReplayState(state) if state.value["parts"][0]["thoughtSignature"] == "original" && state.value["parts"][0]["functionCall"]["id"] == "native")));
    assert_eq!(
        events.last(),
        Some(&ModelEvent::Done(FinishReason::ToolUse))
    );
}

#[tokio::test]
async fn continuation_with_no_token_ends_without_an_extra_request() {
    let (mut events, bodies) = exchange(vec![sse(vec![
        json!({"candidates":[{"finishReason":"CONTINUATION"}]}),
    ])])
    .await;
    assert_eq!(bodies.len(), 1);
    assert!(
        matches!(events.pop(), Some(Err(Error::Provider(message))) if message.contains("missing or unchanged token"))
    );
}

#[tokio::test]
async fn decodes_plain_json_errors_even_with_sse_headers() {
    let response =
        json!({"error":{"code":429,"status":"RESOURCE_EXHAUSTED","message":"synthetic limit"}});
    let (mut events, _) = exchange(vec![response.to_string()]).await;
    assert!(
        matches!(events.pop(), Some(Err(Error::Upstream { status: Some(200), code: Some(code), message })) if code == "RESOURCE_EXHAUSTED" && message.contains("upstream error 429"))
    );
}

#[test]
fn complete_args_do_not_mask_unfinished_fragments() {
    let mut assembler = FunctionCalls::default();
    assert!(assembler.push(&json!({"functionCall":{"name":"lookup","willContinue":true,"partialArgs":[{"jsonPath":"$.key","stringValue":"unfinished","willContinue":true}]}})).unwrap().is_none());
    assert!(assembler
        .push(&json!({"functionCall":{"args":{"key":"unfinished"}}}))
        .is_err());
}

#[test]
fn gemini_contents_appends_continue_after_model_turn_and_merges_adjacent_users() {
    let model_ending = vec![
        ProjectedMessage {
            message_id: "u1".into(),
            role: Role::User,
            content: ProjectedContent::Parts(vec![ContentPart::Text { text: "hi".into() }]),
        },
        ProjectedMessage {
            message_id: "m1".into(),
            role: Role::Assistant,
            content: ProjectedContent::Assistant {
                text: "partial work".into(),
                thinking: String::new(),
                replay_state: None,
                calls: Vec::new(),
            },
        },
    ];
    let contents = gemini_contents(&model_ending, "gemini-4-neon").unwrap();
    assert_eq!(contents.len(), 3);
    assert_eq!(
        contents[2],
        json!({"role":"user","parts":[{"text":"Continue."}]})
    );

    let adjacent_users = vec![
        ProjectedMessage {
            message_id: "u1".into(),
            role: Role::User,
            content: ProjectedContent::Parts(vec![ContentPart::Text { text: "one".into() }]),
        },
        ProjectedMessage {
            message_id: "s1".into(),
            role: Role::System,
            content: ProjectedContent::Parts(vec![ContentPart::Text { text: "two".into() }]),
        },
    ];
    let merged = gemini_contents(&adjacent_users, "gemini-4-neon").unwrap();
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0]["role"], "user");
    assert_eq!(merged[0]["parts"].as_array().unwrap().len(), 2);
}

#[test]
fn gemini_contents_preserves_continue_boundary_across_resume_tool_round() {
    let call1_history = vec![
        ProjectedMessage {
            message_id: "u1".into(),
            role: Role::User,
            content: ProjectedContent::Parts(vec![ContentPart::Text { text: "q".into() }]),
        },
        ProjectedMessage {
            message_id: "m1".into(),
            role: Role::Assistant,
            content: ProjectedContent::Assistant {
                text: "old reply".into(),
                thinking: String::new(),
                replay_state: None,
                calls: Vec::new(),
            },
        },
    ];
    let contents_1 = gemini_contents(&call1_history, "gemini-4-neon").unwrap();
    assert_eq!(contents_1.len(), 3);
    assert_eq!(
        contents_1[2],
        json!({"role":"user","parts":[{"text":"Continue."}]})
    );

    let replay_parts = json!([
        {"functionCall":{"id":"native-call","name":"lookup","args":{"k":"v"}},"thoughtSignature":"sig-turn-2"}
    ]);
    let mut call2_history = call1_history;
    call2_history.push(ProjectedMessage {
        message_id: "cursor:resume:1".into(),
        role: Role::User,
        content: ProjectedContent::Parts(vec![ContentPart::Text {
            text: GEMINI_CONTINUE_TEXT.into(),
        }]),
    });
    call2_history.push(ProjectedMessage {
        message_id: "m2".into(),
        role: Role::Assistant,
        content: ProjectedContent::Assistant {
            text: String::new(),
            thinking: String::new(),
            replay_state: Some(ProviderReplayState {
                provider_kind: REPLAY_KIND.into(),
                value: json!({
                    "parts": replay_parts,
                    "tool_call_ids": ["cursor-call"],
                    "model_id": "gemini-4-neon"
                }),
            }),
            calls: vec![ToolCallContent {
                index: 0,
                call_id: "cursor-call".into(),
                name: "lookup".into(),
                arguments: json!({"k":"v"}),
            }],
        },
    });
    call2_history.push(ProjectedMessage {
        message_id: "t1".into(),
        role: Role::Tool,
        content: ProjectedContent::ToolResult(ToolResultContent {
            call_id: "cursor-call".into(),
            name: "lookup".into(),
            content: "ok".into(),
            is_error: false,
            image: None,
            provider_parts: Vec::new(),
        }),
    });

    let contents_2 = gemini_contents(&call2_history, "gemini-4-neon").unwrap();
    assert_eq!(contents_2.len(), 5);
    assert_eq!(&contents_2[..contents_1.len()], contents_1.as_slice());
    assert_eq!(contents_2[3]["role"], "model");
    assert_eq!(contents_2[3]["parts"], replay_parts);
    assert_eq!(contents_2[4]["role"], "user");
    assert_eq!(
        contents_2[4]["parts"][0]["functionResponse"]["name"],
        "lookup"
    );
}

#[test]
fn gemini_contents_does_not_append_continue_for_pending_tool_call() {
    let pending_tool = vec![
        ProjectedMessage {
            message_id: "u1".into(),
            role: Role::User,
            content: ProjectedContent::Parts(vec![ContentPart::Text { text: "q".into() }]),
        },
        ProjectedMessage {
            message_id: "m1".into(),
            role: Role::Assistant,
            content: ProjectedContent::Assistant {
                text: String::new(),
                thinking: String::new(),
                replay_state: None,
                calls: vec![ToolCallContent {
                    index: 0,
                    call_id: "call_1".into(),
                    name: "lookup".into(),
                    arguments: json!({"k": "v"}),
                }],
            },
        },
    ];
    let contents = gemini_contents(&pending_tool, "gemini-4-neon").unwrap();
    assert_eq!(contents.len(), 2);
    assert_eq!(contents[1]["role"], "model");
    assert!(contents[1]["parts"][0].get("functionCall").is_some());
}

#[test]
fn gemini_keeps_parallel_calls_in_one_model_turn_across_assistant_blocks() {
    let mut history = vec![ProjectedMessage {
        message_id: "question".into(),
        role: Role::User,
        content: ProjectedContent::Parts(vec![ContentPart::Text { text: "q".into() }]),
    }];
    for group in [["a", "b"], ["c", "d"]] {
        history.push(ProjectedMessage {
            message_id: format!("assistant-{}", group[0]),
            role: Role::Assistant,
            content: ProjectedContent::Assistant {
                text: String::new(),
                thinking: String::new(),
                replay_state: None,
                calls: group
                    .into_iter()
                    .enumerate()
                    .map(|(index, id)| ToolCallContent {
                        index,
                        call_id: id.into(),
                        name: "lookup".into(),
                        arguments: json!({}),
                    })
                    .collect(),
            },
        });
    }
    for id in ["d", "c", "b", "a"] {
        history.push(ProjectedMessage {
            message_id: format!("result-{id}"),
            role: Role::Tool,
            content: ProjectedContent::ToolResult(ToolResultContent {
                call_id: id.into(),
                name: "lookup".into(),
                content: "ok".into(),
                is_error: false,
                image: None,
                provider_parts: Vec::new(),
            }),
        });
    }

    let contents = gemini_contents(&history, "gemini-4-neon").unwrap();
    assert_eq!(contents.len(), 3);
    assert_eq!(contents[1]["role"], "model");
    assert_eq!(contents[2]["role"], "user");
    for (group, kind) in [(1, "functionCall"), (2, "functionResponse")] {
        let parts = contents[group]["parts"].as_array().unwrap();
        let ids: Vec<_> = parts
            .iter()
            .map(|part| part[kind]["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["a", "b", "c", "d"]);
    }
}

#[test]
fn gemini_contents_keeps_tool_result_and_next_user_turn_separate() {
    let history = vec![
        ProjectedMessage {
            message_id: "u1".into(),
            role: Role::User,
            content: ProjectedContent::Parts(vec![ContentPart::Text { text: "q".into() }]),
        },
        ProjectedMessage {
            message_id: "m1".into(),
            role: Role::Assistant,
            content: ProjectedContent::Assistant {
                text: String::new(),
                thinking: String::new(),
                replay_state: None,
                calls: vec![ToolCallContent {
                    index: 0,
                    call_id: "call_1".into(),
                    name: "lookup".into(),
                    arguments: json!({}),
                }],
            },
        },
        ProjectedMessage {
            message_id: "t1".into(),
            role: Role::Tool,
            content: ProjectedContent::ToolResult(ToolResultContent {
                call_id: "call_1".into(),
                name: "lookup".into(),
                content: "ok".into(),
                is_error: false,
                image: None,
                provider_parts: Vec::new(),
            }),
        },
        ProjectedMessage {
            message_id: "u2".into(),
            role: Role::User,
            content: ProjectedContent::Parts(vec![ContentPart::Text {
                text: "next turn".into(),
            }]),
        },
    ];
    let contents = gemini_contents(&history, "gemini-4-neon").unwrap();
    assert_eq!(contents.len(), 4);
    assert_eq!(contents[2]["role"], "user");
    assert_eq!(contents[2]["parts"].as_array().unwrap().len(), 1);
    assert!(contents[2]["parts"][0].get("functionResponse").is_some());
    assert_eq!(
        contents[3],
        json!({"role": "user", "parts": [{"text": "next turn"}]})
    );
}

#[test]
fn gemini_contents_preserves_prefix_when_real_user_follows_continue_turn() {
    let first = vec![
        ProjectedMessage {
            message_id: "u1".into(),
            role: Role::User,
            content: ProjectedContent::Parts(vec![ContentPart::Text { text: "q".into() }]),
        },
        ProjectedMessage {
            message_id: "m1".into(),
            role: Role::Assistant,
            content: ProjectedContent::Assistant {
                text: "old".into(),
                thinking: String::new(),
                replay_state: None,
                calls: Vec::new(),
            },
        },
    ];
    let mut second = first.clone();
    second.push(ProjectedMessage {
        message_id: "cursor:resume:1".into(),
        role: Role::User,
        content: ProjectedContent::Parts(vec![ContentPart::Text {
            text: GEMINI_CONTINUE_TEXT.into(),
        }]),
    });
    second.push(ProjectedMessage {
        message_id: "u2".into(),
        role: Role::User,
        content: ProjectedContent::Parts(vec![ContentPart::Text {
            text: "real follow-up".into(),
        }]),
    });

    let contents_1 = gemini_contents(&first, "gemini-4-neon").unwrap();
    let contents_2 = gemini_contents(&second, "gemini-4-neon").unwrap();
    assert_eq!(contents_1.len(), 3);
    assert_eq!(contents_2.len(), 4);
    assert_eq!(&contents_2[..contents_1.len()], contents_1.as_slice());
    assert_eq!(
        contents_2[3],
        json!({"role": "user", "parts": [{"text": "real follow-up"}]})
    );
}
