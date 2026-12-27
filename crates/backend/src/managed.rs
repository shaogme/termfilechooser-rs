use std::{
    collections::{HashMap, HashSet},
    error::Error as StdError,
    fmt::{self, Display, Formatter},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use termfilechooser_domain::{PortalRequest, RequestError};
use termfilechooser_session_channel::{
    AppInstanceChannel, AppInstanceFailure, AppInstanceIdentity, AppInstanceOutcome,
    AppInstanceRequest, SessionChannelError,
};

use crate::service::{
    CompositePipeline, PipelineOutcome, RequestExecutionError, RequestFuture, RequestPipeline,
};

pub struct ManagedAppProvider {
    identity: AppInstanceIdentity,
    channel: Arc<dyn AppInstanceChannel>,
    request_timeout: Duration,
}

impl ManagedAppProvider {
    pub fn new(
        identity: AppInstanceIdentity,
        channel: Arc<dyn AppInstanceChannel>,
        request_timeout: Duration,
    ) -> Self {
        Self {
            identity,
            channel,
            request_timeout,
        }
    }

    pub fn identity(&self) -> &AppInstanceIdentity {
        &self.identity
    }
}

impl RequestPipeline for ManagedAppProvider {
    fn execute(&self, request: PortalRequest) -> RequestFuture<'_> {
        Box::pin(async move {
            if request.app_id != self.identity.app_id() {
                return Err(RequestExecutionError::ProtocolError);
            }
            if self.channel.identity() != &self.identity {
                return Err(RequestExecutionError::ProtocolError);
            }
            let request_id = request.request_id.clone();
            let app_request = AppInstanceRequest {
                request_id: request_id.clone(),
                deadline_unix_ms: deadline_after(self.request_timeout),
                request,
            };
            let outcome = self
                .channel
                .execute(app_request)
                .await
                .map_err(|error| match error {
                    SessionChannelError::AppInstanceOffline => {
                        RequestExecutionError::AppInstanceOffline(self.identity.app_id().to_owned())
                    }
                    SessionChannelError::Timeout => RequestExecutionError::Timeout,
                    SessionChannelError::AuthenticationFailed
                    | SessionChannelError::IdentifierMismatch
                    | SessionChannelError::UnexpectedMessage => {
                        RequestExecutionError::ProtocolError
                    }
                    error => RequestExecutionError::SessionChannel(error),
                })?;
            match outcome {
                AppInstanceOutcome::Selected(selection) => {
                    if selection.request_id() != &request_id {
                        return Err(RequestExecutionError::ProtocolError);
                    }
                    Ok(PipelineOutcome::SelectedGranted(selection))
                }
                AppInstanceOutcome::Cancelled => Ok(PipelineOutcome::Cancelled),
                AppInstanceOutcome::Failed(AppInstanceFailure::GrantDenied) => {
                    Err(RequestExecutionError::GrantDenied)
                }
                AppInstanceOutcome::Failed(AppInstanceFailure::InvalidRequest) => {
                    Ok(PipelineOutcome::Failed(RequestError::InvalidOptions))
                }
                AppInstanceOutcome::Failed(AppInstanceFailure::ChooserFailed) => {
                    Ok(PipelineOutcome::Failed(RequestError::InvalidSelection))
                }
            }
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProviderRegistryError {
    EmptyAppId,
    InvalidAppId,
    ProviderAppIdMismatch,
    ProviderInstanceMismatch,
    DuplicateManagedAppId,
    DuplicateProvider,
}

impl Display for ProviderRegistryError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::EmptyAppId => "managed app ID cannot be empty",
            Self::InvalidAppId => "managed app ID is too long or contains a NUL byte",
            Self::ProviderAppIdMismatch => {
                "managed provider app ID does not match its registry key"
            }
            Self::ProviderInstanceMismatch => {
                "managed provider identity does not match its app-instance channel"
            }
            Self::DuplicateManagedAppId => "managed app ID was registered more than once",
            Self::DuplicateProvider => {
                "more than one active provider instance was registered for an app ID"
            }
        };
        formatter.write_str(message)
    }
}

impl StdError for ProviderRegistryError {}

#[derive(Default)]
pub struct ManagedProviderRegistry {
    managed_app_ids: HashSet<String>,
    providers: HashMap<String, Arc<dyn RequestPipeline>>,
}

impl ManagedProviderRegistry {
    pub fn mark_managed(&mut self, app_id: impl Into<String>) -> Result<(), ProviderRegistryError> {
        let app_id = app_id.into();
        if app_id.is_empty() {
            return Err(ProviderRegistryError::EmptyAppId);
        }
        if app_id.len() > 4096 || app_id.contains('\0') {
            return Err(ProviderRegistryError::InvalidAppId);
        }
        if !self.managed_app_ids.insert(app_id) {
            return Err(ProviderRegistryError::DuplicateManagedAppId);
        }
        Ok(())
    }

    pub fn register_provider(
        &mut self,
        app_id: impl Into<String>,
        provider: Arc<ManagedAppProvider>,
    ) -> Result<(), ProviderRegistryError> {
        let app_id = app_id.into();
        if app_id.is_empty() {
            return Err(ProviderRegistryError::EmptyAppId);
        }
        if app_id.len() > 4096 || app_id.contains('\0') {
            return Err(ProviderRegistryError::InvalidAppId);
        }
        if provider.identity.app_id() != app_id {
            return Err(ProviderRegistryError::ProviderAppIdMismatch);
        }
        if provider.channel.identity() != &provider.identity {
            return Err(ProviderRegistryError::ProviderInstanceMismatch);
        }
        self.managed_app_ids.insert(app_id.clone());
        if self.providers.contains_key(&app_id) {
            return Err(ProviderRegistryError::DuplicateProvider);
        }
        self.providers
            .insert(app_id, provider as Arc<dyn RequestPipeline>);
        Ok(())
    }

    pub fn compose(self, host: Arc<dyn RequestPipeline>) -> CompositePipeline {
        CompositePipeline::new(host, self.managed_app_ids, self.providers)
    }
}

fn deadline_after(timeout: Duration) -> u64 {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    now.saturating_add(timeout.as_millis())
        .min(u64::MAX as u128) as u64
}

#[cfg(test)]
mod tests {
    use std::{future::pending, sync::Arc, time::Duration};

    use termfilechooser_session_channel::{
        AppInstanceChannel, AppInstanceChannelFuture, AppInstanceIdentity, AppInstanceRequest,
    };

    use super::{ManagedAppProvider, ManagedProviderRegistry, ProviderRegistryError};

    struct PendingChannel {
        identity: AppInstanceIdentity,
    }

    impl AppInstanceChannel for PendingChannel {
        fn identity(&self) -> &AppInstanceIdentity {
            &self.identity
        }

        fn execute(&self, _request: AppInstanceRequest) -> AppInstanceChannelFuture<'_> {
            Box::pin(pending())
        }
    }

    #[test]
    fn registry_rejects_ambiguous_provider_instances_for_one_app_id() {
        let identity = AppInstanceIdentity::new("example.app", "instance-one")
            .expect("provider identity should be valid");
        let provider = Arc::new(ManagedAppProvider::new(
            identity.clone(),
            Arc::new(PendingChannel { identity }),
            Duration::from_secs(1),
        ));
        let mut registry = ManagedProviderRegistry::default();
        registry
            .register_provider("example.app", Arc::clone(&provider))
            .expect("first provider should register");
        let mut mismatched_registry = ManagedProviderRegistry::default();
        assert_eq!(
            mismatched_registry.register_provider("other.app", Arc::clone(&provider)),
            Err(ProviderRegistryError::ProviderAppIdMismatch)
        );
        assert_eq!(
            registry.register_provider("example.app", provider),
            Err(ProviderRegistryError::DuplicateProvider)
        );
    }
}
