//! Bounded TCP and WebSocket forwarding. A full write window must not hide traffic
//! received through the same socket in the opposite direction.
use super::{fleet_node::paths::Leg, Bytes, BytesMut, Error, FramedStream, StreamTrait, TcpStream};
use hbb_common::futures_util::Sink;
use std::{
    future::{pending, poll_fn, Future},
    pin::Pin,
    task::{ready, Context, Poll},
};
use tokio_tungstenite::{tungstenite::Message, WebSocketStream};

type Ws = WebSocketStream<TcpStream>;

pub(super) enum Event {
    Input(Option<Result<BytesMut, Error>>),
    Flushed,
}

/// At most one application frame per direction. The select loop disables
/// reads from the source until the destination has flushed this frame.
pub(super) struct Delivery {
    pub len: usize,
    ping: bool,
    pub eof: bool,
    data: Option<Bytes>,
}

impl Delivery {
    pub fn new(data: Bytes, ping: bool) -> Self {
        Self {
            len: data.len(),
            data: Some(data),
            ping,
            eof: false,
        }
    }

    pub(super) fn poll_tcp(
        &mut self,
        stream: &mut FramedStream,
        cx: &mut Context<'_>,
    ) -> Poll<std::io::Result<()>> {
        // Keep the selected BytesCodec: raw for TCP pairs, framed for mixed.
        // HBBR constructs FramedStream::from with no encryption or send timer.
        let mut sink = Pin::new(&mut **stream);
        if self.data.is_some() {
            ready!(sink.as_mut().poll_ready(cx))?;
            let data = self.data.take().expect("frame is queued");
            sink.as_mut().start_send(data)?;
        }
        sink.poll_flush(cx)
    }

    pub(super) fn poll_ws(
        &mut self,
        stream: &mut Ws,
        cx: &mut Context<'_>,
    ) -> Poll<std::io::Result<()>> {
        self.poll(Pin::new(stream), cx).map_err(Error::other)
    }

    fn poll(
        &mut self,
        mut ws: Pin<&mut Ws>,
        cx: &mut Context<'_>,
    ) -> Poll<Result<(), tungstenite::Error>> {
        // The other arm may win select! after Pending. Remember every
        // successful start_send so neither Ping nor payload is replayed.
        if self.ping {
            ready!(ws.as_mut().poll_ready(cx))?;
            ws.as_mut().start_send(Message::Ping(Bytes::new()))?;
            self.ping = false;
        }
        if self.data.is_some() {
            ready!(ws.as_mut().poll_ready(cx))?;
            let data = self.data.take().expect("frame is queued");
            ws.as_mut().start_send(Message::Binary(data))?;
        }
        ws.poll_flush(cx)
    }
}

pub(super) async fn event<T: StreamTrait + ?Sized>(
    socket: &mut T,
    leg: &mut Leg,
    output: &mut Option<Delivery>,
    readable: bool,
) -> std::io::Result<Event> {
    let Some(frame) = output else {
        if !readable {
            return pending().await;
        }
        return Ok(Event::Input(socket.recv(Some(leg)).await));
    };
    poll_fn(|cx| {
        if let Poll::Ready(result) = socket.poll_delivery(frame, cx) {
            return Poll::Ready(result.map(|_| Event::Flushed));
        }
        if !readable || frame.eof {
            return Poll::Pending;
        }
        // Both decoders retain their read state across select! cancellation.
        // A half-close must not discard bytes already queued to this socket.
        match Future::poll(socket.recv(Some(leg)).as_mut(), cx) {
            Poll::Ready(None) => {
                frame.eof = true;
                Poll::Pending
            }
            Poll::Ready(input) => Poll::Ready(Ok(Event::Input(input))),
            Poll::Pending => Poll::Pending,
        }
    })
    .await
}
