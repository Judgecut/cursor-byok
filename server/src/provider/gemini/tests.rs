use std::{collections::VecDeque, sync::Arc, time::Duration};

use axum::{extract::State, http::header, routing::post, Json, Router};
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
    replies: Arc<Mutex<VecDeque<String>>>,
    requests: Arc<Mutex<Vec<Value>>>,
}

async fn exchange(responses: Vec<String>) -> (Vec<Result<ModelEvent>>, Vec<Value>) {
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
