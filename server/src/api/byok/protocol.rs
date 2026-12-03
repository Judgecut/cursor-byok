use base64::Engine;
use serde_json::{json, Map, Value};

use crate::{
    model::{
        ContentPart, ModelLatency, ModelRequest, ModelSpec, ProjectedContent, ProjectedMessage,
        PromptSpec, ProviderType, Role, ToolCallContent, ToolDefinition, ToolResultContent,
    },
    Error, Result,
};

#[derive(Clone, Copy, Debug)]
pub(super) enum Protocol {
    Chat,
    Responses,
    Messages,
}

impl Protocol {
    pub(super) fn provider_type(self) -> ProviderType {
        match self {
            Self::Chat => ProviderType::OpenAiChat,
            Self::Responses => ProviderType::OpenAiResponses,
            Self::Messages => ProviderType::Anthropic,
        }
    }
}

pub(super) struct ParsedRequest {
    pub public_model_id: String,
    pub request: ModelRequest,
    pub stream: bool,
    pub cache_key: Option<String>,
}

pub(super) fn parse(protocol: Protocol, body: &Value) -> Result<ParsedRequest> {
    let public_model_id = required_string(body, "model")?.to_owned();
    let stream = body.get("stream").and_then(Value::as_bool).unwrap_or(false);
    let cache_key = body
        .get("prompt_cache_key")
        .and_then(Value::as_str)
        .filter(|key| !key.is_empty())
        .map(str::to_owned);
    let mut prompt = PromptSpec {
        instructions: String::new(),
        tools: Vec::new(),
    };
    let mut history = Vec::new();
    let mut model = ModelSpec::new(&public_model_id);
    let mut extra_params = Map::new();
    for key in ["temperature", "top_p"] {
        if let Some(value) = body.get(key).filter(|value| !value.is_null()) {
            extra_params.insert(key.into(), value.clone());
        }
    }
    match protocol {
        Protocol::Chat => {
            parse_chat_messages(body.get("messages"), &mut prompt, &mut history)?;
            parse_tools(body.get("tools"), protocol, &mut prompt)?;
            model.max_output_tokens = body
                .get("max_completion_tokens")
                .or_else(|| body.get("max_tokens"))
                .and_then(Value::as_u64);
            if let Some(stop) = normalize_stop_sequences(body.get("stop")) {
                extra_params.insert("stop".into(), stop);
            }
            if let Some(effort) = body
                .get("reasoning_effort")
                .and_then(Value::as_str)
                .filter(|effort| !effort.is_empty())
            {
                model.reasoning.effort = Some(effort.to_owned());
                model.reasoning.enabled = true;
            }
            if matches!(
                body.get("service_tier").and_then(Value::as_str),
                Some("fast" | "priority")
            ) {
                model.latency = ModelLatency::Fast;
            }
        }
        Protocol::Responses => {
            prompt.instructions = body
                .get("instructions")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            match body.get("input") {
                Some(Value::String(text)) => history.push(text_message(0, Role::User, text)),
                Some(input) => parse_responses_input(input, &mut prompt, &mut history)?,
                None => return Err(Error::Protocol("input is required".into())),
            }
            parse_tools(body.get("tools"), protocol, &mut prompt)?;
            model.max_output_tokens = body.get("max_output_tokens").and_then(Value::as_u64);
            if let Some(effort) = body
                .pointer("/reasoning/effort")
                .and_then(Value::as_str)
                .filter(|effort| !effort.is_empty())
            {
                model.reasoning.effort = Some(effort.to_owned());
                model.reasoning.enabled = true;
            }
            if matches!(
                body.get("service_tier").and_then(Value::as_str),
                Some("fast" | "priority")
            ) {
                model.latency = ModelLatency::Fast;
            }
        }
        Protocol::Messages => {
            prompt.instructions = text_content(body.get("system")).unwrap_or_default();
            parse_anthropic_messages(body.get("messages"), &mut history)?;
            parse_tools(body.get("tools"), protocol, &mut prompt)?;
            model.max_output_tokens = body.get("max_tokens").and_then(Value::as_u64);
            if let Some(stop) = normalize_stop_sequences(body.get("stop_sequences")) {
                extra_params.insert("stop".into(), stop);
            }
            match body.pointer("/thinking/type").and_then(Value::as_str) {
                Some("disabled") => {
                    model.reasoning.enabled = false;
                    model.reasoning.enabled_override = Some(false);
                }
                Some("enabled" | "adaptive") => {
                    model.reasoning.enabled = true;
                    model.reasoning.enabled_override = Some(true);
                }
                _ => {}
            }
            if let Some(effort) = body
                .pointer("/output_config/effort")
                .and_then(Value::as_str)
                .filter(|effort| !effort.is_empty())
            {
                model.reasoning.effort = Some(effort.to_owned());
                if model.reasoning.enabled_override != Some(false) {
                    model.reasoning.enabled = true;
                }
            }
        }
    }
    if !extra_params.is_empty() {
        model.extra_params = Value::Object(extra_params);
    }
    if !has_non_empty_history(&history) {
        return Err(Error::Protocol(
            "at least one input message is required".into(),
        ));
    }
    Ok(ParsedRequest {
        public_model_id,
        request: ModelRequest {
            prompt,
            model,
            history,
        },
        stream,
        cache_key,
    })
}

fn normalize_stop_sequences(value: Option<&Value>) -> Option<Value> {
    match value? {
        Value::String(stop) if !stop.is_empty() => Some(json!([stop])),
        Value::Array(stops) => {
            let items: Vec<Value> = stops
                .iter()
                .filter_map(Value::as_str)
                .filter(|stop| !stop.is_empty())
                .map(|stop| Value::String(stop.to_owned()))
                .collect();
            (!items.is_empty()).then_some(Value::Array(items))
        }
        _ => None,
    }
}

fn parse_tool_arguments(value: Option<&Value>) -> Result<Value> {
    match value {
        None | Some(Value::Null) => Ok(json!({})),
        Some(Value::String(raw)) if raw.trim().is_empty() => Ok(json!({})),
        Some(Value::String(raw)) => Ok(serde_json::from_str(raw)?),
        Some(object) if object.is_object() => Ok(object.clone()),
        Some(_) => Err(Error::Protocol(
            "tool arguments must be a JSON string or object".into(),
        )),
    }
}

fn parse_tool_result_content(value: Option<&Value>) -> Result<(String, Vec<ContentPart>)> {
    match value {
        None | Some(Value::Null) => Ok((String::new(), Vec::new())),
        Some(Value::String(text)) => Ok((text.clone(), Vec::new())),
        Some(Value::Array(_)) => {
            let parts = parse_parts(value)?;
            let text = parts
                .iter()
                .filter_map(|part| match part {
                    ContentPart::Text { text } => Some(text.as_str()),
                    ContentPart::Image { .. } => None,
                })
                .collect::<Vec<_>>()
                .join("\n");
            let has_image = parts
                .iter()
                .any(|part| matches!(part, ContentPart::Image { .. }));
            let provider_parts = if has_image { parts } else { Vec::new() };
            Ok((text, provider_parts))
        }
        Some(_) => Ok((String::new(), Vec::new())),
    }
}

fn push_system_instruction(prompt: &mut PromptSpec, text: &str) {
    if text.is_empty() {
        return;
    }
    if !prompt.instructions.is_empty() {
        prompt.instructions.push('\n');
    }
    prompt.instructions.push_str(text);
}

fn required_string<'a>(value: &'a Value, field: &str) -> Result<&'a str> {
    value
        .get(field)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .ok_or_else(|| Error::Protocol(format!("{field} is required")))
}

fn text_message(index: usize, role: Role, text: &str) -> ProjectedMessage {
    ProjectedMessage {
        message_id: format!("external:{index}"),
        role,
        content: ProjectedContent::Parts(vec![ContentPart::Text { text: text.into() }]),
    }
}

fn has_non_empty_history(history: &[ProjectedMessage]) -> bool {
    history.iter().any(|message| match &message.content {
        ProjectedContent::Parts(parts) => parts.iter().any(|part| match part {
            ContentPart::Text { text } => !text.is_empty(),
            ContentPart::Image { .. } => true,
        }),
        ProjectedContent::Assistant {
            text,
            thinking,
            calls,
            ..
        } => !text.is_empty() || !thinking.is_empty() || !calls.is_empty(),
        ProjectedContent::ToolResult(_) => true,
    })
}

fn text_content(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(text) => Some(text.clone()),
        Value::Array(parts) => Some(
            parts
                .iter()
                .filter_map(|part| {
                    part.as_str().or_else(|| {
                        part.get("text")
                            .or_else(|| part.get("refusal"))
                            .and_then(Value::as_str)
                    })
                })
                .collect::<Vec<_>>()
                .join("\n"),
        ),
        _ => None,
    }
}

fn parse_parts(value: Option<&Value>) -> Result<Vec<ContentPart>> {
    let value = value.ok_or_else(|| Error::Protocol("message content is required".into()))?;
    if let Some(text) = value.as_str() {
        return Ok(vec![ContentPart::Text { text: text.into() }]);
    }
    let array = value
        .as_array()
        .ok_or_else(|| Error::Protocol("message content must be text or an array".into()))?;
    array
        .iter()
        .map(|part| {
            let kind = part.get("type").and_then(Value::as_str).unwrap_or("text");
            match kind {
                "text" | "input_text" | "output_text" => Ok(ContentPart::Text {
                    text: part
                        .get("text")
                        .and_then(Value::as_str)
                        .ok_or_else(|| Error::Protocol("text is required".into()))?
                        .into(),
                }),
                "refusal" => Ok(ContentPart::Text {
                    text: part
                        .get("refusal")
                        .or_else(|| part.get("text"))
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .into(),
                }),
                "image_url" | "input_image" | "image" => {
                    let url = part
                        .pointer("/image_url/url")
                        .or_else(|| part.get("image_url"))
                        .or_else(|| part.pointer("/source/data"))
                        .and_then(Value::as_str)
                        .ok_or_else(|| Error::Protocol("image data URL is required".into()))?;
                    let data_url = if url.starts_with("data:") {
                        url.to_owned()
                    } else if let Some(mime) =
                        part.pointer("/source/media_type").and_then(Value::as_str)
                    {
                        format!("data:{mime};base64,{url}")
                    } else {
                        return Err(Error::Protocol(
                            "only base64 image data URLs are supported".into(),
                        ));
                    };
                    let (prefix, encoded) = data_url
                        .split_once(',')
                        .ok_or_else(|| Error::Protocol("invalid image data URL".into()))?;
                    let mime_raw = prefix
                        .strip_prefix("data:")
                        .and_then(|prefix| prefix.strip_suffix(";base64"))
                        .ok_or_else(|| Error::Protocol("invalid image data URL".into()))?;
                    let mime_type = mime_raw.split(';').next().unwrap_or(mime_raw).trim();
                    let cleaned: String;
                    let payload = if encoded.bytes().any(|byte| byte.is_ascii_whitespace()) {
                        cleaned = encoded
                            .chars()
                            .filter(|ch| !ch.is_ascii_whitespace())
                            .collect();
                        cleaned.as_str()
                    } else {
                        encoded
                    };
                    let data = base64::engine::general_purpose::STANDARD
                        .decode(payload)
                        .map_err(|_| Error::Protocol("invalid base64 image".into()))?;
                    Ok(ContentPart::Image {
                        mime_type: mime_type.into(),
                        data,
                    })
                }
                _ => Err(Error::Protocol(format!("unsupported content type: {kind}"))),
            }
        })
        .collect()
}

fn parse_chat_messages(
    value: Option<&Value>,
    prompt: &mut PromptSpec,
    history: &mut Vec<ProjectedMessage>,
) -> Result<()> {
    let messages = value
        .and_then(Value::as_array)
        .ok_or_else(|| Error::Protocol("messages must be an array".into()))?;
    for (index, message) in messages.iter().enumerate() {
        let role = required_string(message, "role")?;
        match role {
            "system" | "developer" => {
                let text = text_content(message.get("content"))
                    .ok_or_else(|| Error::Protocol("system content must be text".into()))?;
                if history.is_empty() {
                    push_system_instruction(prompt, &text);
                } else {
                    history.push(text_message(index, Role::System, &text));
                }
            }
            "user" => history.push(ProjectedMessage {
                message_id: format!("external:{index}"),
                role: Role::User,
                content: ProjectedContent::Parts(parse_parts(message.get("content"))?),
            }),
            "assistant" => {
                let text = text_content(message.get("content")).unwrap_or_default();
                let thinking = message
                    .get("reasoning_content")
                    .or_else(|| message.get("reasoning"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let calls = message
                    .get("tool_calls")
                    .and_then(Value::as_array)
                    .map(|calls| {
                        calls
                            .iter()
                            .enumerate()
                            .map(|(index, call)| {
                                let function = call.get("function").ok_or_else(|| {
                                    Error::Protocol("tool function is required".into())
                                })?;
                                Ok(ToolCallContent {
                                    index,
                                    call_id: required_string(call, "id")?.into(),
                                    name: required_string(function, "name")?.into(),
                                    arguments: parse_tool_arguments(function.get("arguments"))?,
                                })
                            })
                            .collect::<Result<Vec<_>>>()
                    })
                    .transpose()?
                    .unwrap_or_default();
                history.push(ProjectedMessage {
                    message_id: format!("external:{index}"),
                    role: Role::Assistant,
                    content: ProjectedContent::Assistant {
                        text,
                        thinking,
                        replay_state: None,
                        calls,
                    },
                });
            }
            "tool" => {
                let (content, provider_parts) = parse_tool_result_content(message.get("content"))?;
                history.push(ProjectedMessage {
                    message_id: format!("external:{index}"),
                    role: Role::Tool,
                    content: ProjectedContent::ToolResult(ToolResultContent {
                        call_id: required_string(message, "tool_call_id")?.into(),
                        name: message
                            .get("name")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                            .or_else(|| {
                                tool_name(
                                    history,
                                    message
                                        .get("tool_call_id")
                                        .and_then(Value::as_str)
                                        .unwrap_or_default(),
                                )
                            })
                            .unwrap_or_else(|| "tool".into()),
                        content,
                        is_error: false,
                        image: None,
                        provider_parts,
                    }),
                });
            }
            _ => return Err(Error::Protocol(format!("unsupported role: {role}"))),
        }
    }
    Ok(())
}

fn parse_responses_input(
    value: &Value,
    prompt: &mut PromptSpec,
    history: &mut Vec<ProjectedMessage>,
) -> Result<()> {
    let items = value
        .as_array()
        .ok_or_else(|| Error::Protocol("input must be text or an array".into()))?;
    for (index, item) in items.iter().enumerate() {
        match item.get("type").and_then(Value::as_str) {
            Some("reasoning") => continue,
            Some("function_call_output") => {
                let call_id = required_string(item, "call_id")?;
                let (content, provider_parts) = parse_tool_result_content(item.get("output"))?;
                history.push(ProjectedMessage {
                    message_id: format!("external:{index}"),
                    role: Role::Tool,
                    content: ProjectedContent::ToolResult(ToolResultContent {
                        call_id: call_id.into(),
                        name: tool_name(history, call_id).unwrap_or_else(|| "tool".into()),
                        content,
                        is_error: false,
                        image: None,
                        provider_parts,
                    }),
                });
            }
            Some("function_call") => {
                let mut call = ToolCallContent {
                    index: 0,
                    call_id: required_string(item, "call_id")?.into(),
                    name: required_string(item, "name")?.into(),
                    arguments: parse_tool_arguments(item.get("arguments"))?,
                };
                if let Some(ProjectedMessage {
                    role: Role::Assistant,
                    content: ProjectedContent::Assistant { calls, .. },
                    ..
                }) = history.last_mut()
                {
                    call.index = calls.len();
                    calls.push(call);
                } else {
                    history.push(ProjectedMessage {
                        message_id: format!("external:{index}"),
                        role: Role::Assistant,
                        content: ProjectedContent::Assistant {
                            text: String::new(),
                            thinking: String::new(),
                            replay_state: None,
                            calls: vec![call],
                        },
                    });
                }
            }
            Some(kind) if kind != "message" && item.get("content").is_none() => continue,
            _ => {
                let role = item.get("role").and_then(Value::as_str).unwrap_or("user");
                match role {
                    "system" | "developer" => {
                        let text = text_content(item.get("content"))
                            .ok_or_else(|| Error::Protocol("system content must be text".into()))?;
                        if history.is_empty() {
                            push_system_instruction(prompt, &text);
                        } else {
                            history.push(text_message(index, Role::System, &text));
                        }
                    }
                    "user" => history.push(ProjectedMessage {
                        message_id: format!("external:{index}"),
                        role: Role::User,
                        content: ProjectedContent::Parts(parse_parts(item.get("content"))?),
                    }),
                    "assistant" => {
                        let parts = parse_parts(item.get("content"))?;
                        let text = join_text_parts(&parts);
                        history.push(ProjectedMessage {
                            message_id: format!("external:{index}"),
                            role: Role::Assistant,
                            content: ProjectedContent::Assistant {
                                text,
                                thinking: String::new(),
                                replay_state: None,
                                calls: Vec::new(),
                            },
                        });
                    }
                    _ => return Err(Error::Protocol(format!("unsupported role: {role}"))),
                }
            }
        }
    }
    Ok(())
}

fn parse_anthropic_messages(
    value: Option<&Value>,
    history: &mut Vec<ProjectedMessage>,
) -> Result<()> {
    let messages = value
        .and_then(Value::as_array)
        .ok_or_else(|| Error::Protocol("messages must be an array".into()))?;
    for (index, message) in messages.iter().enumerate() {
        let role = required_string(message, "role")?;
        if !matches!(role, "user" | "assistant") {
            return Err(Error::Protocol(format!("unsupported role: {role}")));
        }
        let content = message
            .get("content")
            .ok_or_else(|| Error::Protocol("content is required".into()))?;
        if let Some(blocks) = content.as_array() {
            let mut text_parts = Vec::new();
            let mut thinking = String::new();
            let mut calls = Vec::new();
            for (block_index, block) in blocks.iter().enumerate() {
                match block.get("type").and_then(Value::as_str) {
                    Some("thinking") => {
                        if let Some(delta) = block.get("thinking").and_then(Value::as_str) {
                            thinking.push_str(delta);
                        }
                    }
                    Some("redacted_thinking") => {}
                    Some("tool_use") => calls.push(ToolCallContent {
                        index: calls.len(),
                        call_id: required_string(block, "id")?.into(),
                        name: required_string(block, "name")?.into(),
                        arguments: block
                            .get("input")
                            .cloned()
                            .unwrap_or(Value::Object(Default::default())),
                    }),
                    Some("tool_result") => {
                        if role != "user" {
                            return Err(Error::Protocol(
                                "tool_result must be in a user message".into(),
                            ));
                        }
                        if !text_parts.is_empty() {
                            history.push(ProjectedMessage {
                                message_id: format!("external:{index}:{block_index}:text"),
                                role: Role::User,
                                content: ProjectedContent::Parts(std::mem::take(&mut text_parts)),
                            });
                        }
                        let call_id = required_string(block, "tool_use_id")?;
                        let (result_text, provider_parts) =
                            parse_tool_result_content(block.get("content"))?;
                        history.push(ProjectedMessage {
                            message_id: format!("external:{index}:{block_index}:tool"),
                            role: Role::Tool,
                            content: ProjectedContent::ToolResult(ToolResultContent {
                                call_id: call_id.into(),
                                name: tool_name(history, call_id).unwrap_or_else(|| "tool".into()),
                                content: result_text,
                                is_error: block
                                    .get("is_error")
                                    .and_then(Value::as_bool)
                                    .unwrap_or(false),
                                image: None,
                                provider_parts,
                            }),
                        });
                    }
                    _ => text_parts.extend(parse_parts(Some(&Value::Array(vec![block.clone()])))?),
                }
            }
            if role == "assistant" {
                let text = join_text_parts(&text_parts);
                if !text.is_empty() || !thinking.is_empty() || !calls.is_empty() {
                    history.push(ProjectedMessage {
                        message_id: format!("external:{index}"),
                        role: Role::Assistant,
                        content: ProjectedContent::Assistant {
                            text,
                            thinking,
                            replay_state: None,
                            calls,
                        },
                    });
                }
            } else if !text_parts.is_empty() {
                history.push(ProjectedMessage {
                    message_id: format!("external:{index}"),
                    role: Role::User,
                    content: ProjectedContent::Parts(text_parts),
                });
            }
        } else {
            let role = if role == "user" {
                Role::User
            } else {
                Role::Assistant
            };
            history.push(ProjectedMessage {
                message_id: format!("external:{index}"),
                role,
                content: ProjectedContent::Parts(parse_parts(Some(content))?),
            });
        }
    }
    Ok(())
}

fn join_text_parts(parts: &[ContentPart]) -> String {
    parts
        .iter()
        .filter_map(|part| match part {
            ContentPart::Text { text } => Some(text.as_str()),
            ContentPart::Image { .. } => None,
        })
        .collect::<Vec<_>>()
        .join("")
}

fn parse_tools(value: Option<&Value>, protocol: Protocol, prompt: &mut PromptSpec) -> Result<()> {
    let Some(value) = value else {
        return Ok(());
    };
    let tools = value
        .as_array()
        .ok_or_else(|| Error::Protocol("tools must be an array".into()))?;
    for tool in tools {
        let tool_type = tool.get("type").and_then(Value::as_str);
        if matches!(protocol, Protocol::Responses)
            && tool_type.is_some_and(|kind| kind != "function")
            && tool.get("name").is_none()
        {
            continue;
        }
        if matches!(protocol, Protocol::Chat)
            && tool_type.is_some_and(|kind| kind != "function")
            && tool.get("function").is_none()
        {
            continue;
        }
        let function = if matches!(protocol, Protocol::Chat) {
            tool.get("function").unwrap_or(tool)
        } else {
            tool
        };
        prompt.tools.push(ToolDefinition {
            name: required_string(function, "name")?.into(),
            description: function
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .into(),
            parameters: function
                .get("parameters")
                .or_else(|| function.get("input_schema"))
                .cloned()
                .unwrap_or(serde_json::json!({"type":"object","properties":{}})),
        });
    }
    Ok(())
}

fn tool_name(history: &[ProjectedMessage], call_id: &str) -> Option<String> {
    history
        .iter()
        .rev()
        .find_map(|message| match &message.content {
            ProjectedContent::Assistant { calls, .. } => calls
                .iter()
                .find(|call| call.call_id == call_id)
                .map(|call| call.name.clone()),
            _ => None,
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_anthropic_thinking_empty_text_tool_image_and_rejects_bad_role() {
        let parsed = parse(
            Protocol::Messages,
            &json!({
                "model": "work/claude",
                "max_tokens": 1024,
                "temperature": 0.2,
                "top_p": 0.9,
                "stop_sequences": ["DONE"],
                "thinking": {"type": "enabled", "budget_tokens": 2000},
                "output_config": {"effort": "high"},
                "prompt_cache_key": "sess-1",
                "messages": [
                    {"role": "user", "content": [{"type": "text", "text": ""}]},
                    {
                        "role": "assistant",
                        "content": [
                            {"type": "thinking", "thinking": "step 1", "signature": "sig"},
                            {"type": "redacted_thinking", "data": "opaque"},
                            {"type": "text", "text": "calling"},
                            {"type": "tool_use", "id": "call_1", "name": "read", "input": {"path": "a"}}
                        ]
                    },
                    {
                        "role": "user",
                        "content": [{
                            "type": "tool_result",
                            "tool_use_id": "call_1",
                            "content": [
                                {"type": "text", "text": "ok"},
                                {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AQID"}}
                            ]
                        }]
                    }
                ]
            }),
        )
        .unwrap();

        assert_eq!(parsed.cache_key.as_deref(), Some("sess-1"));
        assert_eq!(parsed.request.model.extra_params["temperature"], 0.2);
        assert_eq!(parsed.request.model.extra_params["top_p"], 0.9);
        assert_eq!(parsed.request.model.extra_params["stop"], json!(["DONE"]));
        assert!(parsed.request.model.reasoning.enabled);
        assert_eq!(parsed.request.model.reasoning.enabled_override, Some(true));
        assert_eq!(
            parsed.request.model.reasoning.effort.as_deref(),
            Some("high")
        );

        assert_eq!(parsed.request.history.len(), 3);
        match &parsed.request.history[1].content {
            ProjectedContent::Assistant {
                text,
                thinking,
                calls,
                ..
            } => {
                assert_eq!(text, "calling");
                assert_eq!(thinking, "step 1");
                assert_eq!(calls.len(), 1);
            }
            other => panic!("expected assistant, got {other:?}"),
        }
        match &parsed.request.history[2].content {
            ProjectedContent::ToolResult(result) => {
                assert_eq!(result.content, "ok");
                assert_eq!(result.provider_parts.len(), 2);
            }
            other => panic!("expected tool result, got {other:?}"),
        }

        let err = parse(
            Protocol::Messages,
            &json!({
                "model": "work/claude",
                "messages": [{"role": "system", "content": [{"type": "text", "text": "bad"}]}]
            }),
        )
        .err()
        .expect("invalid role must error");
        assert!(err.to_string().contains("unsupported role"));
    }

    #[test]
    fn merges_responses_parallel_calls_skips_reasoning_and_builtin_tools() {
        let parsed = parse(
            Protocol::Responses,
            &json!({
                "model": "work/gpt",
                "reasoning": {"effort": "medium"},
                "service_tier": "priority",
                "tools": [
                    {"type": "web_search_preview"},
                    {"type": "function", "name": "lookup", "parameters": {"type": "object"}}
                ],
                "input": [
                    {"role": "developer", "content": [{"type": "input_text", "text": "Be concise"}]},
                    {"role": "user", "content": [{"type": "input_text", "text": "hi"}]},
                    {"type": "reasoning", "id": "rs_1", "summary": []},
                    {"role": "assistant", "content": [{"type": "output_text", "text": "Checking"}]},
                    {"type": "function_call", "call_id": "c1", "name": "lookup", "arguments": ""},
                    {"type": "function_call", "call_id": "c2", "name": "lookup", "arguments": "{\"q\":2}"},
                    {"type": "function_call_output", "call_id": "c1", "output": "res1"},
                    {"type": "function_call_output", "call_id": "c2", "output": "res2"}
                ]
            }),
        )
        .unwrap();

        assert_eq!(parsed.request.prompt.instructions, "Be concise");
        assert_eq!(parsed.request.prompt.tools.len(), 1);
        assert_eq!(parsed.request.model.latency, ModelLatency::Fast);
        assert_eq!(
            parsed.request.model.reasoning.effort.as_deref(),
            Some("medium")
        );
        // user + merged assistant (text + 2 calls) + 2 tool outputs
        assert_eq!(parsed.request.history.len(), 4);
        match &parsed.request.history[1].content {
            ProjectedContent::Assistant { text, calls, .. } => {
                assert_eq!(text, "Checking");
                assert_eq!(calls.len(), 2);
                assert_eq!(calls[0].index, 0);
                assert_eq!(calls[0].arguments, json!({}));
                assert_eq!(calls[1].index, 1);
                assert_eq!(calls[1].arguments, json!({"q": 2}));
            }
            other => panic!("expected merged assistant, got {other:?}"),
        }
    }

    #[test]
    fn parses_chat_mid_history_system_empty_arguments_and_control_params() {
        let parsed = parse(
            Protocol::Chat,
            &json!({
                "model": "work/chat",
                "temperature": 0.4,
                "stop": "STOP",
                "reasoning_effort": "low",
                "service_tier": "fast",
                "prompt_cache_key": "chat-key",
                "messages": [
                    {"role": "system", "content": "sys1"},
                    {"role": "user", "content": "hi"},
                    {"role": "system", "content": "reminder"},
                    {
                        "role": "assistant",
                        "content": "",
                        "reasoning_content": "thought",
                        "tool_calls": [
                            {"id": "c1", "type": "function", "function": {"name": "ping", "arguments": ""}}
                        ]
                    },
                    {"role": "tool", "tool_call_id": "c1", "content": "pong"}
                ]
            }),
        )
        .unwrap();

        assert_eq!(parsed.request.prompt.instructions, "sys1");
        assert_eq!(parsed.cache_key.as_deref(), Some("chat-key"));
        assert_eq!(parsed.request.model.extra_params["stop"], json!(["STOP"]));
        assert_eq!(parsed.request.model.extra_params["temperature"], 0.4);
        assert_eq!(parsed.request.model.latency, ModelLatency::Fast);
        assert_eq!(parsed.request.history[1].role, Role::System);
        match &parsed.request.history[2].content {
            ProjectedContent::Assistant {
                thinking, calls, ..
            } => {
                assert_eq!(thinking, "thought");
                assert_eq!(calls[0].arguments, json!({}));
            }
            other => panic!("expected assistant, got {other:?}"),
        }
    }

    #[test]
    fn handles_refusal_responses_replay_items_mime_params_and_rejects_empty_history() {
        let parsed = parse(
            Protocol::Responses,
            &json!({
                "model": "work/gpt",
                "input": [
                    {"type": "web_search_call", "id": "ws_1", "status": "completed"},
                    {"type": "item_reference", "id": "item_1"},
                    {"role": "assistant", "content": [{"type": "refusal", "refusal": "cannot comply"}]},
                    {"role": "user", "content": [
                        {"type": "input_text", "text": "retry"},
                        {"type": "input_image", "image_url": "data:image/png;charset=utf-8;base64,AQI\nD"}
                    ]}
                ]
            }),
        )
        .unwrap();
        assert_eq!(parsed.request.history.len(), 2);
        match &parsed.request.history[0].content {
            ProjectedContent::Assistant { text, .. } => assert_eq!(text, "cannot comply"),
            other => panic!("expected assistant, got {other:?}"),
        }
        match &parsed.request.history[1].content {
            ProjectedContent::Parts(parts) => match &parts[1] {
                ContentPart::Image { mime_type, data } => {
                    assert_eq!(mime_type, "image/png");
                    assert_eq!(data, &[1, 2, 3]);
                }
                other => panic!("expected image, got {other:?}"),
            },
            other => panic!("expected user parts, got {other:?}"),
        }

        let empty_err = parse(
            Protocol::Chat,
            &json!({
                "model": "work/chat",
                "messages": [{"role": "user", "content": ""}]
            }),
        )
        .err()
        .expect("all-empty history must fail");
        assert!(empty_err
            .to_string()
            .contains("at least one input message is required"));
    }
}
