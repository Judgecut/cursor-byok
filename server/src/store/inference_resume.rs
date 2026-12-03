//! Persists continuation boundaries for Cursor-owned inference history.

use crate::Result;

use super::Store;

impl Store {
    pub(crate) async fn inference_resume_hashes(
        &self,
        conversation_id: &str,
    ) -> Result<Vec<Vec<u8>>> {
        let hashes = sqlx::query_scalar(
            "SELECT history_hash FROM inference_resume_boundaries WHERE conversation_id = ?",
        )
        .bind(conversation_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(hashes)
    }

    pub(crate) async fn record_inference_resume(
        &self,
        conversation_id: &str,
        history_hash: &[u8; 32],
    ) -> Result<()> {
        let _write = self.writes.lock().await;
        sqlx::query("INSERT INTO inference_resume_boundaries (conversation_id, history_hash) VALUES (?, ?) ON CONFLICT DO NOTHING")
            .bind(conversation_id)
            .bind(history_hash.as_slice())
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}
