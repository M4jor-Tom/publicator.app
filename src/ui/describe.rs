use super::{App, BatchProgress, GenerationState, Message, style};
use crate::{
    metadata::{LocalStatus, Source, VISION_MODELS},
    model::has_delivery_success,
};
use iced::{
    Element, Length, Task,
    widget::{button, column, container, row, text, text_editor, text_editor::Binding, text_input},
};
use serde_json::Value;

/// Publication thumbnails for the on-screen placeholders of the Publish list, which report row
/// UUIDs (Pick's report candidate paths and match no row).
pub(super) fn preview_tasks(state: &mut App) -> Task<Message> {
    let Some(rows) = state.publications.as_ref() else {
        return Task::none();
    };
    let capacity = 4usize.saturating_sub(
        state
            .row_previews
            .values()
            .filter(|result| result.is_none())
            .count(),
    );
    let records: Vec<_> = rows
        .iter()
        .filter_map(|row| {
            let uuid = row.get("uuid")?.as_str()?;
            if !state.shown_previews.contains(uuid) || state.row_previews.contains_key(uuid) {
                return None;
            }
            Some((uuid.to_owned(), row.clone()))
        })
        .take(capacity)
        .collect();
    let root = state.application.store().paths().data_dir.clone();
    let cache = root.join(".thumbs");
    let mut tasks = Vec::new();
    for (uuid, row) in records {
        state.row_previews.insert(uuid.clone(), None);
        let task_uuid = uuid.clone();
        let root = root.clone();
        let cache = cache.clone();
        let index = state.artwork_index.clone();
        tasks.push(Task::perform(
            async move {
                tokio::task::spawn_blocking(move || {
                    let index = super::artwork_index(&index, &root)?;
                    crate::artwork::preview_source(index, &row)
                        .and_then(|(source, sha512)| {
                            let thumb = crate::images::ensure_thumb(&source, &cache, &sha512)?;
                            Ok((source, thumb))
                        })
                        .map_err(|error| error.to_string())
                })
                .await
                .unwrap_or_else(|error| Err(error.to_string()))
            },
            move |result| Message::RowPreviewFinished {
                uuid: task_uuid,
                result,
            },
        ));
    }
    Task::batch(tasks)
}

/// A provider or model choice; the current one shows pressed.
fn choice<'a>(label: String, selected: bool, message: Message) -> Element<'a, Message> {
    button(text(label))
        .padding([5, 10])
        .style(style::tab(selected))
        .on_press(message)
        .into()
}

/// The Calendar toolbar's AI provider choices.
fn provider_choices<'a>(state: &App) -> Vec<Element<'a, Message>> {
    let providers = crate::metadata::available_sources().iter();
    providers
        .map(|&source| {
            let label = match source {
                Source::OpenRouter => "OpenRouter",
                Source::Local => "Local Ollama",
            };
            let selected = state.source == source;
            choice(label.into(), selected, Message::SelectSource(source))
        })
        .collect()
}

/// The Calendar toolbar's vision model choices.
fn model_choices<'a>(state: &App) -> Vec<Element<'a, Message>> {
    (VISION_MODELS.iter())
        .map(|model| {
            let message = Message::SelectModel(model.clone());
            choice(model.ollama_name.clone(), state.model == *model, message)
        })
        .collect()
}

/// A labelled row of choices.
fn group<'a>(
    label: &'static str,
    choices: Vec<Element<'a, Message>>,
) -> iced::widget::Row<'a, Message> {
    row![text(label)]
        .extend(choices)
        .spacing(6)
        .align_y(iced::Alignment::Center)
}

/// The local install confirmation, while it waits, in the Calendar toolbar.
pub fn consent_row(state: &App) -> Option<Element<'_, Message>> {
    state.local_install_consent_pending().then(|| {
        container(
            row![
                text(format!("Install {} and generate?", state.model.ollama_name))
                    .width(Length::Fill),
                button("Confirm install and generate").on_press(Message::ConfirmLocalInstall),
                button("Cancel").on_press(Message::CancelLocalInstall),
            ]
            .spacing(8),
        )
        .padding(8)
        .width(Length::Fill)
        .style(style::notice)
        .into()
    })
}

/// The Calendar's toolbar: the provider and model choices, Generate missing (N) with N the
/// undelivered publications lacking a title or description, then the batch summary, the local
/// fit and the install confirmation when they apply. It is always present and keeps its
/// optional lines inside, so the months' list keeps its tree slot.
pub(super) fn toolbar(state: &App) -> Element<'_, Message> {
    let missing = state.marked_generation_ids().len();
    let generate = button(text(format!("Generate missing ({missing})")))
        .padding([5, 10])
        .on_press(Message::GenerateMarked);
    column![
        row![
            group("AI provider", provider_choices(state)),
            group("Model", model_choices(state)),
            generate,
        ]
        .spacing(16)
        .wrap()
        .vertical_spacing(6)
    ]
    .push(batch_summary(state).map(text))
    .push((state.source == Source::Local).then(|| local_fit_view(state)))
    .push(consent_row(state))
    .spacing(6)
    .padding(iced::Padding {
        bottom: 8.0,
        ..iced::Padding::ZERO
    })
    .into()
}

/// The Calendar panel's title input and description editor. `find_focused` sees only widgets
/// with an id: Tab and Enter typed there must not reach the board.
pub(super) const TITLE_INPUT: &str = "calendar-panel-title";
pub(super) const DESCRIPTION_EDITOR: &str = "calendar-panel-description";

/// The Calendar panel's describing part: Title, Description, Generate with its state line, and
/// Save draft with the saved/unsaved line. None once something was sent: its text is locked.
pub(super) fn panel_fields<'a>(state: &'a App, row: &'a Value) -> Option<Element<'a, Message>> {
    if has_delivery_success(row) {
        return None;
    }
    let uuid = row.get("uuid")?.as_str()?;
    let (title, description) = shown_text(state, row, uuid);
    let generate = button(text("Generate").size(12)).on_press(Message::GenerateOne(uuid.into()));
    let save = button(text("Save draft").size(12)).on_press(Message::SaveDraft(uuid.into()));
    let line = |button, status| {
        row![button]
            .push(status)
            .spacing(8)
            .align_y(iced::Alignment::Center)
    };
    Some(
        column![
            text("Title"),
            title_input(uuid, title).id(TITLE_INPUT),
            text("Description"),
            description_editor(state, uuid, description),
            line(generate, generation_line(state, uuid)),
            line(save, Some(saved_status(state, uuid))),
        ]
        .spacing(8)
        .into(),
    )
}

/// The title and description the panel shows: its draft's when it has one, else the stored ones.
fn shown_text<'a>(state: &'a App, row: &'a Value, uuid: &str) -> (&'a str, &'a str) {
    let draft = state.drafts.get(uuid);
    let field = |key, draft_text: fn(&'a super::Draft) -> &'a str| {
        draft
            .map(draft_text)
            .or_else(|| row.get(key)?.as_str())
            .unwrap_or("")
    };
    (
        field("title", super::Draft::title),
        field("description", super::Draft::description),
    )
}

/// The title input; Enter saves the draft.
fn title_input<'a>(uuid: &str, title: &str) -> iced::widget::TextInput<'a, Message> {
    let (title_uuid, save_uuid) = (uuid.to_owned(), uuid.to_owned());
    text_input("Title", title)
        .on_input(move |value| Message::Edited {
            uuid: title_uuid.clone(),
            field: super::drafts::Field::Title,
            text: value,
        })
        .on_submit(Message::SaveDraft(save_uuid))
        .style(style::input)
}

/// "Title: saved; description: unsaved".
fn saved_status<'a>(state: &App, uuid: &str) -> Element<'a, Message> {
    let draft = state.drafts.get(uuid);
    let saved = |field| {
        if draft.is_some_and(|d| d.is_field_dirty(field)) {
            "unsaved"
        } else {
            "saved"
        }
    };
    style::warning(format!(
        "Title: {}; description: {}",
        saved(super::drafts::Field::Title),
        saved(super::drafts::Field::Description)
    ))
}

/// The summary line under "Generate missing (N)".
pub fn batch_summary(state: &App) -> Option<String> {
    Some(match state.batch.as_ref()? {
        BatchProgress::Running {
            ids, active: None, ..
        } => format!("Preparing {}…", ids.len()),
        BatchProgress::Running {
            ids,
            active: Some(active),
            done,
            failed,
        } => format!(
            "Generating {} of {} · {done} done · {failed} failed",
            active + 1,
            ids.len()
        ),
        BatchProgress::Finished {
            succeeded, failed, ..
        } => {
            let mut summary = format!("Generated {succeeded} of {}", succeeded + failed);
            if *failed > 0 {
                summary.push_str(&format!(" · {failed} failed"));
            }
            summary
        }
        BatchProgress::Failed(error) => format!("Generation failed: {error}"),
    })
}

fn local_fit_view(state: &App) -> Element<'_, Message> {
    match state.local_fit_status() {
        Some(status) => text(fit_line(status)).into(),
        None => text("Checking local model fit…").into(),
    }
}

/// "Local fit: good — fits this host. Model is installed.", one period after the fit note
/// whether or not the note ends with one.
fn fit_line(status: &LocalStatus) -> String {
    let reason: String = status.fit.reason.chars().take(512).collect();
    let reason = reason.trim_end_matches('.');
    let availability = if !status.fit.fit {
        "This model does not fit this host."
    } else if !status.available {
        "Ollama is unavailable; generation cannot continue."
    } else if status.installed {
        "Model is installed."
    } else {
        "Model is not installed; installation requires confirmation."
    };
    format!(
        "Local fit: {} — {}. {}",
        status.fit.level,
        if reason.is_empty() {
            "No additional fit notes"
        } else {
            reason
        },
        availability
    )
}

/// A publication's one generation state line; `Generating…` alone is boxed, so the active one
/// stands out.
fn generation_line<'a>(state: &App, uuid: &str) -> Option<Element<'a, Message>> {
    Some(match state.generation_state(uuid) {
        Some(GenerationState::Queued) => text("Queued").color(style::MUTED).into(),
        Some(GenerationState::Generating) => container(text("Generating…"))
            .padding([2, 8])
            .style(style::active)
            .into(),
        Some(GenerationState::Generated) => text("Generated").color(style::TODAY).into(),
        Some(GenerationState::Failed(error)) => text(format!("Failed: {error}"))
            .color(style::ERROR)
            .wrapping(text::Wrapping::WordOrGlyph)
            .into(),
        None => return None,
    })
}

/// The panel's description editor. Escape leaves it without reaching the app: iced lets a
/// lone `Unfocus` through, where it would close the Calendar panel.
fn description_editor<'a>(
    state: &'a App,
    uuid: &str,
    description: &'a str,
) -> Element<'a, Message> {
    // tiny-skia can paint an editor's last line over the viewer; keep its height without the editor.
    if state.viewer.is_some() {
        return container(text(description)).height(120).clip(true).into();
    }
    let Some(editor) = state.description_editors.get(uuid) else {
        return text(description).into();
    };
    let uuid = uuid.to_owned();
    text_editor(editor)
        .placeholder("Description")
        .height(120)
        .on_action(move |action| Message::DescriptionAction {
            uuid: uuid.clone(),
            action,
        })
        .key_binding(|press| match Binding::from_key_press(press)? {
            Binding::Unfocus => Some(Binding::Sequence(vec![Binding::Unfocus])),
            binding => Some(binding),
        })
        .style(style::editor)
        .id(DESCRIPTION_EDITOR)
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metadata::Fit;

    fn status(reason: &str) -> LocalStatus {
        LocalStatus {
            fit: Fit {
                fit: true,
                level: "good".into(),
                reason: reason.into(),
            },
            installed: true,
            available: true,
        }
    }

    #[test]
    fn fit_line_puts_one_period_after_the_fit_note() {
        for reason in ["fits this host.", "fits this host"] {
            assert_eq!(
                fit_line(&status(reason)),
                "Local fit: good — fits this host. Model is installed."
            );
        }
        assert_eq!(
            fit_line(&status("")),
            "Local fit: good — No additional fit notes. Model is installed."
        );
    }
}
