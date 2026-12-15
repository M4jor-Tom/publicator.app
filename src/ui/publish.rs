use super::{App, Message, calendar::actual_http_url, focus, style};
use crate::{
    config::Config,
    model::{has_planned_date, metadata_complete},
    publish_journal::{AttemptState, AttemptStatus, ReconcileOutcome},
    publishing::{PublishCellOutcome, PublishCellState, pending_deviantart},
    workflow::{SELECTION_PLATFORMS, owed},
};
use iced::{
    Element, Length,
    widget::{button, column, container, row, scrollable, text, text_input},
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

pub(super) const MESSAGES: &str = "calendar-publish-messages";

pub(super) fn toolbar(state: &App) -> Element<'_, Message> {
    let mut actions = row![].spacing(12);
    for platform in SELECTION_PLATFORMS {
        actions = actions.push(platform_header(state, platform));
    }
    let count = state.publish_ready_count();
    let send = (!state.publish_disabled()).then_some(Message::PublishSelected);
    let publish = button(text(format!("Publish ready ({count})")))
        .on_press_maybe(send.clone())
        .style(|theme, status| {
            let base = button::primary(theme, status);
            let fill = match status {
                button::Status::Disabled => iced::color!(0x38524f),
                button::Status::Active => iced::color!(0x266962),
                _ => iced::color!(0x337d75),
            };
            button::Style {
                text_color: iced::Color::WHITE,
                ..base.with_background(fill)
            }
        });
    actions = actions.push(focus::target(publish.into(), send));
    if state.publish_active {
        actions = actions.push(focus::button(
            "Cancel after current",
            Some(Message::CancelAfterCurrent),
        ));
    }

    let mut messages = column![].spacing(4).width(Length::Fill);
    for attempt in state.unresolved_publish_attempts() {
        if let Some(row) = attempt_card(state, attempt) {
            let name = row
                .pointer("/files/0/basename")
                .and_then(Value::as_str)
                .unwrap_or(&attempt.uuid);
            messages = messages.push(focus::button(
                format!("Unresolved attempt — {name}"),
                Some(Message::SelectCalendarCard(Some(attempt.uuid.clone()))),
            ));
        } else {
            messages = messages.push(attempt_notice(state, attempt));
        }
    }
    if let Some(error) = &state.publish_lock_error {
        messages = messages.push(style::warning(format!(
            "Publish status unavailable: {error}"
        )));
    } else if let Some(reason @ "No pending registered deliveries selected") =
        state.publish_admission_error()
    {
        messages = messages.push(text(reason).size(13).color(style::MUTED));
    }
    if let Some(result) = &state.publish_result {
        messages = messages.push(text(result));
    }
    for skip in &state.publish_skips {
        messages = messages.push(text(skip));
    }
    if let Some(diagnostic) = &state.publish_diagnostic {
        messages = messages
            .push(text(format!("Worker diagnostic (stderr): {diagnostic}")).color(style::ERROR));
    }
    // Many skips or orphaned attempts must not push the scrolling board off screen.
    column![
        actions.wrap().vertical_spacing(4),
        container(scrollable(messages).id(MESSAGES).height(Length::Shrink)).max_height(136)
    ]
    .spacing(4)
    .into()
}

fn attempt_card<'a>(state: &'a App, attempt: &AttemptStatus) -> Option<&'a Value> {
    attempt
        .database_matches
        .then(|| state.publication(&attempt.uuid))
        .flatten()
}

/// Whether each of the column's editable cells is checked; none leaves the header disabled.
pub(super) fn column_selections(state: &App, platform: &str) -> Vec<bool> {
    state
        .publications
        .as_deref()
        .unwrap_or_default()
        .iter()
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

fn platform_header(state: &App, platform: &'static str) -> Element<'static, Message> {
    let selections = column_selections(state, platform);
    let selection = selection_state(&selections);
    let checked = selection == SelectionState::All;
    let label = format!(
        "Tick all {}{}",
        platform_label(platform),
        if platform == "subscribestar" {
            " (selection only)"
        } else {
            ""
        }
    );
    let control = focus::checkbox(
        checked,
        label,
        (!selections.is_empty()).then_some(Message::SelectColumn {
            platform,
            selected: !checked,
        }),
    );
    column![
        control,
        text(match selection {
            SelectionState::None => "None selected",
            SelectionState::Partial => "Some selected",
            SelectionState::All => "All selected",
        })
        .size(13)
        .color(style::MUTED)
    ]
    .spacing(2)
    .into()
}

fn platform_label(platform: &str) -> &'static str {
    match platform {
        "deviantart" => "DeviantArt",
        "subscribestar" => "SubscribeStar",
        _ => unreachable!("unknown selection platform"),
    }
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

/// `<file> — skipped: <reasons>` for a checked DeviantArt target that is not ready.
pub(super) fn skip_line(config: &Config, publication: &Value) -> Option<String> {
    if !checked_deviantart(config, publication) || pending_deviantart(config, publication) {
        return None;
    }
    let reasons = incomplete_reasons(publication);
    let name = publication
        .pointer("/files/0/basename")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .or_else(|| publication["uuid"].as_str())
        .unwrap_or_default();
    Some(format!("{name} — skipped: {reasons}"))
}

fn incomplete_reasons(publication: &Value) -> String {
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
    reasons.join(", ")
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

/// One platform’s delivery status, shared by the Calendar panel and badges.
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
    if apparition["state"] == "published_or_scheduled" {
        return PlatformStatus::Sent;
    }
    if platform_name(apparition) != "deviantart" {
        return PlatformStatus::Ready;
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

pub(super) fn panel<'a>(state: &'a App, publication: &'a Value) -> Element<'a, Message> {
    let uuid = publication["uuid"].as_str().unwrap_or_default();
    let config = state.application.store().config();
    let apparitions = listed_apparitions(config, publication);
    let mut panel = column![]
        .spacing(8)
        .push(hidden_options(state, publication, uuid));
    for platform in SELECTION_PLATFORMS {
        let entry = apparitions
            .iter()
            .copied()
            .find(|app| platform_name(app) == platform);
        let delivery = delivery(config, publication, platform);
        if matches!(delivery, Delivery::NotOwed) {
            continue;
        }
        let status = entry.map_or_else(
            || unselected_status(publication, platform),
            |app| platform_status(state, publication, app),
        );
        panel = selection_controls(
            panel,
            state,
            publication,
            platform,
            &delivery,
            status,
            entry,
        );
        if let ("deviantart", Delivery::Pending(Some(apparition))) = (platform, delivery) {
            let outcome = outcome_text(state.publish_cell_outcome(uuid).as_ref());
            panel = panel.push(outcome.map(|line| text(line).size(13)));
            panel = panel.push(options_view(state, uuid, apparition));
        }
    }
    for app in apparitions
        .into_iter()
        .filter(|app| !SELECTION_PLATFORMS.contains(&platform_name(app)))
    {
        panel = panel.push(text(format!(
            "{}: {}",
            platform_name(app),
            platform_status(state, publication, app).label()
        )));
        panel = panel.push(actual_url_button(Some(app)));
    }
    for attempt in state
        .unresolved_publish_attempts()
        .filter(|attempt| attempt.database_matches && attempt.uuid == uuid)
    {
        panel = panel.push(attempt_notice(state, attempt));
    }
    panel.into()
}

fn hidden_options<'a>(
    state: &App,
    publication: &Value,
    uuid: &str,
) -> Option<Element<'a, Message>> {
    let config = state.application.store().config();
    if !state.has_dirty_options(uuid)
        || !matches!(
            delivery(config, publication, "deviantart"),
            Delivery::NotOwed
        )
    {
        return None;
    }
    Some(
        column![
            text("Unsaved DeviantArt options cannot be saved before the platform's start date."),
            focus::button(
                "Discard option edits",
                (!state.option_controls_locked(uuid)).then(|| Message::DiscardOptions(uuid.into()))
            ),
        ]
        .spacing(8)
        .into(),
    )
}

fn selection_controls<'a>(
    panel: iced::widget::Column<'a, Message>,
    state: &App,
    publication: &Value,
    platform: &'static str,
    delivery: &Delivery<'_>,
    status: PlatformStatus,
    entry: Option<&Value>,
) -> iced::widget::Column<'a, Message> {
    let uuid = publication["uuid"].as_str().unwrap_or_default();
    let checked = matches!(delivery, Delivery::Locked | Delivery::Pending(Some(_)));
    let qualifier = if platform == "subscribestar" {
        " (selection only)"
    } else {
        ""
    };
    let label = format!(
        "{}{qualifier}: {}",
        platform_label(platform),
        status.label()
    );
    let message = (matches!(delivery, Delivery::Pending(_)) && !state.selection_locked(Some(uuid)))
        .then(|| Message::SelectCell {
            key: format!("{uuid}:{platform}"),
            selected: !checked,
        });
    panel
        .push(focus::checkbox(checked, label, message))
        .push((status == PlatformStatus::Incomplete).then(|| {
            text(incomplete_reasons(publication))
                .size(13)
                .color(style::MUTED)
        }))
        .push(actual_url_button(entry))
}

fn actual_url_button(entry: Option<&Value>) -> Option<Element<'static, Message>> {
    let url = entry.and_then(stored_actual_url)?;
    Some(focus::button(
        "Open actual URL",
        Some(Message::OpenActualUrl(url.to_owned())),
    ))
}

fn unselected_status(publication: &Value, platform: &str) -> PlatformStatus {
    if platform == "deviantart"
        && !(metadata_complete(publication) && has_planned_date(publication))
    {
        PlatformStatus::Incomplete
    } else {
        PlatformStatus::Ready
    }
}

pub(super) fn stored_actual_url(apparition: &Value) -> Option<&str> {
    (apparition["state"] == "published_or_scheduled")
        .then(|| apparition["url"].as_str())
        .flatten()
        .filter(|url| actual_http_url(url).is_ok())
}

fn attempt_notice<'a>(state: &'a App, attempt: &'a AttemptStatus) -> Element<'a, Message> {
    container(attempt_view(state, attempt))
        .padding(8)
        .width(Length::Fill)
        .style(style::notice)
        .into()
}

fn attempt_view<'a>(state: &'a App, attempt: &'a AttemptStatus) -> Element<'a, Message> {
    let mut panel = column![
        text("Unresolved attempt"),
        text("Attempt ID"),
        recovery_identifier(&attempt.attempt_id),
        text("Publication UUID"),
        recovery_identifier(&attempt.uuid),
        text(attempt.reason()),
    ]
    .spacing(4);
    if !attempt.database_matches {
        panel = panel.push(text("This receipt belongs to a different publication database and cannot be reconciled here."));
        return panel.into();
    }
    if let AttemptState::Unknown { error } = &attempt.state {
        panel = panel.push(text(error));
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
    let available = !state.busy && !state.publish_active && state.publish_locks.is_some();
    let mut actions = row![focus::button(
        "I verified this was scheduled",
        available.then_some(Message::ReconcileAttempt {
            attempt_id: scheduled_id,
            outcome: ReconcileOutcome::Scheduled { actual_url },
        })
    )]
    .spacing(8);
    if matches!(
        &attempt.state,
        AttemptState::Pending | AttemptState::Unknown { .. }
    ) {
        actions = actions.push(focus::button(
            "Confirm not submitted",
            available.then(|| Message::ReconcileAttempt {
                attempt_id: attempt.attempt_id.clone(),
                outcome: ReconcileOutcome::NotSubmitted,
            }),
        ));
    }
    panel = panel.push(actions.wrap().vertical_spacing(4));
    panel.into()
}

fn recovery_identifier(value: &str) -> iced::widget::Text<'_> {
    text(value)
        .size(13)
        .font(iced::Font::MONOSPACE)
        .wrapping(text::Wrapping::WordOrGlyph)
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
    outcome
        .filter(|outcome| {
            !matches!(
                outcome.state,
                PublishCellState::Unattempted | PublishCellState::Success
            )
        })
        .map(|outcome| {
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
    let mut panel = column![
        text("DeviantArt options"),
        text("Price (blank clears; free)").size(13)
    ]
    .spacing(4);
    let price_input = text_input("", &price).style(style::input);
    panel = panel.push(if locked {
        price_input
    } else {
        let uuid = uuid.to_owned();
        price_input.on_input(move |value| Message::OptionPriceChanged {
            uuid: uuid.clone(),
            value,
        })
    });
    for (field, values) in [
        ("tiers", &state.application.store().config().tiers),
        ("galleries", &state.application.store().config().galleries),
    ] {
        for value in values {
            let selected = draft
                .map(|options| {
                    if field == "tiers" {
                        &options.tiers
                    } else {
                        &options.galleries
                    }
                    .contains(value)
                })
                .unwrap_or_else(|| contains_option(apparition, field, value));
            let message = (!locked).then(|| {
                if field == "tiers" {
                    Message::OptionTierChanged {
                        uuid: uuid.to_owned(),
                        value: value.clone(),
                        selected: !selected,
                    }
                } else {
                    Message::OptionGalleryChanged {
                        uuid: uuid.to_owned(),
                        value: value.clone(),
                        selected: !selected,
                    }
                }
            });
            panel = panel.push(focus::checkbox(selected, value.as_str(), message));
        }
    }
    if let Some(error) = draft
        .and_then(|options| options.error.as_deref())
        .or(state.publish_lock_error.as_deref())
    {
        panel = panel.push(text(error));
    }
    if draft.is_some_and(|options| options.dirty) {
        panel = panel.push(
            row![
                focus::button(
                    "Save options",
                    (!locked).then(|| Message::SaveOptions(uuid.into()))
                ),
                focus::button(
                    "Discard option edits",
                    (!locked).then(|| Message::DiscardOptions(uuid.into())),
                ),
            ]
            .spacing(8)
            .wrap(),
        );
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
