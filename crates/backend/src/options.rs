use std::collections::HashMap;

use termfilechooser_domain::{
    Choice, ChoiceOption, FileFilter, FilterKind, FilterRule, LocalPath, PortalRequest,
    RequestError, RequestId, RequestOptions,
};
use zbus::zvariant::{OwnedValue, Structure, Value};

use crate::service::BackendInvocation;

type RawFilter = (String, Vec<(u32, String)>);

pub(crate) struct PortalOptionDecoder;

impl PortalOptionDecoder {
    pub(crate) fn decode(invocation: BackendInvocation) -> Result<PortalRequest, RequestError> {
        let mut values = invocation.options;
        let filters = Self::filters(&mut values)?;
        let current_filter = Self::current_filter(&mut values, &filters)?;
        let choices = Self::choices(&mut values)?;
        let request_id = RequestId::random().map_err(|_| RequestError::InvalidOptions)?;
        let options = RequestOptions {
            accept_label: Self::string(&mut values, "accept_label")?,
            modal: Self::boolean(&mut values, "modal")?.unwrap_or(false),
            multiple: Self::boolean(&mut values, "multiple")?.unwrap_or(false),
            directory: Self::boolean(&mut values, "directory")?.unwrap_or(false),
            writable: Self::boolean(&mut values, "writable")?.unwrap_or(false),
            filters,
            current_filter,
            choices,
            current_folder: Self::path(&mut values, "current_folder")?,
            current_name: Self::string(&mut values, "current_name")?,
            current_file: Self::path(&mut values, "current_file")?,
        };
        Ok(PortalRequest {
            request_id,
            app_id: invocation.app_id,
            parent_window: invocation.parent_window,
            title: invocation.title,
            mode: invocation.mode,
            options,
        })
    }

    fn filters(values: &mut HashMap<String, OwnedValue>) -> Result<Vec<FileFilter>, RequestError> {
        let raw = Self::take::<Vec<RawFilter>>(values, "filters")?.unwrap_or_default();
        raw.into_iter()
            .enumerate()
            .map(|(index, (name, raw_rules))| {
                Ok(FileFilter {
                    id: format!("filter-{index}"),
                    name,
                    rules: Self::rules(raw_rules)?,
                })
            })
            .collect()
    }

    fn current_filter(
        values: &mut HashMap<String, OwnedValue>,
        filters: &[FileFilter],
    ) -> Result<Option<String>, RequestError> {
        let Some((name, raw_rules)) = Self::take::<RawFilter>(values, "current_filter")? else {
            return Ok(None);
        };
        let rules = Self::rules(raw_rules)?;
        filters
            .iter()
            .find(|filter| filter.name == name && filter.rules == rules)
            .map(|filter| Some(filter.id.clone()))
            .ok_or(RequestError::InvalidOptions)
    }

    fn choices(values: &mut HashMap<String, OwnedValue>) -> Result<Vec<Choice>, RequestError> {
        let raw = Self::take::<Vec<Structure<'static>>>(values, "choices")?.unwrap_or_default();
        raw.into_iter().map(Self::choice).collect()
    }

    fn choice(raw: Structure<'static>) -> Result<Choice, RequestError> {
        let mut fields = raw.into_fields().into_iter();
        let id = Self::field::<String>(&mut fields)?;
        let label = Self::field::<String>(&mut fields)?;
        let options = Self::field::<Vec<(String, String)>>(&mut fields)?;
        let initial_selection = Self::field::<String>(&mut fields)?;
        if fields.next().is_some() {
            return Err(RequestError::InvalidOptions);
        }
        Ok(Choice {
            id,
            label,
            options: options
                .into_iter()
                .map(|(id, label)| ChoiceOption { id, label })
                .collect(),
            initial_selection: if initial_selection.is_empty() {
                None
            } else {
                Some(initial_selection)
            },
        })
    }

    fn field<T>(fields: &mut impl Iterator<Item = Value<'static>>) -> Result<T, RequestError>
    where
        T: TryFrom<Value<'static>>,
    {
        let value = fields.next().ok_or(RequestError::InvalidOptions)?;
        T::try_from(value).map_err(|_| RequestError::InvalidOptions)
    }

    fn rules(raw: Vec<(u32, String)>) -> Result<Vec<FilterRule>, RequestError> {
        raw.into_iter()
            .map(|(kind, value)| {
                let kind = match kind {
                    0 => FilterKind::Glob,
                    1 => FilterKind::MimeType,
                    _ => return Err(RequestError::InvalidOptions),
                };
                Ok(FilterRule { kind, value })
            })
            .collect()
    }

    fn path(
        values: &mut HashMap<String, OwnedValue>,
        key: &str,
    ) -> Result<Option<LocalPath>, RequestError> {
        Self::take::<Vec<u8>>(values, key)?
            .map(Self::terminated_path)
            .transpose()
    }

    fn terminated_path(mut bytes: Vec<u8>) -> Result<LocalPath, RequestError> {
        if bytes.len() < 2 || bytes.pop() != Some(0) || bytes.contains(&0) {
            return Err(RequestError::InvalidOptions);
        }
        let path = LocalPath::from_bytes(bytes);
        if !path.as_path().is_absolute() {
            return Err(RequestError::InvalidOptions);
        }
        Ok(path)
    }

    fn string(
        values: &mut HashMap<String, OwnedValue>,
        key: &str,
    ) -> Result<Option<String>, RequestError> {
        Self::take(values, key)
    }

    fn boolean(
        values: &mut HashMap<String, OwnedValue>,
        key: &str,
    ) -> Result<Option<bool>, RequestError> {
        Self::take(values, key)
    }

    fn take<T>(
        values: &mut HashMap<String, OwnedValue>,
        key: &str,
    ) -> Result<Option<T>, RequestError>
    where
        T: TryFrom<OwnedValue>,
    {
        values
            .remove(key)
            .map(T::try_from)
            .transpose()
            .map_err(|_| RequestError::InvalidOptions)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use termfilechooser_domain::{FilterKind, RequestMode};
    use zbus::zvariant::{Array, OwnedValue, Structure, StructureBuilder, Value};

    use crate::service::BackendInvocation;

    use super::PortalOptionDecoder;

    fn invocation(options: HashMap<String, OwnedValue>) -> BackendInvocation {
        BackendInvocation {
            handle: "/request/options".to_owned(),
            app_id: "test.app".to_owned(),
            parent_window: String::new(),
            title: "Choose".to_owned(),
            mode: RequestMode::OpenFile,
            options,
        }
    }

    #[test]
    fn decodes_filters_choices_and_nul_terminated_path_bytes() {
        let mut options = HashMap::new();
        options.insert(
            "filters".to_owned(),
            OwnedValue::try_from(Value::new(vec![(
                "Text files".to_owned(),
                vec![(0_u32, "*.txt".to_owned())],
            )]))
            .expect("filter array should be representable"),
        );
        options.insert(
            "current_filter".to_owned(),
            OwnedValue::try_from(Structure::from((
                "Text files".to_owned(),
                vec![(0_u32, "*.txt".to_owned())],
            )))
            .expect("filter structure should be representable"),
        );
        let choice = StructureBuilder::new()
            .add_field("encoding".to_owned())
            .add_field("Encoding".to_owned())
            .add_field(vec![("utf8".to_owned(), "UTF-8".to_owned())])
            .add_field("utf8".to_owned())
            .build()
            .expect("choice structure should build");
        let mut choices = Array::new(choice.signature());
        choices
            .append(Value::from(choice))
            .expect("choice should match its array signature");
        options.insert(
            "choices".to_owned(),
            OwnedValue::try_from(choices).expect("choice array should be representable"),
        );
        options.insert(
            "current_folder".to_owned(),
            OwnedValue::try_from(Value::new(vec![b'/', b't', b'm', b'p', 0]))
                .expect("path bytes should be representable"),
        );
        let request = PortalOptionDecoder::decode(invocation(options))
            .expect("valid portal options should decode");
        assert_eq!(request.options.filters[0].rules[0].kind, FilterKind::Glob);
        assert_eq!(request.options.current_filter.as_deref(), Some("filter-0"));
        assert_eq!(
            request.options.choices[0].initial_selection.as_deref(),
            Some("utf8")
        );
        assert_eq!(
            request
                .options
                .current_folder
                .expect("path exists")
                .as_bytes(),
            b"/tmp"
        );
    }

    #[test]
    fn rejects_path_arrays_without_one_terminal_nul() {
        let mut options = HashMap::new();
        options.insert(
            "current_folder".to_owned(),
            OwnedValue::try_from(Value::new(vec![b'/', b't', b'm', b'p']))
                .expect("path bytes should be representable"),
        );
        assert!(PortalOptionDecoder::decode(invocation(options)).is_err());
    }

    #[test]
    fn rejects_unknown_filter_type_and_wrong_known_option_types() {
        let mut invalid_filter = HashMap::new();
        invalid_filter.insert(
            "filters".to_owned(),
            OwnedValue::try_from(Value::new(vec![(
                "Any".to_owned(),
                vec![(7_u32, "*".to_owned())],
            )]))
            .expect("filter array should be representable"),
        );
        assert!(PortalOptionDecoder::decode(invocation(invalid_filter)).is_err());
        let mut wrong_type = HashMap::new();
        wrong_type.insert(
            "multiple".to_owned(),
            OwnedValue::try_from(Value::new("yes".to_owned()))
                .expect("string value should be representable"),
        );
        assert!(PortalOptionDecoder::decode(invocation(wrong_type)).is_err());
    }

    #[test]
    fn decodes_a_true_writable_open_option() {
        let mut options = HashMap::new();
        options.insert(
            "writable".to_owned(),
            OwnedValue::try_from(Value::new(true))
                .expect("writable boolean should be representable"),
        );

        let request = PortalOptionDecoder::decode(invocation(options))
            .expect("writable open options should decode");

        assert!(request.options.writable);
    }
}
