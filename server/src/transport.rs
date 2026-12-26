//! Keep rmcp's cancellation-safe writer and audit rejected frames before replying.
use futures_util::StreamExt;
use mcp_logging::{Event, Journal, Record, Status, Stream};
use rmcp::{
    RoleServer,
    model::{ErrorData, JsonRpcMessage},
    service::{RxJsonRpcMessage, TxJsonRpcMessage},
    transport::{
        Transport,
        async_rw::{AsyncRwTransport, DEFAULT_MAX_LINE_LENGTH},
    },
};
use std::{io, sync::Arc};
use tokio::io::{AsyncRead, AsyncWrite, Empty};
use tokio_util::codec::{FramedRead, LinesCodec, LinesCodecError};

pub struct Stdio<R, W: AsyncWrite> {
    input: FramedRead<R, LinesCodec>,
    writer: AsyncRwTransport<RoleServer, Empty, W>,
    log: Arc<dyn Journal>,
}

impl<R: AsyncRead, W: AsyncWrite + Unpin + Send + 'static> Stdio<R, W> {
    pub fn new(input: R, output: W, log: Arc<dyn Journal>) -> Self {
        Self {
            input: FramedRead::new(
                input,
                LinesCodec::new_with_max_length(DEFAULT_MAX_LINE_LENGTH),
            ),
            writer: AsyncRwTransport::new(tokio::io::empty(), output),
            log,
        }
    }
}

impl<R, W> Transport<RoleServer> for Stdio<R, W>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    type Error = io::Error;
    fn send(
        &mut self,
        item: TxJsonRpcMessage<RoleServer>,
    ) -> impl Future<Output = io::Result<()>> + Send + 'static {
        self.writer.send(item)
    }

    async fn receive(&mut self) -> Option<RxJsonRpcMessage<RoleServer>> {
        while let Some(line) = self.input.next().await {
            let (error, id) = match line {
                Ok(line) => match serde_json::from_str(&line) {
                    Ok(message) => return Some(message),
                    Err(_) => match serde_json::from_str::<serde_json::Value>(&line) {
                        Ok(value) => (
                            ErrorData::invalid_request("Invalid request", None),
                            serde_json::from_value(value["id"].clone()).ok(),
                        ),
                        Err(_) => (ErrorData::parse_error("Malformed JSON", None), None),
                    },
                },
                Err(LinesCodecError::MaxLineLengthExceeded) => {
                    (ErrorData::invalid_request("Message too large", None), None)
                }
                Err(LinesCodecError::Io(e)) if e.kind() == io::ErrorKind::InvalidData => {
                    (ErrorData::parse_error("Invalid UTF-8", None), None)
                }
                Err(_) => return None,
            };
            let mut r = Record::new(Event::ProtocolRejected);
            r.status = Some(Status::Denied);
            r.error_code = Some("PROTOCOL_ERROR");
            let _ = self.log.record(Stream::Audit, r);
            self.send(JsonRpcMessage::error(error, id)).await.ok()?;
        }
        None
    }
    async fn close(&mut self) -> io::Result<()> {
        self.writer.close().await
    }
}
