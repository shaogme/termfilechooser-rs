use std::{
    env,
    ffi::OsString,
    fs::OpenOptions,
    io::{self, Error, ErrorKind, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use termfilechooser_domain::PortalRequest;
use termfilechooser_ui_protocol::{
    FrameCodec, Message, ProtocolSession, RequestMessage, ResultMessage, UiErrorCode, UiResult,
};
use tokio::{
    net::{UnixListener, UnixStream},
    process::{Child, Command},
    time::timeout,
};

use crate::{RequestExecutor, RequestFuture, RequestSession};

pub struct TerminalExecutorOptions {
    pub launcher: Vec<String>,
    pub title_format: String,
    pub ui_path: PathBuf,
    pub runtime_subdir: String,
    pub request_start_timeout: Duration,
    pub interaction_timeout: Option<Duration>,
    pub ipc_timeout: Duration,
    pub max_frame_bytes: usize,
}

#[derive(Clone)]
pub struct TerminalExecutor {
    options: Arc<TerminalExecutorOptions>,
}

pub(super) struct LauncherContext<'a> {
    ui_path: &'a Path,
    session: &'a str,
    title: &'a str,
}

pub(super) struct TerminalCommand {
    executable: OsString,
    arguments: Vec<OsString>,
}

impl TerminalExecutor {
    pub fn new(options: TerminalExecutorOptions) -> Self {
        Self {
            options: Arc::new(options),
        }
    }

    async fn execute_request(&self, request: PortalRequest) -> Result<UiResult, ()> {
        let runtime_directory = env::var_os("XDG_RUNTIME_DIR").ok_or(())?;
        let session = RequestSession::create_with_subdir(
            PathBuf::from(runtime_directory),
            &self.options.runtime_subdir,
            request.request_id.clone(),
        )
        .map_err(|_| ())?;
        let std_listener = session.bind_listener().map_err(|_| ())?;
        let listener = UnixListener::from_std(std_listener).map_err(|_| ())?;
        let mut protocol = ProtocolSession::random(request.request_id.clone()).map_err(|_| ())?;
        Self::write_nonce(session.directory(), &protocol.nonce()).map_err(|_| ())?;
        let terminal = self.spawn_terminal(&request)?;
        let connection = timeout(self.options.request_start_timeout, listener.accept())
            .await
            .map_err(|_| ())?
            .map_err(|_| ())?;
        let (stream, _) = connection;
        session.validate_helper_stream(&stream).map_err(|_| ())?;
        let outcome = self
            .exchange_with_helper(&mut protocol, stream, request)
            .await?;
        drop(terminal);
        Ok(outcome)
    }

    fn spawn_terminal(&self, request: &PortalRequest) -> Result<Child, ()> {
        let title =
            Self::display_title(&format!("{}: {}", self.options.title_format, request.title));
        let context = LauncherContext {
            ui_path: &self.options.ui_path,
            session: request.request_id.as_str(),
            title: &title,
        };
        let command =
            TerminalCommand::from_argv(&self.options.launcher, context).map_err(|_| ())?;
        Command::new(command.executable)
            .args(command.arguments)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| ())
    }

    async fn exchange_with_helper(
        &self,
        protocol: &mut ProtocolSession,
        mut stream: UnixStream,
        request: PortalRequest,
    ) -> Result<UiResult, ()> {
        let codec = FrameCodec::new(self.options.max_frame_bytes).map_err(|_| ())?;
        let hello = timeout(self.options.ipc_timeout, codec.read_message(&mut stream))
            .await
            .map_err(|_| ())?
            .map_err(|_| ())?
            .ok_or(())?;
        protocol.accept(&hello).map_err(|_| ())?;
        let request_message = Message::Request(RequestMessage {
            request_id: request.request_id.clone(),
            request,
        });
        protocol.accept(&request_message).map_err(|_| ())?;
        timeout(
            self.options.ipc_timeout,
            codec.write_message(&mut stream, &request_message),
        )
        .await
        .map_err(|_| ())?
        .map_err(|_| ())?;
        let result = self.read_result(&codec, &mut stream).await?;
        protocol.accept(&result).map_err(|_| ())?;
        Ok(match result {
            Message::Result(ResultMessage { result, .. }) => result,
            _ => return Err(()),
        })
    }

    async fn read_result(
        &self,
        codec: &FrameCodec,
        stream: &mut UnixStream,
    ) -> Result<Message, ()> {
        let read = codec.read_message(stream);
        let message = match self.options.interaction_timeout {
            Some(duration) => timeout(duration, read).await.map_err(|_| ())?,
            None => read.await,
        }
        .map_err(|_| ())?
        .ok_or(())?;
        Ok(message)
    }

    fn write_nonce(directory: &Path, nonce: &[u8; 32]) -> io::Result<()> {
        let path = directory.join("nonce");
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(nonce)?;
        file.sync_all()
    }

    fn display_title(title: &str) -> String {
        title
            .chars()
            .filter(|character| !character.is_control())
            .take(160)
            .collect()
    }
}

impl TerminalCommand {
    fn from_argv(argv: &[String], context: LauncherContext<'_>) -> io::Result<Self> {
        let Some(program) = argv.first() else {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "terminal launcher argv is empty",
            ));
        };
        if program.is_empty() {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "terminal launcher executable is empty",
            ));
        }
        let executable = Self::expand_argument(program, &context)?;
        let arguments = argv[1..]
            .iter()
            .map(|argument| Self::expand_argument(argument, &context))
            .collect::<io::Result<Vec<_>>>()?;
        Ok(Self {
            executable,
            arguments,
        })
    }

    fn expand_argument(template: &str, context: &LauncherContext<'_>) -> io::Result<OsString> {
        let mut expanded = OsString::new();
        let mut remainder = template;
        while let Some(start) = remainder.find('{') {
            expanded.push(&remainder[..start]);
            let placeholder = &remainder[start..];
            if let Some(tail) = placeholder.strip_prefix("{ui}") {
                expanded.push(context.ui_path.as_os_str());
                remainder = tail;
            } else if let Some(tail) = placeholder.strip_prefix("{session}") {
                expanded.push(context.session);
                remainder = tail;
            } else if let Some(tail) = placeholder.strip_prefix("{title}") {
                expanded.push(context.title);
                remainder = tail;
            } else {
                return Err(Error::new(
                    ErrorKind::InvalidInput,
                    "terminal launcher has an unsupported placeholder",
                ));
            }
        }
        if remainder.contains('}') {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "terminal launcher has an incomplete placeholder",
            ));
        }
        expanded.push(remainder);
        Ok(expanded)
    }
}

impl RequestExecutor for TerminalExecutor {
    fn execute(&self, request: PortalRequest) -> RequestFuture<'_> {
        Box::pin(async move {
            match self.execute_request(request).await {
                Ok(result) => result,
                Err(()) => UiResult::Failed(UiErrorCode::Internal),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{LauncherContext, TerminalCommand};

    #[test]
    fn launcher_arguments_expand_as_separate_values_without_shell_processing() {
        let argv = vec![
            "terminal".to_owned(),
            "--execute={ui}".to_owned(),
            "{session}".to_owned(),
            "{title}".to_owned(),
            "$literal # comment".to_owned(),
        ];
        let command = TerminalCommand::from_argv(
            &argv,
            LauncherContext {
                ui_path: Path::new("/nix/store/example/bin/termfilechooser-ui"),
                session: "0123456789abcdef0123456789abcdef",
                title: "Choose a file",
            },
        )
        .expect("valid argv should expand");
        assert_eq!(command.executable, "terminal");
        assert_eq!(
            command.arguments[0],
            "--execute=/nix/store/example/bin/termfilechooser-ui"
        );
        assert_eq!(command.arguments[1], "0123456789abcdef0123456789abcdef");
        assert_eq!(command.arguments[2], "Choose a file");
        assert_eq!(command.arguments[3], "$literal # comment");
    }
}
