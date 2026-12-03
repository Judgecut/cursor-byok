use std::{collections::BTreeMap, convert::Infallible};

use axum::{
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse, Response,
    },
    Json,
};
use futures_util::StreamExt;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use crate::{
    model::Usage,
    provider::{FinishReason, ModelEvent, ProviderStream},
    Error, Result,
};

use super::protocol::Protocol;

#[derive(Default)]
struct ToolOutput {
    id: String,
    name: String,
    arguments: String,
}

#[derive(Default)]
struct Output {
    text: String,
    thinking: String,
    thinking_signature: Option<String>,
    tools: BTreeMap<usize, ToolOutput>,
    usage: Option<Usage>,
    finish: Option<FinishReason>,
}

impl Output {
    fn update(&mut self, event: &ModelEvent) {
        match event {
            ModelEvent::TextDelta(delta) => self.text.push_str(delta),
            ModelEvent::ThinkingDelta(delta) => self.thinking.push_str(delta),
            ModelEvent::ThinkingSignature(signature) => {
                self.thinking_signature = Some(signature.clone());
            }
            ModelEvent::ToolCallStart {
                index,
                call_id,
                name,
            } => {
                self.tools.insert(
                    *index,
                    ToolOutput {
                        id: call_id.clone(),
                        name: name.clone(),
                        arguments: String::new(),
                    },
                );
            }
            ModelEvent::ToolCallArgumentsDelta { index, delta } => {
                if let Some(tool) = self.tools.get_mut(index) {
                    tool.arguments.push_str(delta);
                }
            }
            ModelEvent::Usage(usage) => self.usage = Some(*usage),
            ModelEvent::Done(reason) => self.finish = Some(*reason),
            _ => {}
        }
    }

    fn json(&self, protocol: Protocol, id: &str, model: &str) -> Value {
        let usage = self.usage_json(protocol);
        let finish = match self.finish.unwrap_or(FinishReason::Stop) {
            FinishReason::Stop => "stop",
            FinishReason::Length => "length",
            FinishReason::ToolUse => "tool_calls",
        };
        match protocol {
            Protocol::Chat => {
                let mut message = json!({"role":"assistant","content":self.text});
                if !self.thinking.is_empty() {
                    message["reasoning_content"] = json!(self.thinking);
                }
                if !self.tools.is_empty() {
                    message["tool_calls"] = json!(self
                        .tools
                        .values()
                        .map(|tool| {
                            json!({"id":tool.id,"type":"function",
                                "function":{"name":tool.name,"arguments":tool.arguments}})
                        })
                        .collect::<Vec<_>>());
                }
                json!({"id":id,"object":"chat.completion","created":0,"model":model,
                    "choices":[{"index":0,"message":message,"finish_reason":finish}],
                    "usage":usage})
            }
            Protocol::Responses => {
                let mut items = Vec::new();
                if !self.thinking.is_empty() {
                    let status = if self.finish == Some(FinishReason::Length) {
                        "incomplete"
                    } else {
                        "completed"
                    };
                    items.push(
                        json!({"id":format!("rs_{id}"),"type":"reasoning","status":status,
                        "summary":[{"type":"summary_text","text":self.thinking}]}),
                    );
                }
                if !self.text.is_empty() {
                    let status = if self.finish == Some(FinishReason::Length) {
                        "incomplete"
                    } else {
                        "completed"
                    };
                    items.push(json!({"id":format!("msg_{id}"),"type":"message","status":status,
                    "role":"assistant","content":[{"type":"output_text","text":self.text,"annotations":[]}]}));
                }
                items.extend(self.tools.values().map(|tool| json!({"type":"function_call","id":format!("fc_{}",tool.id),
                    "call_id":tool.id,"name":tool.name,"arguments":tool.arguments,"status":"completed"})));
                self.responses_envelope(id, model, items, usage)
            }
            Protocol::Messages => {
                let mut content = Vec::new();
                if !self.thinking.is_empty() {
                    let mut block = json!({"type":"thinking","thinking":self.thinking});
                    if let Some(signature) = &self.thinking_signature {
                        block["signature"] = json!(signature);
                    }
                    content.push(block);
                }
                if !self.text.is_empty() {
                    content.push(json!({"type":"text","text":self.text}));
                }
                content.extend(self.tools.values().map(|tool| {
                    json!({"type":"tool_use","id":tool.id,"name":tool.name,
                    "input":serde_json::from_str::<Value>(&tool.arguments).unwrap_or(json!({}))})
                }));
                json!({"id":id,"type":"message","role":"assistant","model":model,"content":content,
                    "stop_reason":match self.finish { Some(FinishReason::Length) => "max_tokens", _ if self.tools.is_empty() => "end_turn", _ => "tool_use" },
                    "stop_sequence":null,"usage":usage})
            }
        }
    }

    fn responses_envelope(&self, id: &str, model: &str, items: Vec<Value>, usage: Value) -> Value {
        let incomplete = self.finish == Some(FinishReason::Length);
        let status = if incomplete {
            "incomplete"
        } else {
            "completed"
        };
        let mut response = json!({"id":id,"object":"response","created_at":0,"status":status,"model":model,
            "output":items,"output_text":self.text,
            "usage":usage});
        if incomplete {
            response["incomplete_details"] = json!({"reason":"max_output_tokens"});
        }
        response
    }

    fn usage_json(&self, protocol: Protocol) -> Value {
        let usage = self.usage.unwrap_or_default();
        let input = usage
            .context_input_tokens
            .or(usage.input_tokens)
            .unwrap_or(0);
        let output = usage.output_tokens.unwrap_or(0);
        match protocol {
            Protocol::Chat => {
                let mut value = json!({"prompt_tokens":input,"completion_tokens":output,
                    "total_tokens":usage.total_tokens.unwrap_or(input.saturating_add(output))});
                if let Some(cached) = usage.cache_read_tokens {
                    value["prompt_tokens_details"] = json!({"cached_tokens":cached});
                }
                if let Some(reasoning) = usage.reasoning_tokens {
                    value["completion_tokens_details"] = json!({"reasoning_tokens":reasoning});
                }
                value
            }
            Protocol::Responses => {
                let mut value = json!({"input_tokens":input,"output_tokens":output,
                    "total_tokens":usage.total_tokens.unwrap_or(input.saturating_add(output))});
                if let Some(cached) = usage.cache_read_tokens {
                    value["input_tokens_details"] = json!({"cached_tokens":cached});
                }
                if let Some(reasoning) = usage.reasoning_tokens {
                    value["output_tokens_details"] = json!({"reasoning_tokens":reasoning});
                }
                value
            }
            Protocol::Messages => {
                let uncached =
                    usage
                        .context_input_tokens
                        .map_or(usage.input_tokens.unwrap_or(0), |total| {
                            total
                                .saturating_sub(usage.cache_read_tokens.unwrap_or(0))
                                .saturating_sub(usage.cache_write_tokens.unwrap_or(0))
                        });
                let mut value = json!({"input_tokens":uncached,"output_tokens":output});
                if let Some(cached) = usage.cache_read_tokens {
                    value["cache_read_input_tokens"] = json!(cached);
                }
                if let Some(written) = usage.cache_write_tokens {
                    value["cache_creation_input_tokens"] = json!(written);
                }
                value
            }
        }
    }
}

pub(super) async fn complete(
    protocol: Protocol,
    mut stream: ProviderStream,
    id: &str,
    model: &str,
) -> Result<Json<Value>> {
    let mut output = Output::default();
    while let Some(event) = stream.next().await {
        output.update(&event?);
    }
    if output.finish.is_none() {
        return Err(Error::Provider(
            "model stream ended without completion".into(),
        ));
    }
    Ok(Json(output.json(protocol, id, model)))
}

struct CancelOnDrop(CancellationToken);
impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

struct StreamToolSlot {
    chat_index: usize,
    block_index: usize,
    item_id: String,
    closed: bool,
}

#[derive(Default)]
struct StreamState {
    next_block_index: usize,
    active_text_block: Option<usize>,
    active_thinking_block: Option<usize>,
    current_text: String,
    current_thinking: String,
    next_chat_tool_index: usize,
    tools: BTreeMap<usize, StreamToolSlot>,
    // A block can end before the provider reports an output limit for its item.
    pending_responses_item: Option<(usize, Value)>,
    completed_responses_items: BTreeMap<usize, Value>,
}

impl StreamState {
    fn alloc_block(&mut self) -> usize {
        let index = self.next_block_index;
        self.next_block_index += 1;
        index
    }

    fn open_thinking(
        &mut self,
        protocol: Protocol,
        id: &str,
        out: &mut Vec<(&'static str, Value)>,
    ) -> usize {
        if let Some(index) = self.active_thinking_block {
            return index;
        }
        self.close_text(protocol, id, out);
        self.finish_responses_item("completed", out);
        let index = self.alloc_block();
        self.active_thinking_block = Some(index);
        self.current_thinking.clear();
        match protocol {
            Protocol::Chat => {}
            Protocol::Responses => {
                out.push((
                    "response.output_item.added",
                    json!({
                        "type": "response.output_item.added",
                        "output_index": index,
                        "item": {
                            "type": "reasoning",
                            "id": format!("rs_{id}_{index}"),
                            "status": "in_progress",
                            "summary": []
                        }
                    }),
                ));
            }
            Protocol::Messages => {
                out.push((
                    "content_block_start",
                    json!({
                        "type": "content_block_start",
                        "index": index,
                        "content_block": {"type": "thinking", "thinking": ""}
                    }),
                ));
            }
        }
        index
    }

    fn close_thinking(
        &mut self,
        protocol: Protocol,
        id: &str,
        out: &mut Vec<(&'static str, Value)>,
    ) {
        let Some(index) = self.active_thinking_block.take() else {
            return;
        };
        let thinking = std::mem::take(&mut self.current_thinking);
        match protocol {
            Protocol::Chat => {}
            Protocol::Responses => {
                out.push((
                    "response.reasoning_summary_text.done",
                    json!({
                        "type": "response.reasoning_summary_text.done",
                        "item_id": format!("rs_{id}_{index}"),
                        "output_index": index,
                        "summary_index": 0,
                        "text": thinking
                    }),
                ));
                let item = json!({
                    "type": "reasoning",
                    "id": format!("rs_{id}_{index}"),
                    "summary": [{"type": "summary_text", "text": thinking}]
                });
                self.pending_responses_item = Some((index, item));
            }
            Protocol::Messages => {
                out.push((
                    "content_block_stop",
                    json!({"type": "content_block_stop", "index": index}),
                ));
            }
        }
    }

    fn open_text(
        &mut self,
        protocol: Protocol,
        id: &str,
        out: &mut Vec<(&'static str, Value)>,
    ) -> usize {
        if let Some(index) = self.active_text_block {
            return index;
        }
        self.close_thinking(protocol, id, out);
        self.finish_responses_item("completed", out);
        let index = self.alloc_block();
        self.active_text_block = Some(index);
        self.current_text.clear();
        match protocol {
            Protocol::Chat => {}
            Protocol::Responses => {
                out.push((
                    "response.output_item.added",
                    json!({
                        "type": "response.output_item.added",
                        "output_index": index,
                        "item": {
                            "type": "message",
                            "id": format!("msg_{id}_{index}"),
                            "status": "in_progress",
                            "role": "assistant",
                            "content": []
                        }
                    }),
                ));
                out.push((
                    "response.content_part.added",
                    json!({
                        "type": "response.content_part.added",
                        "item_id": format!("msg_{id}_{index}"),
                        "output_index": index,
                        "content_index": 0,
                        "part": {"type": "output_text", "text": "", "annotations": []}
                    }),
                ));
            }
            Protocol::Messages => {
                out.push((
                    "content_block_start",
                    json!({
                        "type": "content_block_start",
                        "index": index,
                        "content_block": {"type": "text", "text": ""}
                    }),
                ));
            }
        }
        index
    }

    fn close_text(&mut self, protocol: Protocol, id: &str, out: &mut Vec<(&'static str, Value)>) {
        let Some(index) = self.active_text_block.take() else {
            return;
        };
        let text = std::mem::take(&mut self.current_text);
        match protocol {
            Protocol::Chat => {}
            Protocol::Responses => {
                let item_id = format!("msg_{id}_{index}");
                out.push((
                    "response.output_text.done",
                    json!({
                        "type": "response.output_text.done",
                        "item_id": item_id,
                        "text": text,
                        "output_index": index,
                        "content_index": 0
                    }),
                ));
                out.push((
                    "response.content_part.done",
                    json!({
                        "type": "response.content_part.done",
                        "item_id": item_id,
                        "output_index": index,
                        "content_index": 0,
                        "part": {"type": "output_text", "text": text, "annotations": []}
                    }),
                ));
                let item = json!({
                    "type": "message",
                    "id": item_id,
                    "role": "assistant",
                    "content": [{"type": "output_text", "text": text, "annotations": []}]
                });
                self.pending_responses_item = Some((index, item));
            }
            Protocol::Messages => {
                out.push((
                    "content_block_stop",
                    json!({"type": "content_block_stop", "index": index}),
                ));
            }
        }
    }

    fn finish_responses_item(&mut self, status: &str, out: &mut Vec<(&'static str, Value)>) {
        let Some((index, mut item)) = self.pending_responses_item.take() else {
            return;
        };
        item["status"] = json!(status);
        self.completed_responses_items.insert(index, item.clone());
        out.push((
            "response.output_item.done",
            json!({"type": "response.output_item.done", "output_index": index, "item": item}),
        ));
    }

    fn close_tool(
        protocol: Protocol,
        raw_index: usize,
        slot: &mut StreamToolSlot,
        output: &Output,
        completed_responses_items: &mut BTreeMap<usize, Value>,
        out: &mut Vec<(&'static str, Value)>,
    ) {
        if slot.closed {
            return;
        }
        slot.closed = true;
        match protocol {
            Protocol::Chat => {}
            Protocol::Responses => {
                let tool = output.tools.get(&raw_index);
                let arguments = tool.map(|tool| tool.arguments.as_str()).unwrap_or_default();
                let call_id = tool.map(|tool| tool.id.as_str()).unwrap_or_default();
                let name = tool.map(|tool| tool.name.as_str()).unwrap_or("tool");
                out.push((
                    "response.function_call_arguments.done",
                    json!({
                        "type": "response.function_call_arguments.done",
                        "item_id": slot.item_id,
                        "output_index": slot.block_index,
                        "arguments": arguments
                    }),
                ));
                let item = json!({
                    "type": "function_call",
                    "id": slot.item_id,
                    "call_id": call_id,
                    "name": name,
                    "arguments": arguments,
                    "status": "completed"
                });
                completed_responses_items.insert(slot.block_index, item.clone());
                out.push((
                    "response.output_item.done",
                    json!({
                        "type": "response.output_item.done",
                        "output_index": slot.block_index,
                        "item": item
                    }),
                ));
            }
            Protocol::Messages => {
                out.push((
                    "content_block_stop",
                    json!({"type": "content_block_stop", "index": slot.block_index}),
                ));
            }
        }
    }

    fn push_event(
        &mut self,
        protocol: Protocol,
        event: &ModelEvent,
        id: &str,
        model: &str,
        output: &mut Output,
    ) -> Vec<(&'static str, Value)> {
        let mut out = Vec::new();
        match event {
            ModelEvent::ThinkingStart => {
                self.open_thinking(protocol, id, &mut out);
            }
            ModelEvent::ThinkingDelta(delta) => {
                let index = self.open_thinking(protocol, id, &mut out);
                self.current_thinking.push_str(delta);
                match protocol {
                    Protocol::Chat => out.push((
                        "message",
                        chat_chunk(id, model, json!({"reasoning_content": delta}), Value::Null),
                    )),
                    Protocol::Responses => out.push((
                        "response.reasoning_summary_text.delta",
                        json!({
                            "type": "response.reasoning_summary_text.delta",
                            "item_id": format!("rs_{id}_{index}"),
                            "output_index": index,
                            "summary_index": 0,
                            "delta": delta
                        }),
                    )),
                    Protocol::Messages => out.push((
                        "content_block_delta",
                        json!({
                            "type": "content_block_delta",
                            "index": index,
                            "delta": {"type": "thinking_delta", "thinking": delta}
                        }),
                    )),
                }
            }
            ModelEvent::ThinkingSignature(signature) => {
                if matches!(protocol, Protocol::Messages) {
                    if let Some(index) = self.active_thinking_block {
                        out.push((
                            "content_block_delta",
                            json!({
                                "type": "content_block_delta",
                                "index": index,
                                "delta": {"type": "signature_delta", "signature": signature}
                            }),
                        ));
                    }
                }
            }
            ModelEvent::ThinkingEnd => {
                self.close_thinking(protocol, id, &mut out);
            }
            ModelEvent::TextStart => {
                self.open_text(protocol, id, &mut out);
            }
            ModelEvent::TextDelta(delta) => {
                let index = self.open_text(protocol, id, &mut out);
                self.current_text.push_str(delta);
                match protocol {
                    Protocol::Chat => out.push((
                        "message",
                        chat_chunk(id, model, json!({"content": delta}), Value::Null),
                    )),
                    Protocol::Responses => out.push((
                        "response.output_text.delta",
                        json!({
                            "type": "response.output_text.delta",
                            "item_id": format!("msg_{id}_{index}"),
                            "delta": delta,
                            "output_index": index,
                            "content_index": 0
                        }),
                    )),
                    Protocol::Messages => out.push((
                        "content_block_delta",
                        json!({
                            "type": "content_block_delta",
                            "index": index,
                            "delta": {"type": "text_delta", "text": delta}
                        }),
                    )),
                }
            }
            ModelEvent::TextEnd => {
                self.close_text(protocol, id, &mut out);
            }
            ModelEvent::ToolCallStart {
                index,
                call_id,
                name,
            } => {
                self.close_thinking(protocol, id, &mut out);
                self.close_text(protocol, id, &mut out);
                self.finish_responses_item("completed", &mut out);
                let chat_index = self.next_chat_tool_index;
                self.next_chat_tool_index += 1;
                let block_index = self.alloc_block();
                let item_id = format!("fc_{call_id}");
                self.tools.insert(
                    *index,
                    StreamToolSlot {
                        chat_index,
                        block_index,
                        item_id: item_id.clone(),
                        closed: false,
                    },
                );
                match protocol {
                    Protocol::Chat => out.push((
                        "message",
                        chat_chunk(
                            id,
                            model,
                            json!({"tool_calls":[{"index":chat_index,"id":call_id,"type":"function","function":{"name":name,"arguments":""}}]}),
                            Value::Null,
                        ),
                    )),
                    Protocol::Responses => out.push((
                        "response.output_item.added",
                        json!({
                            "type": "response.output_item.added",
                            "output_index": block_index,
                            "item": {
                                "type": "function_call",
                                "id": item_id,
                                "call_id": call_id,
                                "name": name,
                                "arguments": "",
                                "status": "in_progress"
                            }
                        }),
                    )),
                    Protocol::Messages => out.push((
                        "content_block_start",
                        json!({
                            "type": "content_block_start",
                            "index": block_index,
                            "content_block": {
                                "type": "tool_use",
                                "id": call_id,
                                "name": name,
                                "input": {}
                            }
                        }),
                    )),
                }
            }
            ModelEvent::ToolCallArgumentsDelta { index, delta } => {
                if let Some(slot) = self.tools.get(index) {
                    match protocol {
                        Protocol::Chat => out.push((
                            "message",
                            chat_chunk(
                                id,
                                model,
                                json!({"tool_calls":[{"index":slot.chat_index,"function":{"arguments":delta}}]}),
                                Value::Null,
                            ),
                        )),
                        Protocol::Responses => out.push((
                            "response.function_call_arguments.delta",
                            json!({
                                "type": "response.function_call_arguments.delta",
                                "item_id": slot.item_id,
                                "output_index": slot.block_index,
                                "delta": delta
                            }),
                        )),
                        Protocol::Messages => out.push((
                            "content_block_delta",
                            json!({
                                "type": "content_block_delta",
                                "index": slot.block_index,
                                "delta": {"type": "input_json_delta", "partial_json": delta}
                            }),
                        )),
                    }
                }
            }
            ModelEvent::ToolCallEnd { index } => {
                if let Some(slot) = self.tools.get_mut(index) {
                    Self::close_tool(
                        protocol,
                        *index,
                        slot,
                        output,
                        &mut self.completed_responses_items,
                        &mut out,
                    );
                }
            }
            ModelEvent::Done(reason) => {
                let item_status = if *reason == FinishReason::Length {
                    "incomplete"
                } else {
                    "completed"
                };
                self.close_thinking(protocol, id, &mut out);
                self.close_text(protocol, id, &mut out);
                self.finish_responses_item(item_status, &mut out);
                for (raw_index, slot) in &mut self.tools {
                    Self::close_tool(
                        protocol,
                        *raw_index,
                        slot,
                        output,
                        &mut self.completed_responses_items,
                        &mut out,
                    );
                }
                output.update(event);
                match protocol {
                    Protocol::Chat => {
                        let finish = match reason {
                            FinishReason::Stop => "stop",
                            FinishReason::Length => "length",
                            FinishReason::ToolUse => "tool_calls",
                        };
                        out.push(("message", chat_chunk(id, model, json!({}), json!(finish))));
                        if output.usage.is_some() {
                            out.push((
                                "message",
                                json!({"id":id,"object":"chat.completion.chunk","created":0,"model":model,
                                    "choices":[],"usage":output.usage_json(protocol)}),
                            ));
                        }
                    }
                    Protocol::Responses => {
                        let kind = if *reason == FinishReason::Length {
                            "response.incomplete"
                        } else {
                            "response.completed"
                        };
                        let items: Vec<Value> = std::mem::take(&mut self.completed_responses_items)
                            .into_values()
                            .collect();
                        let response = if items.is_empty() {
                            output.json(protocol, id, model)
                        } else {
                            output.responses_envelope(id, model, items, output.usage_json(protocol))
                        };
                        out.push((kind, json!({"type": kind, "response": response})));
                    }
                    Protocol::Messages => {
                        let stop = match reason {
                            FinishReason::Stop => "end_turn",
                            FinishReason::Length => "max_tokens",
                            FinishReason::ToolUse => "tool_use",
                        };
                        out.push((
                            "message_delta",
                            json!({"type":"message_delta","delta":{"stop_reason":stop,"stop_sequence":null},"usage":output.usage_json(protocol)}),
                        ));
                        out.push(("message_stop", json!({"type":"message_stop"})));
                    }
                }
                return out;
            }
            _ => {}
        }
        output.update(event);
        out
    }
}

pub(super) async fn streamed(
    protocol: Protocol,
    mut provider: ProviderStream,
    cancellation: CancellationToken,
    id: String,
    model: String,
) -> Result<Response> {
    let cancel = CancelOnDrop(cancellation);
    let first_event = match provider.next().await {
        Some(Ok(event)) => event,
        Some(Err(error)) => return Err(error),
        None => {
            return Err(Error::Provider(
                "model stream ended without completion".into(),
            ))
        }
    };
    let events = async_stream::stream! {
        let _cancel = cancel;
        let mut output = Output::default();
        let mut state = StreamState::default();
        if matches!(protocol, Protocol::Chat) {
            yield Ok::<Event, Infallible>(Event::default().data(chat_chunk(&id, &model, json!({"role":"assistant"}), Value::Null).to_string()));
        } else if matches!(protocol, Protocol::Responses) {
            yield Ok(Event::default().event("response.created").data(json!({"type":"response.created","response":{"id":id,"object":"response","created_at":0,"status":"in_progress","model":model,"output":[]}}).to_string()));
            yield Ok(Event::default().event("response.in_progress").data(json!({"type":"response.in_progress","response":{"id":id,"object":"response","created_at":0,"status":"in_progress","model":model,"output":[]}}).to_string()));
        } else {
            yield Ok(Event::default().event("message_start").data(json!({"type":"message_start","message":{"id":id,"type":"message","role":"assistant","model":model,"content":[],"usage":{"input_tokens":0,"output_tokens":0}}}).to_string()));
        }
        for (name, value) in state.push_event(protocol, &first_event, &id, &model, &mut output) {
            yield Ok(sse_event(protocol, name, value));
        }
        while let Some(result) = provider.next().await {
            match result {
                Ok(event) => {
                    for (name, value) in state.push_event(protocol, &event, &id, &model, &mut output) {
                        yield Ok(sse_event(protocol, name, value));
                    }
                }
                Err(error) => {
                    yield Ok(stream_error_event(protocol, &id, &error));
                    return;
                }
            }
        }
        if output.finish.is_some() && matches!(protocol, Protocol::Chat) {
            yield Ok(Event::default().data("[DONE]"));
        }
    };
    Ok(Sse::new(events)
        .keep_alive(KeepAlive::default())
        .into_response())
}

fn sse_event(protocol: Protocol, name: &'static str, value: Value) -> Event {
    let data = value.to_string();
    if matches!(protocol, Protocol::Chat) {
        Event::default().data(data)
    } else {
        Event::default().event(name).data(data)
    }
}

fn stream_error_event(protocol: Protocol, id: &str, error: &Error) -> Event {
    let message = error.to_string();
    match protocol {
        Protocol::Chat => Event::default()
            .data(json!({"error":{"message":message,"type":"upstream_error"}}).to_string()),
        Protocol::Responses => Event::default().event("response.failed").data(
            json!({
                "type": "response.failed",
                "response": {
                    "id": id,
                    "status": "failed",
                    "error": {"message": message, "type": "upstream_error"}
                }
            })
            .to_string(),
        ),
        Protocol::Messages => Event::default().event("error").data(
            json!({
                "type": "error",
                "error": {"type": "api_error", "message": message}
            })
            .to_string(),
        ),
    }
}

fn chat_chunk(id: &str, model: &str, delta: Value, finish: Value) -> Value {
    json!({"id":id,"object":"chat.completion.chunk","created":0,"model":model,
        "choices":[{"index":0,"delta":delta,"finish_reason":finish}]})
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::stream;

    #[test]
    fn output_limit_is_preserved_by_both_compatibility_formats() {
        let mut output = Output {
            text: "partial".into(),
            finish: Some(FinishReason::Length),
            ..Default::default()
        };
        output.tools.insert(
            0,
            ToolOutput {
                id: "test".into(),
                name: "lookup".into(),
                arguments: "{}".into(),
            },
        );
        let responses = output.json(Protocol::Responses, "test", "model");
        assert_eq!(responses["status"], "incomplete");
        assert_eq!(
            responses["incomplete_details"]["reason"],
            "max_output_tokens"
        );
        assert_eq!(responses["output"][0]["content"][0]["text"], "partial");
        let messages = output.json(Protocol::Messages, "test", "model");
        assert_eq!(messages["stop_reason"], "max_tokens");
        let mut state = StreamState::default();
        let events = state.push_event(
            Protocol::Responses,
            &ModelEvent::Done(FinishReason::Length),
            "test",
            "model",
            &mut output,
        );
        assert_eq!(events[0].0, "response.incomplete");
    }

    #[test]
    fn complete_json_omits_empty_tool_calls_and_includes_thinking() {
        let output = Output {
            text: "answer".into(),
            thinking: "plan".into(),
            thinking_signature: Some("sig".into()),
            finish: Some(FinishReason::Stop),
            ..Default::default()
        };

        let chat = output.json(Protocol::Chat, "id1", "m");
        assert!(chat["choices"][0]["message"].get("tool_calls").is_none());
        assert_eq!(chat["choices"][0]["message"]["reasoning_content"], "plan");

        let responses = output.json(Protocol::Responses, "id1", "m");
        assert_eq!(responses["output"][0]["type"], "reasoning");
        assert_eq!(responses["output"][0]["summary"][0]["text"], "plan");
        assert_eq!(responses["output"][1]["type"], "message");

        let messages = output.json(Protocol::Messages, "id1", "m");
        assert_eq!(messages["content"][0]["type"], "thinking");
        assert_eq!(messages["content"][0]["thinking"], "plan");
        assert_eq!(messages["content"][0]["signature"], "sig");
        assert_eq!(messages["content"][1]["type"], "text");
    }

    #[test]
    fn streaming_reindexes_non_zero_tools_thinking_and_multiple_text_segments() {
        let events = [
            ModelEvent::ThinkingStart,
            ModelEvent::ThinkingDelta("plan".into()),
            ModelEvent::ThinkingEnd,
            // AnthropicProvider emits ThinkingSignature after ThinkingEnd.
            ModelEvent::ThinkingSignature("late-sig".into()),
            ModelEvent::TextStart,
            ModelEvent::TextDelta("first".into()),
            ModelEvent::TextEnd,
            ModelEvent::ToolCallStart {
                index: 2,
                call_id: "c1".into(),
                name: "lookup".into(),
            },
            ModelEvent::ToolCallArgumentsDelta {
                index: 2,
                delta: "{}".into(),
            },
            ModelEvent::ToolCallEnd { index: 2 },
            ModelEvent::TextStart,
            ModelEvent::TextDelta("second".into()),
            ModelEvent::TextEnd,
            ModelEvent::Done(FinishReason::ToolUse),
        ];

        for protocol in [Protocol::Chat, Protocol::Responses, Protocol::Messages] {
            let mut output = Output::default();
            let mut state = StreamState::default();
            let mut emitted = Vec::new();
            for event in &events {
                emitted.extend(state.push_event(protocol, event, "id", "m", &mut output));
            }
            match protocol {
                Protocol::Chat => {
                    assert!(emitted
                        .iter()
                        .any(|(_, v)| { v["choices"][0]["delta"]["reasoning_content"] == "plan" }));
                    let tool_start = emitted
                        .iter()
                        .find(|(_, v)| v["choices"][0]["delta"]["tool_calls"].is_array())
                        .unwrap();
                    assert_eq!(
                        tool_start.1["choices"][0]["delta"]["tool_calls"][0]["index"],
                        0
                    );
                }
                Protocol::Responses => {
                    let indices: Vec<(String, u64)> = emitted
                        .iter()
                        .filter_map(|(name, v)| {
                            v.get("output_index")
                                .and_then(Value::as_u64)
                                .map(|idx| ((*name).to_owned(), idx))
                        })
                        .collect();
                    // Block 0 = reasoning, Block 1 = first text, Block 2 = tool, Block 3 = second text
                    assert!(indices.contains(&("response.output_item.added".into(), 0)));
                    assert!(indices.contains(&("response.output_item.added".into(), 1)));
                    assert!(indices.contains(&("response.output_item.added".into(), 2)));
                    assert!(indices.contains(&("response.output_item.added".into(), 3)));
                    for (name, v) in &emitted {
                        if matches!(
                            *name,
                            "response.content_part.added"
                                | "response.output_text.delta"
                                | "response.output_text.done"
                                | "response.content_part.done"
                                | "response.function_call_arguments.delta"
                                | "response.function_call_arguments.done"
                        ) {
                            assert!(
                                v.get("item_id").and_then(Value::as_str).is_some(),
                                "missing item_id on {name}: {v}"
                            );
                        }
                    }
                    let added_ids: Vec<String> = emitted
                        .iter()
                        .filter(|(name, _)| *name == "response.output_item.added")
                        .map(|(_, v)| v["item"]["id"].as_str().unwrap().to_owned())
                        .collect();
                    let completed = emitted
                        .iter()
                        .find(|(name, _)| *name == "response.completed")
                        .unwrap();
                    let completed_ids: Vec<String> = completed.1["response"]["output"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|item| item["id"].as_str().unwrap().to_owned())
                        .collect();
                    assert_eq!(added_ids, completed_ids);
                }
                Protocol::Messages => {
                    let starts: Vec<(u64, String)> = emitted
                        .iter()
                        .filter(|(name, _)| *name == "content_block_start")
                        .map(|(_, v)| {
                            (
                                v["index"].as_u64().unwrap(),
                                v["content_block"]["type"].as_str().unwrap().to_owned(),
                            )
                        })
                        .collect();
                    assert_eq!(
                        starts,
                        vec![
                            (0, "thinking".into()),
                            (1, "text".into()),
                            (2, "tool_use".into()),
                            (3, "text".into()),
                        ]
                    );
                    assert!(!emitted
                        .iter()
                        .any(|(_, v)| { v["delta"]["type"] == "signature_delta" }));
                }
            }
        }
    }

    #[tokio::test]
    async fn streamed_returns_err_when_first_event_fails() {
        let provider: ProviderStream = Box::pin(stream::iter(vec![Err(Error::Upstream {
            status: Some(429),
            code: Some("rate_limit".into()),
            message: "too many requests".into(),
        })]));
        let result = streamed(
            Protocol::Responses,
            provider,
            CancellationToken::new(),
            "id".into(),
            "model".into(),
        )
        .await;
        match result {
            Err(Error::Upstream {
                status: Some(429), ..
            }) => {}
            other => panic!("expected 429 upstream error, got {other:?}"),
        }
    }

    #[test]
    fn responses_completed_output_follows_output_index_when_tools_finish_out_of_order() {
        let events = [
            ModelEvent::ToolCallStart {
                index: 0,
                call_id: "c0".into(),
                name: "t0".into(),
            },
            ModelEvent::ToolCallStart {
                index: 1,
                call_id: "c1".into(),
                name: "t1".into(),
            },
            ModelEvent::ToolCallArgumentsDelta {
                index: 1,
                delta: "{\"b\":2}".into(),
            },
            ModelEvent::ToolCallEnd { index: 1 },
            ModelEvent::ToolCallArgumentsDelta {
                index: 0,
                delta: "{\"a\":1}".into(),
            },
            ModelEvent::ToolCallEnd { index: 0 },
            ModelEvent::Done(FinishReason::ToolUse),
        ];
        let mut output = Output::default();
        let mut state = StreamState::default();
        let mut emitted = Vec::new();
        for event in &events {
            emitted.extend(state.push_event(Protocol::Responses, event, "id", "m", &mut output));
        }
        let completed = emitted
            .iter()
            .find(|(name, _)| *name == "response.completed")
            .unwrap();
        let ids: Vec<&str> = completed.1["response"]["output"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, vec!["fc_c0", "fc_c1"]);
    }

    #[test]
    fn responses_incomplete_stream_marks_truncated_text_item_incomplete() {
        for with_text_end in [true, false] {
            let mut events = vec![
                ModelEvent::ThinkingStart,
                ModelEvent::ThinkingDelta("plan".into()),
                ModelEvent::ThinkingEnd,
                ModelEvent::TextStart,
                ModelEvent::TextDelta("partial".into()),
            ];
            if with_text_end {
                events.push(ModelEvent::TextEnd);
            }
            events.push(ModelEvent::Done(FinishReason::Length));

            let mut output = Output::default();
            let mut state = StreamState::default();
            let mut emitted = Vec::new();
            for event in &events {
                emitted.extend(state.push_event(
                    Protocol::Responses,
                    event,
                    "id",
                    "m",
                    &mut output,
                ));
            }
            let incomplete = emitted
                .iter()
                .find(|(name, _)| *name == "response.incomplete")
                .unwrap();
            assert_eq!(incomplete.1["response"]["status"], "incomplete");
            assert_eq!(
                incomplete.1["response"]["incomplete_details"]["reason"],
                "max_output_tokens"
            );
            let items = incomplete.1["response"]["output"].as_array().unwrap();
            assert_eq!(items[0]["status"], "completed");
            assert_eq!(items[1]["status"], "incomplete");
            let done_items: Vec<_> = emitted
                .iter()
                .filter(|(name, _)| *name == "response.output_item.done")
                .map(|(_, value)| &value["item"])
                .collect();
            assert_eq!(done_items, items.iter().collect::<Vec<_>>());
        }
    }
}
