//! Restores persisted continuation boundaries before dispatching Cursor inference.

use std::collections::HashSet;

use sha2::{Digest, Sha256};

use crate::{
    model::{ContentPart, ProjectedContent, ProjectedMessage, Role},
    store::Store,
    Result,
};

pub(super) const CONTINUE_TEXT: &str = "Continue.";

pub(super) async fn apply_resume_boundaries(
    store: &Store,
    conversation_id: &str,
    history: &mut Vec<ProjectedMessage>,
) -> Result<()> {
    let stored: HashSet<_> = store
        .inference_resume_hashes(conversation_id)
        .await?
        .into_iter()
        .collect();
    if stored.is_empty() && !history.last().is_some_and(is_plain_assistant) {
        return Ok(());
    }

    let mut prefix = Sha256::new();
    let mut pending_calls = HashSet::new();
    let mut boundaries = Vec::new();
    for (index, message) in history.iter().enumerate() {
        // Hash the original prefix, so a rollback or branch with the same last text cannot reuse its boundary.
        serde_json::to_writer(&mut prefix, message)?;
        prefix.update(b"\n");
        match &message.content {
            ProjectedContent::Assistant { calls, .. } => {
                pending_calls.extend(calls.iter().map(|call| call.call_id.as_str()))
            }
            ProjectedContent::ToolResult(result) => {
                pending_calls.remove(result.call_id.as_str());
            }
            ProjectedContent::Parts(_) => {}
        }
        if !pending_calls.is_empty() || !is_plain_assistant(message) {
            continue;
        }
        let hash: [u8; 32] = prefix.clone().finalize().into();
        let existing = stored.contains(hash.as_slice());
        if index + 1 == history.len() && !existing {
            store
                .record_inference_resume(conversation_id, &hash)
                .await?;
        }
        if existing || index + 1 == history.len() {
            boundaries.push(index);
        }
    }
    for index in boundaries.into_iter().rev() {
        history.insert(
            index + 1,
            ProjectedMessage {
                message_id: format!("cursor:resume:{index}"),
                role: Role::User,
                content: ProjectedContent::Parts(vec![ContentPart::Text {
                    text: CONTINUE_TEXT.into(),
                }]),
            },
        );
    }
    Ok(())
}

fn is_plain_assistant(message: &ProjectedMessage) -> bool {
    message.role == Role::Assistant
        && matches!(&message.content, ProjectedContent::Assistant { text, calls, .. } if !text.is_empty() && calls.is_empty())
}
