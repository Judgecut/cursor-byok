//! Carries provider replay state through Cursor's opaque signature fields.
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::Value;

use crate::{model::ProviderReplayState, Error, Result};

pub(super) const REPLAY_ENVELOPE_PREFIX: &str = "cursor-byok:v1:";

pub(super) fn encode_replay_state(replay_state: &ProviderReplayState) -> Result<String> {
    if replay_state.provider_kind == "cursor_opaque" {
        return replay_state
            .value
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| Error::Protocol("Cursor opaque replay state is not a string".into()));
    }
    Ok(format!(
        "{REPLAY_ENVELOPE_PREFIX}{}",
        STANDARD.encode(serde_json::to_vec(replay_state)?)
    ))
}

pub(super) fn decode_replay_state(signature: &str) -> Result<ProviderReplayState> {
    let Some(encoded) = signature.strip_prefix(REPLAY_ENVELOPE_PREFIX) else {
        return Ok(ProviderReplayState {
            provider_kind: "cursor_opaque".into(),
            value: Value::String(signature.into()),
        });
    };
    let bytes = STANDARD.decode(encoded).map_err(|error| {
        Error::Protocol(format!(
            "invalid Cursor BYOK replay envelope base64: {error}"
        ))
    })?;
    serde_json::from_slice(&bytes)
        .map_err(|error| Error::Protocol(format!("invalid Cursor BYOK replay envelope: {error}")))
}
