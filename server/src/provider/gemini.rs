//! Implements the Gemini Developer API streaming provider.
mod function_call;
mod stream;
#[cfg(test)]
mod tests;

use std::collections::HashMap;

use async_stream::try_stream;
use base64::{engine::general_purpose::STANDARD, Engine};
use futures_util::StreamExt;
use serde_json::{json, Map, Value};
use tokio_util::sync::CancellationToken;

use self::function_call::FunctionCalls;
use crate::{
    config::ProviderConfig,
    model::{
        ContentPart, ModelInvocation, ModelRequest, ProjectedContent, ProjectedMessage,
        ProviderReplayState, Role, Usage,
    },
    Error, Result,
};

use super::{
    json_upstream_error, merge_extra_params, provider_event_error, recorder::recorded_headers,
    CallRecorder, FinishReason, ModelEvent, Provider, ProviderStream,
};

const REPLAY_KIND: &str = "gemini";
const GEMINI_CONTINUE_TEXT: &str = "Continue.";

pub struct GeminiProvider {
    client: reqwest::Client,
    config: ProviderConfig,
    recorder: Option<CallRecorder>,
}

impl GeminiProvider {
    pub fn new(client: reqwest::Client, config: ProviderConfig) -> Self {
        Self {
            client,
            config,
            recorder: None,
        }
    }

    pub fn with_recorder(mut self, recorder: Option<CallRecorder>) -> Self {
        self.recorder = recorder;
        self
    }
}

impl Provider for GeminiProvider {
    fn stream(
        &self,
        invocation: ModelInvocation,
        cancellation: CancellationToken,
    ) -> ProviderStream {
        let client = self.client.clone();
        let config = self.config.clone();
        let recorder = self.recorder.clone();
        Box::pin(try_stream! {
            let body = request_body(&invocation.request, config.max_output_tokens)?;
            if let Some(recorder) = &recorder
            {
                recorder.request(recorded_headers(&config, &[("content-type", "application/json")]), &body).await?;
            }
            let incoming = stream::frames(client, config, recorder, cancellation.clone(), body);
            futures_util::pin_mut!(incoming);
            let mut parts = Vec::new();
            let mut tool_calls = Vec::new();
            let mut active_thought = None;
            let mut function_calls = FunctionCalls::default();
            let mut pending_part_index = None;
            let mut segment_usage = Map::new();
            let mut usage = Usage::default();
            let mut first_segment = true;
            let mut finish = None;
            let mut failure = None;
            let mut started = false;

            while let Some(frame) = incoming.next().await
            {
                if cancellation.is_cancelled()
                {
                    return;
                }
                let (http_status, value) = match frame
                {
                    Ok(stream::Frame::Data { status, value }) => (status, value),
                    Ok(stream::Frame::SegmentEnd) =>
                    {
                        if !segment_usage.is_empty()
                        {
                            let hop = gemini_usage(&Value::Object(std::mem::take(&mut segment_usage)));
                            let input = if first_segment { hop.context_input_tokens } else { usage.context_input_tokens };
                            usage += hop;
                            usage.context_input_tokens = input;
                        }
                        first_segment = false;
                        continue;
                    }
                    Err(error) =>
                    {
                        failure.get_or_insert(error);
                        break;
                    }
                };
                if !started
                {
                    started = true;
                    yield ModelEvent::Start { model_call_id: invocation.call_id.clone() };
                }
                if let Some(update) = value.get("usageMetadata").and_then(Value::as_object)
                {
                    segment_usage.extend(update.clone());
                }
                if failure.is_some()
                {
                    continue;
                }
                if let Some(error) = json_upstream_error(Some(http_status), &value).or_else(|| provider_event_error("Gemini", &value))
                {
                    failure = Some(error);
                    continue;
                }
                if let Some(reason) = value.pointer("/promptFeedback/blockReason").and_then(Value::as_str).filter(|reason| *reason != "BLOCK_REASON_UNSPECIFIED")
                {
                    let detail = value.pointer("/promptFeedback/blockReasonMessage").and_then(Value::as_str);
                    failure = Some(upstream_finish_error(http_status, reason, detail));
                    continue;
                }
                let Some(candidate) = value.pointer("/candidates/0") else { continue };
                match candidate.get("finishReason").and_then(Value::as_str)
                {
                    Some("STOP") => { finish.get_or_insert(FinishReason::Stop); }
                    Some("MAX_TOKENS") => { finish.get_or_insert(FinishReason::Length); }
                    None | Some("" | "FINISH_REASON_UNSPECIFIED" | "CONTINUATION") => {}
                    Some(reason) =>
                    {
                        let detail = candidate.get("finishMessage").and_then(Value::as_str);
                        failure = Some(upstream_finish_error(http_status, reason, detail));
                        continue;
                    }
                }
                if let Some(chunk_parts) = candidate.pointer("/content/parts").and_then(Value::as_array)
                {
                    for part in chunk_parts
                    {
                        if part.get("functionCall").is_some()
                        {
                            if finish == Some(FinishReason::Length)
                            {
                                continue;
                            }
                            let Some(completed_part) = function_calls.push(part)? else
                            {
                                if pending_part_index.is_none()
                                {
                                    pending_part_index = Some(parts.len());
                                    parts.push(Value::Null);
                                }
                                continue;
                            };
                            let call = &completed_part["functionCall"];
                            let name = call.get("name").and_then(Value::as_str).filter(|name| !name.is_empty()).ok_or_else(|| Error::Provider("Gemini function call has no name".into()))?;
                            let arguments = call.get("args").cloned().unwrap_or_else(|| json!({}));
                            if !arguments.is_object()
                            {
                                Err(Error::Provider("Gemini function-call arguments must be an object".into()))?;
                            }
                            let call_id = format!("gemini_{}", uuid::Uuid::new_v4().simple());
                            tool_calls.push((call_id, name.to_owned(), serde_json::to_string(&arguments)?));
                            if let Some(index) = pending_part_index.take()
                            {
                                parts[index] = completed_part;
                            }
                            else
                            {
                                parts.push(completed_part);
                            }
                            continue;
                        }
                        if let Some(text) = part.get("text").and_then(Value::as_str).filter(|text| !text.is_empty())
                        {
                            let thought = part.get("thought").and_then(Value::as_bool).unwrap_or(false);
                            if active_thought != Some(thought)
                            {
                                if let Some(previous) = active_thought.replace(thought)
                                {
                                    yield end_block(previous);
                                }
                                yield if thought { ModelEvent::ThinkingStart } else { ModelEvent::TextStart };
                            }
                            yield if thought { ModelEvent::ThinkingDelta(text.into()) } else { ModelEvent::TextDelta(text.into()) };
                        }
                        append_replay_part(&mut parts, part);
                    }
                }
            }
            if cancellation.is_cancelled()
            {
                return;
            }
            if let Some(thought) = active_thought
            {
                yield end_block(thought);
            }
            if usage != Usage::default()
            {
                yield ModelEvent::Usage(usage);
            }
            if let Some(error) = failure
            {
                Err(error)?;
            }
            let mut finish = finish.ok_or_else(|| Error::Provider("Gemini stream ended without a finish reason".into()))?;
            if finish == FinishReason::Stop
            {
                if pending_part_index.is_some()
                {
                    Err(Error::Provider("Gemini stream ended with an incomplete function call".into()))?;
                }
                if !parts.is_empty()
                {
                    let ids = tool_calls.iter().map(|(id, _, _)| id).collect::<Vec<_>>();
                    yield ModelEvent::ProviderReplayState(ProviderReplayState {
                        provider_kind: REPLAY_KIND.into(),
                        value: json!({"parts": parts, "tool_call_ids": ids, "model_id": invocation.request.model.model_id}),
                    });
                }
                if !tool_calls.is_empty()
                {
                    finish = FinishReason::ToolUse;
                    for (index, (call_id, name, delta)) in tool_calls.into_iter().enumerate()
                    {
                        yield ModelEvent::ToolCallStart { index, call_id, name };
                        yield ModelEvent::ToolCallArgumentsDelta { index, delta };
                        yield ModelEvent::ToolCallEnd { index };
                    }
                }
            }
            yield ModelEvent::Done(finish);
        })
    }
}

fn end_block(thought: bool) -> ModelEvent {
    if thought {
        ModelEvent::ThinkingEnd
    } else {
        ModelEvent::TextEnd
    }
}

fn upstream_finish_error(http_status: u16, reason: &str, detail: Option<&str>) -> Error {
    let mut message = format!("Gemini generation stopped: {reason}");
    if let Some(detail) = detail.map(str::trim).filter(|detail| !detail.is_empty()) {
        message.push_str(": ");
        message.push_str(detail);
    }
    Error::Upstream {
        status: Some(http_status),
        code: Some(reason.into()),
        message,
    }
}

fn append_replay_part(parts: &mut Vec<Value>, part: &Value) {
    // Only join consecutive unsigned text deltas. A signature always stays in its original part.
    if let Some(text) = part.get("text").and_then(Value::as_str) {
        if let Some(previous) = parts.last_mut() {
            let text_only = |value: &Value| {
                value.as_object().is_some_and(|object| {
                    object
                        .keys()
                        .all(|name| matches!(name.as_str(), "text" | "thought"))
                })
            };
            if previous.get("thought") == part.get("thought")
                && text_only(previous)
                && text_only(part)
            {
                if let Some(previous_text) =
                    previous.get_mut("text").filter(|value| value.is_string())
                {
                    let Value::String(mut joined) = previous_text.take() else {
                        unreachable!("checked string")
                    };
                    joined.push_str(text);
                    *previous_text = Value::String(joined);
                    return;
                }
            }
        }
    }
    parts.push(part.clone());
}

fn request_body(request: &ModelRequest, default_max_tokens: Option<u64>) -> Result<Value> {
    let mut body = json!({"contents": gemini_contents(&request.history, &request.model.model_id)?});
    if !request.prompt.instructions.is_empty() {
        body["systemInstruction"] = json!({"parts": [{"text": request.prompt.instructions}]});
    }
    if !request.prompt.tools.is_empty() {
        let declarations = request
            .prompt
            .tools
            .iter()
            .map(|tool| {
                json!({
                    "name": tool.name,
                    "description": tool.description,
                    "parametersJsonSchema": tool.parameters,
                })
            })
            .collect::<Vec<_>>();
        body["tools"] = json!([{"functionDeclarations": declarations}]);
    }

    let mut extra = request
        .model
        .extra_params
        .as_object()
        .cloned()
        .ok_or_else(|| Error::Config("model extra params must be an object".into()))?;
    let native = extra.remove("generationConfig");
    let mut generation = Map::new();
    if let Some(max_tokens) = request.model.max_output_tokens.or(default_max_tokens) {
        generation.insert("maxOutputTokens".into(), json!(max_tokens));
    }
    if let Some(native) = native {
        generation.extend(
            native
                .as_object()
                .cloned()
                .ok_or_else(|| Error::Config("Gemini generationConfig must be an object".into()))?,
        );
    }
    for (key, wire_key) in [
        ("temperature", "temperature"),
        ("top_p", "topP"),
        ("stop", "stopSequences"),
    ] {
        if let Some(value) = extra.remove(key) {
            generation.insert(wire_key.into(), value);
        }
    }
    let reasoning = &request.model.reasoning;
    let model = request
        .model
        .model_id
        .strip_prefix("models/")
        .unwrap_or(&request.model.model_id);
    let level = reasoning
        .effort
        .as_deref()
        .and_then(|effort| thinking_level(model, effort));
    let supports_thinking = generation.contains_key("thinkingConfig")
        || thinking_level(model, "high").is_some()
        || model.starts_with("gemini-2.5-");
    if supports_thinking
        && (reasoning.enabled_override.is_some() || reasoning.enabled || level.is_some())
    {
        let thinking = generation
            .entry("thinkingConfig")
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .ok_or_else(|| Error::Config("Gemini thinkingConfig must be an object".into()))?;
        let visible = json!(reasoning.enabled_override.unwrap_or(reasoning.enabled));
        if reasoning.enabled_override.is_some() {
            thinking.remove("include_thoughts");
            thinking.insert("includeThoughts".into(), visible);
        } else if !thinking.contains_key("include_thoughts") {
            thinking.entry("includeThoughts").or_insert(visible);
        }
        if let Some(level) = level.filter(|_| reasoning.enabled_override != Some(false)) {
            thinking.remove("thinkingBudget");
            thinking.remove("thinking_budget");
            thinking.remove("thinking_level");
            thinking.insert("thinkingLevel".into(), json!(level));
        }
    }
    if generation
        .get("candidateCount")
        .is_some_and(|count| count.as_u64() != Some(1))
    {
        return Err(Error::Config("Gemini requires a single candidate".into()));
    }
    if !generation.is_empty() {
        body["generationConfig"] = Value::Object(generation);
    }
    for key in [
        "contents",
        "systemInstruction",
        "system_instruction",
        "generation_config",
        "continuationToken",
        "continuation_token",
    ] {
        if extra.contains_key(key) {
            return Err(Error::Config(format!(
                "Gemini extra params cannot replace {key}"
            )));
        }
    }
    merge_extra_params(&mut body, &Value::Object(extra))?;
    Ok(body)
}

fn thinking_level(model: &str, effort: &str) -> Option<&'static str> {
    let xhigh = model.starts_with("gemini-4-neon") || model.starts_with("gemini-4-hydrogen");
    let supports_level = xhigh
        || [
            "gemini-4-carbon",
            "gemini-4-argon",
            "gemini-3.8-flash",
            "gemini-3.6-flash",
            "gemini-3.5-flash-lite",
            "gemini-3.1-pro",
            "gemini-3.1-flash-lite",
            "gemini-3-flash",
            "gemini-3-pro",
            "gemini-robotics-er-2",
        ]
        .iter()
        .any(|family| model.starts_with(family));
    if !supports_level {
        return None;
    }
    let limited =
        model.starts_with("gemini-3-pro") || model.starts_with("gemini-3.1-flash-lite-image");
    match effort {
        "low" if model.starts_with("gemini-3.1-flash-lite-image") => Some("minimal"),
        "low" => Some("low"),
        "medium" if !limited => Some("medium"),
        "xhigh" | "max" | "ultra" if xhigh => Some("xhigh"),
        "medium" | "high" | "xhigh" | "max" | "ultra" => Some("high"),
        _ => None,
    }
}

fn gemini_contents(messages: &[ProjectedMessage], model: &str) -> Result<Vec<Value>> {
    let mut contents = Vec::new();
    let mut tool_calls = HashMap::<&str, (usize, Value)>::new();
    let mut tool_call_index = 0;
    let mut responses = Vec::new();
    for message in messages {
        if let ProjectedContent::ToolResult(result) = &message.content {
            let (index, call) = tool_calls.remove(result.call_id.as_str()).ok_or_else(|| {
                Error::Protocol(format!(
                    "Gemini tool result has no matching call: {}",
                    result.call_id
                ))
            })?;
            let result_key = if result.is_error { "error" } else { "output" };
            let mut response =
                json!({"name": call["name"], "response": {result_key: result.content}});
            if let Some(id) = call.get("id") {
                response["id"] = id.clone();
            }
            let images = result
                .provider_parts
                .iter()
                .filter(|part| matches!(part, ContentPart::Image { .. }))
                .filter_map(gemini_part)
                .collect::<Vec<_>>();
            if !images.is_empty() {
                response["parts"] = json!(images);
            }
            responses.push((index, json!({"functionResponse": response})));
            continue;
        }
        flush_responses(&mut contents, &mut responses);
        let joins_pending_tool_batch = !tool_calls.is_empty()
            && contents
                .last()
                .is_some_and(|last: &Value| last["role"] == "model");

        let (role, parts) = match &message.content {
            ProjectedContent::Parts(parts) => (
                if message.role == Role::Assistant {
                    "model"
                } else {
                    "user"
                },
                parts.iter().filter_map(gemini_part).collect(),
            ),
            ProjectedContent::Assistant {
                text,
                replay_state,
                calls,
                ..
            } => {
                let replay = replay_state.as_ref().filter(|state| {
                    state.provider_kind == REPLAY_KIND
                        && state
                            .value
                            .get("model_id")
                            .and_then(Value::as_str)
                            .is_none_or(|original| original == model)
                });
                let parts = match replay {
                    Some(state) => state
                        .value
                        .get("parts")
                        .and_then(Value::as_array)
                        .cloned()
                        .ok_or_else(|| {
                            Error::Protocol("Gemini replay state is missing parts".into())
                        })?,
                    None => {
                        let mut parts = Vec::new();
                        if !text.is_empty() {
                            parts.push(json!({"text": text}));
                        }
                        for (index, call) in calls.iter().enumerate() {
                            let mut part = json!({"functionCall": {"id": call.call_id, "name": call.name, "args": call.arguments}});
                            if index == 0 && !joins_pending_tool_batch {
                                // Google documents this marker for tool history imported from a different API.
                                part["thoughtSignature"] =
                                    json!("skip_thought_signature_validator");
                            }
                            parts.push(part);
                        }
                        parts
                    }
                };
                let native_calls = parts
                    .iter()
                    .filter_map(|part| part.get("functionCall"))
                    .collect::<Vec<_>>();
                if native_calls.len() != calls.len() {
                    return Err(Error::Protocol(
                        "Gemini replay does not match projected tool calls".into(),
                    ));
                }
                let legacy_ids = || {
                    let mut projected = calls.iter().collect::<Vec<_>>();
                    projected.sort_by_key(|call| call.index);
                    projected
                        .into_iter()
                        .map(|call| call.call_id.as_str())
                        .collect::<Vec<_>>()
                };
                let ids = match replay.and_then(|state| state.value.get("tool_call_ids")) {
                    Some(ids) => ids
                        .as_array()
                        .and_then(|ids| ids.iter().map(Value::as_str).collect::<Option<Vec<_>>>())
                        .ok_or_else(|| Error::Protocol("invalid Gemini replay tool IDs".into()))?,
                    None if replay.is_some() => legacy_ids(),
                    None => calls.iter().map(|call| call.call_id.as_str()).collect(),
                };
                let expected = calls
                    .iter()
                    .map(|call| call.call_id.as_str())
                    .collect::<std::collections::HashSet<_>>();
                let bound = ids
                    .iter()
                    .copied()
                    .collect::<std::collections::HashSet<_>>();
                if ids.len() != native_calls.len()
                    || expected.len() != calls.len()
                    || bound != expected
                {
                    return Err(Error::Protocol(
                        "Gemini replay tool IDs do not match projected calls".into(),
                    ));
                }
                for (id, native) in ids.into_iter().zip(native_calls) {
                    if tool_calls
                        .insert(id, (tool_call_index, native.clone()))
                        .is_some()
                    {
                        return Err(Error::Protocol("duplicate Gemini tool call ID".into()));
                    }
                    tool_call_index += 1;
                }
                ("model", parts)
            }
            ProjectedContent::ToolResult(_) => unreachable!("handled above"),
        };
        if !parts.is_empty() {
            push_gemini_content(
                &mut contents,
                role,
                parts,
                message.role == Role::System || (role == "model" && joins_pending_tool_batch),
            );
        }
    }
    flush_responses(&mut contents, &mut responses);
    if tool_calls.is_empty()
        && contents
            .last()
            .and_then(|item| item.get("role"))
            .and_then(Value::as_str)
            == Some("model")
    {
        push_gemini_content(
            &mut contents,
            "user",
            vec![json!({"text": GEMINI_CONTINUE_TEXT})],
            false,
        );
    }
    Ok(contents)
}

fn push_gemini_content(
    contents: &mut Vec<Value>,
    role: &str,
    mut parts: Vec<Value>,
    merge_with_previous: bool,
) {
    if parts.is_empty() {
        return;
    }
    if merge_with_previous {
        if let Some(last) = contents.last_mut().filter(|last| {
            last.get("role").and_then(Value::as_str) == Some(role)
                && (role != "user"
                    || last
                        .get("parts")
                        .and_then(Value::as_array)
                        .is_some_and(|existing| {
                            existing
                                .iter()
                                .all(|part| part.get("functionResponse").is_none())
                        }))
        }) {
            if let Some(existing) = last.get_mut("parts").and_then(Value::as_array_mut) {
                existing.append(&mut parts);
                return;
            }
        }
    }
    contents.push(json!({"role": role, "parts": parts}));
}

fn flush_responses(contents: &mut Vec<Value>, responses: &mut Vec<(usize, Value)>) {
    if !responses.is_empty() {
        responses.sort_by_key(|(index, _)| *index);
        let parts = responses
            .drain(..)
            .map(|(_, part)| part)
            .collect::<Vec<_>>();
        push_gemini_content(contents, "user", parts, false);
    }
}

fn gemini_part(part: &ContentPart) -> Option<Value> {
    match part {
        ContentPart::Text { text } if text.is_empty() => None,
        ContentPart::Text { text } => Some(json!({"text": text})),
        ContentPart::Image { mime_type, data } => {
            Some(json!({"inlineData": {"mimeType": mime_type, "data": STANDARD.encode(data)}}))
        }
    }
}

pub(crate) fn gemini_usage(value: &Value) -> Usage {
    let read = |key| value.get(key).and_then(Value::as_u64);
    let prompt = read("promptTokenCount");
    let tool_input = read("toolUsePromptTokenCount");
    let reasoning = read("thoughtsTokenCount");
    let candidates = read("candidatesTokenCount");
    Usage {
        input_tokens: prompt.or(tool_input).map(|_| {
            prompt
                .unwrap_or_default()
                .saturating_add(tool_input.unwrap_or_default())
        }),
        context_input_tokens: prompt,
        output_tokens: candidates.or(reasoning).map(|_| {
            candidates
                .unwrap_or_default()
                .saturating_add(reasoning.unwrap_or_default())
        }),
        total_tokens: read("totalTokenCount"),
        cache_read_tokens: read("cachedContentTokenCount"),
        cache_write_tokens: None,
        reasoning_tokens: reasoning,
    }
}
