//! Forwards matching HTTP protocols without projecting provider messages.
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

use async_stream::try_stream;
use axum::{
    body::Body,
    http::{header, HeaderMap, StatusCode},
    response::Response,
};
use bytes::Bytes;
use eventsource_stream::Eventsource;
use futures_util::StreamExt;
use serde_json::Value;
use tokio_stream::wrappers::ReceiverStream;

use crate::{
    model::{CallOrigin, ModelConfig, NewLlmCall, Usage},
    network::NetworkClients,
    provider::{custom_headers, CallRecorder, FinishReason},
    store::Store,
    Error, Result,
};

use super::protocol::Protocol;

#[derive(Clone)]
pub struct NativeForwarder {
    store: Store,
    clients: NetworkClients,
    request_timeout: Duration,
    stream_idle_timeout: Duration,
}

impl NativeForwarder {
    pub fn new(
        store: Store,
        clients: NetworkClients,
        request_timeout: Duration,
        stream_idle_timeout: Duration,
    ) -> Self {
        Self {
            store,
            clients,
            request_timeout,
            stream_idle_timeout,
        }
    }

    pub(super) async fn forward(
        &self,
        protocol: Protocol,
        incoming_headers: &HeaderMap,
        mut body: Value,
        model: &ModelConfig,
    ) -> Result<Response> {
        let call_id = format!("external-api:{}", uuid::Uuid::new_v4());
        let session_key = body
            .get("prompt_cache_key")
            .and_then(Value::as_str)
            .filter(|key| !key.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| call_id.clone());
        let request_url = model.request_url()?;
        let stream = body.get("stream").and_then(Value::as_bool).unwrap_or(false);
        let new_call = NewLlmCall {
            call_id: call_id.clone(),
            run_id: call_id.clone(),
            conversation_id: session_key.clone(),
            provider_call_index: 0,
            model_hash: model.model_hash.clone(),
            provider_type: model.provider_type(),
            provider_url: request_url.clone(),
            request_type: model.provider_type(),
            request_url: request_url.clone(),
            model_id: model.model_id.clone(),
            display_name: model.display_name.clone(),
            reasoning_effort: model.reasoning_effort.clone(),
            fast: false,
            message_count: body
                .get("messages")
                .or_else(|| body.get("input"))
                .and_then(Value::as_array)
                .map_or(1, Vec::len),
            tool_count: body
                .get("tools")
                .and_then(Value::as_array)
                .map_or(0, Vec::len),
            detailed: false,
            origin: CallOrigin::Run,
            streaming: stream,
        };
        body["model"] = Value::String(model.model_id.clone());
        let mut upstream_headers = HeaderMap::new();
        for (name, value) in incoming_headers {
            if !matches!(
                name.as_str(),
                "authorization"
                    | "x-api-key"
                    | "host"
                    | "content-length"
                    | "content-type"
                    | "connection"
                    | "transfer-encoding"
                    | "accept-encoding"
                    | "cookie"
                    | "proxy-authorization"
                    | "proxy-authenticate"
                    | "te"
                    | "trailer"
                    | "upgrade"
            ) {
                upstream_headers.append(name, value.clone());
            }
        }
        match protocol {
            Protocol::Messages => {
                upstream_headers.insert(
                    "x-api-key",
                    model.api_key.parse().map_err(|error| {
                        Error::Config(format!("invalid API key header: {error}"))
                    })?,
                );
                if !upstream_headers.contains_key("anthropic-version") {
                    upstream_headers.insert("anthropic-version", "2023-06-01".parse().unwrap());
                }
            }
            Protocol::Chat | Protocol::Responses => {
                upstream_headers.insert(
                    header::AUTHORIZATION,
                    format!("Bearer {}", model.api_key)
                        .parse()
                        .map_err(|error| {
                            Error::Config(format!("invalid API key header: {error}"))
                        })?,
                );
            }
        }
        if model.custom_headers_enabled {
            upstream_headers.extend(custom_headers(&model.custom_headers, &session_key)?);
        }
        let logged_headers = upstream_headers
            .iter()
            .filter(|(name, _)| !crate::model::is_sensitive_header(name.as_str()))
            .filter_map(|(name, value)| {
                value
                    .to_str()
                    .ok()
                    .map(|value| (name.as_str().to_owned(), Value::String(value.to_owned())))
            })
            .collect::<serde_json::Map<_, _>>();
        let client = self.clients.provider_client(self.request_timeout).await?;
        let recorder = CallRecorder::start(self.store.clone(), new_call)
            .await?
            .with_upload_guard(self.clients.upload_guard());
        recorder
            .request(Value::Object(logged_headers), &body)
            .await?;
        let mut request = client
            .post(&request_url)
            .headers(upstream_headers)
            .json(&body)
            .build()?;
        if let Err(error) = recorder.prepare_upload(&mut request) {
            recorder.failed(&error).await?;
            return Err(error);
        }
        recorder.mark_request_sent().await;
        let response = match client.execute(request).await {
            Ok(response) => response,
            Err(error) => {
                recorder.mark_stream_ended().await;
                let error = crate::egress::request_error(error);
                recorder.failed(&error).await?;
                return Err(error);
            }
        };
        let status = response.status();
        recorder.response_headers(status.as_u16()).await?;
        let headers = response.headers().clone();
        if stream && status.is_success() {
            Ok(self.stream_response(protocol, response, recorder, status, &headers))
        } else {
            let bytes = match response.bytes().await {
                Ok(bytes) => bytes,
                Err(error) => {
                    recorder.mark_stream_ended().await;
                    let error = Error::Http(error);
                    recorder.failed(&error).await?;
                    return Err(error);
                }
            };
            recorder.mark_stream_ended().await;
            recorder.response_chunk(&bytes).await?;
            if status.is_success() {
                if let Ok(value) = serde_json::from_slice::<Value>(&bytes) {
                    let summary = NativeSummary::from_value(protocol, &value);
                    if let Some(usage) = summary.usage {
                        recorder.usage(usage).await?;
                    }
                    if let Some(message) = summary.failure {
                        recorder.failed(&Error::Provider(message)).await?;
                    } else {
                        recorder
                            .completed(summary.finish.unwrap_or(FinishReason::Stop))
                            .await?;
                    }
                } else {
                    recorder.completed(FinishReason::Stop).await?;
                }
            } else {
                recorder
                    .failed(&Error::Provider(format!("upstream returned {status}")))
                    .await?;
            }
            Ok(build_response(status, &headers, Body::from(bytes)))
        }
    }

    fn stream_response(
        &self,
        protocol: Protocol,
        response: reqwest::Response,
        recorder: CallRecorder,
        status: StatusCode,
        headers: &HeaderMap,
    ) -> Response {
        let idle_timeout = self.stream_idle_timeout;
        let output = try_stream! {
            let _cancel = recorder.cancel_on_drop();
            let (sender, receiver) = tokio::sync::mpsc::channel::<(Bytes, Instant)>(8);
            let observer = tokio::spawn(observe_events(protocol, receiver, recorder.clone()));
            let mut upstream = response.bytes_stream();
            loop {
                let next = tokio::time::timeout(idle_timeout, upstream.next()).await;
                let chunk = match next {
                    Ok(Some(Ok(chunk))) => chunk,
                    Ok(None) => break,
                    Ok(Some(Err(error))) => {
                        recorder.mark_stream_ended().await;
                        let error = Error::Http(error);
                        recorder.failed(&error).await?;
                        Err::<Bytes, Error>(error)?
                    }
                    Err(_) => {
                        recorder.mark_stream_ended().await;
                        let error = Error::Provider("native upstream stream idle timeout".into());
                        recorder.failed(&error).await?;
                        Err::<Bytes, Error>(error)?
                    }
                };
                let received_at = Instant::now();
                recorder.response_chunk(&chunk).await?;
                let _ = sender.send((chunk.clone(), received_at)).await;
                yield chunk;
            }
            recorder.mark_stream_ended().await;
            drop(sender);
            if let Ok(summary) = observer.await {
                if let Some(usage) = summary.usage { recorder.usage(usage).await?; }
                if let Some(message) = summary.failure {
                    recorder.failed(&Error::Provider(message)).await?;
                } else {
                    recorder.completed(summary.finish.unwrap_or(FinishReason::Stop)).await?;
                }
            } else {
                recorder.completed(FinishReason::Stop).await?;
            }
        };
        let output = output.map(|result: Result<Bytes>| result);
        build_response(status, headers, Body::from_stream(output))
    }
}

fn build_response(status: StatusCode, headers: &HeaderMap, body: Body) -> Response {
    let mut response = Response::new(body);
    *response.status_mut() = status;
    for (name, value) in headers {
        if !matches!(
            name.as_str(),
            "content-length" | "content-encoding" | "transfer-encoding" | "connection"
        ) {
            response.headers_mut().append(name, value.clone());
        }
    }
    response
}

#[derive(Default)]
struct NativeSummary {
    usage: Option<Usage>,
    finish: Option<FinishReason>,
    failure: Option<String>,
}

impl NativeSummary {
    fn from_value(protocol: Protocol, value: &Value) -> Self {
        let mut summary = Self::default();
        summary.observe(protocol, value);
        summary
    }

    fn observe(&mut self, protocol: Protocol, value: &Value) {
        if matches!(
            value.get("type").and_then(Value::as_str),
            Some("error" | "response.failed")
        ) || value.get("error").is_some_and(|error| !error.is_null())
        {
            self.failure = Some(
                value
                    .pointer("/error/message")
                    .or_else(|| value.pointer("/response/error/message"))
                    .or_else(|| value.get("message"))
                    .and_then(Value::as_str)
                    .unwrap_or("upstream error event")
                    .to_owned(),
            );
        }
        let usage = match protocol {
            Protocol::Chat => value.get("usage"),
            Protocol::Responses => value
                .pointer("/response/usage")
                .or_else(|| value.get("usage")),
            Protocol::Messages => value
                .pointer("/message/usage")
                .or_else(|| value.get("usage")),
        }
        .filter(|usage| !usage.is_null())
        .map(|usage| crate::provider::native_usage(protocol.provider_type(), usage));
        if let Some(usage) = usage {
            let current = self.usage.get_or_insert_default();
            if matches!(protocol, Protocol::Messages) {
                for (target, incoming) in [
                    (&mut current.input_tokens, usage.input_tokens),
                    (
                        &mut current.context_input_tokens,
                        usage.context_input_tokens,
                    ),
                    (&mut current.output_tokens, usage.output_tokens),
                    (&mut current.total_tokens, usage.total_tokens),
                    (&mut current.cache_read_tokens, usage.cache_read_tokens),
                    (&mut current.cache_write_tokens, usage.cache_write_tokens),
                    (&mut current.reasoning_tokens, usage.reasoning_tokens),
                ] {
                    if let Some(incoming) = incoming {
                        *target = Some(target.map_or(incoming, |existing| existing.max(incoming)));
                    }
                }
                if current.input_tokens.is_some()
                    || current.cache_read_tokens.is_some()
                    || current.cache_write_tokens.is_some()
                {
                    let recomputed = current
                        .input_tokens
                        .unwrap_or(0)
                        .saturating_add(current.cache_read_tokens.unwrap_or(0))
                        .saturating_add(current.cache_write_tokens.unwrap_or(0));
                    current.context_input_tokens = Some(
                        current
                            .context_input_tokens
                            .map_or(recomputed, |existing| existing.max(recomputed)),
                    );
                }
                if let Some(total) = current
                    .context_input_tokens
                    .zip(current.output_tokens)
                    .and_then(|(input, output)| input.checked_add(output))
                {
                    current.total_tokens = Some(total);
                }
            } else {
                for (target, incoming) in [
                    (&mut current.input_tokens, usage.input_tokens),
                    (
                        &mut current.context_input_tokens,
                        usage.context_input_tokens,
                    ),
                    (&mut current.output_tokens, usage.output_tokens),
                    (&mut current.total_tokens, usage.total_tokens),
                    (&mut current.cache_read_tokens, usage.cache_read_tokens),
                    (&mut current.cache_write_tokens, usage.cache_write_tokens),
                    (&mut current.reasoning_tokens, usage.reasoning_tokens),
                ] {
                    if incoming.is_some() {
                        *target = incoming;
                    }
                }
            }
        }
        let reason = match protocol {
            Protocol::Chat => value
                .pointer("/choices/0/finish_reason")
                .and_then(Value::as_str),
            Protocol::Responses => value
                .pointer("/response/incomplete_details/reason")
                .and_then(Value::as_str),
            Protocol::Messages => value
                .pointer("/delta/stop_reason")
                .or_else(|| value.get("stop_reason"))
                .and_then(Value::as_str),
        };
        self.finish = match reason {
            Some("tool_calls" | "tool_use") => Some(FinishReason::ToolUse),
            Some("length" | "max_tokens" | "max_output_tokens") => Some(FinishReason::Length),
            Some(_) => Some(FinishReason::Stop),
            None => self.finish,
        };
        if matches!(protocol, Protocol::Responses)
            && (value.pointer("/item/type").and_then(Value::as_str) == Some("function_call")
                || value
                    .pointer("/response/output")
                    .and_then(Value::as_array)
                    .is_some_and(|items| {
                        items.iter().any(|item| {
                            item.get("type").and_then(Value::as_str) == Some("function_call")
                        })
                    }))
        {
            self.finish = Some(FinishReason::ToolUse);
        }
    }
}

async fn observe_events(
    protocol: Protocol,
    receiver: tokio::sync::mpsc::Receiver<(Bytes, Instant)>,
    recorder: CallRecorder,
) -> NativeSummary {
    let received_at = Mutex::new(Instant::now());
    let source = ReceiverStream::new(receiver)
        .map(|(chunk, at)| {
            *received_at
                .lock()
                .expect("native arrival timestamp lock poisoned") = at;
            Ok::<_, Error>(chunk)
        })
        .eventsource();
    futures_util::pin_mut!(source);
    let mut summary = NativeSummary::default();
    while let Some(event) = source.next().await {
        let Ok(event) = event else {
            break;
        };
        if let Ok(value) = serde_json::from_str::<Value>(&event.data) {
            // Use the arrival of the chunk completing this event, so observer
            // scheduling and persistence cannot inflate the generation interval.
            // Multiple events in one buffered chunk share its arrival timestamp.
            if let Some(thinking) = native_output_kind(protocol, &value) {
                let at = *received_at
                    .lock()
                    .expect("native arrival timestamp lock poisoned");
                if let Err(error) = recorder.note_output_at(thinking, at).await {
                    tracing::warn!(%error, "failed to record native output timing");
                }
            }
            summary.observe(protocol, &value);
        }
    }
    summary
}

/// Mirrors the normalized providers' output rules for one native SSE payload:
/// non-empty text, reasoning content, or a tool name/argument counts as output,
/// while headers, heartbeats, usage, and control events do not.
fn native_output_kind(protocol: Protocol, value: &Value) -> Option<bool> {
    match protocol {
        Protocol::Chat => {
            let delta = value.pointer("/choices/0/delta")?;
            let reasoning = delta
                .get("reasoning_content")
                .or_else(|| delta.get("reasoning"))
                .and_then(Value::as_str);
            if reasoning.is_some_and(|text| !text.trim().is_empty()) {
                return Some(true);
            }
            if delta
                .get("content")
                .and_then(Value::as_str)
                .is_some_and(|text| !text.trim().is_empty())
            {
                return Some(false);
            }
            let tool = delta.get("tool_calls").and_then(Value::as_array)?;
            tool.iter()
                .any(|call| {
                    call.pointer("/function/name")
                        .and_then(Value::as_str)
                        .is_some_and(|name| !name.trim().is_empty())
                        || call
                            .pointer("/function/arguments")
                            .and_then(Value::as_str)
                            .is_some_and(|arguments| !arguments.trim().is_empty())
                })
                .then_some(false)
        }
        Protocol::Responses => match value.get("type").and_then(Value::as_str) {
            // An empty reasoning delta opens a summary block but shows nothing, so
            // it must not start the generation clock.
            Some("response.reasoning_summary_text.delta" | "response.reasoning_text.delta") => {
                value
                    .get("delta")
                    .and_then(Value::as_str)
                    .is_some_and(|delta| !delta.trim().is_empty())
                    .then_some(true)
            }
            Some("response.output_text.delta" | "response.function_call_arguments.delta") => value
                .get("delta")
                .and_then(Value::as_str)
                .is_some_and(|delta| !delta.trim().is_empty())
                .then_some(false),
            Some("response.output_item.added") => value
                .pointer("/item/type")
                .and_then(Value::as_str)
                .filter(|kind| *kind == "function_call")
                .and_then(|_| value.pointer("/item/name").and_then(Value::as_str))
                .is_some_and(|name| !name.trim().is_empty())
                .then_some(false),
            _ => None,
        },
        Protocol::Messages => match value.get("type").and_then(Value::as_str) {
            Some("content_block_start") => {
                let block = value.get("content_block")?;
                match block.get("type").and_then(Value::as_str) {
                    Some("tool_use") => block
                        .get("name")
                        .and_then(Value::as_str)
                        .is_some_and(|name| !name.trim().is_empty())
                        .then_some(false),
                    Some("thinking") => block
                        .get("thinking")
                        .and_then(Value::as_str)
                        .is_some_and(|thinking| !thinking.trim().is_empty())
                        .then_some(true),
                    // Redacted reasoning carries no text, but it is real model
                    // output, so it starts the clock like any other thinking.
                    Some("redacted_thinking") => Some(true),
                    _ => None,
                }
            }
            Some("content_block_delta") => {
                let delta = value.get("delta")?;
                match delta.get("type").and_then(Value::as_str) {
                    Some("thinking_delta") => delta
                        .get("thinking")
                        .and_then(Value::as_str)
                        .is_some_and(|thinking| !thinking.trim().is_empty())
                        .then_some(true),
                    Some("text_delta") => delta
                        .get("text")
                        .and_then(Value::as_str)
                        .is_some_and(|text| !text.trim().is_empty())
                        .then_some(false),
                    Some("input_json_delta") => delta
                        .get("partial_json")
                        .and_then(Value::as_str)
                        .is_some_and(|json| !json.trim().is_empty())
                        .then_some(false),
                    _ => None,
                }
            }
            _ => None,
        },
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn whitespace_only_output_matches_normalized_provider_timing() {
        for (protocol, event) in [
            (
                Protocol::Chat,
                json!({"choices":[{"delta":{"content":" \n\t"}}]}),
            ),
            (
                Protocol::Responses,
                json!({"type":"response.output_text.delta","delta":" \n\t"}),
            ),
            (
                Protocol::Messages,
                json!({"type":"content_block_delta","delta":{"type":"text_delta","text":" \n\t"}}),
            ),
        ] {
            assert_eq!(native_output_kind(protocol, &event), None);
        }
    }

    #[test]
    fn redacted_reasoning_counts_as_output() {
        // Anthropic sends redacted reasoning as a block without any text; ignoring
        // it would delay the first output and overstate the generation rate.
        assert_eq!(
            native_output_kind(
                Protocol::Messages,
                &json!({
                    "type": "content_block_start",
                    "content_block": { "type": "redacted_thinking", "data": "opaque" }
                })
            ),
            Some(true)
        );
    }

    #[test]
    fn empty_reasoning_deltas_do_not_start_the_clock() {
        assert_eq!(
            native_output_kind(
                Protocol::Responses,
                &json!({ "type": "response.reasoning_summary_text.delta", "delta": "" })
            ),
            None
        );
        assert_eq!(
            native_output_kind(
                Protocol::Messages,
                &json!({
                    "type": "content_block_delta",
                    "delta": { "type": "thinking_delta", "thinking": "" }
                })
            ),
            None
        );
        assert_eq!(
            native_output_kind(
                Protocol::Responses,
                &json!({ "type": "response.output_item.added", "item": { "type": "reasoning" } })
            ),
            None
        );
    }

    #[test]
    fn real_output_is_reported_with_its_kind() {
        assert_eq!(
            native_output_kind(
                Protocol::Responses,
                &json!({ "type": "response.reasoning_summary_text.delta", "delta": "plan" })
            ),
            Some(true)
        );
        assert_eq!(
            native_output_kind(
                Protocol::Chat,
                &json!({ "choices": [{ "delta": { "content": "hello" } }] })
            ),
            Some(false)
        );
        assert_eq!(
            native_output_kind(
                Protocol::Messages,
                &json!({
                    "type": "content_block_start",
                    "content_block": { "type": "tool_use", "name": "Shell" }
                })
            ),
            Some(false)
        );
    }

    #[test]
    fn messages_usage_merges_with_max_and_recomputes_total_tokens() {
        let mut summary = NativeSummary::default();
        summary.observe(
            Protocol::Messages,
            &json!({
                "type": "message_start",
                "message": {
                    "usage": {
                        "input_tokens": 120,
                        "cache_read_input_tokens": 800,
                        "cache_creation_input_tokens": 80,
                        "output_tokens": 1
                    }
                }
            }),
        );
        summary.observe(
            Protocol::Messages,
            &json!({
                "type": "message_delta",
                "delta": { "stop_reason": "end_turn" },
                "usage": {
                    "input_tokens": 0,
                    "cache_read_input_tokens": 0,
                    "output_tokens": 50
                }
            }),
        );

        let usage = summary.usage.expect("merged usage");
        assert_eq!(usage.input_tokens, Some(120));
        assert_eq!(usage.cache_read_tokens, Some(800));
        assert_eq!(usage.cache_write_tokens, Some(80));
        assert_eq!(usage.context_input_tokens, Some(1_000));
        assert_eq!(usage.output_tokens, Some(50));
        assert_eq!(usage.total_tokens, Some(1_050));
    }

    #[test]
    fn messages_usage_recomputes_context_input_when_cache_tokens_arrive_in_delta() {
        let mut summary = NativeSummary::default();
        summary.observe(
            Protocol::Messages,
            &json!({
                "type": "message_start",
                "message": { "usage": { "input_tokens": 120, "output_tokens": 1 } }
            }),
        );
        summary.observe(
            Protocol::Messages,
            &json!({
                "type": "message_delta",
                "delta": { "stop_reason": "end_turn" },
                "usage": {
                    "cache_read_input_tokens": 800,
                    "cache_creation_input_tokens": 80,
                    "output_tokens": 50
                }
            }),
        );

        let usage = summary.usage.expect("merged usage");
        assert_eq!(usage.context_input_tokens, Some(1_000));
        assert_eq!(usage.total_tokens, Some(1_050));
    }
}
