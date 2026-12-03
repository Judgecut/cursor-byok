//! Reads Gemini SSE segments and resumes from committed checkpoints.
use async_stream::try_stream;
use bytes::Bytes;
use eventsource_stream::Eventsource;
use futures_util::{stream, Stream, StreamExt};
use serde_json::Value;
use tokio::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

use crate::{config::ProviderConfig, Error, Result};

use super::super::{
    attempt::{send_once, Attempt},
    map_sse_error, CallRecorder,
};

const MAX_CONTINUATIONS: usize = 64;
const MAX_RECOVERIES: usize = 2;
const MAX_JSON_RESPONSE_BYTES: usize = 1024 * 1024;
const MAX_PENDING_BYTES: usize = 32 * 1024 * 1024;
const TERMINAL_DRAIN_WINDOW: Duration = Duration::from_secs(2);

pub(super) enum Frame {
    Data { status: u16, value: Value },
    SegmentEnd,
}

pub(super) fn frames(
    client: reqwest::Client,
    config: ProviderConfig,
    recorder: Option<CallRecorder>,
    cancellation: CancellationToken,
    mut body: Value,
) -> impl Stream<Item = Result<Frame>> {
    try_stream! {
        let mut checkpoint = None::<String>;
        let mut recoveries = 0;
        for segment in 0..=MAX_CONTINUATIONS
        {
            let sent = checkpoint.clone();
            if let Some(token) = &sent
            {
                body["continuationToken"] = token.clone().into();
            }
            let attempt = send_once("Gemini", || client.post(&config.request_url).header("x-goog-api-key", &config.api_key).headers(config.custom_headers.clone()).json(&body), &cancellation, recorder.as_ref()).await?;
            let Attempt::Response(response) = attempt else { return };
            let status = response.status().as_u16();
            let incoming = response_values(response, recorder.clone());
            futures_util::pin_mut!(incoming);
            let mut pending = Vec::new();
            let mut pending_bytes = 0usize;
            let mut terminal = false;
            let mut terminal_deadline = None;
            let mut needs_continuation = false;
            let mut continuation = None;
            let mut transport_error = None;
            while let Some(value) = tokio::select! {
                biased;
                _ = cancellation.cancelled() => return,
                _ = wait_for_terminal_deadline(terminal_deadline) => None,
                value = incoming.next() => value,
            }
            {
                let (value, wire_bytes) = match value
                {
                    Ok(value) => value,
                    Err(error) =>
                    {
                        transport_error = Some(error);
                        break;
                    }
                };
                let candidate = value.pointer("/candidates/0");
                let reason = candidate.and_then(|candidate| candidate.get("finishReason")).and_then(Value::as_str).filter(|reason| !matches!(*reason, "" | "FINISH_REASON_UNSPECIFIED"));
                let token = candidate.and_then(|candidate| candidate.get("continuationToken")).and_then(Value::as_str).filter(|token| !token.is_empty());
                let failed = reason.is_some_and(|reason| !matches!(reason, "STOP" | "MAX_TOKENS" | "CONTINUATION"))
                    || value.get("error").is_some_and(|error| !error.is_null())
                    || matches!(value.get("type").and_then(Value::as_str), Some("error" | "response.failed"))
                    || value.pointer("/promptFeedback/blockReason").and_then(Value::as_str).is_some_and(|reason| reason != "BLOCK_REASON_UNSPECIFIED");
                if failed
                {
                    needs_continuation = false;
                    continuation = None;
                }
                else if !terminal && reason == Some("CONTINUATION")
                {
                    needs_continuation = true;
                    continuation = token.filter(|token| Some(*token) != sent.as_deref()).map(str::to_owned);
                }
                if !terminal && reason.is_some()
                {
                    terminal_deadline = Some(Instant::now() + TERMINAL_DRAIN_WINDOW);
                }
                terminal |= reason.is_some() || failed;
                let committed = token.filter(|token| Some(*token) != checkpoint.as_deref());
                if terminal || committed.is_some() || checkpoint.is_none()
                {
                    if let Some(token) = committed
                    {
                        checkpoint = Some(token.to_owned());
                        recoveries = 0;
                    }
                    for value in pending.drain(..)
                    {
                        yield Frame::Data { status, value };
                    }
                    pending_bytes = 0;
                    yield Frame::Data { status, value };
                }
                else
                {
                    pending_bytes = pending_bytes.saturating_add(wire_bytes).saturating_add(std::mem::size_of::<Value>());
                    if pending_bytes > MAX_PENDING_BYTES
                    {
                        Err(Error::Provider("Gemini uncommitted response exceeds the replay buffer limit".into()))?;
                    }
                    pending.push(value);
                }
                if failed
                {
                    break;
                }
            }
            yield Frame::SegmentEnd;
            if let Some(token) = continuation
            {
                checkpoint = Some(token);
            }
            else if needs_continuation
            {
                Err(Error::Provider("Gemini continuation has a missing or unchanged token".into()))?;
            }
            else if terminal
            {
                if let Some(error) = transport_error.filter(|error| !recoverable(error))
                {
                    Err(error)?;
                }
                return;
            }
            else if checkpoint.is_some() && recoveries < MAX_RECOVERIES && transport_error.as_ref().is_none_or(recoverable)
            {
                // Only committed frames reached the consumer. Discard the rest before resuming.
                recoveries += 1;
            }
            else
            {
                Err(transport_error.unwrap_or_else(|| Error::Provider("Gemini stream ended without a finish reason".into())))?;
            }
            if segment == MAX_CONTINUATIONS
            {
                Err(Error::Provider("Gemini continuation limit exceeded".into()))?;
            }
        }
    }
}

async fn wait_for_terminal_deadline(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

fn recoverable(error: &Error) -> bool {
    matches!(error, Error::Http(_) | Error::Io(_))
}

fn response_values(
    response: reqwest::Response,
    recorder: Option<CallRecorder>,
) -> impl Stream<Item = Result<(Value, usize)>> {
    try_stream! {
        let status = response.status().as_u16();
        let chunks = response.bytes_stream().then(move |chunk| {
            let recorder = recorder.clone();
            async move {
                let chunk = chunk?;
                if let Some(recorder) = recorder
                {
                    recorder.response_chunk(&chunk).await?;
                }
                Ok::<_, Error>(chunk)
            }
        });
        futures_util::pin_mut!(chunks);
        let mut first = Vec::new();
        let mut initial_byte = None;
        while let Some(chunk) = chunks.next().await
        {
            first.extend_from_slice(&chunk?);
            if first.len() < 3 && [0xef, 0xbb, 0xbf].starts_with(&first)
            {
                continue;
            }
            let probe = first.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&first);
            if let Some(first_byte) = probe.iter().find(|byte| !byte.is_ascii_whitespace())
            {
                initial_byte = Some(*first_byte);
                break;
            }
            if first.len() > MAX_JSON_RESPONSE_BYTES
            {
                Err(Error::Provider("Gemini response has no data".into()))?;
            }
        }
        if initial_byte == Some(b'<')
        {
            Err(Error::Upstream { status: Some(status), code: None, message: "Gemini streaming endpoint returned HTML".into() })?;
        }
        if matches!(initial_byte, Some(b'{' | b'['))
        {
            if first.len() > MAX_JSON_RESPONSE_BYTES
            {
                Err(Error::Provider("Gemini non-event response is too large".into()))?;
            }
            while let Some(chunk) = chunks.next().await
            {
                let chunk = chunk?;
                if first.len().saturating_add(chunk.len()) > MAX_JSON_RESPONSE_BYTES
                {
                    Err(Error::Provider("Gemini non-event response is too large".into()))?;
                }
                first.extend_from_slice(&chunk);
            }
            let value: Value = serde_json::from_slice(first.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&first))?;
            if value.get("error").is_none_or(Value::is_null)
            {
                Err(Error::Upstream { status: Some(status), code: None, message: "Gemini streaming endpoint returned ordinary JSON without an error".into() })?;
            }
            yield (value, first.len());
            return;
        }
        let events = stream::iter([Ok(Bytes::from(first))]).chain(chunks).eventsource();
        futures_util::pin_mut!(events);
        while let Some(event) = events.next().await
        {
            let event = event.map_err(|error| map_sse_error("Gemini", error))?;
            yield (serde_json::from_str(&event.data)?, event.data.len());
        }
    }
}
