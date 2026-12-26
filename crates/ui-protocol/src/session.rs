use getrandom::{Error as RandomError, fill};
use termfilechooser_domain::{RequestId, RequestValidator};

use crate::{
    CURRENT_PROTOCOL_VERSION, HelloMessage, Message, ProtocolError, ProtocolVersion,
    RequestMessage, ResultMessage,
};

const NONCE_BYTES: usize = 32;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SessionPhase {
    AwaitHello,
    AwaitRequest,
    AwaitResult,
    Complete,
}

pub struct ProtocolSession {
    request_id: RequestId,
    nonce: [u8; NONCE_BYTES],
    phase: SessionPhase,
}

impl ProtocolSession {
    pub fn random(request_id: RequestId) -> Result<Self, RandomError> {
        let mut nonce = [0_u8; NONCE_BYTES];
        fill(&mut nonce)?;
        Ok(Self::new(request_id, nonce))
    }

    pub fn new(request_id: RequestId, nonce: [u8; NONCE_BYTES]) -> Self {
        Self {
            request_id,
            nonce,
            phase: SessionPhase::AwaitHello,
        }
    }

    pub fn accept(&mut self, message: &Message) -> Result<(), ProtocolError> {
        if self.phase == SessionPhase::Complete {
            return Err(ProtocolError::AlreadyComplete);
        }
        match (&self.phase, message) {
            (SessionPhase::AwaitHello, Message::Hello(hello)) => self.accept_hello(hello),
            (SessionPhase::AwaitRequest, Message::Request(request)) => self.accept_request(request),
            (SessionPhase::AwaitResult, Message::Result(result)) => self.accept_result(result),
            _ => Err(ProtocolError::UnexpectedMessage),
        }
    }

    pub fn is_complete(&self) -> bool {
        self.phase == SessionPhase::Complete
    }

    pub fn request_id(&self) -> &RequestId {
        &self.request_id
    }

    pub fn nonce(&self) -> [u8; NONCE_BYTES] {
        self.nonce
    }

    fn accept_hello(&mut self, hello: &HelloMessage) -> Result<(), ProtocolError> {
        self.ensure_request_id(&hello.request_id)?;
        Self::validate_version(hello.version)?;
        if hello.nonce.len() != NONCE_BYTES {
            return Err(ProtocolError::InvalidNonceLength);
        }
        if hello.nonce.as_slice() != self.nonce {
            return Err(ProtocolError::NonceMismatch);
        }
        self.phase = SessionPhase::AwaitRequest;
        Ok(())
    }

    fn accept_request(&mut self, request: &RequestMessage) -> Result<(), ProtocolError> {
        self.ensure_request_id(&request.request_id)?;
        self.ensure_request_id(&request.request.request_id)?;
        RequestValidator::validate(&request.request).map_err(|_| ProtocolError::InvalidRequest)?;
        self.phase = SessionPhase::AwaitResult;
        Ok(())
    }

    fn accept_result(&mut self, result: &ResultMessage) -> Result<(), ProtocolError> {
        self.ensure_request_id(&result.request_id)?;
        self.phase = SessionPhase::Complete;
        Ok(())
    }

    fn ensure_request_id(&self, request_id: &RequestId) -> Result<(), ProtocolError> {
        if request_id == &self.request_id {
            Ok(())
        } else {
            Err(ProtocolError::MismatchedRequestId)
        }
    }

    fn validate_version(version: ProtocolVersion) -> Result<(), ProtocolError> {
        if version.major != CURRENT_PROTOCOL_VERSION.major {
            return Err(ProtocolError::UnsupportedMajor {
                expected: CURRENT_PROTOCOL_VERSION.major,
                actual: version.major,
            });
        }
        if version.minor > CURRENT_PROTOCOL_VERSION.minor {
            return Err(ProtocolError::UnsupportedMinor {
                supported: CURRENT_PROTOCOL_VERSION.minor,
                actual: version.minor,
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use termfilechooser_domain::{PortalRequest, RequestId, RequestMode, RequestOptions};

    use crate::{
        CURRENT_PROTOCOL_VERSION, HelloMessage, Message, ProtocolError, ProtocolSession,
        ProtocolVersion, RequestMessage, ResultMessage, UiResult,
    };

    fn request(id: RequestId) -> PortalRequest {
        PortalRequest {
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
                current_folder: None,
                current_name: None,
                current_file: None,
            },
        }
    }

    fn hello(id: RequestId, version: ProtocolVersion, nonce: Vec<u8>) -> Message {
        Message::Hello(HelloMessage {
            version,
            request_id: id,
            nonce,
        })
    }

    #[test]
    fn protocol_session_accepts_one_complete_ordered_exchange() {
        let id = RequestId::from_bytes([6; 16]);
        let nonce = [11; 32];
        let mut session = ProtocolSession::new(id.clone(), nonce);
        assert!(!session.is_complete());
        session
            .accept(&hello(id.clone(), CURRENT_PROTOCOL_VERSION, nonce.to_vec()))
            .expect("hello should pass");
        session
            .accept(&Message::Request(RequestMessage {
                request_id: id.clone(),
                request: request(id.clone()),
            }))
            .expect("request should pass");
        session
            .accept(&Message::Result(ResultMessage {
                request_id: id,
                result: UiResult::Cancelled,
            }))
            .expect("cancel should pass");
        assert!(session.is_complete());
    }

    #[test]
    fn random_protocol_session_exposes_one_nonce_for_the_helper_handshake() {
        let id = RequestId::random().expect("request ID should be available");
        let session = ProtocolSession::random(id.clone()).expect("nonce should be available");
        assert_eq!(session.request_id(), &id);
        assert_eq!(session.nonce().len(), 32);
    }

    #[test]
    fn protocol_session_rejects_version_request_id_and_nonce_mismatches() {
        let id = RequestId::from_bytes([7; 16]);
        let mut session = ProtocolSession::new(id.clone(), [12; 32]);
        assert_eq!(
            session.accept(&hello(
                id.clone(),
                ProtocolVersion { major: 2, minor: 0 },
                vec![12; 32],
            )),
            Err(ProtocolError::UnsupportedMajor {
                expected: 1,
                actual: 2,
            })
        );
        assert_eq!(
            session.accept(&hello(id.clone(), CURRENT_PROTOCOL_VERSION, vec![1; 32])),
            Err(ProtocolError::NonceMismatch)
        );
        assert_eq!(
            session.accept(&hello(
                RequestId::from_bytes([8; 16]),
                CURRENT_PROTOCOL_VERSION,
                vec![12; 32]
            )),
            Err(ProtocolError::MismatchedRequestId)
        );
    }

    #[test]
    fn protocol_session_rejects_repeated_or_out_of_order_messages() {
        let id = RequestId::from_bytes([9; 16]);
        let nonce = [13; 32];
        let mut session = ProtocolSession::new(id.clone(), nonce);
        let request_message = Message::Request(RequestMessage {
            request_id: id.clone(),
            request: request(id.clone()),
        });
        assert_eq!(
            session.accept(&request_message),
            Err(ProtocolError::UnexpectedMessage)
        );
        session
            .accept(&hello(id.clone(), CURRENT_PROTOCOL_VERSION, nonce.to_vec()))
            .expect("hello should pass");
        assert_eq!(session.accept(&request_message), Ok(()));
        assert_eq!(
            session.accept(&request_message),
            Err(ProtocolError::UnexpectedMessage)
        );
        session
            .accept(&Message::Result(ResultMessage {
                request_id: id,
                result: UiResult::Cancelled,
            }))
            .expect("result should pass");
        assert_eq!(
            session.accept(&request_message),
            Err(ProtocolError::AlreadyComplete)
        );
    }
}
