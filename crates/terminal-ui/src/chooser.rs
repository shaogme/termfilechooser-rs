use std::{
    ffi::OsStr,
    fs::{self, symlink_metadata},
    future::Future,
    io::ErrorKind,
    path::Path,
    sync::Arc,
};

use termfilechooser_domain::{
    ChoiceSelection, GrantValidatedSelection, GrantVerificationError, GrantVerifier, LocalPath,
    PortalRequest, RequestMode, RequestValidator, ResultValidator, SelectedFiles, SelectionLimits,
};
use termfilechooser_session_channel::{
    AppInstanceFailure, AppInstanceFuture, AppInstanceHandler, AppInstanceOutcome,
    AppInstanceRequest, AppInstanceServer, SessionChannelError,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChooserError {
    Cancelled,
    DriverFailed,
    InteractionFailed,
    InvalidSelection,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ChooserOutcome {
    Selected(SelectedFiles),
    Cancelled,
}

pub trait ChooserDriver: Send + Sync {
    fn choose_paths(
        &self,
        request: &PortalRequest,
        limits: SelectionLimits,
    ) -> Result<Option<Vec<LocalPath>>, ChooserError>;
}

pub trait ChooserInteraction: Send + Sync {
    fn select_filter(&self, request: &PortalRequest) -> Result<Option<String>, ChooserError>;

    fn select_choices(&self, request: &PortalRequest)
    -> Result<Vec<ChoiceSelection>, ChooserError>;

    fn save_name(
        &self,
        request: &PortalRequest,
        directory: &LocalPath,
    ) -> Result<Option<String>, ChooserError>;

    fn confirm_overwrite(&self, target: &LocalPath) -> Result<bool, ChooserError>;
}

pub struct ChooserApi {
    driver: Arc<dyn ChooserDriver>,
    interaction: Arc<dyn ChooserInteraction>,
    limits: SelectionLimits,
}

impl ChooserApi {
    pub fn new(
        driver: Arc<dyn ChooserDriver>,
        interaction: Arc<dyn ChooserInteraction>,
        limits: SelectionLimits,
    ) -> Self {
        Self {
            driver,
            interaction,
            limits,
        }
    }

    pub fn choose(&self, request: &PortalRequest) -> Result<ChooserOutcome, ChooserError> {
        let mut paths = match self.driver.choose_paths(request, self.limits) {
            Ok(Some(paths)) => paths,
            Ok(None) | Err(ChooserError::Cancelled) => return Ok(ChooserOutcome::Cancelled),
            Err(error) => return Err(error),
        };
        if request.mode == RequestMode::SaveFile {
            let save_paths = match self.complete_save_path(request, paths) {
                Ok(Some(paths)) => paths,
                Ok(None) | Err(ChooserError::Cancelled) => return Ok(ChooserOutcome::Cancelled),
                Err(error) => return Err(error),
            };
            paths = save_paths;
        }
        let selected = SelectedFiles {
            paths,
            selected_filter: match self.interaction.select_filter(request) {
                Ok(selected) => selected,
                Err(ChooserError::Cancelled) => return Ok(ChooserOutcome::Cancelled),
                Err(error) => return Err(error),
            },
            choices: match self.interaction.select_choices(request) {
                Ok(selected) => selected,
                Err(ChooserError::Cancelled) => return Ok(ChooserOutcome::Cancelled),
                Err(error) => return Err(error),
            },
            writable: match request.mode {
                RequestMode::OpenFile => Some(request.options.writable),
                RequestMode::SaveFile => None,
            },
        };
        let selected = ResultValidator::validate_structure(request, selected, self.limits)
            .map_err(|_| ChooserError::InvalidSelection)?;
        Ok(ChooserOutcome::Selected(selected))
    }

    fn complete_save_path(
        &self,
        request: &PortalRequest,
        paths: Vec<LocalPath>,
    ) -> Result<Option<Vec<LocalPath>>, ChooserError> {
        if paths.len() != 1
            || paths[0].contains_nul()
            || !paths[0].as_path().is_absolute()
            || paths[0].as_bytes().len() > self.limits.max_path_bytes()
        {
            return Err(ChooserError::InvalidSelection);
        }
        let directory = paths
            .into_iter()
            .next()
            .ok_or(ChooserError::InvalidSelection)?;
        let name = self.interaction.save_name(request, &directory)?;
        let Some(name) = name else {
            return Ok(None);
        };
        let target = Self::save_target(&directory, &name)?;
        match fs::symlink_metadata(target.as_path()) {
            Ok(metadata) if metadata.file_type().is_file() => {
                if !self.interaction.confirm_overwrite(&target)? {
                    return Ok(None);
                }
            }
            Ok(_) => return Err(ChooserError::InvalidSelection),
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(_) => return Err(ChooserError::InvalidSelection),
        }
        Ok(Some(vec![target]))
    }

    fn save_target(directory: &LocalPath, name: &str) -> Result<LocalPath, ChooserError> {
        let name_path = Path::new(name);
        let Some(file_name) = name_path.file_name() else {
            return Err(ChooserError::InvalidSelection);
        };
        if name.is_empty()
            || name == "."
            || name == ".."
            || name_path.is_absolute()
            || file_name != OsStr::new(name)
        {
            return Err(ChooserError::InvalidSelection);
        }
        Ok(LocalPath::new(directory.as_path().join(name)))
    }
}

pub struct ManagedAppSession {
    chooser: ChooserApi,
    verifier: Arc<dyn GrantVerifier>,
    limits: SelectionLimits,
}

impl ManagedAppSession {
    pub fn new(
        chooser: ChooserApi,
        verifier: Arc<dyn GrantVerifier>,
        limits: SelectionLimits,
    ) -> Self {
        Self {
            chooser,
            verifier,
            limits,
        }
    }

    pub fn validate_grant(
        &self,
        request: &PortalRequest,
        selection: SelectedFiles,
    ) -> Result<GrantValidatedSelection, GrantVerificationError> {
        let granted = GrantValidatedSelection::verify(
            request,
            selection,
            self.verifier.as_ref(),
            self.limits,
        )?;
        Self::validate_app_paths(request, granted.selection())?;
        Ok(granted)
    }

    fn validate_app_paths(
        request: &PortalRequest,
        selection: &SelectedFiles,
    ) -> Result<(), GrantVerificationError> {
        for path in &selection.paths {
            match request.mode {
                RequestMode::OpenFile => {
                    let metadata = fs::metadata(path.as_path())
                        .map_err(|_| GrantVerificationError::InvalidSelection)?;
                    let valid_kind = if request.options.directory {
                        metadata.is_dir()
                    } else {
                        metadata.is_file()
                    };
                    if !valid_kind {
                        return Err(GrantVerificationError::InvalidSelection);
                    }
                }
                RequestMode::SaveFile => {
                    let parent = path
                        .as_path()
                        .parent()
                        .ok_or(GrantVerificationError::InvalidSelection)?;
                    let metadata = fs::metadata(parent)
                        .map_err(|_| GrantVerificationError::InvalidSelection)?;
                    if !metadata.is_dir() {
                        return Err(GrantVerificationError::InvalidSelection);
                    }
                    match fs::metadata(path.as_path()) {
                        Ok(metadata) if metadata.is_file() => {}
                        Ok(_) => return Err(GrantVerificationError::InvalidSelection),
                        Err(error) if error.kind() == ErrorKind::NotFound => {
                            if symlink_metadata(path.as_path()).is_ok() {
                                return Err(GrantVerificationError::InvalidSelection);
                            }
                        }
                        Err(_) => return Err(GrantVerificationError::InvalidSelection),
                    }
                }
            }
        }
        Ok(())
    }

    pub async fn serve(
        self: Arc<Self>,
        server: &AppInstanceServer,
        shutdown: impl Future<Output = ()> + Send,
    ) -> Result<(), SessionChannelError> {
        server.serve_until(self, shutdown).await
    }
}

impl AppInstanceHandler for ManagedAppSession {
    fn handle(&self, request: AppInstanceRequest) -> AppInstanceFuture<'_> {
        Box::pin(async move {
            if request.request_id != request.request.request_id
                || RequestValidator::validate(&request.request).is_err()
            {
                return AppInstanceOutcome::Failed(AppInstanceFailure::InvalidRequest);
            }
            let selection = match self.chooser.choose(&request.request) {
                Ok(ChooserOutcome::Selected(selection)) => selection,
                Ok(ChooserOutcome::Cancelled) => return AppInstanceOutcome::Cancelled,
                Err(_) => return AppInstanceOutcome::Failed(AppInstanceFailure::ChooserFailed),
            };
            match self.validate_grant(&request.request, selection) {
                Ok(selection) => AppInstanceOutcome::Selected(selection),
                Err(GrantVerificationError::Denied | GrantVerificationError::Unavailable) => {
                    AppInstanceOutcome::Failed(AppInstanceFailure::GrantDenied)
                }
                Err(GrantVerificationError::InvalidSelection) => {
                    AppInstanceOutcome::Failed(AppInstanceFailure::ChooserFailed)
                }
            }
        })
    }
}
