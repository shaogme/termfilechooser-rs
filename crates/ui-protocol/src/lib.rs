//! Versioned IPC protocol shared by the daemon and UI helper.

mod error;
mod frame;
mod message;
mod session;

pub use error::{ProtocolError, ProtocolErrorKind};
pub use frame::{DEFAULT_MAX_FRAME_BYTES, FrameCodec};
pub use message::{
    CURRENT_PROTOCOL_VERSION, HelloMessage, Message, MessageKind, ProtocolVersion, RequestMessage,
    ResultMessage, UiErrorCode, UiResult,
};
pub use session::ProtocolSession;
