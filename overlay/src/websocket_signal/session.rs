use hbb_common::{
    futures_util::{stream::SplitSink, SinkExt},
    tokio::{
        self,
        net::TcpStream,
        sync::mpsc::{self, error::TrySendError},
    },
};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use tokio_tungstenite::WebSocketStream;
use tungstenite::Message;

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum SendError {
    Closed,
    Full,
}

pub(crate) enum OutboundFrame {
    Binary(Vec<u8>),
    Pong(Vec<u8>),
    Close,
}

pub(crate) struct Queues {
    control: mpsc::Receiver<OutboundFrame>,
    candidates: mpsc::Receiver<super::webrtc::Delivery>,
}

#[derive(Clone)]
pub(crate) struct WsWriteTransport {
    candidates: mpsc::Sender<super::webrtc::Delivery>,
    pub(crate) browser: bool,
    pub(crate) trusted_wss: bool,
    pub(crate) max_frame_bytes: usize,
    tx: mpsc::Sender<OutboundFrame>,
    closed: Arc<AtomicBool>,
    pub(crate) connection_id: u64,
}

impl WsWriteTransport {
    pub(super) fn channel(connection_id: u64, capacity: usize) -> (Self, Queues) {
        let (tx, control) = mpsc::channel(capacity);
        let (low, candidates) = mpsc::channel(capacity.min(16));
        (
            Self {
                tx,
                candidates: low,
                browser: false,
                trusted_wss: false,
                max_frame_bytes: 65_536,
                closed: Arc::new(AtomicBool::new(false)),
                connection_id,
            },
            Queues {
                control,
                candidates,
            },
        )
    }

    pub(super) fn send_ice(&self, frame: super::webrtc::Delivery) -> bool {
        !self.is_closed() && self.candidates.try_send(frame).is_ok()
    }

    pub(crate) fn send_binary(&self, bytes: Vec<u8>) -> Result<(), SendError> {
        self.try_send(OutboundFrame::Binary(bytes))
    }

    pub(crate) fn send_pong(&self, bytes: Vec<u8>) -> Result<(), SendError> {
        self.try_send(OutboundFrame::Pong(bytes))
    }

    fn try_send(&self, frame: OutboundFrame) -> Result<(), SendError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(SendError::Closed);
        }
        match self.tx.try_send(frame) {
            Ok(()) => Ok(()),
            Err(TrySendError::Closed(_)) => {
                self.closed.store(true, Ordering::Release);
                Err(SendError::Closed)
            }
            Err(TrySendError::Full(_)) => {
                self.closed.store(true, Ordering::Release);
                let _ = self.tx.try_send(OutboundFrame::Close);
                Err(SendError::Full)
            }
        }
    }

    pub(crate) fn close(&self) {
        if !self.closed.load(Ordering::Acquire) {
            if self.tx.try_send(OutboundFrame::Close).is_err() {
                self.closed.store(true, Ordering::Release);
            }
        }
    }

    pub(crate) fn abort(&self) {
        if !self.closed.swap(true, Ordering::AcqRel) {
            let _ = self.tx.try_send(OutboundFrame::Close);
        }
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }
}

pub(super) async fn writer_loop(
    mut sink: SplitSink<WebSocketStream<TcpStream>, Message>,
    mut rx: Queues,
    closed: WsWriteTransport,
) {
    loop {
        // A burst of candidates must never occupy a slot for an answer or heartbeat.
        let frame = tokio::select! {
            biased;
            frame = rx.control.recv() => match frame {
                Some(frame) => frame,
                None => break,
            },
            delivery = rx.candidates.recv() => match delivery {
                Some(delivery) => match delivery.into_bytes() {
                    Some(bytes) => OutboundFrame::Binary(bytes),
                    None => continue,
                },
                None => break,
            },
        };
        if closed.is_closed() && !matches!(frame, OutboundFrame::Close) {
            break;
        }
        let is_close = matches!(frame, OutboundFrame::Close);
        let result = match frame {
            OutboundFrame::Binary(bytes) => sink.send(Message::Binary(bytes.into())).await,
            OutboundFrame::Pong(bytes) => sink.send(Message::Pong(bytes.into())).await,
            OutboundFrame::Close => sink.send(Message::Close(None)).await,
        };
        if result.is_err() || closed.is_closed() || is_close {
            break;
        }
    }
    closed.closed.store(true, Ordering::Release);
    let _ = sink.close().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_queue_marks_slow_writer_closed() {
        let (transport, _rx) = WsWriteTransport::channel(7, 1);
        assert_eq!(transport.send_binary(vec![1]), Ok(()));
        assert_eq!(transport.send_binary(vec![2]), Err(SendError::Full));
        assert!(transport.is_closed());
    }
}
