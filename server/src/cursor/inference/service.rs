//! Owns one client-loop inference stream per Cursor request ID.
use std::{collections::HashMap, sync::Arc};

use axum::http::HeaderMap;
use futures_util::StreamExt;
use parking_lot::Mutex;
use prost::Message;
use tokio::{
    sync::{mpsc, Mutex as AsyncMutex, Notify},
    task::JoinSet,
};
use tokio_util::sync::CancellationToken;

use crate::{
    cursor::{
        protocol::{
            connect,
            proto::{agent::v1 as agent, inference as pb},
        },
        replay::encode_replay_state,
        transport::{OutputHub, OutputSubscription, TransportRegistry},
        variant,
    },
    model::{CallOrigin, ModelInvocation, RequestFormat},
    provider::{FinishReason, ModelEvent, Provider},
    store::Store,
    Error, Result,
};

use super::{
    history::apply_resume_boundaries,
    project,
    selection::{RunHeaders, Selections},
};

#[derive(Clone)]
pub(crate) struct InferenceService {
    state: Arc<Mutex<State>>,
    changed: Arc<Notify>,
    registry: TransportRegistry,
}

#[derive(Default)]
struct State {
    routes: HashMap<String, RouteEntry>,
    selections: Selections,
}

struct RouteEntry {
    route: Arc<InferenceRoute>,
    streams: usize,
}

impl State {
    fn remove_route(&mut self, request_id: &str) {
        self.routes.remove(request_id);
        self.selections.finish(request_id);
    }
}

pub(crate) enum InferenceRoute {
    Local(Run),
    Upstream,
}

pub(crate) struct Run {
    input: mpsc::Sender<pb::RunInferenceClientMessage>,
    output: Arc<OutputHub>,
    next_seqno: AsyncMutex<i64>,
}

struct ModelInfo {
    display_name: String,
    request_format: RequestFormat,
    context_window_tokens: Option<u64>,
    model_id: String,
    reasoning_effort: Option<String>,
}

impl InferenceService {
    pub fn new(registry: TransportRegistry) -> Self {
        Self {
            state: Arc::new(Mutex::new(State::default())),
            changed: Arc::new(Notify::new()),
            registry,
        }
    }

    pub fn route(&self, request_id: &str) -> Option<Arc<InferenceRoute>> {
        self.state
            .lock()
            .routes
            .get(request_id)
            .map(|entry| entry.route.clone())
    }

    pub async fn wait_route(&self, request_id: &str) -> Arc<InferenceRoute> {
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if let Some(entry) = self.state.lock().routes.get_mut(request_id) {
                entry.streams += 1;
                return entry.route.clone();
            }
            changed.await;
        }
    }

    pub async fn begin(
        &self,
        request_id: &str,
        message: &pb::RunInferenceClientMessage,
        headers: &HeaderMap,
    ) -> Result<Arc<InferenceRoute>> {
        let Some(pb::run_inference_client_message::Message::RunRequest(request)) =
            message.message.as_ref()
        else {
            return Err(Error::Protocol(
                "first RunInference message must start a run".into(),
            ));
        };
        let requested_model = request
            .requested_model
            .as_ref()
            .filter(|model| !model.model_id.is_empty())
            .ok_or_else(|| Error::Protocol("RunInference model is required".into()))?;
        if request.conversation_id.is_empty() {
            return Err(Error::Protocol(
                "RunInference conversation ID is required".into(),
            ));
        }
        let resolved =
            variant::resolve_cursor_model(&self.registry, &requested_model.model_id).await?;
        let requested_model = variant::apply_to_inference_model(requested_model, &resolved);
        let model_id = resolved.base_model_id.as_str();
        let incoming_selection = project(&pb::InferenceStreamRequest::default(), &requested_model)?;
        let configured = resolved.configured;
        let local = resolved.local;
        let mut state = self.state.lock();
        if let Some(entry) = state.routes.get(request_id) {
            return Ok(entry.route.clone());
        }
        let route = if local {
            let headers = RunHeaders::parse(headers)?;
            let default_effort = configured.as_ref().and_then(|model| {
                if model.request_format == RequestFormat::Anthropic {
                    model.anthropic_thinking_effort.as_deref().or(Some("xhigh"))
                } else {
                    model.reasoning_effort.as_deref()
                }
            });
            let requested_model = state.selections.resolve(
                &request.conversation_id,
                &requested_model,
                &headers,
                default_effort,
            )?;
            let selection = project(&pb::InferenceStreamRequest::default(), &requested_model)?;
            state.selections.remember(
                request_id,
                &request.conversation_id,
                &requested_model,
                &headers,
            )?;
            tracing::info!(
                request_id,
                model_id,
                conversation_id = %request.conversation_id,
                parent_request_id = ?headers.parent_request_id,
                root_parent_request_id = ?headers.root_parent_request_id,
                incoming_run_effort = ?incoming_selection.model.reasoning.effort,
                incoming_run_thinking_override = ?incoming_selection.model.reasoning.enabled_override,
                run_effort = ?selection.model.reasoning.effort,
                run_thinking_override = ?selection.model.reasoning.enabled_override,
                run_context_tokens = ?selection.model.context_window_tokens,
                run_latency = ?selection.model.latency,
                "routing Cursor RunInference to BYOK provider"
            );
            let (sender, receiver) = mpsc::channel(64);
            let output = Arc::new(OutputHub::default());
            let run = Run {
                input: sender,
                output: output.clone(),
                next_seqno: AsyncMutex::new(0),
            };
            tokio::spawn(serve(
                receiver,
                output,
                ServeContext {
                    provider: self.registry.provider(),
                    store: self.registry.store().clone(),
                    run_id: request_id.into(),
                    conversation_id: request.conversation_id.clone(),
                    requested_model,
                    model_info: configured.map(|model| ModelInfo {
                        display_name: model.display_name,
                        request_format: model.request_format,
                        context_window_tokens: model.context_window_tokens,
                        model_id: model.model_id,
                        reasoning_effort: if model.request_format == RequestFormat::Anthropic {
                            model
                                .anthropic_thinking_effort
                                .or_else(|| Some("xhigh".into()))
                        } else {
                            model.reasoning_effort
                        },
                    }),
                },
            ));
            InferenceRoute::Local(run)
        } else {
            tracing::info!(
                request_id,
                model_id,
                "routing Cursor RunInference to Cursor upstream"
            );
            InferenceRoute::Upstream
        };
        let route = Arc::new(route);
        state.routes.insert(
            request_id.into(),
            RouteEntry {
                route: route.clone(),
                streams: 0,
            },
        );
        drop(state);
        self.changed.notify_waiters();
        self.expire_unsubscribed(request_id, &route);
        Ok(route)
    }

    fn expire_unsubscribed(&self, request_id: &str, route: &Arc<InferenceRoute>) {
        let state = Arc::downgrade(&self.state);
        let route = Arc::downgrade(route);
        let request_id = request_id.to_owned();
        tokio::spawn(async move {
            tokio::time::sleep(ROUTE_ATTACH_TIMEOUT).await;
            if let (Some(state), Some(route)) = (state.upgrade(), route.upgrade()) {
                let mut state = state.lock();
                if state
                    .routes
                    .get(&request_id)
                    .is_some_and(|entry| entry.streams == 0 && Arc::ptr_eq(&entry.route, &route))
                {
                    state.remove_route(&request_id);
                }
            }
        });
    }

    pub fn finish(&self, request_id: &str, route: &Arc<InferenceRoute>) {
        let mut state = self.state.lock();
        if state
            .routes
            .get(request_id)
            .is_some_and(|entry| Arc::ptr_eq(&entry.route, route))
        {
            state.remove_route(request_id);
        }
    }

    pub fn release_stream(&self, request_id: &str, route: &Arc<InferenceRoute>) {
        let mut state = self.state.lock();
        if let Some(entry) = state
            .routes
            .get_mut(request_id)
            .filter(|entry| Arc::ptr_eq(&entry.route, route))
        {
            entry.streams -= 1;
            if entry.streams == 0 {
                state.remove_route(request_id);
            }
        }
    }
}

impl Run {
    pub async fn append(&self, seqno: i64, message: pb::RunInferenceClientMessage) -> Result<()> {
        let mut next = self.next_seqno.lock().await;
        if seqno < *next {
            return Ok(());
        }
        if seqno != *next {
            return Err(Error::Protocol(format!(
                "RunInference append sequence {seqno} differs from expected {}",
                *next
            )));
        }
        self.input
            .send(message)
            .await
            .map_err(|_| Error::Protocol("RunInference stream has ended".into()))?;
        *next += 1;
        Ok(())
    }

    pub fn subscribe(&self) -> OutputSubscription {
        self.output.subscribe()
    }
}

struct ServeContext {
    provider: Arc<dyn Provider>,
    store: Store,
    run_id: String,
    conversation_id: String,
    requested_model: pb::InferenceRequestedModel,
    model_info: Option<ModelInfo>,
}

async fn serve(
    mut input: mpsc::Receiver<pb::RunInferenceClientMessage>,
    output: Arc<OutputHub>,
    context: ServeContext,
) {
    let ServeContext {
        provider,
        store,
        run_id,
        conversation_id,
        requested_model,
        model_info,
    } = context;
    let invocations = Arc::new(Mutex::new(HashMap::<String, CancellationToken>::new()));
    let mut tasks = JoinSet::new();
    let mut finished = false;
    let mut provider_call_index = 0;
    while let Some(message) = tokio::select! {
        biased;
        _ = output.wait_closed() => None,
        message = input.recv() => message,
    } {
        use pb::run_inference_client_message::Message;
        match message.message {
            Some(Message::RunRequest(_)) => {
                let ready = run_ready(Some(requested_model.clone()), model_info.as_ref());
                emit(
                    &output,
                    pb::run_inference_server_message::Message::RunReady(ready),
                );
            }
            Some(Message::InvokeModel(invoke)) => {
                let id = invoke.invocation_id.clone();
                let Some(request) = invoke.request else {
                    invocation_error(&output, id, "RunInference model request is missing");
                    continue;
                };
                if invoke.delta_base.is_some() || invoke.compressed_request.is_some() {
                    invocation_error(
                        &output,
                        id,
                        "RunInference delta or compressed requests are not supported",
                    );
                    continue;
                }
                let mut request = match project(&request, &requested_model) {
                    Ok(request) => request,
                    Err(error) => {
                        invocation_error(&output, id, &error.to_string());
                        continue;
                    }
                };
                tracing::info!(
                    request_id = %run_id,
                    invocation_id = %id,
                    purpose = invoke.purpose,
                    effective_effort = ?request.model.reasoning.effort,
                    effective_thinking_override = ?request.model.reasoning.enabled_override,
                    configured_effort = ?model_info.as_ref().and_then(|model| model.reasoning_effort.as_deref()),
                    "resolved Cursor RunInference model selection"
                );
                if request.model.context_window_tokens.is_none() {
                    request.model.context_window_tokens = model_info
                        .as_ref()
                        .and_then(|model| model.context_window_tokens);
                }
                request.model.stream_idle_timeout = Some(INVOCATION_STREAM_IDLE_TIMEOUT);
                if invoke.purpose == INVOCATION_PURPOSE_UNSPECIFIED {
                    if let Err(error) =
                        apply_resume_boundaries(&store, &conversation_id, &mut request.history)
                            .await
                    {
                        let failure = emit_failure(&output, &id, &error);
                        emit(
                            &output,
                            pb::run_inference_server_message::Message::InvocationEnd(
                                pb::RunInferenceInvocationEnd {
                                    invocation_id: id,
                                    error: Some(failure),
                                    ..Default::default()
                                },
                            ),
                        );
                        continue;
                    }
                }
                let cancellation = CancellationToken::new();
                invocations.lock().insert(id.clone(), cancellation.clone());
                tasks.spawn(serve_invocation(
                    provider.clone(),
                    output.clone(),
                    invocations.clone(),
                    cancellation,
                    ModelInvocation {
                        call_id: id,
                        run_id: run_id.clone(),
                        conversation_id: conversation_id.clone(),
                        provider_call_index,
                        origin: CallOrigin::Run,
                        request,
                    },
                ));
                provider_call_index += 1;
            }
            Some(Message::CancelInvocation(cancel)) => {
                if let Some(token) = invocations.lock().remove(&cancel.invocation_id) {
                    token.cancel();
                }
            }
            Some(Message::FinishRun(finish)) => {
                finished = true;
                if finish.aborted {
                    for (_, token) in invocations.lock().drain() {
                        token.cancel();
                    }
                }
                break;
            }
            None => {}
        }
    }
    if !finished {
        for (_, token) in invocations.lock().drain() {
            token.cancel();
        }
    }
    while tasks.join_next().await.is_some() {}
    output.emit(connect::encode_end_stream());
    output.close();
}

fn run_ready(
    requested_model: Option<pb::InferenceRequestedModel>,
    model_info: Option<&ModelInfo>,
) -> pb::RunInferenceRunReady {
    let (display_name, request_format) = model_info
        .map(|model| (model.display_name.clone(), model.request_format))
        .unwrap_or_else(|| (String::new(), RequestFormat::OpenAiChat));
    let anthropic = request_format == RequestFormat::Anthropic;
    let name = model_info
        .map(|model| model.model_id.to_ascii_lowercase())
        .unwrap_or_default();
    let selection = requested_model
        .as_ref()
        .and_then(|model| project(&pb::InferenceStreamRequest::default(), model).ok())
        .map(|request| request.model);
    let reasoning_effort = if selection
        .as_ref()
        .is_some_and(|model| model.reasoning.enabled_override == Some(false))
    {
        None
    } else {
        selection
            .as_ref()
            .and_then(|model| model.reasoning.effort.clone())
            .or_else(|| model_info.and_then(|model| model.reasoning_effort.clone()))
    };
    let context_limit = selection
        .as_ref()
        .and_then(|model| model.context_window_tokens)
        .or_else(|| model_info.and_then(|model| model.context_window_tokens));
    let claude = anthropic && name.contains("claude");
    let gpt5 = !anthropic && name.starts_with("gpt-5");
    let resolved_model = requested_model.map(|mut model| {
        if let Some(selection) = selection.as_ref() {
            if let Some(variant_id) = variant::encode_legacy_slug(
                &model.model_id,
                model_info.and_then(|info| info.context_window_tokens),
                selection,
            ) {
                model.model_id = variant_id;
            }
        }
        model
    });
    let supports_self_summary = resolved_model.is_some();
    let self_summary_flavor = supports_self_summary.then(|| SELF_SUMMARY_FLAVOR.into());
    let summarization = resolved_model
        .clone()
        .map(|model| pb::RunInferenceSummarizationConfig {
            model: Some(model),
            is_fallback_to_main_model: true,
            max_prompt_chars: 0,
            background: Some(pb::RunInferenceBackgroundSummarizationConfig {
                unused_tokens_threshold_to_start: None,
                unused_percent_tokens_threshold_to_start: Some(
                    BACKGROUND_SUMMARIZATION_RESERVE_FRACTION,
                ),
                unused_tokens_threshold_to_persist: None,
                unused_percent_tokens_threshold_to_persist: Some(
                    BACKGROUND_SUMMARIZATION_RESERVE_FRACTION,
                ),
                require_trigger_threshold_for_mid_loop_persist: false,
                discard_on_error: true,
            }),
        });
    pb::RunInferenceRunReady {
        resolved_model,
        supports_self_summary,
        routed_model_display_name: (!display_name.is_empty()).then_some(display_name),
        prompt_model_metadata: Some(pb::RunInferencePromptModelMetadata {
            vendor: if anthropic { "anthropic" } else { "openai" }.into(),
            prompt_version: "latest".into(),
            reasoning_effort,
            agent_token_limit: context_limit.map(|limit| count(Some(limit))),
            is_claude_4x: claude,
            is_sonnet4: claude && name.contains("sonnet"),
            is_gpt5_family: gpt5,
            is_gpt5: gpt5,
            persona: "auto".into(),
            self_identity_name: "Cursor".into(),
            agent_mode_configs: agent_mode_configs(),
            use_new_plan_mode_prompts: Some(true),
            ask_question_config: Some(pb::RunInferenceAskQuestionConfig {
                tool_name: "AskQuestion".into(),
                auto_reject_first: false,
            }),
            ..Default::default()
        }),
        summarization,
        accepts_aborted_finish: true,
        self_summary_flavor,
        ..Default::default()
    }
}

fn agent_mode_configs() -> Vec<pb::RunInferenceAgentModeConfig> {
    vec![
        mode_config("agent", true, Some(&["plan", "debug"])),
        mode_config("chat", true, None),
        mode_config("plan", true, Some(&["agent"])),
        mode_config("debug", true, Some(&["agent", "plan"])),
        mode_config("triage", true, None),
        mode_config("multitask", true, Some(&["agent", "plan", "debug"])),
    ]
}

fn mode_config(
    mode_id: &str,
    enable_ask_question_tool: bool,
    switch_targets: Option<&[&str]>,
) -> pb::RunInferenceAgentModeConfig {
    pb::RunInferenceAgentModeConfig {
        mode_id: mode_id.into(),
        enable_ask_question_tool,
        switch_mode_tool_config: switch_targets.map(|targets| {
            pb::RunInferenceSwitchModeToolConfig {
                target_modes: targets.iter().map(|&mode| mode.into()).collect(),
            }
        }),
    }
}

const INVOCATION_PURPOSE_UNSPECIFIED: i32 = 0;
const SELF_SUMMARY_FLAVOR: &str = "generic";
/// Fraction of the effective context window kept free before triggering and
/// persisting background self-summary (10% reserve = 90% trigger/persist line).
const BACKGROUND_SUMMARIZATION_RESERVE_FRACTION: f64 = 0.10;
const INVOCATION_STREAM_IDLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5 * 60);
const ROUTE_ATTACH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

pub(crate) async fn serve_invocation(
    provider: Arc<dyn Provider>,
    output: Arc<OutputHub>,
    invocations: Arc<Mutex<HashMap<String, CancellationToken>>>,
    cancellation: CancellationToken,
    invocation: ModelInvocation,
) {
    let id = invocation.call_id.clone();
    let context_window_tokens = invocation.request.model.context_window_tokens;
    let mut stream = provider.stream(invocation, cancellation.clone());
    let mut tool_calls = HashMap::<usize, (String, String, String)>::new();
    let mut error = None;
    let mut saw_text = false;
    let mut finished = false;
    while let Some(next) = tokio::select! {
        biased;
        _ = output.wait_closed() => {
            cancellation.cancel();
            None
        }
        next = stream.next() => next,
    } {
        let next = match next {
            Ok(ModelEvent::ProviderReplayState(state)) if state.provider_kind == "gemini" => {
                encode_replay_state(&state).map(ModelEvent::ThinkingSignature)
            }
            Ok(ModelEvent::Done(FinishReason::Length)) => Err(Error::Upstream {
                status: None,
                code: Some("output_token_limit_exceeded".into()),
                message: "model reached its output token limit".into(),
            }),
            other => other,
        };
        match next {
            Ok(event) => {
                saw_text |= matches!(event, ModelEvent::TextDelta(_));
                if let ModelEvent::Done(reason) = event {
                    finished = true;
                    if reason == FinishReason::ToolUse && !saw_text {
                        continue;
                    }
                }
                for response in model_responses(event, &mut tool_calls, context_window_tokens) {
                    emit(
                        &output,
                        pb::run_inference_server_message::Message::InvocationResponse(
                            pb::RunInferenceInvocationResponse {
                                invocation_id: id.clone(),
                                response: Some(response),
                            },
                        ),
                    );
                }
            }
            Err(value) => {
                error = Some(emit_failure(&output, &id, &value));
                break;
            }
        }
    }
    if error.is_none() && !finished && cancellation.is_cancelled() {
        error = Some(emit_failure(&output, &id, &Error::Cancelled));
    }
    invocations.lock().remove(&id);
    let message = pb::RunInferenceInvocationEnd {
        invocation_id: id,
        error,
        ..Default::default()
    };
    emit(
        &output,
        pb::run_inference_server_message::Message::InvocationEnd(message),
    );
}

fn emit_failure(output: &OutputHub, id: &str, error: &Error) -> pb::RunInferenceInvocationError {
    let (code, failure) = super::events::failure(error);
    let message = failure.message.clone();
    emit(
        output,
        pb::run_inference_server_message::Message::InvocationResponse(
            pb::RunInferenceInvocationResponse {
                invocation_id: id.into(),
                response: Some(pb::InferenceStreamResponse {
                    response: Some(pb::inference_stream_response::Response::Error(failure)),
                }),
            },
        ),
    );
    pb::RunInferenceInvocationError { code, message }
}

fn model_responses(
    event: ModelEvent,
    tool_calls: &mut HashMap<usize, (String, String, String)>,
    context_window_tokens: Option<u64>,
) -> impl Iterator<Item = pb::InferenceStreamResponse> {
    // Cursor resolves usage and extended_usage independently. Its context ring reads
    // used tokens from usage.total_tokens and the limit from extended_usage.max_tokens.
    let usage_response = if let ModelEvent::Usage(usage) = &event {
        let input_tokens = usage.context_input_tokens.or(usage.input_tokens);
        let total_tokens = input_tokens
            .map(|input| input.saturating_add(usage.output_tokens.unwrap_or_default()))
            .or(usage.total_tokens);
        Some(pb::InferenceStreamResponse {
            response: Some(pb::inference_stream_response::Response::Usage(
                pb::InferenceUsageInfo {
                    prompt_tokens: count(input_tokens),
                    completion_tokens: count(usage.output_tokens),
                    total_tokens: total_tokens.map(|total| count(Some(total))),
                },
            )),
        })
    } else {
        None
    };
    usage_response
        .into_iter()
        .chain(model_response(event, tool_calls, context_window_tokens))
}

fn model_response(
    event: ModelEvent,
    tool_calls: &mut HashMap<usize, (String, String, String)>,
    context_window_tokens: Option<u64>,
) -> Option<pb::InferenceStreamResponse> {
    use pb::inference_stream_response::Response;
    let response = match event {
        ModelEvent::TextDelta(text) => Response::TextPart(pb::InferenceTextStreamPart {
            text,
            is_final: false,
        }),
        ModelEvent::Done(FinishReason::Stop | FinishReason::ToolUse) => {
            Response::TextPart(pb::InferenceTextStreamPart {
                text: String::new(),
                is_final: true,
            })
        }
        ModelEvent::ThinkingDelta(text) => {
            Response::ThinkingPart(pb::InferenceThinkingStreamPart {
                text,
                is_final: false,
                ..Default::default()
            })
        }
        ModelEvent::ThinkingEnd => Response::ThinkingPart(pb::InferenceThinkingStreamPart {
            text: String::new(),
            is_final: true,
            ..Default::default()
        }),
        ModelEvent::ThinkingSignature(signature) => {
            Response::ThinkingPart(pb::InferenceThinkingStreamPart {
                text: String::new(),
                signature: Some(signature),
                is_final: true,
                ..Default::default()
            })
        }
        ModelEvent::RedactedThinking(data) => {
            Response::ThinkingPart(pb::InferenceThinkingStreamPart {
                text: String::new(),
                redacted_data: Some(data),
                is_final: true,
                ..Default::default()
            })
        }
        ModelEvent::ToolCallStart {
            index,
            call_id,
            name,
        } => {
            tool_calls.insert(index, (call_id.clone(), name.clone(), String::new()));
            Response::ToolCallPart(pb::InferenceToolCallStreamPart {
                tool_call_id: call_id,
                tool_name: name,
                args: String::new(),
                is_complete: false,
                tool_index: i32::try_from(index).ok(),
            })
        }
        ModelEvent::ToolCallArgumentsDelta { index, delta } => {
            let (call_id, _, arguments) = tool_calls.get_mut(&index)?;
            arguments.push_str(&delta);
            Response::ToolCallPart(pb::InferenceToolCallStreamPart {
                tool_call_id: call_id.clone(),
                tool_name: String::new(),
                args: delta,
                is_complete: false,
                tool_index: i32::try_from(index).ok(),
            })
        }
        ModelEvent::ToolCallEnd { index } => {
            let (call_id, name, arguments) = tool_calls.remove(&index)?;
            Response::ToolCallPart(pb::InferenceToolCallStreamPart {
                tool_call_id: call_id,
                tool_name: name,
                args: arguments,
                is_complete: true,
                tool_index: i32::try_from(index).ok(),
            })
        }
        ModelEvent::Usage(usage) => Response::ExtendedUsage(pb::InferenceExtendedUsageInfo {
            input_tokens: count(usage.context_input_tokens.or(usage.input_tokens)),
            output_tokens: count(usage.output_tokens),
            cache_read_tokens: count(usage.cache_read_tokens),
            cache_write_tokens: count(usage.cache_write_tokens),
            max_tokens: count(context_window_tokens),
            reasoning_tokens: usage.reasoning_tokens.map(|tokens| count(Some(tokens))),
        }),
        ModelEvent::Start { model_call_id } => {
            Response::InvocationId(pb::InferenceInvocationIdInfo {
                invocation_id: model_call_id,
            })
        }
        ModelEvent::TextStart
        | ModelEvent::TextEnd
        | ModelEvent::ThinkingStart
        | ModelEvent::ProviderReplayState(_)
        | ModelEvent::Done(_) => return None,
    };
    Some(pb::InferenceStreamResponse {
        response: Some(response),
    })
}

fn count(value: Option<u64>) -> i32 {
    value.unwrap_or_default().min(i32::MAX as u64) as i32
}

fn invocation_error(output: &OutputHub, id: String, message: &str) {
    emit(
        output,
        pb::run_inference_server_message::Message::InvocationEnd(pb::RunInferenceInvocationEnd {
            invocation_id: id,
            error: Some(pb::RunInferenceInvocationError {
                code: 3,
                message: message.into(),
            }),
            ..Default::default()
        }),
    );
}

fn emit(output: &OutputHub, message: pb::run_inference_server_message::Message) {
    let message = pb::RunInferenceServerMessage {
        message: Some(message),
    };
    if let Ok(frame) = connect::encode_message(&message) {
        output.emit(frame);
    }
}

pub(crate) fn decode_append(data: &[u8]) -> Result<pb::RunInferenceClientMessage> {
    pb::RunInferenceClientMessage::decode(data).map_err(Error::from)
}

/// Identifies an unrouted `BidiAppend` first frame that starts a client-owned
/// `RunInference` stream rather than an `AgentService` run.
///
/// Both top-level client messages place `RunRequest` at field 1, and `RunRequest`
/// shares field 1 (wire type LEN) and field 3 (`model_id` at field 1). Plain string
/// `conversation_id` values make no format assumptions (such as UUID shape); instead,
/// we verify whether the frame fails `AgentClientMessage` decoding or lacks any
/// `AgentRunRequest`-specific message structure.
pub(crate) fn starts_run_inference(payload: &[u8]) -> bool {
    let Ok(pb::RunInferenceClientMessage {
        message: Some(pb::run_inference_client_message::Message::RunRequest(inference)),
    }) = decode_append(payload)
    else {
        return false;
    };
    if inference.conversation_id.is_empty()
        || !inference
            .requested_model
            .as_ref()
            .is_some_and(|model| !model.model_id.is_empty())
    {
        return false;
    }
    let Ok(agent::AgentClientMessage {
        message: Some(agent::agent_client_message::Message::RunRequest(agent)),
    }) = agent::AgentClientMessage::decode(payload)
    else {
        return true;
    };
    !looks_like_agent_run_request(&agent, &inference)
}

fn looks_like_agent_run_request(
    agent: &agent::AgentRunRequest,
    inference: &pb::RunInferenceRunRequest,
) -> bool {
    agent.requested_model.is_some()
        || agent
            .action
            .as_ref()
            .is_some_and(|action| *action != agent::ConversationAction::default())
        || agent
            .mcp_tools
            .as_ref()
            .is_some_and(|tools| !tools.mcp_tools.is_empty())
        || is_populated_conversation_state(agent.conversation_state.as_ref())
        || inference
            .conversation_id
            .bytes()
            .any(|byte| byte < 0x20 || byte == 0x7f)
}

fn is_populated_conversation_state(state: Option<&agent::ConversationStateStructure>) -> bool {
    let Some(state) = state else {
        return false;
    };
    let valid_mode = state.mode.filter(|mode| (0..=8).contains(mode));
    let baseline = agent::ConversationStateStructure {
        mode: state.mode,
        ..Default::default()
    };
    state != &baseline || valid_mode.is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        cursor::replay::decode_replay_state,
        model::{ModelRequest, ModelSpec, PromptSpec, ProviderReplayState},
        provider::ProviderStream,
    };

    struct EventProvider(Vec<ModelEvent>);

    impl Provider for EventProvider {
        fn stream(&self, _: ModelInvocation, _: CancellationToken) -> ProviderStream {
            Box::pin(futures_util::stream::iter(
                self.0.clone().into_iter().map(Ok),
            ))
        }
    }

    async fn messages(
        events: Vec<ModelEvent>,
        cancelled: bool,
    ) -> Vec<pb::run_inference_server_message::Message> {
        let output = Arc::new(OutputHub::default());
        let mut subscriber = output.subscribe();
        let cancellation = CancellationToken::new();
        if cancelled {
            cancellation.cancel();
        }
        serve_invocation(
            Arc::new(EventProvider(events)),
            output,
            Arc::new(Mutex::default()),
            cancellation,
            ModelInvocation {
                call_id: "test".into(),
                run_id: "run".into(),
                conversation_id: "conversation".into(),
                provider_call_index: 0,
                origin: CallOrigin::Run,
                request: ModelRequest {
                    model: ModelSpec::new("gemini-4-neon"),
                    prompt: PromptSpec {
                        instructions: String::new(),
                        tools: Vec::new(),
                    },
                    history: Vec::new(),
                },
            },
        )
        .await;
        let mut messages = Vec::new();
        while let Ok(encoded) = subscriber.try_recv() {
            for (_, frame) in connect::decode_frames(&encoded).unwrap() {
                messages.push(
                    pb::RunInferenceServerMessage::decode(frame)
                        .unwrap()
                        .message
                        .unwrap(),
                );
            }
        }
        messages
    }

    #[tokio::test]
    async fn gemini_replay_is_sent_in_a_cursor_reasoning_signature() {
        use pb::{inference_stream_response::Response, run_inference_server_message::Message};
        let example = ProviderReplayState {
            provider_kind: "gemini".into(),
            value: serde_json::json!({"parts":[{"text":"","thoughtSignature":"original"}],"tool_call_ids":[]}),
        };
        let sent = messages(
            vec![
                ModelEvent::ProviderReplayState(example.clone()),
                ModelEvent::Done(FinishReason::Stop),
            ],
            false,
        )
        .await;
        let signature = sent
            .iter()
            .find_map(|message| match message {
                Message::InvocationResponse(response) => {
                    match &response.response.as_ref()?.response {
                        Some(Response::ThinkingPart(part)) => part.signature.as_deref(),
                        _ => None,
                    }
                }
                _ => None,
            })
            .unwrap();
        assert_eq!(decode_replay_state(signature).unwrap(), example);
    }

    #[tokio::test]
    async fn gemini_length_preserves_text_without_sending_a_success_marker() {
        use pb::{inference_stream_response::Response, run_inference_server_message::Message};
        let sent = messages(
            vec![
                ModelEvent::TextDelta("partial".into()),
                ModelEvent::TextEnd,
                ModelEvent::Done(FinishReason::Length),
            ],
            false,
        )
        .await;
        let mut output_limit = false;
        for message in &sent {
            if let Message::InvocationResponse(response) = message {
                match response
                    .response
                    .as_ref()
                    .unwrap()
                    .response
                    .as_ref()
                    .unwrap()
                {
                    Response::TextPart(part) => {
                        assert_eq!(part.text, "partial");
                        assert!(!part.is_final);
                    }
                    Response::Error(error) => output_limit = error.is_output_token_limit_error,
                    _ => {}
                }
            }
        }
        assert!(output_limit);
        assert!(matches!(sent.last(), Some(Message::InvocationEnd(end)) if end.error.is_some()));
    }

    #[tokio::test]
    async fn cancelled_gemini_invocation_explicitly_closes_as_cancelled() {
        let sent = messages(Vec::new(), true).await;
        assert!(
            matches!(sent.last(), Some(pb::run_inference_server_message::Message::InvocationEnd(end)) if end.error.as_ref().is_some_and(|error| error.code == 1))
        );
    }

    #[tokio::test]
    async fn resume_boundaries_match_the_full_prefix_and_skip_pending_tools() {
        use crate::model::{
            ContentPart, ProjectedContent, ProjectedMessage, Role, ToolCallContent,
        };

        let store = Store::connect("sqlite::memory:").await.unwrap();
        let user_msg = |id: &str, text: &str| ProjectedMessage {
            message_id: id.into(),
            role: Role::User,
            content: ProjectedContent::Parts(vec![ContentPart::Text { text: text.into() }]),
        };
        let assistant_msg = |id: &str, text: &str| ProjectedMessage {
            message_id: id.into(),
            role: Role::Assistant,
            content: ProjectedContent::Assistant {
                text: text.into(),
                thinking: String::new(),
                replay_state: None,
                calls: Vec::new(),
            },
        };

        // Run 1: old conversation ends on plain assistant turn -> Continue inserted.
        let mut run1 = vec![user_msg("u1", "q"), assistant_msg("m1", "old reply")];
        apply_resume_boundaries(&store, "conv-1", &mut run1)
            .await
            .unwrap();
        assert_eq!(run1.len(), 3);
        assert_eq!(run1[2].message_id, "cursor:resume:1");

        // Run 2: Cursor appends a real user message -> boundary stays preserved before it.
        let mut run2 = vec![
            user_msg("u1", "q"),
            assistant_msg("m1", "old reply"),
            user_msg("u2", "follow-up"),
        ];
        apply_resume_boundaries(&store, "conv-1", &mut run2)
            .await
            .unwrap();
        assert_eq!(run2.len(), 4);
        assert_eq!(run2[..3], run1[..]);
        assert_eq!(run2[3].message_id, "u2");

        let mut fork = vec![
            user_msg("u1", "different question"),
            assistant_msg("m1", "old reply"),
            user_msg("u2", "follow-up"),
        ];
        apply_resume_boundaries(&store, "conv-1", &mut fork)
            .await
            .unwrap();
        assert_eq!(fork.len(), 3);

        // Pending tool call on an assistant turn does NOT trigger a Continue boundary.
        let mut pending_tool = vec![
            user_msg("u1", "q"),
            ProjectedMessage {
                message_id: "m_tool".into(),
                role: Role::Assistant,
                content: ProjectedContent::Assistant {
                    text: String::new(),
                    thinking: String::new(),
                    replay_state: None,
                    calls: vec![ToolCallContent {
                        index: 0,
                        call_id: "c1".into(),
                        name: "lookup".into(),
                        arguments: serde_json::json!({}),
                    }],
                },
            },
        ];
        pending_tool.push(assistant_msg("m2", "Still waiting"));
        apply_resume_boundaries(&store, "conv-2", &mut pending_tool)
            .await
            .unwrap();
        assert_eq!(pending_tool.len(), 3);
    }
}
