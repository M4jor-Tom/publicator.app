use super::{
    App, Message,
    publish::{self, PlatformStatus},
    style,
};
use crate::{
    artwork,
    calendar::{self, Event},
    config::Config,
    model::{deliveries_complete, has_delivery_success, metadata_complete, needs_generation},
    prompts::PromptMatch,
    scheduling,
    workflow::{SELECTION_PLATFORMS, owed},
};
use chrono::{DateTime, Datelike, NaiveDate, Utc};
use iced::{
    Element, Length, Padding, Rectangle, Renderer, Size, Task, Theme, Vector,
    advanced::{
        Layout, Widget, layout, renderer,
        widget::{Id, Operation, Tree, operation},
    },
    mouse,
    widget::{Column, button, column, container, row, scrollable, space, stack, text},
};

/// The id of the current month's week row that contains today.
const TODAY_WEEK: &str = "calendar-today-week";
const WEEKDAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Debug)]
pub struct Preparation {
    /// Per row UUID: `artwork::preview_source` (the file and its recorded SHA-512), or why it
    /// has no artwork.
    pub artwork: HashMap<String, Result<(PathBuf, String), String>>,
    pub prompts: Vec<(PathBuf, PromptMatch)>,
}

pub(super) fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

pub fn view(state: &App) -> Element<'_, Message> {
    let rows = state.publications.as_deref().unwrap_or_default();
    let mut content = column![].spacing(8);
    if let Some(error) = &state.calendar_error {
        return text(format!("Calendar unavailable: {error}"))
            .color(style::ERROR)
            .into();
    }
    let events = match calendar::timeline(rows) {
        Ok(events) => events,
        Err(error) => return column![text("Calendar unavailable"), text(error.to_string())].into(),
    };
    let config = state.application.store().config();
    let now = now();
    let empty = HashSet::new();
    let held = state.publish_locks.as_ref().unwrap_or(&empty);
    let board = match board(rows, &events, config, held, now) {
        Ok(board) => board,
        Err(error) => return column![text("Calendar unavailable"), text(error.to_string())].into(),
    };
    let zone = board.zone;
    let today = local_date(now, zone);
    content = content.push(text(format!("Publication dates — {zone}")).color(style::MUTED));
    match calendar::months(&events, zone, now) {
        Ok(months) => {
            for month in months {
                content = content.push(month_view(state, &board.days, month, today, now, zone));
            }
        }
        Err(error) => content = content.push(text(error.to_string())),
    }
    // The board keeps its tree slot whether or not the panel follows it, and the list keeps its
    // own whether or not the strip shows, so no scroll resets.
    let panel = state
        .calendar_selected
        .as_deref()
        .and_then(|uuid| panel_view(state, uuid));
    let strip = (!board.strip.is_empty()).then(|| strip_view(state, &board.strip));
    row![column![
        column![].push(strip),
        super::tab_scrollable(super::Tab::Calendar, content)
    ]]
    .push(panel)
    .spacing(PANEL_GAP)
    .into()
}

/// The Unscheduled strip: one card per undated publication, in stored order. It stays above the
/// scrolling months and scrolls sideways when its cards do not fit.
fn strip_view<'a>(state: &'a App, rows: &[&'a Value]) -> Element<'a, Message> {
    let cards = rows.iter().filter_map(|publication| {
        let uuid = publication.get("uuid")?.as_str()?;
        Some(
            container(card_view(state, uuid, publication, None, false))
                .width(STRIP_CARD_WIDTH)
                .into(),
        )
    });
    container(
        column![
            text("Unscheduled").size(12).color(style::MUTED),
            scrollable(row(cards).spacing(CARD_GAP))
                .horizontal()
                .width(Length::Fill),
        ]
        .spacing(4),
    )
    .padding(Padding {
        bottom: 8.0,
        ..Padding::ZERO
    })
    .into()
}

/// The selected publication's panel width, right of the board.
const PANEL_WIDTH: f32 = 320.0;
const PANEL_GAP: f32 = 16.0;
/// The page's padding on each side of the board.
const PAGE_PADDING: f32 = 20.0;
const DAY_PADDING: f32 = 2.0;
const CARD_PADDING: f32 = 2.0;
const CARD_GAP: f32 = 4.0;
/// The tallest card thumbnail; it is as wide as its card.
const THUMB_HEIGHT: f32 = 120.0;
/// An Unscheduled strip card: its thumbnail is at least 88 px wide.
const STRIP_CARD_WIDTH: f32 = 100.0;

/// A dated publication's card: its first event, which carries its shared date, and its row.
pub(super) type Card<'e, 'r> = (&'e Event, &'r Value);

/// One card per dated publication, in board order (`timeline`'s stable timestamp order).
pub(super) fn cards<'e, 'r>(rows: &'r [Value], events: &'e [Event]) -> Vec<Card<'e, 'r>> {
    let by_uuid = rows
        .iter()
        .filter_map(|row| Some((row.get("uuid")?.as_str()?, row)))
        .collect::<HashMap<_, _>>();
    let mut seen = HashSet::new();
    events
        .iter()
        .filter(|event| seen.insert(event.uuid.as_str()))
        .filter_map(|event| Some((event, *by_uuid.get(event.uuid.as_str())?)))
        .collect()
}

/// What a day shows, in time order.
pub(super) enum Item<'e, 'r> {
    /// A card outside every slot, with its own time.
    Card(Card<'e, 'r>),
    /// An upcoming slot of `profile`: its cards in place order, then `free` free places.
    Slot {
        at: i64,
        profile: String,
        cards: Vec<Card<'e, 'r>>,
        free: usize,
    },
}

impl<'e, 'r> Item<'e, 'r> {
    fn at(&self) -> i64 {
        match self {
            Item::Card((event, _)) => event.timestamp,
            Item::Slot { at, .. } => *at,
        }
    }

    /// The item's cards in on-screen order.
    pub(super) fn cards(&self) -> &[Card<'e, 'r>] {
        match self {
            Item::Card(card) => std::slice::from_ref(card),
            Item::Slot { cards, .. } => cards,
        }
    }
}

/// The Calendar's one layout, shared by the view and Tab.
pub(super) struct Board<'e, 'r> {
    /// The schedule timezone: the board's days and times are local to it.
    pub zone: chrono_tz::Tz,
    /// The publications without a Calendar event, in stored order.
    pub strip: Vec<&'r Value>,
    /// Each day's items in time order.
    pub days: BTreeMap<NaiveDate, Vec<Item<'e, 'r>>>,
}

/// Lays the board out: every upcoming slot of each profile on its local day, holding the cards
/// dated at its exact instant in the scheduler's place order (rows that hold a reserved place
/// first, stored order kept), then its free places; every other card on its own day; and every
/// publication without an event in the strip. `held` is as for `scheduling::repack`.
pub(super) fn board<'e, 'r>(
    rows: &'r [Value],
    events: &'e [Event],
    config: &Config,
    held: &HashSet<String>,
    now: i64,
) -> crate::error::Result<Board<'e, 'r>> {
    let zone = scheduling::timezone(config)?;
    let profiles = scheduling::profiles(config)?;
    let slots = upcoming(&profiles, zone, now)?;
    // Two profiles can share an instant across a DST gap (02:00 resolves like 03:00): each
    // keeps its slot, and the first profile's takes the cards dated there.
    let first = (slots.iter().enumerate().rev())
        .map(|(index, (at, ..))| (*at, index))
        .collect::<HashMap<_, _>>();
    let mut members = vec![Vec::new(); slots.len()];
    let mut days = BTreeMap::<_, Vec<_>>::new();
    for card in cards(rows, events) {
        match first.get(&card.0.timestamp) {
            Some(&index) => members[index].push(card),
            None => {
                if let Some(date) = local_date(card.0.timestamp, zone) {
                    days.entry(date).or_default().push(Item::Card(card));
                }
            }
        }
    }
    for ((at, date, profile), mut members) in slots.into_iter().zip(members) {
        // A stable sort: each group keeps its stored order.
        members.sort_by_key(|(_, row)| !scheduling::holds_reserved_place(row, &profiles, held));
        days.entry(date).or_default().push(Item::Slot {
            at,
            profile: profile.name.clone(),
            free: profile.per_slot.saturating_sub(members.len()),
            cards: members,
        });
    }
    // A stable sort: slots sharing an instant stay in profile order.
    for items in days.values_mut() {
        items.sort_by_key(Item::at);
    }
    Ok(Board {
        zone,
        strip: undated(rows, events),
        days,
    })
}

/// Every profile's upcoming slots: instant, local day and profile.
fn upcoming(
    profiles: &[scheduling::Profile],
    zone: chrono_tz::Tz,
    now: i64,
) -> crate::error::Result<Vec<(i64, NaiveDate, &scheduling::Profile)>> {
    let mut slots = Vec::new();
    for profile in profiles {
        let instants = scheduling::slots(profile, zone, now)?;
        slots.extend(
            instants
                .into_iter()
                .filter_map(|at| Some((at, local_date(at, zone)?, profile))),
        );
    }
    Ok(slots)
}

/// The publications without a Calendar event, in stored order.
fn undated<'r>(rows: &'r [Value], events: &[Event]) -> Vec<&'r Value> {
    let dated = events
        .iter()
        .map(|event| event.uuid.as_str())
        .collect::<HashSet<_>>();
    rows.iter()
        .filter(|row| {
            row.get("uuid")
                .and_then(Value::as_str)
                .is_some_and(|uuid| !dated.contains(uuid))
        })
        .collect()
}

/// The card uuids in on-screen order, as Tab moves through them: the strip, then the board's
/// days in date order, each day's items in time order and a slot's cards in place order.
pub(super) fn card_order(state: &App, now: i64) -> Vec<String> {
    let rows = state.publications.as_deref().unwrap_or_default();
    let Ok(events) = calendar::timeline(rows) else {
        return Vec::new();
    };
    let empty = HashSet::new();
    let held = state.publish_locks.as_ref().unwrap_or(&empty);
    let Ok(board) = board(rows, &events, state.application.store().config(), held, now) else {
        return Vec::new();
    };
    let strip = board
        .strip
        .iter()
        .filter_map(|row| row.get("uuid")?.as_str());
    let days = board
        .days
        .values()
        .flatten()
        .flat_map(Item::cards)
        .map(|(event, _)| event.uuid.as_str());
    strip.chain(days).map(str::to_owned).collect()
}

/// Whether a day's cards fit two to a row: each thumbnail at least 88 px wide, or 64 px
/// beside the panel. Otherwise they stack.
fn paired(window_width: f32, panel_open: bool) -> bool {
    let (panel, minimum) = if panel_open {
        (PANEL_WIDTH + PANEL_GAP, 64.0)
    } else {
        (0.0, 88.0)
    };
    let day = (window_width - 2.0 * PAGE_PADDING - panel) / 7.0;
    (day - 2.0 * DAY_PADDING - CARD_GAP) / 2.0 - 2.0 * CARD_PADDING >= minimum
}

/// The preview key of a Calendar card's thumbnail; other tabs' loaders ignore it.
pub(super) fn preview_key(uuid: &str) -> String {
    format!("calendar:{uuid}")
}

pub(super) fn month_view<'a>(
    state: &'a App,
    days: &BTreeMap<NaiveDate, Vec<Item<'_, 'a>>>,
    month: NaiveDate,
    today: Option<NaiveDate>,
    now: i64,
    zone: chrono_tz::Tz,
) -> Element<'a, Message> {
    let current = today.and_then(|today| today.with_day(1)) == Some(month);
    let title = if current {
        format!("{} — current month", month.format("%B %Y"))
    } else {
        month.format("%B %Y").to_string()
    };
    let length = days_in_month(month);
    let first_weekday = month.weekday().num_days_from_monday() as usize;
    let pairs = paired(state.window_width, state.calendar_selected.is_some());
    // A grid cell is its background and, laid out apart, its content (see the week stack below).
    let background = || container(space()).width(Length::Fill).height(Length::Fill);
    let blank = || -> (Element<'a, Message>, Element<'a, Message>) {
        (
            background().style(style::other_day).into(),
            space().width(Length::Fill).into(),
        )
    };
    let section = column![
        text(title)
            .font(style::BOLD)
            .color(if current { style::TODAY } else { style::MUTED }),
        row(WEEKDAYS.map(|day| text(day)
            .size(12)
            .color(style::MUTED)
            .center()
            .width(Length::Fill)
            .into())),
    ]
    .spacing(4);
    let mut cells = (0..first_weekday).map(|_| blank()).collect::<Vec<_>>();
    for day in 1..=length {
        let date = month.with_day(day).unwrap();
        let items = days.get(&date).map(Vec::as_slice).unwrap_or_default();
        let cell = day_view(state, day, items, pairs, now, zone);
        // Like the web's 78px table cell: a minimum that grows to show every card.
        cells.push((
            background().style(style::day(Some(date) == today)).into(),
            container(row![space().height(74.0), cell])
                .width(Length::Fill)
                .padding(DAY_PADDING)
                .into(),
        ));
    }
    while !cells.len().is_multiple_of(7) {
        cells.push(blank());
    }
    let mut weeks = column![];
    // The grid row holding today, counting the leading blanks.
    let today_week = today
        .filter(|_| current)
        .map(|today| (today.day() as usize - 1 + first_weekday) / 7);
    let mut week_index = 0;
    while !cells.is_empty() {
        // Every cell of a week is as tall as its tallest day. A Shrink row gives Fill-height
        // children only the height of the siblings laid out before them (iced 0.14 flex), but a
        // stack lays its under layer out at its base layer's size: the contents set the height.
        let (backgrounds, contents): (Vec<_>, Vec<_>) = cells.drain(..7).unzip();
        let week = stack![row(contents)].push_under(row(backgrounds));
        weeks = weeks.push(if today_week == Some(week_index) {
            // `today_week_offset` finds this week to open the Calendar on it.
            container(week).id(TODAY_WEEK).into()
        } else {
            Element::from(week)
        });
        week_index += 1;
    }
    section.push(weeks).into()
}

/// A day's number, then its items in time order.
fn day_view<'a>(
    state: &'a App,
    day: u32,
    items: &[Item<'_, 'a>],
    pairs: bool,
    now: i64,
    zone: chrono_tz::Tz,
) -> Column<'a, Message> {
    let mut cell =
        column![text(day.to_string()).size(11).color(iced::color!(0x777777))].spacing(CARD_GAP);
    // Consecutive cards outside slots pair up like a slot's places.
    let mut loose = Vec::new();
    for item in items {
        match item {
            Item::Card((event, publication)) => {
                let time =
                    local_time(event.timestamp, zone).unwrap_or_else(|| "time unavailable".into());
                let finished = event.timestamp < now && deliveries_complete(publication);
                loose.push(card_view(
                    state,
                    &event.uuid,
                    publication,
                    Some(time),
                    finished,
                ));
            }
            Item::Slot {
                at,
                profile,
                cards,
                free,
            } => {
                cell = places(cell, loose.drain(..), pairs);
                let time = local_time(*at, zone).unwrap_or_default();
                cell = cell.push(
                    text(format!("{time} {profile}"))
                        .size(11)
                        .wrapping(text::Wrapping::WordOrGlyph),
                );
                // An upcoming slot's cards are never finished; its header carries the time.
                let cards = cards.iter().map(|(event, publication)| {
                    card_view(state, &event.uuid, publication, None, false)
                });
                cell = places(cell, cards.chain((0..*free).map(|_| free_place())), pairs);
            }
        }
    }
    places(cell, loose, pairs)
}

/// Pushes `places` onto `cell`, two to a row when `pairs`, else one per row.
fn places<'a>(
    mut cell: Column<'a, Message>,
    places: impl IntoIterator<Item = Element<'a, Message>>,
    pairs: bool,
) -> Column<'a, Message> {
    let mut places = places.into_iter();
    while let Some(first) = places.next() {
        cell = cell.push(if pairs {
            // A lone last place keeps its half, so every thumbnail of the day is as wide.
            let second = places
                .next()
                .unwrap_or_else(|| space().width(Length::Fill).into());
            row![first, second].spacing(CARD_GAP).into()
        } else {
            first
        });
    }
    cell
}

/// A slot's free place: it is never pressed, focused or in `card_order`.
fn free_place<'a>() -> Element<'a, Message> {
    stack![
        container(text("free").size(11).color(style::MUTED))
            .center(Length::Fill)
            .height(THUMB_HEIGHT)
    ]
    .push(Element::new(DashedFrame))
    .into()
}

fn days_in_month(month: NaiveDate) -> u32 {
    // `calendar::months` only lists months whose following month exists.
    let next = calendar::next_month(month).unwrap();
    (next - month).num_days() as u32
}

pub(super) fn prompt_view<'a>(state: &'a App, publication: &Value) -> Option<Element<'a, Message>> {
    let uuid = publication.get("uuid")?.as_str()?;
    let artwork = state.calendar_art(uuid).map(|(path, _)| path);
    let data_dir = &state.application.store().paths().data_dir;
    state
        .prompt_matches
        .get(&prompt_path(artwork, data_dir, basename(publication))?)
        .map(super::prompt::view)
}

fn basename(publication: &Value) -> Option<&str> {
    publication.pointer("/files/0/basename")?.as_str()
}

/// Where a publication's prompt is matched: its resolved artwork, else `data_dir/<basename>`.
fn prompt_path(artwork: Option<&Path>, data_dir: &Path, basename: Option<&str>) -> Option<PathBuf> {
    artwork
        .map(Path::to_owned)
        .or_else(|| basename.map(|name| data_dir.join(name)))
}

fn local_date(timestamp: i64, zone: chrono_tz::Tz) -> Option<NaiveDate> {
    DateTime::<Utc>::from_timestamp(timestamp, 0)
        .map(|instant| instant.with_timezone(&zone).date_naive())
}

fn local_time(timestamp: i64, zone: chrono_tz::Tz) -> Option<String> {
    DateTime::<Utc>::from_timestamp(timestamp, 0)
        .map(|instant| instant.with_timezone(&zone).format("%H:%M").to_string())
}

/// A publication's card, with its `time` line when given; a `finished` one is dimmed.
fn card_view<'a>(
    state: &'a App,
    uuid: &str,
    publication: &'a Value,
    time: Option<String>,
    finished: bool,
) -> Element<'a, Message> {
    let thumbnail = match state.calendar_artwork.get(uuid) {
        Some(Err(_)) => text("Artwork unavailable")
            .size(11)
            .color(style::MUTED)
            .into(),
        // The card selects on press: its thumbnail does not open the viewer.
        _ => style::art(
            state.calendar_previews.get(uuid),
            None,
            false,
            THUMB_HEIGHT,
            &preview_key(uuid),
            None,
        ),
    };
    let sent = has_delivery_success(publication);
    let focused = state.calendar_focus.as_deref() == Some(uuid);
    let card = button(
        column![]
            .push(time.map(|time| text(time).size(11)))
            .push(thumbnail)
            .push(
                row(badges(state, publication).into_iter().map(badge_view))
                    .spacing(2)
                    .wrap()
                    .vertical_spacing(2),
            )
            .spacing(2),
    )
    .padding(CARD_PADDING)
    .width(Length::Fill)
    .style(style::event(!finished, !sent, focused))
    .on_press(Message::SelectCalendarCard(Some(uuid.to_owned())));
    if sent || focused {
        card.into()
    } else {
        stack![card].push(Element::new(DashedFrame)).into()
    }
}

/// A Calendar badge: letters and an ASCII status symbol, so no state is told by colour alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Badge {
    pub text: String,
    pub tone: Tone,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Good,
    Accent,
    Warn,
    Bad,
    Muted,
}

/// Description, then each badged platform (DA, SubscribeStar, others in record order), then
/// the lock.
pub fn badges(state: &App, publication: &Value) -> Vec<Badge> {
    let badge = |text: String, tone| Badge { text, tone };
    let mut badges = vec![if metadata_complete(publication) {
        badge("D+".into(), Tone::Good)
    } else {
        badge("D-".into(), Tone::Bad)
    }];
    for (platform, status) in platforms(state, publication) {
        let (symbol, tone) = mark(status.map(|(_, status)| status));
        badges.push(badge(format!("{}{symbol}", platform_label(platform)), tone));
    }
    if publication.get("scheduleIsManual").and_then(Value::as_bool) == Some(true)
        || has_delivery_success(publication)
    {
        badges.push(badge("lock".into(), Tone::Muted));
    }
    badges
}

/// The badged platforms in order, each with its apparition and status; none for a selection
/// platform that is owed the publication but has no entry ("off").
fn platforms<'a>(
    state: &App,
    publication: &'a Value,
) -> Vec<(&'a str, Option<(&'a Value, PlatformStatus)>)> {
    let config = state.application.store().config();
    let mut found = publish::listed_apparitions(config, publication)
        .into_iter()
        .map(|app| {
            let status = publish::platform_status(state, publication, app);
            (publish::platform_name(app), Some((app, status)))
        })
        .collect::<Vec<_>>();
    let entries = publication
        .get("apparitions")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    for platform in SELECTION_PLATFORMS {
        if !entries
            .iter()
            .any(|app| publish::platform_name(app) == platform)
            && owed(config, publication, platform)
        {
            found.push((platform, None));
        }
    }
    found.sort_by_key(|(platform, _)| publish::platform_rank(platform));
    found
}

/// A platform badge's symbol and tone; `None` is "off".
fn mark(status: Option<PlatformStatus>) -> (char, Tone) {
    match status {
        None => ('o', Tone::Muted),
        Some(PlatformStatus::Sent) => ('+', Tone::Good),
        Some(PlatformStatus::Ready) => ('*', Tone::Accent),
        Some(PlatformStatus::Incomplete) => ('!', Tone::Warn),
        Some(PlatformStatus::Failed) => ('x', Tone::Bad),
        Some(PlatformStatus::Unknown) => ('?', Tone::Bad),
    }
}

fn platform_label(platform: &str) -> String {
    match platform {
        "deviantart" => "DA".into(),
        "subscribestar" => "SS".into(),
        "pixiv" => "PX".into(),
        other => other.chars().take(2).collect::<String>().to_uppercase(),
    }
}

fn badge_view<'a>(badge: Badge) -> Element<'a, Message> {
    let color = match badge.tone {
        Tone::Good => style::TODAY,
        Tone::Accent => style::ACCENT,
        Tone::Warn => style::WARNING,
        Tone::Bad => style::ERROR,
        Tone::Muted => style::MUTED,
    };
    container(text(badge.text).size(10).color(color))
        .padding([0, 2])
        .style(style::badge(color))
        .into()
}

/// The selected publication, read-only: nothing here writes the store.
fn panel_view<'a>(state: &'a App, uuid: &str) -> Option<Element<'a, Message>> {
    let publication = state.publication(uuid)?;
    let preview = match state.calendar_artwork.get(uuid) {
        None => text("Checking artwork…").into(),
        Some(Err(error)) => text(format!("Artwork unavailable: {error}")).into(),
        // At most the cached 300 px thumbnail, never scaled up; it opens the viewer.
        Some(Ok((original, _))) => style::art(
            state.calendar_previews.get(uuid),
            Some(original),
            false,
            300.0,
            &preview_key(uuid),
            Some(uuid),
        ),
    };
    let title = if needs_generation(publication) {
        "AI metadata pending"
    } else {
        publication
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or_default()
    };
    let mut panel = column![
        row![
            text("Publication").font(style::BOLD).width(Length::Fill),
            button(text("Close").size(12)).on_press(Message::SelectCalendarCard(None)),
        ]
        .align_y(iced::Alignment::Center),
        preview,
        text(basename(publication).unwrap_or_default())
            .size(12)
            .color(style::MUTED),
        text(title).font(style::BOLD),
        text(
            publication
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or_default()
        )
        .size(13),
        text(super::schedule::date_label(state, publication)),
    ]
    .spacing(8);
    for (platform, status) in platforms(state, publication) {
        let label = status.map_or("off", |(_, status)| status.label());
        let mut line = row![
            text(format!("{}: {label}", platform_label(platform)))
                .size(13)
                .width(Length::Fill)
        ]
        .spacing(8)
        .align_y(iced::Alignment::Center);
        if let Some(url) = status
            .and_then(|(app, _)| app.get("url")?.as_str())
            .filter(|url| actual_http_url(url).is_ok())
        {
            line = line.push(
                button(text("Open actual URL").size(12))
                    .on_press(Message::OpenActualUrl(url.to_owned())),
            );
        }
        panel = panel.push(line);
    }
    if let Some(prompt) = prompt_view(state, publication) {
        panel = panel.push(prompt);
    }
    panel = panel.push(
        button(text("Open publication").size(12))
            .on_press(Message::JumpToPublication(uuid.to_owned())),
    );
    Some(
        container(scrollable(panel.padding(10)).height(Length::Fill))
            .width(PANEL_WIDTH)
            .height(Length::Fill)
            .style(style::panel)
            .into(),
    )
}

/// Iced borders are solid. Paint dashes over the stock button without handling input.
struct DashedFrame;

impl Widget<Message, Theme, Renderer> for DashedFrame {
    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fill)
    }

    fn layout(&mut self, _: &mut Tree, _: &Renderer, limits: &layout::Limits) -> layout::Node {
        layout::Node::new(limits.max())
    }

    fn draw(
        &self,
        _: &Tree,
        renderer: &mut Renderer,
        _: &Theme,
        _: &renderer::Style,
        layout: Layout<'_>,
        _: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        use iced::advanced::Renderer as _;
        let bounds = layout.bounds();
        if !bounds.intersects(viewport) {
            return;
        }
        let Rectangle {
            x,
            y,
            width,
            height,
        } = bounds;
        let mut dash = |x, y, width, height| {
            renderer.fill_quad(
                renderer::Quad {
                    bounds: Rectangle {
                        x,
                        y,
                        width,
                        height,
                    },
                    snap: true,
                    ..renderer::Quad::default()
                },
                style::EVENT_OUTLINE,
            );
        };
        // Leave the rounded corners clear and trim the last dash to the available edge.
        for (length, horizontal) in [(width, true), (height, false)] {
            let mut offset = 3.0;
            while offset < length - 3.0 {
                let segment = 5.0_f32.min(length - 3.0 - offset);
                if horizontal {
                    dash(x + offset, y, segment, 2.0);
                    dash(x + offset, y + height - 2.0, segment, 2.0);
                } else {
                    dash(x, y + offset, 2.0, segment);
                    dash(x + width - 2.0, y + offset, 2.0, segment);
                }
                offset += 8.0;
            }
        }
    }
}

/// The laid-out offset of today's week inside the Calendar list; nothing when it isn't shown.
pub(super) fn today_week_offset() -> Task<f32> {
    #[derive(Default)]
    struct Find {
        /// The list content's top and how far it can scroll.
        list: Option<(f32, f32)>,
        week: Option<f32>,
    }
    impl Operation<f32> for Find {
        fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation<f32>)) {
            operate(self);
        }
        fn container(&mut self, id: Option<&Id>, bounds: Rectangle) {
            if id == Some(&Id::new(TODAY_WEEK)) {
                self.week = Some(bounds.y);
            }
        }
        fn scrollable(
            &mut self,
            id: Option<&Id>,
            bounds: Rectangle,
            content_bounds: Rectangle,
            _translation: Vector,
            _state: &mut dyn operation::Scrollable,
        ) {
            if id == Some(&Id::new(super::Tab::Calendar.scroll_id())) {
                let end = (content_bounds.height - bounds.height).max(0.0);
                self.list = Some((content_bounds.y, end));
            }
        }
        fn finish(&self) -> operation::Outcome<f32> {
            match (self.list, self.week) {
                // Clamped as drawn: an offset past the end would follow later growth down.
                (Some((top, end)), Some(week)) => operation::Outcome::Some((week - top).min(end)),
                _ => operation::Outcome::None,
            }
        }
    }
    iced::advanced::widget::operate(Find::default())
}

pub(super) fn prepare_task(state: &mut App) -> Task<Message> {
    if state.calendar_prepared || state.calendar_preparing {
        return Task::none();
    }
    let generation = state.rows_generation;
    let rows = state.publications.as_deref().unwrap_or_default().to_vec();
    if let Err(error) = calendar::timeline(&rows) {
        return Task::done(Message::CalendarPrepared(
            generation,
            Err(error.to_string()),
        ));
    }
    let data_dir = state.application.store().paths().data_dir.clone();
    let index = state.artwork_index.clone();
    let archive = state.prompt_archive.clone();
    let archive_error = state.prompt_archive_error.clone();
    state.calendar_preparing = true;
    Task::perform(
        async move {
            tokio::task::spawn_blocking(move || {
                let index = super::artwork_index(&index, &data_dir)?;
                // Every row: the strip's undated cards show artwork and prompts too.
                let artwork = rows
                    .iter()
                    .filter_map(|row| {
                        let uuid = row.get("uuid")?.as_str()?;
                        let source = artwork::preview_source(index, row);
                        Some((uuid.to_owned(), source.map_err(|error| error.to_string())))
                    })
                    .collect::<HashMap<_, _>>();
                let paths = rows
                    .iter()
                    .filter_map(|row| {
                        let uuid = row.get("uuid")?.as_str()?;
                        let found = artwork.get(uuid).and_then(|art| art.as_ref().ok());
                        prompt_path(
                            found.map(|(path, _)| path.as_path()),
                            &data_dir,
                            basename(row),
                        )
                    })
                    .collect();
                let prompts = super::resolve_prompt_matches(
                    archive.as_deref(),
                    archive_error.as_deref(),
                    paths,
                );
                Ok(Preparation { artwork, prompts })
            })
            .await
            .unwrap_or_else(|error| Err(error.to_string()))
        },
        move |result| Message::CalendarPrepared(generation, result),
    )
}

/// Thumbnails for the cards reported near the viewport and the selected one, at most 4 in
/// flight; each finished one starts the next.
pub(super) fn preview_tasks(state: &mut App) -> Task<Message> {
    let Some(rows) = state.publications.as_deref() else {
        return Task::none();
    };
    let capacity = 4usize.saturating_sub(
        state
            .calendar_previews
            .values()
            .filter(|result| result.is_none())
            .count(),
    );
    let records = rows
        .iter()
        .filter_map(|row| {
            let uuid = row.get("uuid")?.as_str()?;
            let wanted = state.shown_previews.contains(&preview_key(uuid))
                || state.calendar_selected.as_deref() == Some(uuid);
            if !wanted || state.calendar_previews.contains_key(uuid) {
                return None;
            }
            let (source, sha) = state.calendar_art(uuid)?;
            Some((uuid.to_owned(), source.to_owned(), sha.to_owned()))
        })
        .take(capacity)
        .collect::<Vec<_>>();
    let cache = state.application.store().paths().data_dir.join(".thumbs");
    let generation = state.rows_generation;
    let mut tasks = Vec::new();
    for (uuid, source, sha) in records {
        state.calendar_previews.insert(uuid.clone(), None);
        let task_uuid = uuid.clone();
        let cache = cache.clone();
        tasks.push(Task::perform(
            super::preview::prepare(source, sha, cache),
            move |result| Message::CalendarPreviewFinished {
                generation,
                uuid: task_uuid,
                result,
            },
        ));
    }
    Task::batch(tasks)
}

pub fn actual_http_url(value: &str) -> Result<url::Url, String> {
    if value.trim() != value || value.chars().any(char::is_control) {
        return Err("actual URL must be a valid HTTP(S) URL".into());
    }
    let url = url::Url::parse(value).map_err(|_| "actual URL must be a valid HTTP(S) URL")?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("actual URL must be a valid HTTP(S) URL".into());
    }
    Ok(url)
}

pub fn open_stored_actual_url_with(
    rows: &[Value],
    value: &str,
    opener: impl FnOnce(&str) -> Result<(), String>,
) -> Result<(), String> {
    let url = actual_http_url(value)?;
    let stored = rows
        .iter()
        .flat_map(|row| row.get("apparitions").and_then(Value::as_array))
        .flatten()
        .any(|apparition| apparition.get("url").and_then(Value::as_str) == Some(value));
    if !stored {
        return Err("URL is not stored on an apparition".into());
    }
    opener(url.as_str())
}

pub(super) fn system_open_url(value: &str) -> Result<(), String> {
    let url = actual_http_url(value)?;
    #[cfg(target_os = "windows")]
    let result = std::process::Command::new("rundll32.exe")
        .arg("url.dll,FileProtocolHandler")
        .arg(url.as_str())
        .spawn();
    #[cfg(target_os = "macos")]
    let result = std::process::Command::new("open").arg(url.as_str()).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let result = std::process::Command::new("xdg-open")
        .arg(url.as_str())
        .spawn();
    result
        .map(|_| ())
        .map_err(|error| format!("could not open actual URL: {error}"))
}

#[cfg(test)]
mod tests {
    use super::{Item, board, local_date};
    use crate::{calendar::timeline, config::Config};
    use chrono::{NaiveDate, TimeZone, Utc};
    use chrono_tz::Europe::Paris;
    use serde_json::json;

    #[test]
    fn event_cell_date_uses_configured_timezone_instead_of_utc_date() {
        let timestamp = Utc
            .with_ymd_and_hms(2026, 1, 5, 23, 30, 0)
            .unwrap()
            .timestamp();
        let row = json!({
            "uuid":"time-zone-fixture", "title":"Local day",
            "description":"d", "submissionTimestamp":timestamp,
            "files":[{"basename":"art.png","sha512sum":"a".repeat(128)}],
            "apparitions":[{"platformName":"deviantart","state":"unpublished"}]
        });
        let event = timeline(&[row]).unwrap().remove(0);
        let cell_date = local_date(event.timestamp, Paris);
        assert_eq!(
            cell_date,
            Some(NaiveDate::from_ymd_opt(2026, 1, 6).unwrap())
        );
        assert_ne!(
            cell_date,
            Some(Utc.timestamp_opt(timestamp, 0).unwrap().date_naive())
        );
    }

    #[test]
    fn picked_plan_uses_saved_override_in_the_configured_timezone() {
        let row = json!({
            "uuid":"picked",
            "submissionTimestamp":Utc.with_ymd_and_hms(2026, 1, 2, 12, 0, 0).unwrap().timestamp(),
            "apparitionTimestampIfDifferentThanSubmission":Utc.with_ymd_and_hms(2026, 1, 5, 23, 30, 0).unwrap().timestamp()
        });
        let event = timeline(&[row]).unwrap().remove(0);
        assert_eq!(event.apparition, None);
        assert_eq!(
            local_date(event.timestamp, Paris),
            Some(NaiveDate::from_ymd_opt(2026, 1, 6).unwrap())
        );
    }

    fn utc(y: i32, m: u32, d: u32, h: u32, min: u32) -> i64 {
        Utc.with_ymd_and_hms(y, m, d, h, min, 0)
            .unwrap()
            .timestamp()
    }

    /// A `default`-profile row at `at` (undated and platformless without one).
    fn row(n: u32, at: Option<i64>, locked: bool) -> serde_json::Value {
        let mut row = json!({"uuid": format!("row-{n}"), "submissionTimestamp": 0,
            "scheduleProfile": "default", "scheduleIsManual": locked, "apparitions": []});
        if let Some(at) = at {
            row["apparitionTimestampIfDifferentThanSubmission"] = at.into();
        }
        row
    }

    /// Each shown day's items: `HH:MM uuid` for a card, `HH:MM profile [uuids] +free` for a slot.
    fn days(board: &super::Board) -> Vec<(NaiveDate, Vec<String>)> {
        let time = |at: i64| super::local_time(at, chrono_tz::UTC).unwrap();
        board
            .days
            .iter()
            .map(|(day, items)| {
                let items = items.iter().map(|item| match item {
                    Item::Card((event, _)) => format!("{} {}", time(event.timestamp), event.uuid),
                    Item::Slot {
                        at,
                        profile,
                        cards,
                        free,
                    } => {
                        let uuids = cards
                            .iter()
                            .map(|(e, _)| e.uuid.as_str())
                            .collect::<Vec<_>>();
                        format!("{} {profile} [{}] +{free}", time(*at), uuids.join(" "))
                    }
                });
                (*day, items.collect())
            })
            .collect()
    }

    /// Across Paris's spring-forward gap, 02:00 and 03:00 profiles share an instant: both show
    /// their slot, and the first profile's holds the card.
    #[test]
    fn profiles_sharing_an_instant_each_show_their_slot() {
        let config = Config {
            schedule: toml::from_str(
                "timezone = 'Europe/Paris'\n\
                 [[profiles]]\nname = 'early'\nday = 'sunday'\nhour = 2\n\
                 [[profiles]]\nname = 'late'\nday = 'sunday'\nhour = 3",
            )
            .unwrap(),
            ..Config::default()
        };
        let shared = utc(2026, 3, 29, 1, 0); // 03:00 CEST, the first instant after the gap
        let rows = [row(1, Some(shared), true)];
        let events = timeline(&rows).unwrap();
        let now = utc(2026, 3, 28, 12, 0);
        let board = board(&rows, &events, &config, &Default::default(), now).unwrap();
        let day = NaiveDate::from_ymd_opt(2026, 3, 29).unwrap();
        let slots = board.days[&day]
            .iter()
            .map(|item| match item {
                Item::Slot {
                    at,
                    profile,
                    cards,
                    free,
                } => (*at, profile.as_str(), cards.len(), *free),
                Item::Card(_) => panic!("the card is in a slot"),
            })
            .collect::<Vec<_>>();
        assert_eq!(slots, [(shared, "early", 1, 1), (shared, "late", 0, 2)]);
    }

    /// Slots hold the cards at their exact instant, reserved (locked or held) first in stored
    /// order, all of them over capacity; a custom time, a past slot time and undated rows stay
    /// out, and every upcoming slot shows its free places.
    #[test]
    fn board_places_slot_cards_in_scheduler_order_with_free_places_and_a_strip() {
        let mut config = Config::default();
        config.schedule.insert("timezone".into(), "UTC".into());
        let now = utc(2026, 1, 5, 12, 0); // a Monday; `default` is Tuesday 20:00, two places
        let slot = utc(2026, 1, 6, 20, 0);
        let rows = [
            row(1, Some(slot), false),
            row(2, Some(slot), true),
            row(3, Some(slot), false),
            row(4, Some(utc(2026, 1, 6, 15, 30)), true),
            row(5, Some(utc(2026, 1, 13, 20, 0)), false),
            row(6, Some(utc(2025, 12, 30, 20, 0)), true),
            row(7, None, false),
            row(8, None, true),
        ];
        let events = timeline(&rows).unwrap();
        let held = std::collections::HashSet::from(["row-3".to_owned()]);
        let board = board(&rows, &events, &config, &held, now).unwrap();
        let date = |d| NaiveDate::from_ymd_opt(2026, 1, d).unwrap();
        let shown = days(&board);
        assert_eq!(
            shown[..4],
            [
                (
                    NaiveDate::from_ymd_opt(2025, 12, 30).unwrap(),
                    vec!["20:00 row-6".to_owned()]
                ),
                (
                    date(6),
                    vec![
                        "15:30 row-4".into(),
                        "20:00 default [row-2 row-3 row-1] +0".into()
                    ]
                ),
                (date(13), vec!["20:00 default [row-5] +1".into()]),
                (date(20), vec!["20:00 default [] +2".into()]),
            ]
        );
        assert_eq!(
            shown.len(),
            1 + 52,
            "the past day, then every upcoming slot's"
        );
        let strip = board
            .strip
            .iter()
            .map(|row| &row["uuid"])
            .collect::<Vec<_>>();
        assert_eq!(strip, ["row-7", "row-8"]);
        let on_board = board.days.values().flatten().flat_map(Item::cards);
        assert!(on_board.count() == 6 && events.iter().all(|e| !strip.contains(&&json!(e.uuid))));
    }
}
