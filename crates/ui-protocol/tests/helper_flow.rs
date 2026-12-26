use std::{
    env::temp_dir,
    fs,
    os::unix::{fs::PermissionsExt, net::UnixStream as StdUnixStream},
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

use termfilechooser_backend::RequestSession;
use termfilechooser_domain::{
    LocalPath, PortalRequest, RequestId, RequestMode, RequestOptions, SelectedFiles,
};
use termfilechooser_ui_protocol::{
    CURRENT_PROTOCOL_VERSION, FrameCodec, HelloMessage, Message, ProtocolSession, RequestMessage,
    ResultMessage, UiResult,
};
use tokio::{io::duplex, net::UnixStream, spawn};

fn runtime_directory() -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock should be after unix epoch")
        .as_nanos();
    let path = temp_dir().join(format!("tfch-{stamp}"));
    fs::create_dir(&path).expect("runtime directory should be created");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700))
        .expect("runtime directory should be private");
    path
}

#[tokio::test]
async fn fake_ui_helper_completes_a_request_over_a_private_unix_session() {
    let id = RequestId::from_bytes([37; 16]);
    let nonce = [42; 32];
    let runtime = runtime_directory();
    let request_session = RequestSession::create(&runtime, id.clone())
        .expect("private runtime should create a request session");
    let listener = request_session
        .bind_listener()
        .expect("private listener should bind");
    let helper_stream = StdUnixStream::connect(request_session.socket_path())
        .expect("helper should connect to the private socket");
    let daemon_stream = request_session
        .accept_helper(&listener)
        .expect("same-user helper should pass peer checks");
    helper_stream
        .set_nonblocking(true)
        .expect("helper socket should become nonblocking");
    daemon_stream
        .set_nonblocking(true)
        .expect("daemon socket should become nonblocking");
    let mut daemon_stream = UnixStream::from_std(daemon_stream)
        .expect("daemon socket should join the asynchronous runtime");
    let mut helper_stream = UnixStream::from_std(helper_stream)
        .expect("helper socket should join the asynchronous runtime");
    drop(listener);
    let request = PortalRequest {
        request_id: id.clone(),
        app_id: "test.desktop".to_owned(),
        parent_window: "x11:0x1234".to_owned(),
        title: "Select a document".to_owned(),
        mode: RequestMode::OpenFile,
        options: RequestOptions {
            accept_label: Some("Open".to_owned()),
            modal: true,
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
    };
    let daemon_codec = FrameCodec::new(4096).expect("frame limit should be valid");
    let helper_codec = FrameCodec::new(4096).expect("frame limit should be valid");
    let helper_request = request.clone();
    let helper_id = id.clone();
    let helper = spawn(async move {
        helper_codec
            .write_message(
                &mut helper_stream,
                &Message::Hello(HelloMessage {
                    version: CURRENT_PROTOCOL_VERSION,
                    request_id: helper_id.clone(),
                    nonce: nonce.to_vec(),
                }),
            )
            .await
            .expect("helper hello should write");
        let request_message = helper_codec
            .read_message(&mut helper_stream)
            .await
            .expect("request should decode")
            .expect("daemon should send a request");
        assert!(
            request_message
                == Message::Request(RequestMessage {
                    request_id: helper_id.clone(),
                    request: helper_request,
                })
        );
        helper_codec
            .write_message(
                &mut helper_stream,
                &Message::Result(ResultMessage {
                    request_id: helper_id,
                    result: UiResult::Cancelled,
                }),
            )
            .await
            .expect("helper result should write");
    });
    let mut protocol_session = ProtocolSession::new(id.clone(), nonce);
    let hello = daemon_codec
        .read_message(&mut daemon_stream)
        .await
        .expect("hello should decode")
        .expect("helper should connect");
    protocol_session.accept(&hello).expect("hello should pass");
    let request_message = Message::Request(RequestMessage {
        request_id: id.clone(),
        request,
    });
    protocol_session
        .accept(&request_message)
        .expect("request model should pass");
    daemon_codec
        .write_message(&mut daemon_stream, &request_message)
        .await
        .expect("request should write");
    let result = daemon_codec
        .read_message(&mut daemon_stream)
        .await
        .expect("result should decode")
        .expect("helper should return a result");
    protocol_session
        .accept(&result)
        .expect("result should pass");
    assert!(protocol_session.is_complete());
    helper.await.expect("fake helper should finish");
    drop(daemon_stream);
    drop(request_session);
    fs::remove_dir_all(runtime).expect("runtime test directory should be removed");
}

#[tokio::test]
async fn writable_true_survives_a_helper_result_frame_round_trip() {
    let request_id = RequestId::from_bytes([63; 16]);
    let expected = Message::Result(ResultMessage {
        request_id,
        result: UiResult::Selected(SelectedFiles {
            paths: vec![LocalPath::new("/tmp/writable-selection.txt")],
            selected_filter: None,
            choices: Vec::new(),
            writable: Some(true),
        }),
    });
    let codec = FrameCodec::new(4096).expect("frame limit should be valid");
    let (mut writer, mut reader) = duplex(4096);

    codec
        .write_message(&mut writer, &expected)
        .await
        .expect("writable result should encode");
    let actual = codec
        .read_message(&mut reader)
        .await
        .expect("writable result should decode")
        .expect("writable result frame should be present");

    assert!(actual == expected);
}
