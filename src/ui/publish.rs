use super::{App, Message, style};
use crate::{
    config::Config,
    model::has_planned_date,
    publish_journal::{AttemptState, AttemptStatus, ReconcileOutcome},
    publishing::{PublishCellOutcome, PublishCellState, pending_deviantart},
    workflow::{listed_in_publish, owed},
};
use iced::{
    Element, Length,
    widget::{button, checkbox, column, container, row, table, text, text_input},
};
use serde_json::Value;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SelectionState {
    None,
    Partial,
    All,
}

pub fn selection_state(selected: &[bool]) -> SelectionState {
    match (
        selected.iter().any(|value| *value),
        selected.iter().all(|value| *value),
    ) {
        (false, _) => SelectionState::None,
        (true, true) => SelectionState::All,
        (true, false) => SelectionState::Partial,
    }
}

pub fn view(state: &App) -> Element<'_, Message> {
    let mut content = column![
        text("Cell keyboard: F6 enter/exit · Tab/Shift+Tab move · Space toggle · Esc exit")
            .color(style::MUTED),
    ]
    .spacing(10);
    if state.publish_keyboard_mode {
        let focus = state
            .publish_keyboard_focus
            .as_ref()
            .map(|(uuid, platform)| {
                format!("Keyboard focus: {uuid} — {}", platform_label(platform))
            })
            .unwrap_or_else(|| "No editable platform cell to focus".into());
        content = content.push(text(focus));
    }
    if let Some(error) = &state.publish_lock_error {
        content =
            content.push(text(format!("Publish status unavailable: {error}")).color(style::ERROR));
    }

    let rows = ordered_rows(
        state.publications.as_deref().unwrap_or_default(),
        state.application.store().config(),
        state.revealed_publication(),
    );
    let mut list = column![
        container(
            table(
                [
                    table::column(text("Publication").font(style::BOLD), |publication| {
                        summary(state, publication)
                    })
                    .width(Length::Fill),
                    table::column(platform_header(state, &rows, "deviantart"), |publication| {
                        platform_cell(state, publication, "deviantart")
                    },)
                    .width(Length::Fill),
                    table::column(
                        platform_header(state, &rows, "subscribestar"),
                        |publication| platform_cell(state, publication, "subscribestar"),
                    )
                    .width(Length::Fill),
                ],
                rows,
            )
            .width(Length::Fill)
            .padding(12)
            .separator(1),
        )
        .style(style::cell)
    ]
    .spacing(12);
    for attempt in state.unresolved_publish_attempts() {
        list = list.push(
            container(attempt_view(state, attempt))
                .padding(12)
                .width(Length::Fill)
                .style(style::notice),
        );
    }
    // The optional status lines stay inside one header child, so the list keeps its slot.
    column![
        publish_actions(state, content),
        super::tab_scrollable(super::Tab::Publish, list),
    ]
    .spacing(10)
    .into()
}

/// Whether each of the column's editable cells is checked; none leaves the header disabled.
pub(super) fn column_selections(state: &App, rows: &[&Value], platform: &str) -> Vec<bool> {
    rows.iter()
        .filter_map(|row| {
            let uuid = row["uuid"].as_str()?;
            if state.selection_locked(Some(uuid)) {
                return None;
            }
            match delivery(state.application.store().config(), row, platform) {
                Delivery::Pending(app) => Some(app.is_some()),
                _ => None,
            }
        })
        .collect()
}

fn platform_header(
    state: &App,
    rows: &[&Value],
    platform: &'static str,
) -> Element<'static, Message> {
    let selections = column_selections(state, rows, platform);
    let selection = selection_state(&selections);
    let control = checkbox(selection == SelectionState::All).label(platform_label(platform));
    column![
        control.on_toggle_maybe(
            (!selections.is_empty())
                .then_some(move |selected| { Message::SelectColumn { platform, selected } })
        ),
        text(format!(
            "{}{}",
            if platform == "subscribestar" {
                "Selection only · "
            } else {
                ""
            },
            match selection {
                SelectionState::None => "None selected",
                SelectionState::Partial => "Some selected",
                SelectionState::All => "All selected",
            }
        ))
        .size(13)
        .color(style::MUTED),
    ]
    .spacing(4)
    .into()
}

fn platform_label(platform: &str) -> &'static str {
    match platform {
        "deviantart" => "DeviantArt",
        "subscribestar" => "SubscribeStar",
        _ => unreachable!("unknown selection platform"),
    }
}

fn publish_actions<'a>(
    state: &'a App,
    mut content: iced::widget::Column<'a, Message>,
) -> iced::widget::Column<'a, Message> {
    let publish = button("Publish selected");
    let publish = if state.publish_disabled() {
        publish
    } else {
        publish.on_press(Message::PublishSelected)
    };
    let mut actions = row![publish].spacing(8);
    if state.publish_active {
        actions =
            actions.push(button("Cancel after current").on_press(Message::CancelAfterCurrent));
    }
    content = content.push(actions);
    if let Some(result) = &state.publish_result {
        content = content.push(text(result));
    }
    for skip in &state.publish_skips {
        content = content.push(text(skip));
    }
    if let Some(diagnostic) = &state.publish_diagnostic {
        content = content
            .push(text(format!("Worker diagnostic (stderr): {diagnostic}")).color(style::ERROR));
    }
    content
}

/// Whether the row's DeviantArt target is checked, not yet delivered, and owed.
pub(super) fn checked_deviantart(config: &Config, publication: &Value) -> bool {
    owed(config, publication, "deviantart")
        && publication
            .get("apparitions")
            .and_then(Value::as_array)
            .is_some_and(|apps| {
                apps.iter().any(|a| {
                    a.get("platformName").and_then(Value::as_str) == Some("deviantart")
                        && a.get("state").and_then(Value::as_str) == Some("unpublished")
                })
            })
}

/// `<file> — skipped: <reasons>` for a checked DeviantArt row that Publish selected does not send.
pub(super) fn skip_line(config: &Config, publication: &Value) -> Option<String> {
    if !checked_deviantart(config, publication) || pending_deviantart(config, publication) {
        return None;
    }
    let blank = |key| {
        publication
            .get(key)
            .and_then(Value::as_str)
            .is_none_or(|value| value.trim().is_empty())
    };
    let mut reasons = Vec::new();
    if !has_planned_date(publication) {
        reasons.push("no publication date");
    }
    if blank("title") {
        reasons.push("no title");
    }
    if blank("description") {
        reasons.push("no description");
    }
    if publication["title"]
        .as_str()
        .is_some_and(|title| title.chars().count() > 50)
    {
        reasons.push("title over 50 characters");
    }
    let name = publication
        .pointer("/files/0/basename")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .or_else(|| publication.get("uuid").and_then(Value::as_str))
        .unwrap_or_default();
    Some(format!("{name} — skipped: {}", reasons.join(", ")))
}

pub(super) enum Delivery<'a> {
    Locked,
    Pending(Option<&'a Value>),
    /// Undelivered and before the platform's start date: no cell, status or keyboard stop.
    NotOwed,
    Other,
}

pub(super) fn delivery<'a>(
    config: &Config,
    publication: &'a Value,
    platform: &str,
) -> Delivery<'a> {
    let target = publication
        .get("apparitions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|apparition| {
            apparition.get("platformName").and_then(Value::as_str) == Some(platform)
        });
    match target.and_then(|apparition| apparition.get("state").and_then(Value::as_str)) {
        Some("published_or_scheduled") => Delivery::Locked,
        _ if !owed(config, publication, platform) => Delivery::NotOwed,
        Some("unpublished") | None => Delivery::Pending(target),
        Some(_) => Delivery::Other,
    }
}

fn summary<'a>(state: &'a App, publication: &'a Value) -> Element<'a, Message> {
    let uuid = publication
        .get("uuid")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let title = publication
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or_default();
    column![
        state.row_art(uuid, 90.0),
        text(title).font(style::BOLD),
        text(super::schedule::date_label(state, publication)).font(style::BOLD),
        text(status_line(state, publication)),
    ]
    .spacing(4)
    .into()
}

/// One line of per-platform delivery: DA, then SubscribeStar, then others in record order.
/// Undelivered entries of a platform that is not owed the publication are left out.
pub fn status_line(state: &App, publication: &Value) -> String {
    let apparitions = listed_apparitions(state.application.store().config(), publication);
    if apparitions.is_empty() {
        return "No platform selected".into();
    }
    apparitions
        .into_iter()
        .map(|app| {
            let label = match platform_name(app) {
                "deviantart" => "DA",
                "subscribestar" => "SubscribeStar",
                other => other,
            };
            format!(
                "{label}: {}",
                platform_status(state, publication, app).label()
            )
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

/// The apparitions a status shows, DA, then SubscribeStar, then others in record order;
/// undelivered entries of a platform that is not owed the publication are left out.
pub(super) fn listed_apparitions<'a>(config: &Config, publication: &'a Value) -> Vec<&'a Value> {
    let mut apparitions: Vec<&Value> = publication
        .get("apparitions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|app| {
            !matches!(
                delivery(config, publication, platform_name(app)),
                Delivery::NotOwed
            )
        })
        .collect();
    apparitions.sort_by_key(|app| platform_rank(platform_name(app)));
    apparitions
}

/// DA first, then SubscribeStar, then the rest.
pub(super) fn platform_rank(platform: &str) -> u8 {
    match platform {
        "deviantart" => 0,
        "subscribestar" => 1,
        _ => 2,
    }
}

pub(super) fn platform_name(apparition: &Value) -> &str {
    apparition
        .get("platformName")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// One platform's delivery status, as the Publish tab and the Calendar badges show it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PlatformStatus {
    Sent,
    Ready,
    Incomplete,
    Failed,
    Unknown,
}

impl PlatformStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Sent => "sent",
            Self::Ready => "ready",
            Self::Incomplete => "incomplete",
            Self::Failed => "failed",
            Self::Unknown => "unknown",
        }
    }
}

/// DA comes from its publish outcome, else ready when sendable, else incomplete; other
/// platforms are sent or ready.
pub fn platform_status(state: &App, publication: &Value, apparition: &Value) -> PlatformStatus {
    if platform_name(apparition) != "deviantart" {
        return if apparition.get("state").and_then(Value::as_str) == Some("published_or_scheduled")
        {
            PlatformStatus::Sent
        } else {
            PlatformStatus::Ready
        };
    }
    let uuid = publication["uuid"].as_str().unwrap_or_default();
    match state
        .publish_cell_outcome(uuid)
        .map(|outcome| outcome.state)
    {
        Some(PublishCellState::Success) => PlatformStatus::Sent,
        Some(PublishCellState::SafeFailed) => PlatformStatus::Failed,
        Some(PublishCellState::Unknown) => PlatformStatus::Unknown,
        _ if pending_deviantart(state.application.store().config(), publication) => {
            PlatformStatus::Ready
        }
        _ => PlatformStatus::Incomplete,
    }
}

fn platform_cell<'a>(
    state: &'a App,
    publication: &'a Value,
    platform: &'static str,
) -> Element<'a, Message> {
    let uuid = publication["uuid"].as_str().unwrap_or_default();
    let label = platform_label(platform);
    let is_da = platform == "deviantart";
    let mut cell = column![].spacing(6);
    if state.publish_keyboard_mode
        && state
            .publish_keyboard_focus
            .as_ref()
            .is_some_and(|(id, name)| id == uuid && *name == platform)
    {
        cell = cell.push(text(format!("Keyboard focus → {label}")).color(style::ACCENT));
    }
    if is_da && state.revealed_publication() == Some(uuid) {
        cell = cell.push(style::warning(format!(
            "Opened from Calendar — {uuid} — {label}"
        )));
    }
    cell = cell.push(selection_view(state, publication, uuid, platform));
    let config = state.application.store().config();
    if is_da && let Delivery::Pending(pending) = delivery(config, publication, platform) {
        cell = cell.push(deviantart_actions(state, uuid, pending));
    }
    cell.into()
}

fn selection_view<'a>(
    state: &'a App,
    publication: &'a Value,
    uuid: &'a str,
    platform: &'static str,
) -> Element<'a, Message> {
    let pending = match delivery(state.application.store().config(), publication, platform) {
        Delivery::Pending(apparition) => apparition,
        Delivery::NotOwed => return column![].into(),
        Delivery::Locked => return checkbox(true).label("Published (locked)").into(),
        Delivery::Other => return checkbox(false).label("Unavailable").into(),
    };
    let checked = pending.is_some();
    let key = format!("{uuid}:{platform}");
    let selection = checkbox(checked).label(if checked { "Selected" } else { "Select" });
    selection
        .on_toggle_maybe(
            (!state.selection_locked(Some(uuid))).then_some(move |selected| Message::SelectCell {
                key: key.clone(),
                selected,
            }),
        )
        .into()
}

fn deviantart_actions<'a>(
    state: &'a App,
    uuid: &'a str,
    pending: Option<&'a Value>,
) -> Element<'a, Message> {
    let mut cell = column![].spacing(6);
    let outcome = state.publish_cell_outcome(uuid);
    if let Some(outcome) = outcome_text(outcome.as_ref()) {
        cell = cell.push(text(outcome));
    }
    if let Some(apparition) = pending {
        cell = cell.push(options_view(state, uuid, apparition));
    }
    cell.into()
}

/// The rows a selection platform is owed, the Calendar-revealed one first.
pub(super) fn ordered_rows<'a>(
    rows: &'a [Value],
    config: &Config,
    target: Option<&str>,
) -> Vec<&'a Value> {
    super::revealed_rows(
        rows.iter().filter(|row| listed_in_publish(config, row)),
        target,
    )
}

fn attempt_view<'a>(state: &'a App, attempt: &'a AttemptStatus) -> Element<'a, Message> {
    let mut panel = column![
        text(format!(
            "Unresolved attempt {} — {}",
            attempt.attempt_id, attempt.uuid
        )),
        text(attempt.reason()),
    ]
    .spacing(4);
    if !attempt.database_matches {
        panel = panel.push(text("This receipt belongs to a different publication database and cannot be reconciled here."));
        return panel.into();
    }
    if attempt.current_matches == Some(false) {
        panel = panel
            .push(text(approved_summary(attempt)))
            .push(text(current_summary(state, &attempt.uuid)));
    }
    if let Some(error) = &attempt.current_error {
        panel = panel.push(text(format!(
            "Current snapshot could not be verified: {error}"
        )));
    }
    let attempt_id = attempt.attempt_id.clone();
    let value = state
        .reconcile_urls
        .get(&attempt.attempt_id)
        .map(String::as_str)
        .unwrap_or("");
    panel = panel.push(
        text_input("Actual HTTP(S) URL (optional)", value)
            .on_input(move |value| Message::ReconcileUrlChanged {
                attempt_id: attempt_id.clone(),
                value,
            })
            .style(style::input),
    );
    let actual_url = if value.trim().is_empty() {
        None
    } else {
        Some(value.trim().to_owned())
    };
    let scheduled_id = attempt.attempt_id.clone();
    let mut actions =
        row![
            button("I verified this was scheduled").on_press(Message::ReconcileAttempt {
                attempt_id: scheduled_id,
                outcome: ReconcileOutcome::Scheduled { actual_url },
            })
        ]
        .spacing(8);
    if matches!(
        &attempt.state,
        AttemptState::Pending | AttemptState::Unknown { .. }
    ) {
        actions = actions.push(button("Confirm not submitted").on_press(
            Message::ReconcileAttempt {
                attempt_id: attempt.attempt_id.clone(),
                outcome: ReconcileOutcome::NotSubmitted,
            },
        ));
    }
    panel = panel.push(actions);
    panel.into()
}

fn approved_summary(attempt: &AttemptStatus) -> String {
    let approved = &attempt.approved;
    format!(
        "Approved snapshot: title={:?}; description={:?}; schedule={}; price={:?}; tiers={:?}; galleries={:?}",
        approved.title,
        approved.description,
        approved.schedule_epoch,
        approved.price,
        approved.tiers,
        approved.galleries
    )
}

fn current_summary(state: &App, uuid: &str) -> String {
    let current = state
        .publications
        .as_deref()
        .unwrap_or_default()
        .iter()
        .find(|row| row.get("uuid").and_then(Value::as_str) == Some(uuid));
    let Some(row) = current else {
        return "Current publication is missing".into();
    };
    let apparition = row
        .get("apparitions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|app| app.get("platformName").and_then(Value::as_str) == Some("deviantart"));
    format!(
        "Current publication: title={:?}; description={:?}; schedule={:?}; price={:?}; tiers={:?}; galleries={:?}",
        row.get("title").and_then(Value::as_str),
        row.get("description").and_then(Value::as_str),
        row.get("apparitionTimestampIfDifferentThanSubmission")
            .and_then(Value::as_i64)
            .or_else(|| row.get("submissionTimestamp").and_then(Value::as_i64)),
        apparition
            .and_then(|app| app.get("priceIfNotFree"))
            .and_then(Value::as_f64),
        apparition.and_then(|app| app.get("tiers")),
        apparition.and_then(|app| app.get("galleries"))
    )
}

fn outcome_text(outcome: Option<&PublishCellOutcome>) -> Option<String> {
    outcome.map(|outcome| {
        let retry = if outcome.retryable() {
            "retry available"
        } else {
            "retry blocked"
        };
        let status = match &outcome.state {
            PublishCellState::Success => "Published",
            PublishCellState::SafeFailed => "Safe failure",
            PublishCellState::Unknown => "Unknown; reconcile first",
            PublishCellState::Unattempted => "Unattempted",
            PublishCellState::ConfirmedNotSubmitted => "Confirmed not submitted",
        };
        format!(
            "{status} ({retry}){}",
            outcome
                .detail
                .as_deref()
                .map(|detail| format!(": {detail}"))
                .unwrap_or_default()
        )
    })
}

fn options_view<'a>(state: &'a App, uuid: &'a str, apparition: &'a Value) -> Element<'a, Message> {
    let draft = state.publish_options.get(uuid);
    let price = draft
        .map(|options| options.price.clone())
        .or_else(|| {
            apparition
                .get("priceIfNotFree")
                .and_then(Value::as_f64)
                .map(|price| price.to_string())
        })
        .unwrap_or_default();
    let locked = state.options_locked(uuid);
    let mut panel = column![text("DeviantArt options")].spacing(4);
    let price_input = text_input("Price (blank clears/free)", &price).style(style::input);
    panel = panel.push(if locked {
        price_input
    } else {
        let uuid = uuid.to_owned();
        price_input.on_input(move |value| Message::OptionPriceChanged {
            uuid: uuid.clone(),
            value,
        })
    });
    for tier in &state.application.store().config().tiers {
        let selected = draft
            .map(|options| options.tiers.contains(tier))
            .unwrap_or_else(|| contains_option(apparition, "tiers", tier));
        let control = checkbox(selected).label(tier.as_str());
        let uuid = uuid.to_owned();
        let tier = tier.clone();
        panel = panel.push(
            control.on_toggle_maybe((!locked).then_some(move |selected| {
                Message::OptionTierChanged {
                    uuid: uuid.clone(),
                    value: tier.clone(),
                    selected,
                }
            })),
        );
    }
    for gallery in &state.application.store().config().galleries {
        let selected = draft
            .map(|options| options.galleries.contains(gallery))
            .unwrap_or_else(|| contains_option(apparition, "galleries", gallery));
        let control = checkbox(selected).label(gallery.as_str());
        let uuid = uuid.to_owned();
        let gallery = gallery.clone();
        panel = panel.push(
            control.on_toggle_maybe((!locked).then_some(move |selected| {
                Message::OptionGalleryChanged {
                    uuid: uuid.clone(),
                    value: gallery.clone(),
                    selected,
                }
            })),
        );
    }
    if let Some(error) = draft
        .and_then(|options| options.error.as_deref())
        .or(state.publish_lock_error.as_deref())
    {
        panel = panel.push(text(error));
    }
    if draft.is_some_and(|options| options.dirty) {
        let save = button("Save options");
        panel = panel.push(if locked {
            save
        } else {
            save.on_press(Message::SaveOptions(uuid.to_owned()))
        });
        if state.publish_locks.is_none() {
            panel = panel.push(text("Checking unresolved attempts; options are locked."));
        }
    }
    panel.into()
}

fn contains_option(apparition: &Value, key: &str, selected: &str) -> bool {
    apparition
        .get(key)
        .and_then(Value::as_array)
        .is_some_and(|values| values.iter().any(|value| value.as_str() == Some(selected)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn revealed_publish_publication_is_first_in_the_scroll_list() {
        let rows = vec![
            serde_json::json!({"uuid":"first"}),
            serde_json::json!({"uuid":"target"}),
        ];
        let ordered = ordered_rows(&rows, &Config::default(), Some("target"));
        assert_eq!(ordered[0]["uuid"], "target");
    }

    #[test]
    fn every_publication_is_listed_once() {
        let rows = [
            serde_json::json!({"uuid":"undated"}),
            serde_json::json!({"uuid":"dated", "apparitionTimestampIfDifferentThanSubmission": 1}),
            serde_json::json!({"uuid":"delivered", "apparitions":[{"platformName":"deviantart","state":"published_or_scheduled"}]}),
        ];
        assert_eq!(
            ordered_rows(&rows, &Config::default(), None),
            rows.iter().collect::<Vec<_>>()
        );
    }
}
