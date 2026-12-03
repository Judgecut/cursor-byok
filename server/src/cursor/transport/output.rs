//! Buffers, replays, broadcasts, and atomically closes downstream output.

use std::sync::Arc;

use bytes::Bytes;
use tokio::sync::{mpsc::error::TryRecvError, watch};
use tokio_util::sync::CancellationToken;

use crate::cursor::protocol::connect::{encode_error_end_stream, ConnectCode, ConnectStreamError};

const MAX_REPLAY_BYTES: usize = 32 * 1024 * 1024;

pub struct OutputHub {
    state: Arc<parking_lot::Mutex<OutputState>>,
    changed: watch::Sender<()>,
    closed: CancellationToken,
    max_bytes: usize,
}

pub(crate) enum EmitOutcome {
    Delivered,
    Closed,
    LimitReached,
}

pub struct OutputSubscription {
    state: Arc<parking_lot::Mutex<OutputState>>,
    changed: watch::Receiver<()>,
    next: usize,
}

#[derive(Default)]
struct OutputState {
    history: Vec<Bytes>,
    bytes: usize,
    closed: bool,
}

impl Default for OutputHub {
    fn default() -> Self {
        Self {
            state: Arc::default(),
            changed: watch::channel(()).0,
            closed: CancellationToken::new(),
            max_bytes: MAX_REPLAY_BYTES,
        }
    }
}

impl OutputHub {
    pub(crate) fn emit(&self, frame: Bytes) -> EmitOutcome {
        let mut state = self.state.lock();
        if state.closed {
            return EmitOutcome::Closed;
        }
        let size = frame.len().saturating_add(std::mem::size_of::<Bytes>());
        if size > self.max_bytes - state.bytes {
            state.history.push(
                encode_error_end_stream(&ConnectStreamError {
                    code: ConnectCode::ResourceExhausted,
                    message: "Cursor response replay buffer limit exceeded".into(),
                    details: Vec::new(),
                })
                .expect("static Connect error is serializable"),
            );
            state.closed = true;
            drop(state);
            self.closed.cancel();
            self.changed.send_replace(());
            return EmitOutcome::LimitReached;
        }
        state.bytes += size;
        state.history.push(frame);
        drop(state);
        self.changed.send_replace(());
        EmitOutcome::Delivered
    }

    pub fn subscribe(&self) -> OutputSubscription {
        OutputSubscription {
            state: self.state.clone(),
            changed: self.changed.subscribe(),
            next: 0,
        }
    }

    pub fn close(&self) -> bool {
        let mut state = self.state.lock();
        if state.closed {
            return false;
        }
        state.closed = true;
        drop(state);
        self.closed.cancel();
        self.changed.send_replace(());
        true
    }

    pub(crate) async fn wait_closed(&self) {
        self.closed.cancelled().await;
    }
}

impl Drop for OutputHub {
    fn drop(&mut self) {
        self.close();
    }
}

impl OutputSubscription {
    pub fn try_recv(&mut self) -> Result<Bytes, TryRecvError> {
        let state = self.state.lock();
        if let Some(frame) = state.history.get(self.next) {
            self.next += 1;
            Ok(frame.clone())
        } else if state.closed {
            Err(TryRecvError::Disconnected)
        } else {
            Err(TryRecvError::Empty)
        }
    }

    pub async fn recv(&mut self) -> Option<Bytes> {
        loop {
            match self.try_recv() {
                Ok(frame) => return Some(frame),
                Err(TryRecvError::Disconnected) => return None,
                Err(TryRecvError::Empty) => {
                    // After the last sender is dropped, the final state is still readable.
                    let _ = self.changed.changed().await;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cursor::protocol::connect::{decode_frames, END_STREAM_FLAG};

    #[tokio::test]
    async fn slow_and_late_subscribers_get_the_same_prefix_and_limit_error() {
        let frame = Bytes::from_static(b"complete frame");
        let mut hub = OutputHub::default();
        hub.max_bytes = frame.len() + std::mem::size_of::<Bytes>();
        let mut slow = hub.subscribe();
        assert!(matches!(hub.emit(frame.clone()), EmitOutcome::Delivered));
        assert!(matches!(
            hub.emit(Bytes::from_static(b"overflow")),
            EmitOutcome::LimitReached
        ));
        assert!(matches!(
            hub.emit(Bytes::from_static(b"later")),
            EmitOutcome::Closed
        ));
        for subscription in [&mut slow, &mut hub.subscribe()] {
            assert_eq!(subscription.recv().await, Some(frame.clone()));
            let terminal = subscription.recv().await.unwrap();
            let (flag, body) = decode_frames(&terminal).unwrap().pop().unwrap();
            assert_eq!(flag, END_STREAM_FLAG);
            let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(value["error"]["code"], "resource_exhausted");
            assert!(subscription.recv().await.is_none());
        }
    }
}
