use std::{
    error::Error as StdError,
    fmt::{self, Display, Formatter},
    io::{self, Write},
};

use termfilechooser_domain::{ChoiceSelection, FileFilter, LocalPath, PortalRequest};

use crate::chooser::{ChooserError, ChooserInteraction};

#[derive(Debug)]
pub(super) enum PromptError {
    InputClosed,
    InputFailed,
    InvalidAnswer,
}

pub(super) enum ManagerMenuAnswer {
    Selected(usize),
    Retry,
    Cancelled,
}

pub(super) struct Prompt;

pub struct TerminalChooserInteraction;

impl ChooserInteraction for TerminalChooserInteraction {
    fn select_filter(&self, request: &PortalRequest) -> Result<Option<String>, ChooserError> {
        Prompt::choose_filter(request).map_err(Self::map_error)
    }

    fn select_choices(
        &self,
        request: &PortalRequest,
    ) -> Result<Vec<ChoiceSelection>, ChooserError> {
        Prompt::choose_choices(request).map_err(Self::map_error)
    }

    fn save_name(
        &self,
        request: &PortalRequest,
        directory: &LocalPath,
    ) -> Result<Option<String>, ChooserError> {
        let default = request.options.current_name.as_deref().or_else(|| {
            request
                .options
                .current_file
                .as_ref()?
                .as_path()
                .file_name()?
                .to_str()
        });
        println!("Saving in {}", directory.as_path().display());
        Prompt::save_name(default)
            .map(Some)
            .map_err(Self::map_error)
    }

    fn confirm_overwrite(&self, target: &LocalPath) -> Result<bool, ChooserError> {
        let display = target.as_path().to_string_lossy();
        Prompt::confirm_overwrite(&display).map_err(Self::map_error)
    }
}

impl TerminalChooserInteraction {
    fn map_error(error: PromptError) -> ChooserError {
        match error {
            PromptError::InputClosed => ChooserError::Cancelled,
            PromptError::InputFailed | PromptError::InvalidAnswer => {
                ChooserError::InteractionFailed
            }
        }
    }
}

impl Prompt {
    pub(super) fn choose_manager(managers: &[(&str, &str)]) -> Result<Option<usize>, PromptError> {
        for (index, (display_name, id)) in managers.iter().enumerate() {
            println!(
                "  {}. {} ({})",
                index + 1,
                Self::safe_text(display_name),
                Self::safe_text(id)
            );
        }
        Self::manager_choice_with(managers.len(), Self::read_line)
    }

    fn manager_choice_with(
        count: usize,
        mut read_line: impl FnMut(&str) -> Result<String, PromptError>,
    ) -> Result<Option<usize>, PromptError> {
        loop {
            let line = read_line(&format!("Manager [1-{count}, q cancels]: "))?;
            match Self::parse_manager_answer(&line, count) {
                ManagerMenuAnswer::Selected(index) => return Ok(Some(index)),
                ManagerMenuAnswer::Retry => {
                    println!("Enter a listed manager number or q to cancel.")
                }
                ManagerMenuAnswer::Cancelled => return Ok(None),
            }
        }
    }

    pub(super) fn choose_filter(request: &PortalRequest) -> Result<Option<String>, PromptError> {
        if request.options.filters.is_empty() {
            return Ok(None);
        }
        let filters = &request.options.filters;
        let initial = request
            .options
            .current_filter
            .as_deref()
            .and_then(|current| filters.iter().position(|filter| filter.id == current))
            .unwrap_or(0);
        Self::show_filters(filters, initial);
        if filters.len() == 1 {
            return Ok(Some(filters[0].id.clone()));
        }
        let selected = Self::read_index("Filter", filters.len(), initial)?;
        Ok(Some(filters[selected].id.clone()))
    }

    pub(super) fn choose_choices(
        request: &PortalRequest,
    ) -> Result<Vec<ChoiceSelection>, PromptError> {
        request
            .options
            .choices
            .iter()
            .map(|choice| {
                Self::show_text(&choice.label);
                for (index, option) in choice.options.iter().enumerate() {
                    println!("  {}. {}", index + 1, Self::safe_text(&option.label));
                }
                let initial = choice
                    .initial_selection
                    .as_deref()
                    .and_then(|selected| {
                        choice
                            .options
                            .iter()
                            .position(|option| option.id == selected)
                    })
                    .unwrap_or(0);
                let selected = if choice.options.len() == 1 {
                    initial
                } else {
                    Self::read_index("Choice", choice.options.len(), initial)?
                };
                Ok(ChoiceSelection {
                    id: choice.id.clone(),
                    value: choice.options[selected].id.clone(),
                })
            })
            .collect()
    }

    pub(super) fn save_name(default: Option<&str>) -> Result<String, PromptError> {
        loop {
            let suffix = default
                .map(|value| format!(" [{}]", Self::safe_text(value)))
                .unwrap_or_default();
            let line = Self::read_line(&format!("Save as{suffix}: "))?;
            let value = if line.is_empty() {
                default.unwrap_or_default()
            } else {
                &line
            };
            if !value.is_empty() {
                return Ok(value.to_owned());
            }
            println!("Enter a file name or press Ctrl-C to cancel.");
        }
    }

    pub(super) fn confirm_overwrite(path: &str) -> Result<bool, PromptError> {
        let answer = Self::read_line(&format!(
            "{} already exists. Replace it? [y/N] ",
            Self::safe_text(path)
        ))?;
        Ok(matches!(answer.as_str(), "y" | "Y" | "yes" | "YES"))
    }

    fn show_filters(filters: &[FileFilter], initial: usize) {
        println!("File filters:");
        for (index, filter) in filters.iter().enumerate() {
            let marker = if index == initial { "*" } else { " " };
            println!(" {marker} {}. {}", index + 1, Self::safe_text(&filter.name));
        }
    }

    fn read_index(prompt: &str, count: usize, default: usize) -> Result<usize, PromptError> {
        let line = Self::read_line(&format!(
            "{prompt} [1-{count}, Enter keeps {}]: ",
            default + 1
        ))?;
        if line.is_empty() {
            return Ok(default);
        }
        let selected = line
            .parse::<usize>()
            .map_err(|_| PromptError::InvalidAnswer)?;
        if (1..=count).contains(&selected) {
            Ok(selected - 1)
        } else {
            Err(PromptError::InvalidAnswer)
        }
    }

    fn parse_manager_answer(line: &str, count: usize) -> ManagerMenuAnswer {
        let answer = line.trim();
        if answer.eq_ignore_ascii_case("q") {
            return ManagerMenuAnswer::Cancelled;
        }
        match answer.parse::<usize>() {
            Ok(selected) if (1..=count).contains(&selected) => {
                ManagerMenuAnswer::Selected(selected - 1)
            }
            _ => ManagerMenuAnswer::Retry,
        }
    }

    fn read_line(prompt: &str) -> Result<String, PromptError> {
        print!("{prompt}");
        io::stdout().flush().map_err(|_| PromptError::InputFailed)?;
        let mut line = String::new();
        let bytes = io::stdin()
            .read_line(&mut line)
            .map_err(|_| PromptError::InputFailed)?;
        if bytes == 0 {
            return Err(PromptError::InputClosed);
        }
        if line.ends_with('\n') {
            line.pop();
        }
        if line.ends_with('\r') {
            line.pop();
        }
        Ok(line)
    }

    fn show_text(text: &str) {
        println!("{}", Self::safe_text(text));
    }

    fn safe_text(text: &str) -> String {
        text.chars()
            .filter(|character| !character.is_control())
            .take(256)
            .collect()
    }
}

impl Display for PromptError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::InputClosed => "terminal input closed before the request finished",
            Self::InputFailed => "terminal input could not be read",
            Self::InvalidAnswer => "the terminal prompt received an invalid choice",
        };
        formatter.write_str(message)
    }
}

impl StdError for PromptError {}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use super::{ManagerMenuAnswer, Prompt, PromptError};

    #[test]
    fn manager_menu_uses_one_based_numbers_and_retries_invalid_answers() {
        assert!(matches!(
            Prompt::parse_manager_answer("2", 3),
            ManagerMenuAnswer::Selected(1)
        ));
        assert!(matches!(
            Prompt::parse_manager_answer("0", 3),
            ManagerMenuAnswer::Retry
        ));
        assert!(matches!(
            Prompt::parse_manager_answer("four", 3),
            ManagerMenuAnswer::Retry
        ));
        assert!(matches!(
            Prompt::parse_manager_answer("q", 3),
            ManagerMenuAnswer::Cancelled
        ));
    }

    #[test]
    fn manager_menu_retries_then_selects_and_maps_q_or_eof_to_cancellation() {
        let mut answers = VecDeque::from([Ok("wrong".to_owned()), Ok("2".to_owned())]);
        let selected = Prompt::manager_choice_with(3, |_| {
            answers.pop_front().expect("one answer should remain")
        })
        .expect("valid answer should complete the menu");
        assert_eq!(selected, Some(1));

        let cancelled = Prompt::manager_choice_with(2, |_| Ok("q".to_owned()))
            .expect("q should cancel cleanly");
        assert_eq!(cancelled, None);

        let eof = Prompt::manager_choice_with(2, |_| Err(PromptError::InputClosed));
        assert!(matches!(eof, Err(PromptError::InputClosed)));
    }
}
