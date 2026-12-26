use std::collections::HashMap;

use termfilechooser_domain::{
    ChoiceSelection, FileFilter, FilterKind, PortalResults, RequestOutcome,
};
use zbus::zvariant::{Array, OwnedValue, Structure};

type PortalReply = (u32, HashMap<String, OwnedValue>);

pub(crate) struct PortalResponseEncoder;

impl PortalResponseEncoder {
    pub(crate) fn encode(outcome: RequestOutcome) -> PortalReply {
        match outcome {
            RequestOutcome::Success(results) => match Self::success(results) {
                Ok(values) => (0, values),
                Err(()) => Self::error(),
            },
            RequestOutcome::Cancelled => (1, HashMap::new()),
            RequestOutcome::Failed(_) => Self::error(),
        }
    }

    pub(crate) fn error() -> PortalReply {
        (2, HashMap::new())
    }

    fn success(results: PortalResults) -> Result<HashMap<String, OwnedValue>, ()> {
        Self::validate_uris(&results.uris)?;
        let mut values = HashMap::new();
        Self::insert(&mut values, "uris", Self::uri_array(results.uris)?);
        if let Some(filter) = results.current_filter {
            Self::insert(&mut values, "current_filter", Self::filter(filter)?);
        }
        if !results.choices.is_empty() {
            Self::insert(&mut values, "choices", Self::choice_array(results.choices)?);
        }
        if let Some(writable) = results.writable {
            Self::insert(&mut values, "writable", OwnedValue::from(writable));
        }
        Ok(values)
    }

    fn filter(filter: FileFilter) -> Result<OwnedValue, ()> {
        let rules = filter
            .rules
            .into_iter()
            .map(|rule| {
                let kind = match rule.kind {
                    FilterKind::Glob => 0_u32,
                    FilterKind::MimeType => 1_u32,
                };
                (kind, rule.value)
            })
            .collect::<Vec<_>>();
        OwnedValue::try_from(Structure::from((filter.name, rules))).map_err(|_| ())
    }

    fn uri_array(uris: Vec<String>) -> Result<OwnedValue, ()> {
        OwnedValue::try_from(Array::from(uris)).map_err(|_| ())
    }

    fn choice_array(choices: Vec<ChoiceSelection>) -> Result<OwnedValue, ()> {
        let values = choices
            .into_iter()
            .map(|choice| (choice.id, choice.value))
            .collect::<Vec<_>>();
        OwnedValue::try_from(Array::from(values)).map_err(|_| ())
    }

    fn validate_uris(uris: &[String]) -> Result<(), ()> {
        if uris.is_empty() || uris.iter().any(|uri| !uri.starts_with("file://")) {
            return Err(());
        }
        Ok(())
    }

    fn insert(values: &mut HashMap<String, OwnedValue>, key: &str, value: OwnedValue) {
        values.insert(key.to_owned(), value);
    }
}

#[cfg(test)]
mod tests {
    use super::PortalResponseEncoder;
    use termfilechooser_domain::{
        ChoiceSelection, FileFilter, FilterKind, FilterRule, PortalResults, RequestError,
        RequestOutcome,
    };

    #[test]
    fn cancellation_and_errors_never_include_fake_result_values() {
        for outcome in [
            RequestOutcome::Cancelled,
            RequestOutcome::Failed(RequestError::InvalidSelection),
        ] {
            let response = PortalResponseEncoder::encode(outcome);
            assert!(response.0 == 1 || response.0 == 2);
            assert!(response.1.is_empty());
        }
    }

    #[test]
    fn success_encodes_uri_filter_choice_and_both_writable_values() {
        for writable in [false, true] {
            let outcome = RequestOutcome::Success(PortalResults {
                uris: vec!["file:///tmp/a%23b".to_owned()],
                current_filter: Some(FileFilter {
                    id: "filter-0".to_owned(),
                    name: "Text files".to_owned(),
                    rules: vec![FilterRule {
                        kind: FilterKind::Glob,
                        value: "*.txt".to_owned(),
                    }],
                }),
                choices: vec![ChoiceSelection {
                    id: "encoding".to_owned(),
                    value: "utf8".to_owned(),
                }],
                writable: Some(writable),
            });
            let (response, values) = PortalResponseEncoder::encode(outcome);
            assert_eq!(response, 0);
            assert_eq!(values.len(), 4);
            assert!(values.contains_key("uris"));
            assert!(values.contains_key("current_filter"));
            assert!(values.contains_key("choices"));
            assert!(
                bool::try_from(values.get("writable").expect("writable is encoded"))
                    .is_ok_and(|encoded| encoded == writable)
            );
        }
    }
}
