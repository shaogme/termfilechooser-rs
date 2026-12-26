use std::{
    error::Error as StdError,
    fmt::{self, Display, Formatter},
    io::ErrorKind,
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ProtocolError {
    InvalidFrameLimit,
    EmptyFrame,
    FrameTooLarge { length: usize, limit: usize },
    TruncatedFrame,
    Io(ErrorKind),
    MalformedCbor(String),
    TrailingCborData,
    UnsupportedMajor { expected: u16, actual: u16 },
    UnsupportedMinor { supported: u16, actual: u16 },
    InvalidNonceLength,
    NonceMismatch,
    MismatchedRequestId,
    InvalidRequest,
    UnexpectedMessage,
    AlreadyComplete,
}

impl Display for ProtocolError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidFrameLimit => formatter.write_str("IPC frame limit is invalid"),
            Self::EmptyFrame => formatter.write_str("IPC frame is empty"),
            Self::FrameTooLarge { length, limit } => {
                write!(
                    formatter,
                    "IPC frame has {length} bytes; the limit is {limit}"
                )
            }
            Self::TruncatedFrame => formatter.write_str("IPC frame ended before it was complete"),
            Self::Io(kind) => write!(formatter, "IPC stream error: {kind}"),
            Self::MalformedCbor(detail) => write!(formatter, "invalid CBOR message: {detail}"),
            Self::TrailingCborData => formatter.write_str("IPC frame contains trailing CBOR data"),
            Self::UnsupportedMajor { expected, actual } => write!(
                formatter,
                "IPC protocol major version {actual} is unsupported; expected {expected}"
            ),
            Self::UnsupportedMinor { supported, actual } => write!(
                formatter,
                "IPC protocol minor version {actual} is newer than supported version {supported}"
            ),
            Self::InvalidNonceLength => {
                formatter.write_str("IPC session nonce has the wrong length")
            }
            Self::NonceMismatch => formatter.write_str("IPC session nonce does not match"),
            Self::MismatchedRequestId => {
                formatter.write_str("IPC message request ID does not match")
            }
            Self::InvalidRequest => formatter.write_str("IPC request model is invalid"),
            Self::UnexpectedMessage => formatter.write_str("IPC message arrived out of order"),
            Self::AlreadyComplete => formatter.write_str("IPC session already completed"),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProtocolErrorKind {
    Transport,
    Encoding,
    Version,
    Handshake,
    Request,
    State,
}

impl ProtocolError {
    pub fn kind(&self) -> ProtocolErrorKind {
        match self {
            Self::InvalidFrameLimit
            | Self::EmptyFrame
            | Self::FrameTooLarge { .. }
            | Self::TruncatedFrame
            | Self::Io(_) => ProtocolErrorKind::Transport,
            Self::MalformedCbor(_) | Self::TrailingCborData => ProtocolErrorKind::Encoding,
            Self::UnsupportedMajor { .. } | Self::UnsupportedMinor { .. } => {
                ProtocolErrorKind::Version
            }
            Self::InvalidNonceLength | Self::NonceMismatch | Self::MismatchedRequestId => {
                ProtocolErrorKind::Handshake
            }
            Self::InvalidRequest => ProtocolErrorKind::Request,
            Self::UnexpectedMessage | Self::AlreadyComplete => ProtocolErrorKind::State,
        }
    }
}

impl StdError for ProtocolError {}

#[cfg(test)]
mod tests {
    use std::io::ErrorKind;

    use super::ProtocolError;

    #[test]
    fn protocol_errors_keep_specific_categories() {
        assert_eq!(
            ProtocolError::TruncatedFrame.to_string(),
            "IPC frame ended before it was complete"
        );
        assert_eq!(
            ProtocolError::Io(ErrorKind::BrokenPipe).to_string(),
            "IPC stream error: broken pipe"
        );
    }

    #[test]
    fn protocol_errors_include_frame_limits_without_payload_data() {
        let error = ProtocolError::FrameTooLarge {
            length: 4097,
            limit: 4096,
        };
        assert_eq!(
            error.to_string(),
            "IPC frame has 4097 bytes; the limit is 4096"
        );
    }
}
