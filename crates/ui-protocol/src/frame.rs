use std::{
    io::{self, Cursor, ErrorKind},
    mem::size_of,
};

use ciborium::{de::from_reader, ser::into_writer};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::{Message, ProtocolError};

pub const DEFAULT_MAX_FRAME_BYTES: usize = 1_048_576;

pub struct FrameCodec {
    max_frame_bytes: usize,
}

impl FrameCodec {
    pub fn new(max_frame_bytes: usize) -> Result<Self, ProtocolError> {
        if max_frame_bytes == 0 || max_frame_bytes > u32::MAX as usize {
            return Err(ProtocolError::InvalidFrameLimit);
        }
        Ok(Self { max_frame_bytes })
    }

    pub fn default_limit() -> Self {
        Self {
            max_frame_bytes: DEFAULT_MAX_FRAME_BYTES,
        }
    }

    pub fn max_frame_bytes(&self) -> usize {
        self.max_frame_bytes
    }

    pub fn encode_frame(&self, message: &Message) -> Result<Vec<u8>, ProtocolError> {
        let mut payload = Vec::new();
        into_writer(message, &mut payload)
            .map_err(|error| ProtocolError::MalformedCbor(error.to_string()))?;
        self.frame_payload(payload)
    }

    pub fn decode_payload(&self, payload: &[u8]) -> Result<Message, ProtocolError> {
        if payload.is_empty() {
            return Err(ProtocolError::EmptyFrame);
        }
        if payload.len() > self.max_frame_bytes {
            return Err(ProtocolError::FrameTooLarge {
                length: payload.len(),
                limit: self.max_frame_bytes,
            });
        }
        let mut reader = Cursor::new(payload);
        let message: Message = from_reader(&mut reader)
            .map_err(|error| ProtocolError::MalformedCbor(error.to_string()))?;
        if reader.position() as usize != payload.len() {
            return Err(ProtocolError::TrailingCborData);
        }
        Ok(message)
    }

    pub fn decode_frame(&self, frame: &[u8]) -> Result<Message, ProtocolError> {
        if frame.len() < size_of::<u32>() {
            return Err(ProtocolError::TruncatedFrame);
        }
        let mut prefix = [0_u8; 4];
        prefix.copy_from_slice(&frame[..size_of::<u32>()]);
        let payload_length = u32::from_be_bytes(prefix) as usize;
        if payload_length == 0 {
            return Err(ProtocolError::EmptyFrame);
        }
        if payload_length > self.max_frame_bytes {
            return Err(ProtocolError::FrameTooLarge {
                length: payload_length,
                limit: self.max_frame_bytes,
            });
        }
        let frame_length = size_of::<u32>() + payload_length;
        if frame.len() < frame_length {
            return Err(ProtocolError::TruncatedFrame);
        }
        if frame.len() > frame_length {
            return Err(ProtocolError::TrailingCborData);
        }
        self.decode_payload(&frame[size_of::<u32>()..])
    }

    pub async fn read_message<R>(&self, reader: &mut R) -> Result<Option<Message>, ProtocolError>
    where
        R: AsyncRead + Unpin,
    {
        let mut prefix = [0_u8; 4];
        let first_read = reader
            .read(&mut prefix[..1])
            .await
            .map_err(|error| ProtocolError::Io(error.kind()))?;
        if first_read == 0 {
            return Ok(None);
        }
        reader
            .read_exact(&mut prefix[1..])
            .await
            .map_err(Self::read_error)?;
        let payload_length = u32::from_be_bytes(prefix) as usize;
        if payload_length == 0 {
            return Err(ProtocolError::EmptyFrame);
        }
        if payload_length > self.max_frame_bytes {
            return Err(ProtocolError::FrameTooLarge {
                length: payload_length,
                limit: self.max_frame_bytes,
            });
        }
        let mut payload = vec![0_u8; payload_length];
        reader
            .read_exact(&mut payload)
            .await
            .map_err(Self::read_error)?;
        self.decode_payload(&payload).map(Some)
    }

    pub async fn write_message<W>(
        &self,
        writer: &mut W,
        message: &Message,
    ) -> Result<(), ProtocolError>
    where
        W: AsyncWrite + Unpin,
    {
        let frame = self.encode_frame(message)?;
        writer
            .write_all(&frame)
            .await
            .map_err(|error| ProtocolError::Io(error.kind()))
    }

    fn frame_payload(&self, payload: Vec<u8>) -> Result<Vec<u8>, ProtocolError> {
        if payload.is_empty() {
            return Err(ProtocolError::EmptyFrame);
        }
        if payload.len() > self.max_frame_bytes {
            return Err(ProtocolError::FrameTooLarge {
                length: payload.len(),
                limit: self.max_frame_bytes,
            });
        }
        let length = u32::try_from(payload.len()).map_err(|_| ProtocolError::InvalidFrameLimit)?;
        let mut frame = Vec::with_capacity(size_of::<u32>() + payload.len());
        frame.extend_from_slice(&length.to_be_bytes());
        frame.extend_from_slice(&payload);
        Ok(frame)
    }

    fn read_error(error: io::Error) -> ProtocolError {
        if error.kind() == ErrorKind::UnexpectedEof {
            ProtocolError::TruncatedFrame
        } else {
            ProtocolError::Io(error.kind())
        }
    }
}

impl Default for FrameCodec {
    fn default() -> Self {
        Self::default_limit()
    }
}

#[cfg(test)]
mod tests {
    use ciborium::ser::into_writer;
    use serde::Serialize;
    use termfilechooser_domain::RequestId;
    use tokio::{
        io::{AsyncWriteExt, duplex},
        spawn,
    };

    use crate::{
        CURRENT_PROTOCOL_VERSION, FrameCodec, HelloMessage, Message, ProtocolError, ProtocolVersion,
    };

    fn hello(id: RequestId) -> Message {
        Message::Hello(HelloMessage {
            version: CURRENT_PROTOCOL_VERSION,
            request_id: id,
            nonce: vec![8; 32],
        })
    }

    #[test]
    fn cbor_payload_round_trips_and_frame_length_is_big_endian() {
        let codec = FrameCodec::new(4096).expect("frame limit should be valid");
        let message = hello(RequestId::from_bytes([9; 16]));
        let frame = codec.encode_frame(&message).expect("message should encode");
        let payload_length = u32::from_be_bytes(frame[..4].try_into().expect("four-byte prefix"));
        assert_eq!(payload_length as usize, frame.len() - 4);
        assert!(codec.decode_frame(&frame).expect("message should decode") == message);
    }

    #[test]
    fn oversized_payload_is_rejected_before_message_decoding() {
        let codec = FrameCodec::new(8).expect("frame limit should be valid");
        let frame = [0, 0, 0, 9];
        assert!(matches!(
            codec.decode_frame(&frame),
            Err(ProtocolError::FrameTooLarge {
                length: 9,
                limit: 8,
            })
        ));
    }

    #[test]
    fn truncated_and_empty_frames_are_rejected() {
        let codec = FrameCodec::new(32).expect("frame limit should be valid");
        assert!(matches!(
            codec.decode_frame(&[0, 0, 0]),
            Err(ProtocolError::TruncatedFrame)
        ));
        assert!(matches!(
            codec.decode_frame(&[0, 0, 0, 0]),
            Err(ProtocolError::EmptyFrame)
        ));
    }

    #[test]
    fn unknown_message_fields_and_trailing_cbor_are_rejected() {
        #[derive(Serialize)]
        struct HelloPayload {
            version: ProtocolVersion,
            request_id: RequestId,
            #[serde(with = "serde_bytes")]
            nonce: Vec<u8>,
            unexpected_required_field: bool,
        }

        #[derive(Serialize)]
        struct ExtraFieldMessage {
            #[serde(rename = "type")]
            kind: &'static str,
            payload: HelloPayload,
        }

        let codec = FrameCodec::new(4096).expect("frame limit should be valid");
        let message = ExtraFieldMessage {
            kind: "hello",
            payload: HelloPayload {
                version: CURRENT_PROTOCOL_VERSION,
                request_id: RequestId::from_bytes([10; 16]),
                nonce: vec![8; 32],
                unexpected_required_field: true,
            },
        };
        let mut payload = Vec::new();
        into_writer(&message, &mut payload).expect("unknown-field message should encode");
        assert!(matches!(
            codec.decode_payload(&payload),
            Err(ProtocolError::MalformedCbor(_))
        ));
        let valid = hello(RequestId::from_bytes([11; 16]));
        let mut frame = codec.encode_frame(&valid).expect("message should encode");
        frame.push(0);
        assert!(matches!(
            codec.decode_frame(&frame),
            Err(ProtocolError::TrailingCborData)
        ));
    }

    #[tokio::test]
    async fn read_message_handles_fragmented_prefix_and_payload() {
        let codec = FrameCodec::new(4096).expect("frame limit should be valid");
        let expected = hello(RequestId::from_bytes([4; 16]));
        let frame = codec
            .encode_frame(&expected)
            .expect("message should encode");
        let (mut writer, mut reader) = duplex(1);
        let writing = spawn(async move {
            for byte in frame {
                writer.write_all(&[byte]).await.expect("byte should write");
            }
        });
        assert!(
            codec
                .read_message(&mut reader)
                .await
                .expect("message should decode")
                == Some(expected)
        );
        writing.await.expect("writer task should finish");
    }

    #[tokio::test]
    async fn read_message_handles_coalesced_frames() {
        let codec = FrameCodec::new(4096).expect("frame limit should be valid");
        let first = hello(RequestId::from_bytes([1; 16]));
        let second = hello(RequestId::from_bytes([2; 16]));
        let mut combined = codec.encode_frame(&first).expect("first should encode");
        combined.extend_from_slice(&codec.encode_frame(&second).expect("second should encode"));
        let (mut writer, mut reader) = duplex(4096);
        writer
            .write_all(&combined)
            .await
            .expect("frames should write");
        assert!(
            codec
                .read_message(&mut reader)
                .await
                .expect("first should decode")
                == Some(first)
        );
        assert!(
            codec
                .read_message(&mut reader)
                .await
                .expect("second should decode")
                == Some(second)
        );
    }
}
