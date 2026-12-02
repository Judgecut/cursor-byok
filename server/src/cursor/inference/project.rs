//! Projects client-owned model calls into the provider-independent request.
use base64::{engine::general_purpose::STANDARD, Engine};
use prost_types::{value::Kind, Struct, Value as ProtoValue};
use serde_json::{Map, Value};

use crate::{
    cursor::{
        protocol::proto::inference as pb,
        replay::{decode_replay_state, REPLAY_ENVELOPE_PREFIX},
    },
    model::{
        ContentPart, ModelRequest, ModelSpec, ProjectedContent, ProjectedMessage, PromptSpec,
        ProviderReplayState, Role, ToolCallContent, ToolDefinition, ToolResultContent,
    },
    Error, Result,
};

pub(crate) fn project(
    input: &pb::InferenceStreamRequest,
    run_model: &pb::InferenceRequestedModel,
) -> Result<ModelRequest> {
    let mut model = ModelSpec::new(&run_model.model_id);
    if let Some(config) = &input.model_config {
        model.max_output_tokens = config
            .max_tokens
            .map(|value| {
                u64::try_from(value)
                    .ok()
                    .filter(|tokens| *tokens > 0)
                    .ok_or_else(|| Error::Protocol("max_tokens must be positive".into()))
            })
            .transpose()?;
        let mut extra = Map::new();
        if let Some(value) = config.temperature {
            extra.insert("temperature".into(), Value::from(value));
        }
        if let Some(value) = config.top_p {
            extra.insert("top_p".into(), Value::from(value));
        }
        if !config.stop_sequences.is_empty() {
            extra.insert("stop".into(), Value::from(config.stop_sequences.clone()));
        }
        model.extra_params = Value::Object(extra);
    }
    // Cursor strips requested_model from InvokeModel after sending it in RunRequest.
    // Apply this run's selection first, then any invocation-specific parameters.
    for requested in std::iter::once(run_model).chain(input.requested_model.as_ref()) {
        model.reasoning.enabled |= requested.max_mode;
        crate::cursor::model_selection::apply(
            &mut model,
            requested
                .parameters
                .iter()
                .map(|parameter| (parameter.id.as_str(), parameter.value.as_str())),
        )?;
    }

    let tools = input
        .tools
        .iter()
        .map(|tool| {
            let parameters = tool
                .parameters
                .as_ref()
                .map(struct_value)
                .unwrap_or_else(|| serde_json::json!({}));
            ToolDefinition {
                name: tool.name.clone(),
                description: tool.description.clone(),
                parameters: parameters.get("jsonSchema").cloned().unwrap_or(parameters),
            }
        })
        .collect();

    let mut instructions = Vec::new();
    let mut history = Vec::new();
    let mut system_prefix = true;
    for (index, message) in input.messages.iter().enumerate() {
        let role = match message.role {
            1 => Role::User,
            2 => Role::Assistant,
            3 => Role::Tool,
            4 => Role::System,
            value => {
                return Err(Error::Protocol(format!(
                    "RunInference message {index} has unsupported role {value}"
                )))
            }
        };
        let parts = parts(message.content.as_ref())?;
        if role == Role::System && system_prefix {
            instructions.push(text_parts(&parts));
            continue;
        }
        system_prefix = false;

        if let Some(pb::inference_core_message::Content::ToolContent(content)) =
            message.content.as_ref()
        {
            for (part_index, part) in content.parts.iter().enumerate() {
                let provider_parts = parts_from_wire(&part.experimental_content)?;
                let content = part.result.as_ref().map(proto_value).unwrap_or(Value::Null);
                history.push(ProjectedMessage {
                    message_id: format!("cursor:{index}:tool:{part_index}"),
                    role: Role::Tool,
                    content: ProjectedContent::ToolResult(ToolResultContent {
                        call_id: part.tool_call_id.clone(),
                        name: part.tool_name.clone(),
                        content: match &content {
                            Value::String(text) => text.clone(),
                            value => value.to_string(),
                        },
                        is_error: part.is_error,
                        image: None,
                        provider_parts,
                    }),
                });
            }
            continue;
        }

        let content = if role == Role::Assistant {
            let calls = message
                .tool_calls
                .iter()
                .enumerate()
                .map(|(index, call)| {
                    let arguments = match &call.raw_tool_call_args {
                        Some(raw) => serde_json::from_str(raw)?,
                        None => call
                            .args
                            .as_ref()
                            .map(struct_value)
                            .unwrap_or_else(|| serde_json::json!({})),
                    };
                    Ok(ToolCallContent {
                        index,
                        call_id: call.tool_call_id.clone(),
                        name: call.tool_name.clone(),
                        arguments,
                    })
                })
                .collect::<Result<Vec<_>>>()?;
            let thinking = message
                .reasoning_parts
                .iter()
                .map(|part| part.text.as_str())
                .collect::<String>();
            let mut replay_state = None;
            let mut blocks = Vec::new();
            for part in &message.reasoning_parts {
                if let Some(signature) = &part.signature {
                    if signature.starts_with(REPLAY_ENVELOPE_PREFIX) {
                        let replay = decode_replay_state(signature)?;
                        if replay_state.replace(replay).is_some() {
                            return Err(Error::Protocol(
                                "duplicate Cursor provider replay state".into(),
                            ));
                        }
                        continue;
                    }
                    blocks.push(serde_json::json!({"type": "thinking", "thinking": part.text, "signature": signature}));
                } else if let Some(data) = &part.redacted_data {
                    blocks.push(serde_json::json!({"type": "redacted_thinking", "data": data}));
                }
            }
            let replay_state = replay_state.or_else(|| {
                (!blocks.is_empty()).then(|| ProviderReplayState {
                    provider_kind: "anthropic".into(),
                    value: serde_json::json!({"blocks": blocks}),
                })
            });
            ProjectedContent::Assistant {
                text: text_parts(&parts),
                thinking,
                replay_state,
                calls,
            }
        } else {
            ProjectedContent::Parts(parts)
        };
        history.push(ProjectedMessage {
            message_id: format!("cursor:{index}"),
            role,
            content,
        });
    }
    Ok(ModelRequest {
        prompt: PromptSpec {
            instructions: instructions.join("\n\n"),
            tools,
        },
        model,
        history,
    })
}

fn parts(content: Option<&pb::inference_core_message::Content>) -> Result<Vec<ContentPart>> {
    match content {
        Some(pb::inference_core_message::Content::Text(text)) => {
            Ok(vec![ContentPart::Text { text: text.clone() }])
        }
        Some(pb::inference_core_message::Content::Parts(parts)) => parts_from_wire(&parts.parts),
        Some(pb::inference_core_message::Content::ToolContent(_)) | None => Ok(Vec::new()),
    }
}

fn parts_from_wire(parts: &[pb::InferenceContentPart]) -> Result<Vec<ContentPart>> {
    parts
        .iter()
        .map(|part| match part.part.as_ref() {
            Some(pb::inference_content_part::Part::Text(text)) => Ok(ContentPart::Text {
                text: text.text.clone(),
            }),
            Some(pb::inference_content_part::Part::Image(image)) => {
                let (mime_type, data) = image_data(&image.data, image.mime_type.as_deref())?;
                Ok(ContentPart::Image { mime_type, data })
            }
            Some(pb::inference_content_part::Part::File(file)) => Err(Error::Protocol(format!(
                "RunInference file content is not supported: {}",
                file.filename.as_deref().unwrap_or(&file.media_type)
            ))),
            None => Err(Error::Protocol("RunInference content part is empty".into())),
        })
        .collect()
}

fn image_data(value: &str, fallback_mime: Option<&str>) -> Result<(String, Vec<u8>)> {
    let (mime_type, encoded) = if let Some((metadata, data)) = value
        .strip_prefix("data:")
        .and_then(|value| value.split_once(","))
    {
        (metadata.trim_end_matches(";base64"), data)
    } else {
        (fallback_mime.unwrap_or("image/png"), value)
    };
    let data = STANDARD
        .decode(encoded)
        .map_err(|error| Error::Protocol(format!("invalid RunInference image: {error}")))?;
    Ok((mime_type.into(), data))
}

fn text_parts(parts: &[ContentPart]) -> String {
    parts
        .iter()
        .filter_map(|part| match part {
            ContentPart::Text { text } => Some(text.as_str()),
            ContentPart::Image { .. } => None,
        })
        .collect()
}

fn struct_value(value: &Struct) -> Value {
    Value::Object(
        value
            .fields
            .iter()
            .map(|(key, value)| (key.clone(), proto_value(value)))
            .collect(),
    )
}

fn proto_value(value: &ProtoValue) -> Value {
    match value.kind.as_ref() {
        Some(Kind::NullValue(_)) | None => Value::Null,
        Some(Kind::NumberValue(value)) => Value::from(*value),
        Some(Kind::StringValue(value)) => Value::from(value.clone()),
        Some(Kind::BoolValue(value)) => Value::from(*value),
        Some(Kind::StructValue(value)) => struct_value(value),
        Some(Kind::ListValue(value)) => {
            Value::Array(value.values.iter().map(proto_value).collect())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restores_gemini_replay_through_cursor_reasoning_signature() {
        let state = ProviderReplayState {
            provider_kind: "gemini".into(),
            value: serde_json::json!({"parts":[{"functionCall":{"id":"native","name":"Read","args":{}},"thoughtSignature":"original"}],"tool_call_ids":["cursor"]}),
        };
        let signature = format!(
            "cursor-byok:v1:{}",
            STANDARD.encode(serde_json::to_vec(&state).unwrap())
        );
        let input = pb::InferenceStreamRequest {
            messages: vec![pb::InferenceCoreMessage {
                role: 2,
                reasoning_parts: vec![pb::InferenceReasoningPart {
                    signature: Some(signature),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        let request = project(&input, &pb::InferenceRequestedModel::default()).unwrap();
        assert!(
            matches!(&request.history[0].content, ProjectedContent::Assistant { replay_state: Some(replay), .. } if replay == &state)
        );
    }

    #[test]
    fn invocation_can_disable_inherited_thinking_and_fast() {
        let run = pb::InferenceRequestedModel {
            model_id: "model".into(),
            parameters: vec![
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
        };
        let inherited = project(&pb::InferenceStreamRequest::default(), &run).unwrap();
        assert_eq!(inherited.model.latency, crate::model::ModelLatency::Fast);
        let input = pb::InferenceStreamRequest {
            requested_model: Some(pb::InferenceRequestedModel {
                parameters: vec![
                    pb::InferenceModelParameterValue {
                        id: "thinking".into(),
                        value: "false".into(),
                    },
                    pb::InferenceModelParameterValue {
                        id: "fast".into(),
                        value: "false".into(),
                    },
                ],
                ..Default::default()
            }),
            ..Default::default()
        };
        let overridden = project(&input, &run).unwrap();
        assert!(!overridden.model.reasoning.enabled);
        assert!(overridden.model.reasoning.effort.is_none());
        assert_eq!(
            overridden.model.latency,
            crate::model::ModelLatency::Standard
        );
        assert_eq!(
            project(&pb::InferenceStreamRequest::default(), &run)
                .unwrap()
                .model,
            inherited.model
        );
    }

    #[test]
    fn invalid_model_parameters_are_rejected() {
        for (id, value) in [
            ("fast", "yes"),
            ("thinking", "0"),
            ("reasoning", ""),
            ("context", "0"),
        ] {
            let run = pb::InferenceRequestedModel {
                model_id: "model".into(),
                parameters: vec![pb::InferenceModelParameterValue {
                    id: id.into(),
                    value: value.into(),
                }],
                ..Default::default()
            };
            assert!(
                project(&pb::InferenceStreamRequest::default(), &run).is_err(),
                "{id}={value}"
            );
        }
    }

    #[test]
    fn unchanged_client_history_remains_an_exact_provider_prefix() {
        let mut input = pb::InferenceStreamRequest {
            messages: vec![text(4, "You are an assistant"), text(1, "First question")],
            ..Default::default()
        };
        let model = pb::InferenceRequestedModel {
            model_id: "test-model".into(),
            parameters: vec![
                pb::InferenceModelParameterValue {
                    id: "reasoning".into(),
                    value: "high".into(),
                },
                pb::InferenceModelParameterValue {
                    id: "context".into(),
                    value: "1m".into(),
                },
            ],
            ..Default::default()
        };
        let first = project(&input, &model).unwrap();
        input.messages.push(text(2, "First answer"));
        input.messages.push(text(1, "Second question"));
        let second = project(&input, &model).unwrap();

        assert_eq!(first.prompt.instructions, second.prompt.instructions);
        assert_eq!(first.history, second.history[..first.history.len()]);
        assert_eq!(first.model.reasoning.effort.as_deref(), Some("high"));
        assert_eq!(first.model.context_window_tokens, Some(1_000_000));
        assert_eq!(first.model, second.model);
    }

    #[test]
    fn invalid_context_parameters_are_rejected() {
        let run_model = pb::InferenceRequestedModel::default();
        for value in ["", "0", "-1", "invalid", "18446744073709551615m"] {
            let input = pb::InferenceStreamRequest {
                requested_model: Some(pb::InferenceRequestedModel {
                    parameters: vec![pb::InferenceModelParameterValue {
                        id: "context".into(),
                        value: value.into(),
                    }],
                    ..Default::default()
                }),
                ..Default::default()
            };
            assert!(
                project(&input, &run_model).is_err(),
                "accepted context: {value}"
            );
        }
    }

    #[test]
    fn tool_parameters_use_the_nested_json_schema() {
        let schema = Struct {
            fields: [(
                "type".into(),
                ProtoValue {
                    kind: Some(Kind::StringValue("object".into())),
                },
            )]
            .into_iter()
            .collect(),
        };
        let input = pb::InferenceStreamRequest {
            tools: vec![pb::InferenceAgentTool {
                name: "Shell".into(),
                parameters: Some(Struct {
                    fields: [(
                        "jsonSchema".into(),
                        ProtoValue {
                            kind: Some(Kind::StructValue(schema)),
                        },
                    )]
                    .into_iter()
                    .collect(),
                }),
                ..Default::default()
            }],
            ..Default::default()
        };

        let request = project(
            &input,
            &pb::InferenceRequestedModel {
                model_id: "test-model".into(),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            request.prompt.tools[0].parameters,
            serde_json::json!({"type":"object"})
        );
    }

    fn text(role: i32, content: &str) -> pb::InferenceCoreMessage {
        pb::InferenceCoreMessage {
            role,
            content: Some(pb::inference_core_message::Content::Text(content.into())),
            ..Default::default()
        }
    }
}
