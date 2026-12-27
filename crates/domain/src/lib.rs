//! Portal-independent types shared by the workspace.

mod path;
mod request;
mod result;

pub use path::LocalPath;
pub use request::{
    Choice, ChoiceOption, ChoiceSelection, FileFilter, FilterKind, FilterRule, PortalRequest,
    RequestError, RequestId, RequestMode, RequestOptions, RequestValidator,
};
pub use result::{
    GrantValidatedSelection, GrantVerificationError, GrantVerifier, PortalResponseCode,
    PortalResults, RequestOutcome, ResultValidator, SelectedFiles, SelectionLimits,
};
