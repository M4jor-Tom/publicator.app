use super::{App, BatchProgress, GenerationState, Message, style};
use crate::{
    metadata::{Source, VISION_MODELS},
    model::{has_delivery_success, metadata_blank},
};
use iced::{
    Element, Length, Rectangle, Renderer, Size, Task, Theme,
    advanced::{Layout, Widget, layout, mouse, renderer, text::paragraph, widget::Tree},
    widget::{
        Column, button, column, container, row, text, text_editor, text_editor::Binding, text_input,
    },
};
use serde_json::Value;

const ROW_ART_HEIGHT: f32 = 108.0;
const ROWS_MIN_WINDOW_WIDTH: f32 = 760.0;

/// Publication thumbnails for the on-screen placeholders of the Schedule, Describe and Publish
/// lists, which report row UUIDs (Pick's report candidate paths and match no row).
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

/// A provider, model or layout choice: compact in a row, else as wide as its column; the current
/// one shows pressed.
fn choice<'a>(
    label: String,
    selected: bool,
    message: Message,
    compact: bool,
) -> Element<'a, Message> {
    let button = if compact {
        button(text(label)).padding([5, 10])
    } else {
        style::wide(label)
    };
    button.style(style::tab(selected)).on_press(message).into()
}

/// The AI provider choices, shared by Describe and the Calendar toolbar.
fn provider_choices<'a>(state: &App, compact: bool) -> Vec<Element<'a, Message>> {
    let providers = crate::metadata::available_sources().iter();
    providers
        .map(|&source| {
            let label = match source {
                Source::OpenRouter => "OpenRouter",
                Source::Local => "Local Ollama",
            };
            let selected = state.source == source;
            choice(
                label.into(),
                selected,
                Message::SelectSource(source),
                compact,
            )
        })
        .collect()
}

/// The vision model choices, shared by Describe and the Calendar toolbar.
fn model_choices<'a>(state: &App, compact: bool) -> Vec<Element<'a, Message>> {
    (VISION_MODELS.iter())
        .map(|model| {
            let message = Message::SelectModel(model.clone());
            choice(
                model.ollama_name.clone(),
                state.model == *model,
                message,
                compact,
            )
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

/// The provider, model and layout choices, Generate marked and its summary.
fn controls(state: &App) -> Column<'_, Message> {
    let compact = state.describe_layout == DescribeLayout::Rows;
    let providers = provider_choices(state, compact);
    let models = model_choices(state, compact);
    let layouts = [
        (DescribeLayout::Grid, "Grid"),
        (DescribeLayout::Rows, "Rows"),
    ]
    .into_iter()
    .map(|(layout, label)| {
        choice(
            label.into(),
            state.describe_layout == layout,
            Message::SelectDescribeLayout(layout),
            compact,
        )
    });
    let mut controls = column![].spacing(8);
    if compact {
        controls = controls.push(
            row![
                group("AI provider", providers),
                group("Model", models),
                group("Layout", layouts.collect()),
                button("Generate marked")
                    .padding([5, 10])
                    .on_press(Message::GenerateMarked)
            ]
            .spacing(16)
            .wrap(),
        );
    } else {
        controls = controls
            .push(text("AI provider"))
            .extend(providers)
            .push(text("Model"))
            .extend(models)
            .push(text("Layout"))
            .extend(layouts)
            .push(text(format!(
                "Selected: {:?} / {}",
                state.source, state.model.ollama_name
            )))
            .push(style::wide("Generate marked").on_press(Message::GenerateMarked));
    }
    if let Some(summary) = batch_summary(state) {
        controls = controls.push(text(summary));
    }
    if state.source == Source::Local {
        controls = controls.push(local_fit_view(state));
    }
    controls
}

pub fn view(state: &App) -> Element<'_, Message> {
    let mut cards = vec![controls(state).into()];
    cards.extend(publication_cards(state));
    let list = match state.describe_layout {
        DescribeLayout::Grid => style::cards(cards),
        DescribeLayout::Rows => style::rows(cards),
    };
    let list = super::tab_scrollable(super::Tab::Describe, list);
    let list = if state.describe_layout == DescribeLayout::Rows {
        list.spacing(4)
    } else {
        list
    };
    column![super::floating(list, super::schedule::delete_banner(state))]
        .push(consent_row(state))
        .spacing(12)
        .into()
}

/// The local install confirmation, while it waits; Describe and the Calendar toolbar show it.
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
            group("AI provider", provider_choices(state, true)),
            group("Model", model_choices(state, true)),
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
            description_editor(state, uuid, description, Some(DESCRIPTION_EDITOR)),
            line(generate, generation_line(state, uuid, false)),
            line(save, Some(saved_status(state, uuid))),
        ]
        .spacing(8)
        .into(),
    )
}

/// The title and description a card shows: its draft's when it has one, else the stored ones.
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

/// The listed publications' cards, the current batch's first.
fn publication_cards(state: &App) -> Vec<Element<'_, Message>> {
    let mut cards = Vec::new();
    for row in ordered_rows(
        state.publications.as_deref().unwrap_or_default(),
        state.batch_ids(),
        state.revealed_publication(),
    ) {
        let Some(uuid) = row.get("uuid").and_then(Value::as_str).map(str::to_owned) else {
            continue;
        };
        cards.push(metadata_card(state, row, uuid));
    }
    cards
}

/// The summary line under "Generate marked".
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
    let Some(status) = state.local_fit_status() else {
        return text("Checking local model fit…").into();
    };
    let reason: String = status.fit.reason.chars().take(512).collect();
    let availability = if !status.fit.fit {
        "This model does not fit this host."
    } else if !status.available {
        "Ollama is unavailable; generation cannot continue."
    } else if status.installed {
        "Model is installed."
    } else {
        "Model is not installed; installation requires confirmation."
    };
    text(format!(
        "Local fit: {} — {}. {}",
        status.fit.level,
        if reason.is_empty() {
            "No additional fit notes"
        } else {
            &reason
        },
        availability
    ))
    .into()
}

/// A card's one generation state line; `Generating…` alone is boxed, so the active card
/// stands out.
fn generation_line<'a>(state: &App, uuid: &str, marked: bool) -> Option<Element<'a, Message>> {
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
        None if marked => style::warning("Marked for generation"),
        None => return None,
    })
}

fn layout_card<'a>(
    state: &'a App,
    uuid: &str,
    details: Element<'a, Message>,
) -> Element<'a, Message> {
    if state.describe_layout == DescribeLayout::Grid {
        return style::card(column![state.row_art(uuid, 240.0), details].spacing(8)).into();
    }
    let content: Element<'a, Message> = if state.window_width >= ROWS_MIN_WINDOW_WIDTH {
        row![
            container(state.row_art(uuid, ROW_ART_HEIGHT)).width(164),
            details
        ]
        .spacing(12)
        .into()
    } else {
        column![state.row_art(uuid, ROW_ART_HEIGHT), details]
            .spacing(6)
            .into()
    };
    style::card(content).padding(8).into()
}

fn metadata_card<'a>(state: &'a App, row: &'a Value, uuid: String) -> Element<'a, Message> {
    let compact = state.describe_layout == DescribeLayout::Rows;
    let (title, description) = shown_text(state, row, &uuid);
    let title_input = title_input(&uuid, title);
    let status = saved_status(state, &uuid);
    let progress = generation_line(state, &uuid, metadata_blank(title, description));
    let date = text(super::schedule::date_label(state, row));
    let revealed = state.revealed_publication() == Some(uuid.as_str());
    let actions = [
        ("Generate one", Message::GenerateOne(uuid.clone())),
        ("Save draft", Message::SaveDraft(uuid.clone())),
        ("Delete…", Message::AskDeletePublication(uuid.clone())),
    ];
    let mut details;
    if compact {
        details = column![row![date, status].push(progress).spacing(12).wrap()]
            .spacing(4)
            .width(Length::Fill);
        if revealed {
            details = details.push(style::warning("Opened from Calendar"));
        }
        details = details.push(
            row![text("Title"), title_input]
                .spacing(8)
                .align_y(iced::Alignment::Center),
        );
        let expanded = state.expanded_description.as_ref() == Some(&uuid);
        let edit = button(if expanded {
            "Done editing"
        } else {
            "Edit description"
        })
        .on_press(Message::ToggleDescriptionEditor(uuid.clone()));
        details = if expanded {
            details
                .push(
                    row![text("Description"), edit]
                        .spacing(8)
                        .align_y(iced::Alignment::Center),
                )
                .push(description_editor(state, &uuid, description, None))
        } else {
            details.push(
                row![Element::new(DescriptionPreview(description)), edit]
                    .spacing(8)
                    .align_y(iced::Alignment::Center),
            )
        };
        details = details.push(
            iced::widget::Row::with_children(
                actions
                    .map(|(label, action)| button(label).padding([5, 10]).on_press(action).into()),
            )
            .spacing(6)
            .wrap(),
        );
    } else {
        details = column![date].spacing(8).push(progress);
        if revealed {
            details = details.push(style::warning("Opened from Calendar"));
        }
        details = details
            .push(text("Title"))
            .push(title_input)
            .push(text("Description"))
            .push(description_editor(state, &uuid, description, None))
            .push(
                Column::with_children(
                    actions.map(|(label, action)| style::wide(label).on_press(action).into()),
                )
                .spacing(8),
            )
            .push(status);
    }
    layout_card(state, &uuid, details.into())
}

/// The description editor, with widget `id` when given. Escape leaves it without reaching the
/// app: iced lets a lone `Unfocus` through, where it would close the Calendar panel.
fn description_editor<'a>(
    state: &'a App,
    uuid: &str,
    description: &'a str,
    id: Option<&'static str>,
) -> Element<'a, Message> {
    // tiny-skia can paint an editor's last line over the viewer; keep its height without the editor.
    if state.viewer.is_some() {
        return container(text(description)).height(120).clip(true).into();
    }
    let Some(editor) = state.description_editors.get(uuid) else {
        return text(description).into();
    };
    let uuid = uuid.to_owned();
    let mut editor = text_editor(editor)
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
        .style(style::editor);
    if let Some(id) = id {
        editor = editor.id(id);
    }
    editor.into()
}

/// A two-line resting preview. Measure with the same font and wrapping that we draw with;
/// counting characters or source lines cannot tell whether a particular window clips the text.
struct DescriptionPreview<'a>(&'a str);

#[derive(Default)]
struct PreviewText {
    full: paragraph::Plain<<Renderer as iced::advanced::text::Renderer>::Paragraph>,
    clipped: paragraph::Plain<<Renderer as iced::advanced::text::Renderer>::Paragraph>,
    cue: paragraph::Plain<<Renderer as iced::advanced::text::Renderer>::Paragraph>,
    overflow: bool,
}

impl Widget<Message, Theme, Renderer> for DescriptionPreview<'_> {
    fn tag(&self) -> iced::advanced::widget::tree::Tag {
        iced::advanced::widget::tree::Tag::of::<PreviewText>()
    }

    fn state(&self) -> iced::advanced::widget::tree::State {
        iced::advanced::widget::tree::State::new(PreviewText::default())
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fixed(40.0))
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let size = self.size();
        let bounds = limits.resolve(size.width, size.height, Size::ZERO);
        let state = tree.state.downcast_mut::<PreviewText>();
        let format = || text::Format {
            line_height: text::LineHeight::Absolute(20.0.into()),
            shaping: text::Shaping::Advanced,
            wrapping: text::Wrapping::WordOrGlyph,
            ..text::Format::default()
        };
        let measure = |width| layout::Limits::new(Size::ZERO, Size::new(width, f32::INFINITY));
        let body = if self.0.trim().is_empty() {
            "No description"
        } else {
            self.0
        };
        text::layout(
            &mut state.full,
            renderer,
            &measure(bounds.width),
            body,
            format(),
        );
        state.overflow = state.full.min_height() > bounds.height;
        if state.overflow {
            text::layout(
                &mut state.cue,
                renderer,
                &measure(bounds.width),
                "…",
                format(),
            );
            let body_width = (bounds.width - state.cue.min_width() - 6.0).max(0.0);
            text::layout(
                &mut state.clipped,
                renderer,
                &measure(body_width),
                body,
                format(),
            );
        }
        layout::Node::new(bounds)
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        _theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        _cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let bounds = layout.bounds();
        let Some(clip) = bounds.intersection(viewport) else {
            return;
        };
        let state = tree.state.downcast_ref::<PreviewText>();
        let body = if state.overflow {
            &state.clipped
        } else {
            &state.full
        };
        text::draw(
            renderer,
            style,
            bounds,
            body.raw(),
            text::Style::default(),
            &clip,
        );
        if state.overflow {
            let cue_bounds = Rectangle {
                x: bounds.x + bounds.width - state.cue.min_width(),
                y: bounds.y + bounds.height - state.cue.min_height(),
                width: state.cue.min_width(),
                height: state.cue.min_height(),
            };
            text::draw(
                renderer,
                style,
                cue_bounds,
                state.cue.raw(),
                text::Style {
                    color: Some(style::ACCENT),
                },
                &clip,
            );
        }
    }
}

/// Undelivered rows; the `batch` ones first, in its order, the others in store order.
pub(super) fn ordered_rows<'a>(
    rows: &'a [Value],
    batch: &[String],
    target: Option<&str>,
) -> Vec<&'a Value> {
    let mut listed: Vec<_> = rows
        .iter()
        .filter(|row| !has_delivery_success(row))
        .collect();
    // A stable sort: rows outside the batch keep their store order.
    listed.sort_by_key(|row| {
        row.get("uuid")
            .and_then(Value::as_str)
            .and_then(|uuid| batch.iter().position(|id| id == uuid))
            .unwrap_or(usize::MAX)
    });
    super::revealed_rows(listed.into_iter(), target)
}

/// The Describe card arrangement, kept in memory for the session.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DescribeLayout {
    /// Cards in a responsive grid.
    Grid,
    /// One full-width card per row.
    #[default]
    Rows,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn revealed_scheduled_publication_is_first_without_reordering_saved_rows() {
        let rows = vec![
            serde_json::json!({"uuid":"first"}),
            serde_json::json!({"uuid":"target"}),
        ];
        let ordered = ordered_rows(&rows, &[], Some("target"));
        assert_eq!(ordered[0]["uuid"], "target");
        assert_eq!(rows[0]["uuid"], "first");
    }

    #[test]
    fn only_undelivered_rows_are_listed() {
        let rows = vec![
            serde_json::json!({"uuid":"pending", "apparitions":[{"platformName":"deviantart","state":"unpublished"}]}),
            serde_json::json!({"uuid":"delivered", "apparitions":[{"platformName":"deviantart","state":"published_or_scheduled"}]}),
            serde_json::json!({"uuid":"bare"}),
        ];
        let ordered = ordered_rows(&rows, &[], None);
        let uuids: Vec<_> = ordered.iter().map(|row| row["uuid"].clone()).collect();
        assert_eq!(uuids, ["pending", "bare"]);
    }

    fn uuids(ordered: &[&Value]) -> Vec<String> {
        ordered
            .iter()
            .map(|row| row["uuid"].as_str().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn batch_rows_come_first_in_batch_order_and_the_rest_keep_store_order() {
        let rows: Vec<_> = ["a", "b", "c", "d", "e"]
            .map(|uuid| serde_json::json!({"uuid": uuid}))
            .into();
        let batch = ["d".to_owned(), "b".to_owned()];
        assert_eq!(
            uuids(&ordered_rows(&rows, &batch, None)),
            ["d", "b", "a", "c", "e"]
        );
        // The Calendar-revealed row still swaps to the top.
        assert_eq!(
            uuids(&ordered_rows(&rows, &batch, Some("e"))),
            ["e", "b", "a", "c", "d"]
        );
    }
}
