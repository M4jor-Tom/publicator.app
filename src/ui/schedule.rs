use super::{App, Message, style};
use crate::{
    application::Application,
    error::Result,
    model::{effective_schedule, has_delivery_success},
    scheduling::{is_unscheduled, profiles, timezone},
    workflow::{self, DateEdit},
};
use chrono::{DateTime, Utc};
use iced::{
    Alignment, Element, Length, Task,
    widget::{checkbox, column, container, pick_list, row, stack, text, text_input},
};
use serde_json::Value;
use std::{
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

/// Returns whether a profile change reset the row's unsent DeviantArt options.
pub fn edit_date(application: &Application, uuid: &str, edit: DateEdit, now: i64) -> Result<bool> {
    application.mutate(Some(uuid), |store| {
        workflow::edit_date(store, uuid, edit, now)
    })
}

/// `edit_date` off the UI thread, at the time it runs; the error is its message.
pub(super) async fn edit_off_thread(
    application: Arc<Application>,
    uuid: String,
    edit: DateEdit,
) -> std::result::Result<bool, String> {
    let now = super::calendar::now();
    tokio::task::spawn_blocking(move || edit_date(&application, &uuid, edit, now))
        .await
        .unwrap_or_else(|error| Err(crate::error::Error::Config(error.to_string())))
        .map_err(|error| error.to_string())
}

/// The single path for the panel's profile, custom date, lock and unlock saves: any of them
/// supersedes the row's unsaved custom input. While a save or publish run is under way it
/// changes nothing and says why. A preset that resets DeviantArt options says so.
pub(super) fn date_task(app: &mut App, uuid: String, edit: DateEdit) -> Task<Message> {
    if let Some(wait) = super::calendar::moves_blocked(app) {
        app.result = Some(wait.into());
        return Task::none();
    }
    app.custom_dates.remove(&uuid);
    let profile = match &edit {
        DateEdit::Preset(name) => name.clone(),
        _ => String::new(),
    };
    let application = app.application.clone();
    app.busy = true;
    Task::perform(edit_off_thread(application, uuid, edit), move |result| {
        Message::WorkflowFinished {
            message: match result {
                Ok(true) => format!("Tiers and price now follow {profile}"),
                Ok(false) => "Saved schedule date".into(),
                Err(_) => "Could not save the date".into(),
            },
            result: result.map(|_reset| ()),
        }
    })
}

pub(super) fn custom_task(app: &mut App, uuid: String) -> Task<Message> {
    let Some((date, time)) = app.custom_dates.get(&uuid).cloned() else {
        return Task::none();
    };
    date_task(app, uuid, DateEdit::Custom(format!("{date}T{time}")))
}

pub(super) fn delete_task(app: &mut App) -> Task<Message> {
    if app.busy {
        app.result = Some("Wait for the current save to finish before deleting".into());
        return Task::none();
    }
    let Some(uuid) = app.pending_publication_delete.take() else {
        return Task::none();
    };
    if app.drafts.get(&uuid).is_some_and(|draft| draft.is_saving()) {
        app.result = Some("Wait for the draft save to finish before deleting".into());
        return Task::none();
    }
    let application = app.application.clone();
    app.busy = true;
    Task::perform(
        async move {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs() as i64;
            let deleted = uuid.clone();
            let result =
                tokio::task::spawn_blocking(move || application.delete_publication(&deleted, now))
                    .await
                    .unwrap_or_else(|error| Err(crate::error::Error::Config(error.to_string())))
                    .map_err(|error| error.to_string());
            (uuid, result)
        },
        |(uuid, result)| Message::PublicationDeleted { uuid, result },
    )
}

/// The confirmation for a Delete…, floating over the Calendar.
pub(super) fn delete_banner(state: &App) -> Option<Element<'_, Message>> {
    let uuid = state.pending_publication_delete.as_deref()?;
    let title = state
        .publication(uuid)
        .and_then(|row| row.get("title")?.as_str())
        .filter(|title| !title.is_empty())
        .unwrap_or("Untitled");
    Some(style::confirmation(
        format!(
            "Delete publication {title} ({uuid})? Its artwork returns to Pick. Unsaved edits for this publication will be discarded."
        ),
        Message::ConfirmDeletePublication,
        Message::CancelDeletePublication,
    ))
}

/// A button asking to delete its publication entry.
pub(super) fn delete_button<'a>(uuid: String) -> iced::widget::Button<'a, Message> {
    style::wide("Delete…").on_press(Message::AskDeletePublication(uuid))
}

pub(super) fn date_parts(state: &App, row: &Value) -> (String, String) {
    let uuid = row.get("uuid").and_then(Value::as_str).unwrap_or_default();
    if let Some(parts) = state.custom_dates.get(uuid) {
        return parts.clone();
    }
    timezone(state.application.store().config())
        .ok()
        .and_then(|zone| local_schedule(row, zone))
        .map(|local| {
            (
                local.format("%Y-%m-%d").to_string(),
                local.format("%H:%M").to_string(),
            )
        })
        .unwrap_or_default()
}

/// The effective schedule in the configured timezone, as the cards and table show it.
pub(super) fn date_label(state: &App, row: &Value) -> String {
    let zone = timezone(state.application.store().config()).unwrap_or(chrono_tz::UTC);
    local_schedule(row, zone)
        .map(|local| local.format("%Y-%m-%d %H:%M %Z").to_string())
        .unwrap_or_else(|| "Date unavailable".into())
}

fn local_schedule(row: &Value, zone: chrono_tz::Tz) -> Option<DateTime<chrono_tz::Tz>> {
    effective_schedule(row)
        .and_then(|ts| DateTime::<Utc>::from_timestamp(ts, 0))
        .map(|date| date.with_timezone(&zone))
}

/// The panel's date inputs. `find_focused` sees only widgets with an id: Tab and Enter typed
/// there must not reach the board.
pub(super) const DATE_INPUT: &str = "calendar-panel-date";
const TIME_INPUT: &str = "calendar-panel-time";

/// The width of the panel's control labels, so their controls share a left edge.
const LABEL_WIDTH: f32 = 56.0;

/// The Profile pick list, its label drawn over it. ponytail: iced 0.14's tiny-skia renderer
/// repaints a pick list's own label, which is vertically centred, only from its centre down,
/// so switching cards left half of the previous label behind. A `text` label repaints whole.
/// Drop the overlay once iced fixes `Text::Cached` damage.
fn profile_picker<'a>(
    names: Vec<String>,
    current: Option<String>,
    uuid: String,
) -> Element<'a, Message> {
    let (label, color) = match &current {
        Some(name) => (name.clone(), iced::Color::BLACK),
        None => ("Custom / unassigned".to_owned(), style::PLACEHOLDER),
    };
    let picker = pick_list(names, current, move |profile| Message::PresetDate {
        uuid: uuid.clone(),
        profile,
    })
    .placeholder("Custom / unassigned")
    .style(style::select_unlabelled)
    .width(Length::Fill);
    // The pick list's own padding, and room for its arrow.
    let padding = iced::Padding {
        left: 10.0,
        right: 30.0,
        ..iced::Padding::ZERO
    };
    // A long name is cut short of the arrow rather than wrapped.
    let label = container(text(label).color(color).wrapping(text::Wrapping::None))
        .width(Length::Fill)
        .clip(true);
    let label = container(label)
        .padding(padding)
        .width(Length::Fill)
        .height(Length::Fill)
        .align_y(Alignment::Center);
    stack![picker, label].width(Length::Fill).into()
}

/// The Calendar panel's date controls: Profile, the custom date and time with Save custom, Lock
/// and Unschedule, inactive while unscheduled. None once something was sent: its date is locked.
pub(super) fn panel_controls<'a>(state: &App, row: &Value) -> Option<Element<'a, Message>> {
    if has_delivery_success(row) {
        return None;
    }
    let uuid = row.get("uuid")?.as_str()?.to_owned();
    let names: Vec<String> = profiles(state.application.store().config())
        .unwrap_or_default()
        .into_iter()
        .map(|profile| profile.name)
        .collect();
    let current = row
        .get("scheduleProfile")
        .and_then(Value::as_str)
        .filter(|name| names.iter().any(|known| known == name))
        .map(str::to_owned);
    let locked = row.get("scheduleIsManual").and_then(Value::as_bool) == Some(true);
    let (date, time) = date_parts(state, row);
    let (preset_uuid, date_uuid, time_uuid, lock_uuid, save_uuid) = (
        uuid.clone(),
        uuid.clone(),
        uuid.clone(),
        uuid.clone(),
        uuid.clone(),
    );
    Some(
        column![
            row![
                text("Profile").width(LABEL_WIDTH),
                profile_picker(names, current, preset_uuid),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
            row![
                text("Date").width(LABEL_WIDTH),
                text_input("YYYY-MM-DD", &date)
                    .id(DATE_INPUT)
                    .on_input(move |value| Message::CustomDate {
                        uuid: date_uuid.clone(),
                        value
                    })
                    .style(style::input)
                    .width(Length::Fill),
                text_input("HH:MM", &time)
                    .id(TIME_INPUT)
                    .on_input(move |value| Message::CustomTime {
                        uuid: time_uuid.clone(),
                        value
                    })
                    .style(style::input)
                    .width(Length::Fixed(80.0)),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
            style::wide("Save custom").on_press(Message::SaveCustomDate(save_uuid)),
            checkbox(locked)
                .label("Lock")
                .on_toggle(move |locked| Message::SetLock {
                    uuid: lock_uuid.clone(),
                    locked,
                }),
            style::wide("Unschedule")
                .on_press_maybe((!is_unscheduled(row)).then_some(Message::Unschedule(uuid))),
        ]
        .spacing(8)
        .into(),
    )
}
