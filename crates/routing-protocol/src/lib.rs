use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use termfilechooser_domain::{PortalRequest, RequestId, RequestMode};

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum RequestOperation {
    OpenFile,
    OpenMultipleFiles,
    OpenDirectory,
    OpenMultipleDirectories,
    SaveDirectory,
}

impl RequestOperation {
    pub fn from_request(request: &PortalRequest) -> Self {
        match request.mode {
            RequestMode::SaveFile => Self::SaveDirectory,
            RequestMode::OpenFile => match (request.options.directory, request.options.multiple) {
                (false, false) => Self::OpenFile,
                (false, true) => Self::OpenMultipleFiles,
                (true, false) => Self::OpenDirectory,
                (true, true) => Self::OpenMultipleDirectories,
            },
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::OpenFile => "open-file",
            Self::OpenMultipleFiles => "open-multiple-files",
            Self::OpenDirectory => "open-directory",
            Self::OpenMultipleDirectories => "open-multiple-directories",
            Self::SaveDirectory => "save-directory",
        }
    }
}

#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ExecutorId(String);

impl ExecutorId {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RouteHint {
    Application(String),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RouteQuery {
    pub request_id: RequestId,
    pub app_id: String,
    pub operation: RequestOperation,
    pub hints: Vec<RouteHint>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RouteEntry {
    pub operation: RequestOperation,
    pub executor_ids: Vec<ExecutorId>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RouteTable {
    entries: BTreeMap<RequestOperation, Vec<ExecutorId>>,
}

impl RouteTable {
    pub fn new(entries: impl IntoIterator<Item = RouteEntry>) -> Self {
        Self {
            entries: entries
                .into_iter()
                .map(|entry| (entry.operation, entry.executor_ids))
                .collect(),
        }
    }

    pub fn candidates(&self, operation: RequestOperation) -> &[ExecutorId] {
        self.entries
            .get(&operation)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RouteMatchReason {
    ExactOperation,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RouteDecision {
    Matched {
        operation: RequestOperation,
        candidates: Vec<ExecutorId>,
        reason: RouteMatchReason,
    },
    NoRoute {
        operation: RequestOperation,
    },
}

pub trait RequestRouter: Send + Sync {
    fn route(&self, query: &RouteQuery, table: &RouteTable) -> RouteDecision;
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ExactOperationRouter;

impl RequestRouter for ExactOperationRouter {
    fn route(&self, query: &RouteQuery, table: &RouteTable) -> RouteDecision {
        let candidates = table.candidates(query.operation);
        if candidates.is_empty() {
            RouteDecision::NoRoute {
                operation: query.operation,
            }
        } else {
            RouteDecision::Matched {
                operation: query.operation,
                candidates: candidates.to_vec(),
                reason: RouteMatchReason::ExactOperation,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ExactOperationRouter, ExecutorId, RequestOperation, RequestRouter, RouteDecision,
        RouteEntry, RouteMatchReason, RouteQuery, RouteTable,
    };
    use termfilechooser_domain::RequestId;

    #[test]
    fn exact_operation_route_preserves_configured_candidate_order() {
        let table = RouteTable::new([RouteEntry {
            operation: RequestOperation::OpenFile,
            executor_ids: vec![ExecutorId::new("first"), ExecutorId::new("second")],
        }]);
        let query = RouteQuery {
            request_id: RequestId::from_bytes([1; 16]),
            app_id: "test.app".to_owned(),
            operation: RequestOperation::OpenFile,
            hints: Vec::new(),
        };
        assert_eq!(
            ExactOperationRouter.route(&query, &table),
            RouteDecision::Matched {
                operation: RequestOperation::OpenFile,
                candidates: vec![ExecutorId::new("first"), ExecutorId::new("second")],
                reason: RouteMatchReason::ExactOperation,
            }
        );
    }

    #[test]
    fn missing_exact_operation_is_a_route_miss_without_fallback() {
        let table = RouteTable::new([RouteEntry {
            operation: RequestOperation::OpenDirectory,
            executor_ids: vec![ExecutorId::new("directory")],
        }]);
        let query = RouteQuery {
            request_id: RequestId::from_bytes([2; 16]),
            app_id: "test.app".to_owned(),
            operation: RequestOperation::OpenMultipleDirectories,
            hints: Vec::new(),
        };
        assert_eq!(
            ExactOperationRouter.route(&query, &table),
            RouteDecision::NoRoute {
                operation: RequestOperation::OpenMultipleDirectories,
            }
        );
    }
}
