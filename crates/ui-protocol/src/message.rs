use serde::{Deserialize, Serialize};
use termfilechooser_domain::{PortalRequest, RequestId, SelectedFiles};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProtocolVersion {
    pub major: u16,
    pub minor: u16,
}

pub const CURRENT_PROTOCOL_VERSION: ProtocolVersion = ProtocolVersion { major: 1, minor: 0 };

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HelloMessage {
    pub version: ProtocolVersion,
    pub request_id: RequestId,
    #[serde(with = "serde_bytes")]
    pub nonce: Vec<u8>,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RequestMessage {
    pub request_id: RequestId,
    pub request: PortalRequest,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UiErrorCode {
    InvalidRequest,
    UnsupportedCapability,
    ManagerFailed,
    ProtocolMismatch,
    Internal,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UiResult {
    Selected(SelectedFiles),
    Cancelled,
    Failed(UiErrorCode),
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ResultMessage {
    pub request_id: RequestId,
    pub result: UiResult,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MessageKind {
    Hello,
    Request,
    Result,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(
    tag = "type",
    content = "payload",
    deny_unknown_fields,
    rename_all = "snake_case"
)]
pub enum Message {
    Hello(HelloMessage),
    Request(RequestMessage),
    Result(ResultMessage),
}

impl Message {
    pub fn kind(&self) -> MessageKind {
        match self {
            Self::Hello(_) => MessageKind::Hello,
            Self::Request(_) => MessageKind::Request,
            Self::Result(_) => MessageKind::Result,
        }
    }

    pub fn request_id(&self) -> &RequestId {
        match self {
            Self::Hello(message) => &message.request_id,
            Self::Request(message) => &message.request_id,
            Self::Result(message) => &message.request_id,
        }
    }
}

#[cfg(test)]
mod tests {
    use termfilechooser_domain::{
        LocalPath, PortalRequest, RequestId, RequestMode, RequestOptions,
    };

    use crate::FrameCodec;

    use super::{
        CURRENT_PROTOCOL_VERSION, HelloMessage, Message, MessageKind, RequestMessage,
        ResultMessage, UiErrorCode, UiResult,
    };

    #[test]
    fn message_models_retain_typed_outcomes() {
        let id = RequestId::from_bytes([0x2a; 16]);
        let hello = HelloMessage {
            version: CURRENT_PROTOCOL_VERSION,
            request_id: id.clone(),
            nonce: vec![7; 32],
        };
        let result = ResultMessage {
            request_id: id,
            result: UiResult::Failed(UiErrorCode::ManagerFailed),
        };
        assert_eq!(hello.nonce.len(), 32);
        assert_eq!(result.result, UiResult::Failed(UiErrorCode::ManagerFailed));
        assert_eq!(Message::Hello(hello.clone()).kind(), MessageKind::Hello);
        assert_eq!(Message::Result(result).request_id(), &hello.request_id);
    }

    #[test]
    fn local_path_message_field_remains_a_byte_path() {
        let path = LocalPath::from_bytes(vec![b'/', b't', b'm', b'p', b'/', 0xff]);
        assert_eq!(path.as_bytes(), &[b'/', b't', b'm', b'p', b'/', 0xff]);
        let id = RequestId::from_bytes([1; 16]);
        let message = Message::Request(RequestMessage {
            request_id: RequestId::from_bytes([1; 16]),
            request: PortalRequest {
                request_id: id,
                app_id: "test.app".to_owned(),
                parent_window: String::new(),
                title: "Choose".to_owned(),
                mode: RequestMode::OpenFile,
                options: RequestOptions {
                    accept_label: None,
                    modal: false,
                    multiple: false,
                    directory: false,
                    writable: false,
                    filters: Vec::new(),
                    current_filter: None,
                    choices: Vec::new(),
                    current_folder: Some(path),
                    current_name: None,
                    current_file: None,
                },
            },
        });
        let codec = FrameCodec::new(4096).expect("frame limit should be valid");
        let frame = codec.encode_frame(&message).expect("request should encode");
        assert!(codec.decode_frame(&frame).expect("request should decode") == message);
    }
}
