use super::{
    App, GenerationState, Message,
    publish::{self, PlatformStatus},
    style,
};
use crate::{
    artwork,
    calendar::{self, Event},
    config::Config,
    model::{deliveries_complete, has_delivery_success, metadata_complete},
    prompts::PromptMatch,
    scheduling::{self, MoveTarget},
    workflow::{DateEdit, SELECTION_PLATFORMS, owed},
};
use chrono::{DateTime, Datelike, NaiveDate, Utc};
use iced::{
    Animation, Color, Element, Length, Padding, Point, Rectangle, Renderer, Size, Task, Theme,
    Vector,
    advanced::{
        Clipboard, Layout, Shell, Widget, layout, renderer,
        widget::{Id, Operation, Tree, operation, tree},
    },
    animation::Easing,
    mouse,
    time::Instant,
    widget::{
        Column, button, column, container, image, mouse_area, pin, row, scrollable, space, stack,
        text,
    },
};

/// The id of the current month's week row that contains today.
const TODAY_WEEK: &str = "calendar-today-week";
const WEEKDAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::LazyLock,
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
        content = content
            .push(text(format!("Calendar artwork unavailable: {error}")).color(style::ERROR));
    }
    let events = match calendar::timeline(rows) {
        Ok(events) => events,
        Err(error) => return column![text("Calendar unavailable"), text(error.to_string())].into(),
    };
    let config = state.application.store().config();
    let now = now();
    let held = held(state);
    let board = match board(rows, &events, config, held, now) {
        Ok(board) => board,
        Err(error) => return column![text("Calendar unavailable"), text(error.to_string())].into(),
    };
    let zone = board.zone;
    let today = local_date(now, zone);
    let dragging = (state.calendar_drag.as_ref()).map(|drag| Dragging {
        board: &board,
        drag,
        now,
        held,
    });
    content = content.push(text(format!("Publication dates — {zone}")).color(style::MUTED));
    match calendar::months(&events, zone, now) {
        Ok(months) => {
            for month in months {
                let (days, dragging) = (&board.days, dragging.as_ref());
                let month = month_view(state, days, month, today, now, zone, dragging);
                content = content.push(month);
            }
        }
        Err(error) => content = content.push(text(error.to_string())),
    }
    // The board keeps its tree slot whether or not the panel follows it, and the list keeps its
    // own whether or not the strip or the drop zone shows, so no scroll resets.
    let panel = state
        .calendar_selected
        .as_deref()
        .and_then(|uuid| panel_view(state, uuid));
    let strip_look = look(dragging.as_ref(), &Spot::Strip);
    let strip = (!board.strip.is_empty()).then(|| strip_view(state, &board.strip, strip_look));
    // The scrollbar overlays the list, so leave a gutter to keep Sunday's cards visible.
    let gutter = Padding {
        right: SCROLLBAR_WIDTH,
        ..Padding::ZERO
    };
    let content = container(content).padding(gutter);
    // With no strip, the empty drop zone overlays the months and leaves the gutter clear.
    let zone = (board.strip.is_empty() && dragging.is_some())
        .then(|| container(strip_view(state, &board.strip, strip_look)).padding(gutter));
    let board_column = column![
        super::describe::toolbar(state),
        publish::toolbar(state),
        iced::widget::rule::horizontal(1).style(|_| iced::widget::rule::Style {
            color: iced::color!(0x454e4d),
            radius: 0.0.into(),
            fill_mode: iced::widget::rule::FillMode::Full,
            snap: true,
        }),
        column![].push(strip),
        stack![super::tab_scrollable(super::Tab::Calendar, content)].push(zone)
    ];
    let page = arrange_panes(board_column, panel, panel_beside(state));
    super::floating(page, super::schedule::delete_banner(state))
}

/// The board and panel keep their child order in both layouts so resize retains scroll state.
fn arrange_panes<'a>(
    board: Column<'a, Message>,
    panel: Option<Element<'a, Message>>,
    beside: bool,
) -> Element<'a, Message> {
    // The top pane also contains the toolbar and must leave room for a card below it.
    let board_height = if panel.is_some() && !beside {
        Length::FillPortion(8)
    } else {
        Length::Fill
    };
    let board = board.width(Length::Fill).height(board_height);
    if beside {
        row![board].push(panel).spacing(PANEL_GAP).into()
    } else {
        column![board].push(panel).spacing(PANEL_GAP).into()
    }
}

/// The Unscheduled strip: one card per undated publication, in stored order. It stays above the
/// scrolling months and scrolls sideways when its cards do not fit. While a card is dragged
/// (`look`), all of it is a drop spot, its heading in the page's text colour on a drop fill;
/// without cards it is then an empty drop zone.
fn strip_view<'a>(state: &'a App, rows: &[&'a Value], look: Option<Look>) -> Element<'a, Message> {
    let cards = rows.iter().filter_map(|publication| {
        let uuid = publication.get("uuid")?.as_str()?;
        Some(
            container(card_view(state, uuid, publication, None, false, None))
                .width(STRIP_CARD_WIDTH)
                .into(),
        )
    });
    let strip = container(
        column![
            text("Unscheduled")
                .size(12)
                .color_maybe(fill(look).is_none().then_some(style::MUTED)),
            scrollable(row(cards).spacing(CARD_GAP))
                .horizontal()
                .width(Length::Fill),
        ]
        .spacing(4),
    )
    .width(Length::Fill)
    .height(if rows.is_empty() {
        Length::Fixed(DROP_ZONE_HEIGHT)
    } else {
        Length::Shrink
    })
    .style(style::free_place(fill(look)))
    .id(STRIP);
    container(spotted(strip, Spot::Strip, look))
        .padding(Padding {
            bottom: 8.0,
            ..Padding::ZERO
        })
        .into()
}

/// The selected publication's panel width, right of the board.
pub(super) const PANEL_SCROLL: &str = "calendar-panel";
const PANEL_WIDTH: f32 = 320.0;
const PANEL_GAP: f32 = 16.0;
/// The page's padding on each side of the board.
const PAGE_PADDING: f32 = 20.0;
const DAY_PADDING: f32 = 2.0;
const CARD_PADDING: f32 = 2.0;
const CARD_GAP: f32 = 4.0;

fn panel_beside(state: &App) -> bool {
    // Leave room for one readable thumbnail per day, after padding and the scrollbar.
    let min_day = 64.0 + 2.0 * (DAY_PADDING + CARD_PADDING);
    state.window_width
        >= 2.0 * PAGE_PADDING + PANEL_WIDTH + PANEL_GAP + SCROLLBAR_WIDTH + 7.0 * min_day
}
/// The tallest card thumbnail; it is as wide as its card.
const THUMB_HEIGHT: f32 = 120.0;
/// An Unscheduled strip card: its thumbnail is at least 88 px wide.
const STRIP_CARD_WIDTH: f32 = 100.0;
/// The empty Unscheduled drop zone's height, heading included.
const DROP_ZONE_HEIGHT: f32 = 48.0;
/// The width of the list's scrollbar: Iced's default scrollbar and scroller are 10 px wide.
const SCROLLBAR_WIDTH: f32 = 10.0;
/// The id of the Unscheduled strip's fill, which `list_metrics` asks for.
const STRIP: &str = "calendar-unscheduled-strip";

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
    let held = held(state);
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

/// The uuids a send in flight or an unresolved attempt holds, as far as they are known.
fn held(state: &App) -> &HashSet<String> {
    static NONE: LazyLock<HashSet<String>> = LazyLock::new(HashSet::new);
    state.publish_locks.as_ref().unwrap_or(&NONE)
}

fn uuid_of(row: &Value) -> Option<&str> {
    row.get("uuid")?.as_str()
}

/// What the pointer is over while a card is dragged: a board card, a slot's free place, a
/// day's background, or the Unscheduled strip, its cards included.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Spot {
    Card(String),
    /// The `index`th free place of `profile`'s slot at `at`.
    Free {
        at: i64,
        profile: String,
        index: usize,
    },
    Day(NaiveDate),
    Strip,
}

/// A card being dragged.
#[derive(Clone, Debug)]
pub(super) struct Drag {
    pub uuid: String,
    /// The spot under the pointer.
    pub over: Option<Spot>,
    /// The pointer in window coordinates, once it moves; none again once it leaves the window.
    pub cursor: Option<Point>,
    /// The pointer was in an edge band of the list when last measured: ticks scroll the list.
    pub edge: bool,
}

impl Drag {
    /// The pointer entering or leaving a spot, moving or leaving the window, or entering or
    /// leaving an edge band of the list.
    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::CalendarHover(spot, inside) => self.hover(spot, inside),
            Message::CalendarDragMoved(cursor) => {
                self.cursor = cursor;
                self.edge &= cursor.is_some();
                let edge = self.edge;
                return cursor.map_or_else(Task::none, |cursor| edge_check(cursor, edge));
            }
            Message::CalendarAtEdge(edge) => self.edge = edge,
            _ => unreachable!("message routed to calendar drag handler"),
        }
        Task::none()
    }

    /// The pointer entered (`inside`) or left `spot`. Leaving a spot other than the current
    /// one changes nothing: the next one's entry can come first.
    fn hover(&mut self, spot: Spot, inside: bool) {
        if inside {
            self.over = Some(spot);
        } else if self.over.as_ref() == Some(&spot) {
            self.over = None;
        }
    }
}

/// A move or unschedule sent from the board, until the reload that follows it.
pub(super) struct Move {
    pub uuid: String,
    /// The panel input this move supersedes only on success, if still unchanged.
    date_input: Option<(String, String)>,
    /// The edit unschedules the card rather than moving it.
    pub unschedule: bool,
    /// It was dropped: its reload glides what it placed differently, which otherwise redraws at
    /// once.
    pub glide: bool,
    /// `load_generation` at the drop: a reply after a newer reload request marks nothing.
    pub dropped: u64,
    /// The reload its success requested, whose rows set the markers.
    pub reload: Option<u64>,
    /// The move reset DeviantArt options to the new profile's defaults.
    pub reset: bool,
    /// Each publication's placement as the board showed it at the drop.
    pub before: HashMap<String, Option<i64>>,
    /// Where the list and every card were drawn at the drop, once measured.
    pub from: Drawn,
    /// Each card's thumbnail loaded at the drop: the reload clears them.
    pub thumbnails: HashMap<String, PathBuf>,
}

/// How a spot looks while a card is dragged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Look {
    /// A drop here moves or unschedules the card.
    Target,
    /// The target under the pointer.
    Over,
    /// A past day, or a card on one or that cannot be displaced.
    Refused,
    /// Neither, like the dragged card's own place or the empty part of a slot's day.
    Plain,
}

/// The board as the dragged card sees it.
pub(super) struct Dragging<'b, 'e, 'r> {
    board: &'b Board<'e, 'r>,
    drag: &'b Drag,
    now: i64,
    held: &'b HashSet<String>,
}

impl Dragging<'_, '_, '_> {
    fn look(&self, spot: &Spot) -> Look {
        let dragged = self.drag.uuid.as_str();
        if refused(self.board, dragged, spot, self.now, self.held) {
            Look::Refused
        } else if drop_target(self.board, dragged, spot, self.now, self.held).is_none() {
            Look::Plain
        } else if self.drag.over.as_ref() == Some(spot) {
            Look::Over
        } else {
            Look::Target
        }
    }
}

fn look(dragging: Option<&Dragging>, spot: &Spot) -> Option<Look> {
    dragging.map(|dragging| dragging.look(spot))
}

/// `content` as a drop spot: while a card is dragged (`look`), it reports the pointer entering
/// and leaving it, and shows the pointer whether a drop there is refused.
fn spotted<'a>(
    content: impl Into<Element<'a, Message>>,
    spot: Spot,
    look: Option<Look>,
) -> Element<'a, Message> {
    let area = mouse_area(content);
    let Some(look) = look else {
        return area.into();
    };
    area.on_enter(Message::CalendarHover(spot.clone(), true))
        .on_exit(Message::CalendarHover(spot, false))
        .interaction(if look == Look::Refused {
            mouse::Interaction::NotAllowed
        } else {
            mouse::Interaction::Grabbing
        })
        .into()
}

/// The edit a drop of `dragged` on `spot` asks for, if any. A slot's card or free place gives
/// that place, counted as the board shows the slot; a day from today on without an upcoming
/// slot gives the day; the strip unschedules a board card. A card that cannot be displaced, a
/// past day, the empty part of a slot's day and wherever the dragged card already is give none.
pub(super) fn drop_target(
    board: &Board,
    dragged: &str,
    spot: &Spot,
    now: i64,
    held: &HashSet<String>,
) -> Option<DateEdit> {
    let today = local_date(now, board.zone)?;
    let target = match spot {
        Spot::Card(uuid) => card_target(board, dragged, uuid, today, held),
        Spot::Free { at, profile, index } => free_target(board, dragged, *at, profile, *index),
        Spot::Day(date) => day_target(board, dragged, *date, today),
        Spot::Strip => return locate(board, dragged).map(|_| DateEdit::Unschedule),
    };
    target.map(DateEdit::Move)
}

fn card_target(
    board: &Board,
    dragged: &str,
    uuid: &str,
    today: NaiveDate,
    held: &HashSet<String>,
) -> Option<MoveTarget> {
    let (date, item, place) = locate(board, uuid)?;
    if uuid == dragged || !displaceable(item.cards()[place].1, held) {
        return None;
    }
    match item {
        Item::Slot { at, profile, .. } => Some(MoveTarget::Place {
            profile: profile.clone(),
            slot: *at,
            place,
        }),
        Item::Card(_) => day_target(board, dragged, date, today),
    }
}

fn free_target(
    board: &Board,
    dragged: &str,
    at: i64,
    profile: &str,
    index: usize,
) -> Option<MoveTarget> {
    let (cards, free) = board.days.values().flatten().find_map(|item| match item {
        Item::Slot {
            at: slot,
            profile: name,
            cards,
            free,
        } if *slot == at && name == profile => Some((cards, *free)),
        _ => None,
    })?;
    let own = cards.iter().any(|(event, _)| event.uuid == dragged);
    (index < free && !own).then(|| MoveTarget::Place {
        profile: profile.to_owned(),
        slot: at,
        place: cards.len() + index,
    })
}

/// A day from `today` on that holds no upcoming slot, unless the dragged card is on it.
fn day_target(
    board: &Board,
    dragged: &str,
    date: NaiveDate,
    today: NaiveDate,
) -> Option<MoveTarget> {
    let items = board.days.get(&date).map(Vec::as_slice).unwrap_or_default();
    let taken = items.iter().any(|item| match item {
        Item::Slot { .. } => true,
        Item::Card((event, _)) => event.uuid == dragged,
    });
    (date >= today && !taken).then_some(MoveTarget::Day(date))
}

/// Whether a drop on `spot` is refused outright: a day before today, or a card other than the
/// dragged one that is on such a day or cannot be displaced.
pub(super) fn refused(
    board: &Board,
    dragged: &str,
    spot: &Spot,
    now: i64,
    held: &HashSet<String>,
) -> bool {
    let Some(today) = local_date(now, board.zone) else {
        return false;
    };
    match spot {
        Spot::Card(uuid) if uuid != dragged => {
            locate(board, uuid).is_some_and(|(date, item, place)| {
                date < today || !displaceable(item.cards()[place].1, held)
            })
        }
        Spot::Day(date) => *date < today,
        _ => false,
    }
}

/// The day and item of `uuid`'s board card, and its place in that item.
fn locate<'b, 'e, 'r>(
    board: &'b Board<'e, 'r>,
    uuid: &str,
) -> Option<(NaiveDate, &'b Item<'e, 'r>, usize)> {
    board.days.iter().find_map(|(date, items)| {
        items.iter().find_map(|item| {
            let place = item
                .cards()
                .iter()
                .position(|(event, _)| event.uuid == uuid)?;
            Some((*date, item, place))
        })
    })
}

/// A card a drop may push aside: not locked, nothing sent for it and no send holding it.
fn displaceable(row: &Value, held: &HashSet<String>) -> bool {
    row.get("scheduleIsManual").and_then(Value::as_bool) != Some(true)
        && !has_delivery_success(row)
        && !uuid_of(row).is_some_and(|uuid| held.contains(uuid))
}

/// Why `row` cannot be dragged, if it cannot.
fn pinned(row: &Value, held: &HashSet<String>) -> Option<&'static str> {
    if has_delivery_success(row) {
        Some("something was sent for it")
    } else if uuid_of(row).is_some_and(|uuid| held.contains(uuid)) {
        Some("a send in flight or unresolved holds it")
    } else {
        None
    }
}

/// How the status line names a publication: its title, else its file's basename.
pub(super) fn name(row: &Value) -> &str {
    (row.get("title").and_then(Value::as_str))
        .filter(|title| !title.is_empty())
        .or_else(|| basename(row))
        .unwrap_or_default()
}

/// The status line after a move or unschedule: what happened to `name` ("moved to Tue 8 Dec",
/// "unscheduled"), how many other publications it moved, and the profile whose defaults the
/// moved one's DeviantArt options now follow, if they were reset.
pub(super) fn summary(name: &str, outcome: &str, others: usize, reset: Option<&str>) -> String {
    let mut line = format!("{name} {outcome}");
    match others {
        0 => {}
        1 => line.push_str("; 1 other rescheduled"),
        others => line.push_str(&format!("; {others} others rescheduled")),
    }
    if let Some(profile) = reset {
        line.push_str(&format!(". Tiers and price now follow {profile}"));
    }
    line
}

/// Each publication's Calendar placement: its event's timestamp, or none in the strip.
pub(super) fn placements(rows: &[Value]) -> HashMap<String, Option<i64>> {
    let events = calendar::timeline(rows).unwrap_or_default();
    let dated = (events.iter())
        .map(|event| (event.uuid.as_str(), event.timestamp))
        .collect::<HashMap<_, _>>();
    (rows.iter().filter_map(uuid_of))
        .map(|uuid| (uuid.to_owned(), dated.get(uuid).copied()))
        .collect()
}

/// The publications placed differently `after` than `before`, each captioned with where it
/// was: "from Tue 8", or "from Unscheduled".
fn moved_from(
    before: &HashMap<String, Option<i64>>,
    after: &HashMap<String, Option<i64>>,
    zone: chrono_tz::Tz,
) -> HashMap<String, String> {
    after
        .iter()
        .filter_map(|(uuid, at)| {
            let was = *before.get(uuid)?;
            let from = was.and_then(|ts| local_label(ts, zone, "%a %-d"));
            (was != *at).then(|| {
                let from = from.unwrap_or_else(|| "Unscheduled".into());
                (uuid.clone(), format!("from {from}"))
            })
        })
        .collect()
}

/// Ends the last move's markers, and a glide with its own, at a store reload. The reload that
/// followed a move instead marks every publication it placed differently and sums the move up
/// on the status line; after a drop they glide first and show their markers when it ends.
pub(super) fn mark_moved(state: &mut App) {
    state.calendar_glide = None;
    state.calendar_moved.clear();
    let generation = state.rows_generation;
    let Some(pending) = (state.calendar_move).take_if(|pending| pending.reload == Some(generation))
    else {
        return;
    };
    let Some(rows) = state.publications.as_deref() else {
        return;
    };
    let Ok(zone) = scheduling::timezone(state.application.store().config()) else {
        return;
    };
    let after = placements(rows);
    let moved = moved_from(&pending.before, &after, zone);
    if let Some(row) = rows.iter().find(|row| uuid_of(row) == Some(&pending.uuid)) {
        let outcome = if pending.unschedule {
            "unscheduled".into()
        } else {
            let to = (after.get(&pending.uuid).copied().flatten())
                .and_then(|ts| local_label(ts, zone, "%a %-d %b"))
                .unwrap_or_else(|| "Unscheduled".into());
            format!("moved to {to}")
        };
        let others = moved.keys().filter(|uuid| **uuid != pending.uuid).count();
        let profile = (pending.reset)
            .then(|| row.get("scheduleProfile").and_then(Value::as_str))
            .flatten();
        state.result = Some(summary(name(row), &outcome, others, profile));
    }
    if !pending.glide {
        state.calendar_moved = moved;
        return;
    }
    let start = Instant::now();
    state.calendar_glide = Some(Glide {
        animation: glide_animation(start),
        at: start,
        from: pending.from,
        to: Drawn::default(),
        thumbnails: pending.thumbnails,
        markers: moved,
    });
}

const WAIT_FOR_SAVE: &str = "Wait for the current save to finish before moving a card";
const WAIT_FOR_GENERATION: &str = "Wait for generation to finish before moving a card";
const WAIT_FOR_PUBLISH: &str = "Publishing is active; move cards after it finishes";

/// Why no card can move, and no panel control save a date, now. A running generation, which
/// also holds `busy`, is named as such: no save is under way then.
pub(super) fn moves_blocked(state: &App) -> Option<&'static str> {
    let generating = matches!(state.batch, Some(super::BatchProgress::Running { .. }))
        || state.generation_states.values().any(GenerationState::busy);
    if state.busy && generating {
        Some(WAIT_FOR_GENERATION)
    } else if state.busy {
        Some(WAIT_FOR_SAVE)
    } else if state.publish_active {
        Some(WAIT_FOR_PUBLISH)
    } else {
        None
    }
}

pub(super) fn update_drag(state: &mut App, message: Message) -> Task<Message> {
    match message {
        Message::CalendarGrab(uuid) => grab(state, uuid),
        Message::CalendarAutoscroll => return autoscroll_step(state),
        Message::CalendarDrop => return drop_card(state),
        Message::CalendarMoved(result) => return moved(state, result),
        Message::CalendarFrame(at) => return glide_frame(state, at),
        Message::CalendarDrawn(drawn, at_drop) => measured(state, drawn, at_drop),
        message => {
            if let Some(drag) = &mut state.calendar_drag {
                return drag.update(message);
            }
        }
    }
    Task::none()
}

/// Starts dragging `uuid`, unless a save or publish run is under way or the card cannot move;
/// the status line then says why.
fn grab(state: &mut App, uuid: String) {
    let refusal = moves_blocked(state).map(str::to_owned).or_else(|| {
        let row = state.publication(&uuid)?;
        pinned(row, held(state)).map(|why| format!("{} cannot move: {why}", name(row)))
    });
    match refusal {
        Some(refusal) => state.result = Some(refusal),
        None => {
            state.calendar_drag = Some(Drag {
                uuid,
                over: None,
                cursor: None,
                edge: false,
            });
        }
    }
}

/// Ends the glide and the drag. A drop on a target while no save or publish run is under way
/// moves the card off the UI thread, and measures where every card is drawn for the glide after
/// it; any other drop changes nothing.
fn drop_card(state: &mut App) -> Task<Message> {
    end_glide(state);
    let Some(drag) = state.calendar_drag.take() else {
        return Task::none();
    };
    if let Some(wait) = moves_blocked(state) {
        state.result = Some(wait.into());
        return Task::none();
    }
    let Some(edit) = dropped(state, &drag, now()) else {
        return Task::none();
    };
    // Batched, not chained: the move never waits on a measurement.
    Task::batch([
        send_move(state, drag.uuid, edit, true),
        drawn().map(|drawn| Message::CalendarDrawn(drawn, true)),
    ])
}

/// Sends `edit` of `uuid` off the UI thread as the pending move, which its reply and reload
/// sum up and mark; a `glide` one's reload glides too.
fn send_move(state: &mut App, uuid: String, edit: DateEdit, glide: bool) -> Task<Message> {
    let before = placements(state.publications.as_deref().unwrap_or_default());
    let thumbnails = (state.calendar_previews.iter())
        .filter_map(|(uuid, preview)| Some((uuid.clone(), preview.clone()?.ok()?)))
        .collect();
    state.calendar_move = Some(Move {
        uuid: uuid.clone(),
        date_input: state.custom_dates.get(&uuid).cloned(),
        unschedule: edit == DateEdit::Unschedule,
        glide,
        dropped: state.load_generation,
        reload: None,
        reset: false,
        before,
        from: Drawn::default(),
        thumbnails,
    });
    state.calendar_moved.clear();
    let dirty_options = state.dirty_option_ids();
    state.busy = true;
    let application = state.application.clone();
    Task::perform(
        super::schedule::edit_off_thread(application, uuid, edit, dirty_options),
        Message::CalendarMoved,
    )
}

/// The panel's Unschedule, and U on the focused card: unschedules `uuid` unless it already is
/// or a save, generation or publish run is under way; its reload redraws at once, unglided.
pub(super) fn unschedule(state: &mut App, uuid: String) -> Task<Message> {
    if state
        .publication(&uuid)
        .is_none_or(scheduling::is_unscheduled)
    {
        return Task::none();
    }
    if let Some(wait) = moves_blocked(state) {
        state.result = Some(wait.into());
        return Task::none();
    }
    end_glide(state);
    send_move(state, uuid, DateEdit::Unschedule, false)
}

/// U unschedules the focused card as its panel's Unschedule does; a sent card has none, so the
/// status line says why. Without a focused card it does nothing.
pub(super) fn unschedule_key(state: &mut App) -> Task<Message> {
    let Some(uuid) = state.calendar_focus.clone() else {
        return Task::none();
    };
    let Some(row) = state.publication(&uuid) else {
        return Task::none();
    };
    if has_delivery_success(row) {
        let line = format!(
            "{} cannot be unscheduled: something was sent for it",
            name(row)
        );
        state.result = Some(line);
        return Task::none();
    }
    unschedule(state, uuid)
}

/// The edit a drop of the dragged card asks for on the board as it shows now.
fn dropped(state: &App, drag: &Drag, now: i64) -> Option<DateEdit> {
    let rows = state.publications.as_deref()?;
    let events = calendar::timeline(rows).ok()?;
    let held = held(state);
    let board = board(rows, &events, state.application.store().config(), held, now).ok()?;
    drop_target(&board, &drag.uuid, drag.over.as_ref()?, now, held)
}

/// The move's reply. A refusal says why. A success reloads the store and, unless a newer
/// reload was requested since the drop, that reload marks what moved.
fn moved(state: &mut App, result: Result<bool, String>) -> Task<Message> {
    state.busy = false;
    let Some(mut pending) = state.calendar_move.take() else {
        return Task::none();
    };
    let reset = match result {
        Ok(reset) => reset,
        Err(reason) => {
            let name = state
                .publication(&pending.uuid)
                .map_or(&*pending.uuid, name);
            let verb = if pending.unschedule {
                "unschedule"
            } else {
                "move"
            };
            let line = format!("Could not {verb} {name}: {reason}");
            state.result = Some(line);
            return Task::none();
        }
    };
    if let Some(input) = pending.date_input.take() {
        state.clear_saved_date_input(&pending.uuid, &input);
    }
    let current = pending.dropped == state.load_generation;
    let reload = state.reload_task();
    if current {
        pending.reset = reset;
        pending.reload = Some(state.load_generation);
        state.calendar_move = Some(pending);
    }
    reload
}

/// While a card is dragged: the pointer moving or leaving the window, and the release that
/// drops it.
fn drag_event(
    event: iced::Event,
    _status: iced::event::Status,
    _window: iced::window::Id,
) -> Option<Message> {
    match event {
        iced::Event::Mouse(mouse::Event::CursorMoved { position }) => {
            Some(Message::CalendarDragMoved(Some(position)))
        }
        iced::Event::Mouse(mouse::Event::CursorLeft) => Some(Message::CalendarDragMoved(None)),
        iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
            Some(Message::CalendarDrop)
        }
        _ => None,
    }
}

/// How near, in logical pixels, a dragged card comes to the list's top or bottom edge before
/// the list scrolls that way, and how far it scrolls every `AUTOSCROLL_EVERY`: 600 px/s.
const AUTOSCROLL_BAND: f32 = 40.0;
const AUTOSCROLL_STEP: f32 = 12.0;
const AUTOSCROLL_EVERY: std::time::Duration = std::time::Duration::from_millis(20);

/// The list's next offset while a dragged card is held at `y`: a step up in the band below the
/// list's `top`, a step down in the band above its `bottom`, within `0..=end`. None outside both
/// bands or the list, and at the end it would scroll towards.
pub(super) fn autoscroll(y: f32, top: f32, bottom: f32, offset: f32, end: f32) -> Option<f32> {
    if !(top..=bottom).contains(&y) {
        None
    } else if y < top + AUTOSCROLL_BAND {
        (offset > 0.0).then(|| (offset - AUTOSCROLL_STEP).max(0.0))
    } else if y > bottom - AUTOSCROLL_BAND {
        (offset < end).then(|| (offset + AUTOSCROLL_STEP).min(end))
    } else {
        None
    }
}

/// While a card is dragged: the pointer moving or leaving the window and the button's release,
/// and, while the pointer is in an edge band of the list, the ticks that scroll it.
pub(super) fn drag_subscription(state: &App) -> iced::Subscription<Message> {
    let Some(drag) = &state.calendar_drag else {
        return iced::Subscription::none();
    };
    let ticks = if drag.edge {
        iced::time::every(AUTOSCROLL_EVERY).map(|_| Message::CalendarAutoscroll)
    } else {
        iced::Subscription::none()
    };
    iced::Subscription::batch([iced::event::listen_with(drag_event), ticks])
}

/// The list's next offset with the pointer at `cursor`, given `list_metrics`.
fn next_offset(cursor: Point, (list, offset, end): (Rectangle, f32, f32)) -> Option<f32> {
    let (top, bottom) = (list.y, list.y + list.height);
    list.contains(cursor)
        .then(|| autoscroll(cursor.y, top, bottom, offset, end))
        .flatten()
}

/// Whether the pointer, moved to `cursor`, is in an edge band of the list as laid out now, when
/// that differs from `edge`.
fn edge_check(cursor: Point, edge: bool) -> Task<Message> {
    list_metrics().then(move |list| match next_offset(cursor, list).is_some() {
        now if now != edge => Task::done(Message::CalendarAtEdge(now)),
        _ => Task::none(),
    })
}

/// One step of the list towards the edge the dragged card is held at, measured as the list is
/// laid out now; without one, the ticks stop. The step is relative: ticks queued behind a slow
/// frame all measure the same offset, and absolute steps would then advance once per frame, not
/// per tick. Where it leaves the list is stored like a user scroll: programmatic scrolls report
/// no offset.
fn autoscroll_step(state: &App) -> Task<Message> {
    let Some(cursor) = state.calendar_drag.as_ref().and_then(|drag| drag.cursor) else {
        return Task::none();
    };
    list_metrics().then(move |list| {
        let Some(next) = next_offset(cursor, list) else {
            return Task::done(Message::CalendarAtEdge(false));
        };
        let step = scrollable::AbsoluteOffset {
            x: 0.0,
            y: next - list.1,
        };
        let stored = list_metrics().map(|(_, y, _)| {
            let offset = scrollable::AbsoluteOffset { x: 0.0, y };
            Message::Scrolled(super::Tab::Calendar, offset)
        });
        iced::widget::operation::scroll_by(super::Tab::Calendar.scroll_id(), step).chain(stored)
    })
}

/// The Calendar list's laid-out bounds, its offset and how far it can scroll. The bounds start
/// below the empty drop zone while it lies over the list's top, so the edge band stays usable.
fn list_metrics() -> Task<(Rectangle, f32, f32)> {
    #[derive(Default)]
    struct Find {
        list: Option<(Rectangle, f32, f32)>,
        strip: Option<Rectangle>,
    }
    impl Operation<(Rectangle, f32, f32)> for Find {
        fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation<(Rectangle, f32, f32)>)) {
            operate(self);
        }
        fn container(&mut self, id: Option<&Id>, bounds: Rectangle) {
            if id == Some(&Id::new(STRIP)) {
                self.strip = Some(bounds);
            }
        }
        fn scrollable(
            &mut self,
            id: Option<&Id>,
            bounds: Rectangle,
            content_bounds: Rectangle,
            translation: Vector,
            _state: &mut dyn operation::Scrollable,
        ) {
            if id == Some(&Id::new(super::Tab::Calendar.scroll_id())) {
                let end = (content_bounds.height - bounds.height).max(0.0);
                self.list = Some((bounds, translation.y, end));
            }
        }
        fn finish(&self) -> operation::Outcome<(Rectangle, f32, f32)> {
            self.list
                .map(|(list, offset, end)| (uncovered(list, self.strip), offset, end))
                .map_or(operation::Outcome::None, operation::Outcome::Some)
        }
    }
    iced::advanced::widget::operate(Find::default())
}

/// `list` below the part of its top that `strip` lies over: all of it when the strip is above it.
pub(super) fn uncovered(list: Rectangle, strip: Option<Rectangle>) -> Rectangle {
    let covered = strip.map_or(0.0, |strip| strip.y + strip.height - list.y);
    let covered = covered.clamp(0.0, list.height);
    Rectangle {
        y: list.y + covered,
        height: list.height - covered,
        ..list
    }
}

/// The dragged card's copy: its thumbnail, or its name until that loads, below and right of
/// the pointer.
pub(super) fn drag_copy(state: &App) -> Option<Element<'_, Message>> {
    let drag = state.calendar_drag.as_ref()?;
    let at = drag.cursor?;
    let thumbnail = match state.calendar_previews.get(&drag.uuid) {
        Some(Some(Ok(path))) => Some(path.as_path()),
        _ => None,
    };
    let name = state.publication(&drag.uuid).map_or("", name);
    let copy = card_copy(thumbnail, name, Length::Shrink).width(STRIP_CARD_WIDTH);
    Some(pin(copy).position(at + Vector::new(12.0, 12.0)).into())
}

/// A card's copy above the page: its `thumbnail`, as wide as the copy and `height` tall, or its
/// `name` without one, in the drag copy's frame.
fn card_copy<'a>(
    thumbnail: Option<&Path>,
    name: &'a str,
    height: Length,
) -> container::Container<'a, Message> {
    let face: Element<'a, Message> = match thumbnail {
        Some(path) => image(image::Handle::from_path(path))
            .width(Length::Fill)
            .height(height)
            .into(),
        None => text(name).size(11).into(),
    };
    container(face)
        .padding(CARD_PADDING)
        .style(style::drag_copy)
}

/// How long the cards a move placed differently glide from where they were drawn at the drop
/// to their new place.
const GLIDE: std::time::Duration = std::time::Duration::from_millis(300);

/// Where the Calendar list and every card are drawn, in window coordinates: each card's
/// rectangle and whether it is on the board, in the list, rather than in the strip.
#[derive(Clone, Debug, Default)]
pub struct Drawn {
    list: Option<Rectangle>,
    cards: HashMap<String, (Rectangle, bool)>,
}

/// The cards a move placed differently, gliding to their new place after its reload.
pub(super) struct Glide {
    animation: Animation<bool>,
    /// The instant drawn: the glide's start, then each frame's.
    pub at: Instant,
    /// Where the cards were drawn at the drop, and are laid out at the last frame.
    from: Drawn,
    to: Drawn,
    /// Each card's thumbnail loaded at the drop.
    thumbnails: HashMap<String, PathBuf>,
    /// The move's markers, shown when the glide ends.
    pub markers: HashMap<String, String>,
}

impl Glide {
    /// Where `uuid`'s copy is drawn now, if it glides and is drawn at all.
    fn drawn(&self, uuid: &str) -> Option<Rectangle> {
        self.markers.get(uuid)?;
        let (from, to) = (self.from.cards.get(uuid)?, self.to.cards.get(uuid)?);
        glide_rect(*from, *to, self.to.list?, &self.animation, self.at)
    }
}

/// A glide's animation from `start`.
pub(super) fn glide_animation(start: Instant) -> Animation<bool> {
    Animation::new(false)
        .duration(GLIDE)
        .easing(Easing::EaseInOut)
        .go(true, start)
}

/// Where a gliding card is drawn `at` an instant of `animation`: eased from `from` to `to`, each
/// a rectangle and whether it is on the board. A board end is clamped vertically into the list's
/// visible bounds `list`, flush inside its nearer edge; a strip end is not. None when both ends
/// are on the board out of the list's view.
pub(super) fn glide_rect(
    from: (Rectangle, bool),
    to: (Rectangle, bool),
    list: Rectangle,
    animation: &Animation<bool>,
    at: Instant,
) -> Option<Rectangle> {
    let hidden = |(rect, board): (Rectangle, bool)| board && !rect.intersects(&list);
    if hidden(from) && hidden(to) {
        return None;
    }
    let clamp = |(rect, board): (Rectangle, bool)| Rectangle {
        y: if board {
            (rect.y.min(list.y + list.height - rect.height)).max(list.y)
        } else {
            rect.y
        },
        ..rect
    };
    let (from, to) = (clamp(from), clamp(to));
    let t = animation.interpolate(0.0, 1.0, at);
    let ease = |from: f32, to: f32| from * (1.0 - t) + to * t;
    Some(Rectangle {
        x: ease(from.x, to.x),
        y: ease(from.y, to.y),
        width: ease(from.width, to.width),
        height: ease(from.height, to.height),
    })
}

/// While cards glide, a frame at `at`: past the glide's end, it ends; otherwise it measures
/// where the gliding cards are laid out now, as thumbnails load and weeks change height.
fn glide_frame(state: &mut App, at: Instant) -> Task<Message> {
    let Some(glide) = &mut state.calendar_glide else {
        return Task::none();
    };
    glide.at = at;
    if glide.animation.is_animating(at) {
        return drawn().map(|drawn| Message::CalendarDrawn(drawn, false));
    }
    end_glide(state);
    Task::none()
}

/// Where cards are drawn: at a drop, where the move's glide starts; on a frame, where it ends.
fn measured(state: &mut App, drawn: Drawn, at_drop: bool) {
    if at_drop {
        if let Some(pending) = &mut state.calendar_move {
            pending.from = drawn;
        }
    } else if let Some(glide) = &mut state.calendar_glide {
        glide.to = drawn;
    }
}

/// Ends the glide, if any: every card draws at its place, the glide's markers with it.
pub(super) fn end_glide(state: &mut App) {
    if let Some(glide) = state.calendar_glide.take() {
        state.calendar_moved = glide.markers;
    }
}

/// While cards glide, a frame on every redraw.
pub(super) fn glide_subscription(state: &App) -> iced::Subscription<Message> {
    match state.calendar_glide {
        Some(_) => iced::window::frames().map(Message::CalendarFrame),
        None => iced::Subscription::none(),
    }
}

/// Each gliding card's copy where it is drawn now: its thumbnail as loaded at the drop, or its
/// name, filling its rectangle. Like the drag copy, it takes no input.
pub(super) fn glide_copies(state: &App) -> Option<Element<'_, Message>> {
    let glide = state.calendar_glide.as_ref()?;
    let copies = glide.markers.keys().filter_map(|uuid| {
        let rect = glide.drawn(uuid)?;
        let thumbnail = glide.thumbnails.get(uuid).map(PathBuf::as_path);
        let name = state.publication(uuid).map_or("", name);
        let copy = card_copy(thumbnail, name, Length::Fill)
            .width(rect.width)
            .height(rect.height);
        Some(pin(copy).position(rect.position()).into())
    });
    Some(stack(copies).into())
}

/// The card a `Grab` lays out, as `drawn` finds it.
struct Placed(String);

/// Where the Calendar list and every card are drawn now: operations see a scrolled list's
/// content unscrolled, so each card is moved by the scrollables around it.
fn drawn() -> Task<Drawn> {
    #[derive(Default)]
    struct Find {
        drawn: Drawn,
        /// The scrollables entered: their total translation, and whether one is the list.
        scrolled: Vec<(Vector, bool)>,
        /// The scrollable whose content the next traversal enters.
        entering: Option<(Vector, bool)>,
    }
    impl Find {
        fn scroll(&self) -> (Vector, bool) {
            self.scrolled
                .last()
                .copied()
                .unwrap_or((Vector::ZERO, false))
        }
    }
    impl Operation<Drawn> for Find {
        fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation<Drawn>)) {
            let (outer, board) = self.scroll();
            let entered = (self.entering.take())
                .map(|(translation, list)| (outer + translation, board || list));
            self.scrolled.extend(entered);
            operate(self);
            if entered.is_some() {
                self.scrolled.pop();
            }
        }
        fn scrollable(
            &mut self,
            id: Option<&Id>,
            bounds: Rectangle,
            _content_bounds: Rectangle,
            translation: Vector,
            _state: &mut dyn operation::Scrollable,
        ) {
            let list = id == Some(&Id::new(super::Tab::Calendar.scroll_id()));
            if list {
                self.drawn.list = Some(bounds - self.scroll().0);
            }
            self.entering = Some((translation, list));
        }
        fn custom(&mut self, _id: Option<&Id>, bounds: Rectangle, state: &mut dyn std::any::Any) {
            if let Some(Placed(uuid)) = state.downcast_ref() {
                let (scroll, board) = self.scroll();
                self.drawn
                    .cards
                    .insert(uuid.clone(), (bounds - scroll, board));
            }
        }
        fn finish(&self) -> operation::Outcome<Drawn> {
            operation::Outcome::Some(self.drawn.clone())
        }
    }
    iced::advanced::widget::operate(Find::default())
}

/// Whether a day's cards fit two to a row: each thumbnail at least 88 px wide, or 64 px
/// beside the panel. Otherwise they stack.
fn paired(window_width: f32, panel_open: bool) -> bool {
    let (panel, minimum) = if panel_open {
        (PANEL_WIDTH + PANEL_GAP, 64.0)
    } else {
        (0.0, 88.0)
    };
    let day = (window_width - 2.0 * PAGE_PADDING - panel - SCROLLBAR_WIDTH) / 7.0;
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
    dragging: Option<&Dragging>,
) -> Element<'a, Message> {
    let current = today.and_then(|today| today.with_day(1)) == Some(month);
    let title = if current {
        format!("{} — current month", month.format("%B %Y"))
    } else {
        month.format("%B %Y").to_string()
    };
    let length = days_in_month(month);
    let first_weekday = month.weekday().num_days_from_monday() as usize;
    let pairs = paired(
        state.window_width,
        state.calendar_selected.is_some() && panel_beside(state),
    );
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
        let cell = day_view(state, day, items, pairs, now, zone, dragging);
        let spot = Spot::Day(date);
        let look = look(dragging, &spot);
        // Like the web's 78px table cell: a minimum that grows to show every card.
        cells.push((
            spotted(
                background().style(style::day(Some(date) == today, fill(look))),
                spot,
                look,
            ),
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
    dragging: Option<&Dragging>,
) -> Column<'a, Message> {
    let mut cell =
        column![text(day.to_string()).size(11).color(iced::color!(0x777777))].spacing(CARD_GAP);
    let card = |uuid: &str, publication: &'a Value, time: Option<String>, finished: bool| {
        let spot = Spot::Card(uuid.to_owned());
        let look = look(dragging, &spot);
        spotted(
            card_view(state, uuid, publication, time, finished, look),
            spot,
            look,
        )
    };
    // Consecutive cards outside slots pair up like a slot's places.
    let mut loose = Vec::new();
    for item in items {
        match item {
            Item::Card((event, publication)) => {
                let time =
                    local_time(event.timestamp, zone).unwrap_or_else(|| "time unavailable".into());
                let finished = event.timestamp < now && deliveries_complete(publication);
                loose.push(card(&event.uuid, publication, Some(time), finished));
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
                let cards = (cards.iter())
                    .map(|(event, publication)| card(&event.uuid, publication, None, false));
                let free = (0..*free).map(|index| {
                    let spot = Spot::Free {
                        at: *at,
                        profile: profile.clone(),
                        index,
                    };
                    let look = look(dragging, &spot);
                    spotted(free_place(look), spot, look)
                });
                cell = places(cell, cards.chain(free), pairs);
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

/// A slot's free place: it is never pressed, focused or in `card_order`, only dropped on.
fn free_place<'a>(look: Option<Look>) -> Element<'a, Message> {
    stack![
        container(text("free").size(11).color(style::MUTED))
            .center(Length::Fill)
            .height(THUMB_HEIGHT)
            .style(style::free_place(fill(look)))
    ]
    .push(Element::new(DashedFrame))
    .into()
}

/// A day's or free place's background while a card is dragged.
fn fill(look: Option<Look>) -> Option<Color> {
    match look? {
        Look::Over => Some(style::DROP_OVER),
        Look::Target => Some(style::DROP_FILL),
        Look::Refused => Some(style::REFUSED_FILL),
        Look::Plain => None,
    }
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
    local_label(timestamp, zone, "%H:%M")
}

/// `timestamp` in the schedule zone, as chrono's `format` writes it.
fn local_label(timestamp: i64, zone: chrono_tz::Tz, format: &str) -> Option<String> {
    DateTime::<Utc>::from_timestamp(timestamp, 0)
        .map(|instant| instant.with_timezone(&zone).format(format).to_string())
}

/// A publication's card, with its `time` line when given; a `finished` one is dimmed. It selects
/// on a click and is dragged when pressed and moved; `look` is how a drag sees it.
pub(super) fn card_view<'a>(
    state: &'a App,
    uuid: &str,
    publication: &'a Value,
    time: Option<String>,
    finished: bool,
    look: Option<Look>,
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
    let selected = state.calendar_selected.as_deref() == Some(uuid);
    let moved = state.calendar_moved.get(uuid);
    let (outline, fill) = frame(look, focused, selected, moved.is_some());
    // An unsent card's lock badge is its lock toggle.
    let badges = (badges(state, publication).into_iter())
        .filter(|badge| sent || badge.text != "lock")
        .map(badge_view)
        .chain((!sent).then(|| lock_toggle(uuid, locked(publication))));
    let card = button(
        column![]
            .push(time.map(|time| text(time).size(11)))
            .push(thumbnail)
            .push(row(badges).spacing(2).wrap().vertical_spacing(2))
            // "Unscheduled" is wider than a narrow card: break it rather than clip it.
            .push(moved.map(|from| {
                text(from)
                    .size(11)
                    .color(style::MOVED)
                    .wrapping(text::Wrapping::WordOrGlyph)
            }))
            .spacing(2),
    )
    .padding(CARD_PADDING)
    .width(Length::Fill)
    .style(style::event(!finished, !sent, outline, fill))
    .on_press(Message::SelectCalendarCard(Some(uuid.to_owned())));
    let card = if sent || outline.is_some() {
        card.into()
    } else {
        stack![card].push(Element::new(DashedFrame)).into()
    };
    Element::new(Grab {
        card,
        uuid: uuid.to_owned(),
        dragging: state.calendar_drag.is_some(),
        gliding: (state.calendar_glide.as_ref()).is_some_and(|glide| glide.drawn(uuid).is_some()),
    })
}

/// The id of the container around a card's lock toggle, which `Grab` asks for.
const LOCK_TOGGLE: &str = "calendar-lock-toggle";

fn locked(publication: &Value) -> bool {
    publication.get("scheduleIsManual").and_then(Value::as_bool) == Some(true)
}

/// An unsent card's lock toggle: the lock badge while locked, `unlocked` otherwise. A click on
/// it flips the lock as the panel's Lock does, without selecting or dragging the card.
fn lock_toggle<'a>(uuid: &str, locked: bool) -> Element<'a, Message> {
    let face = if locked {
        badge_view(Badge {
            text: "lock".into(),
            tone: Tone::Muted,
        })
    } else {
        container(text("unlocked").size(10).color(style::UNLOCKED))
            .padding([0, 2])
            .style(style::badge(style::UNLOCKED))
            .into()
    };
    button(container(face).id(LOCK_TOGGLE))
        .padding(0)
        .style(|_, _| button::Style::default())
        .on_press(Message::SetLock {
            uuid: uuid.to_owned(),
            locked: !locked,
        })
        .into()
}

/// L flips the focused card's lock as its toggle does; a sent card has none, so the status
/// line says why. Without a focused card it does nothing.
pub(super) fn lock_key(state: &mut App) -> Task<Message> {
    let Some(uuid) = state.calendar_focus.clone() else {
        return Task::none();
    };
    let Some(row) = state.publication(&uuid) else {
        return Task::none();
    };
    if has_delivery_success(row) {
        let line = format!(
            "{} cannot be unlocked: something was sent for it",
            name(row)
        );
        state.result = Some(line);
        return Task::none();
    }
    let locked = !locked(row);
    state.update(Message::SetLock { uuid, locked })
}

/// A card's outline and fill: drag, then keyboard focus, panel selection or a move marker.
fn frame(
    look: Option<Look>,
    focused: bool,
    selected: bool,
    moved: bool,
) -> (Option<Color>, Option<Color>) {
    match look {
        Some(Look::Over) => (Some(style::DROP), Some(style::DROP_OVER)),
        Some(Look::Target) => (Some(style::DROP), None),
        Some(Look::Refused) => (Some(style::REFUSED), None),
        _ if focused => (Some(style::ACCENT), None),
        _ if selected => (Some(style::SELECTED), None),
        _ => (moved.then_some(style::MOVED), None),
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

/// Description (its generation state while it has one), then each badged platform (DA,
/// SubscribeStar, others in record order), then the lock.
pub fn badges(state: &App, publication: &Value) -> Vec<Badge> {
    let badge = |text: String, tone| Badge { text, tone };
    let (text, tone) = description_badge(state, publication);
    let mut badges = vec![badge(text.into(), tone)];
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

/// The description badge: queued, generating, done or failed while a generation run covered
/// it since the last Refresh, else complete or missing.
fn description_badge(state: &App, publication: &Value) -> (&'static str, Tone) {
    match uuid_of(publication).and_then(|uuid| state.generation_state(uuid)) {
        Some(GenerationState::Queued) => ("AI.", Tone::Muted),
        Some(GenerationState::Generating) => ("AI~", Tone::Accent),
        Some(GenerationState::Generated) => ("AI+", Tone::Good),
        Some(GenerationState::Failed(_)) => ("AIx", Tone::Bad),
        None if metadata_complete(publication) => ("D+", Tone::Good),
        None => ("D-", Tone::Bad),
    }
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

/// A sent publication's title and description: locked, they are plain text.
fn locked_text(publication: &Value) -> Element<'_, Message> {
    let text_of = |key| {
        publication
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
    };
    column![
        text(text_of("title")).font(style::BOLD),
        text(text_of("description")).size(13),
    ]
    .spacing(8)
    .into()
}

/// The selected publication. An unsent one's title and description are fields above its date
/// line, its date controls follow that line, and its Delete… ends the panel.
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
        super::describe::panel_fields(state, publication)
            .unwrap_or_else(|| locked_text(publication)),
        text(super::schedule::date_label(state, publication)),
    ]
    .spacing(8);
    let controls = super::schedule::panel_controls(state, publication);
    let unsent = controls.is_some();
    panel = panel.push(controls);
    panel = panel.push(publish::panel(state, publication));
    if let Some(prompt) = prompt_view(state, publication) {
        panel = panel.push(prompt);
    }
    if unsent {
        panel = panel.push(super::schedule::delete_button(uuid.to_owned()));
    }
    Some(
        container(
            scrollable(panel.padding(10))
                .id(PANEL_SCROLL)
                .height(Length::Fill),
        )
        .width(if panel_beside(state) {
            Length::Fixed(PANEL_WIDTH)
        } else {
            Length::Fill
        })
        .height(if panel_beside(state) {
            Length::Fill
        } else {
            Length::FillPortion(5)
        })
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

/// How far, in logical pixels, a pressed card moves before it is dragged rather than clicked.
const DRAG_THRESHOLD: f32 = 4.0;

/// A card's button, which selects it on a click. Moved past `DRAG_THRESHOLD` while pressed, the
/// card asks to be dragged instead, and its button lets go without selecting.
struct Grab<'a> {
    card: Element<'a, Message>,
    uuid: String,
    /// A drag is under way: the spot under the pointer shows its cursor, not the card.
    dragging: bool,
    /// Its copy glides here: the card is laid out and takes input, but is not drawn.
    gliding: bool,
}

/// Where the card was pressed, and whether it has moved past the threshold since.
#[derive(Default)]
struct Press {
    origin: Option<Point>,
    moved: bool,
}

impl Widget<Message, Theme, Renderer> for Grab<'_> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<Press>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(Press::default())
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.card)]
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_ref(&self.card));
    }

    fn size(&self) -> Size<Length> {
        self.card.as_widget().size()
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        (self.card.as_widget_mut()).layout(&mut tree.children[0], renderer, limits)
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &Renderer,
        operation: &mut dyn Operation,
    ) {
        operation.custom(None, layout.bounds(), &mut Placed(self.uuid.clone()));
        (self.card.as_widget_mut()).operate(&mut tree.children[0], layout, renderer, operation);
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &iced::Event,
        layout: Layout<'_>,
        mut cursor: mouse::Cursor,
        renderer: &Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        let press = tree.state.downcast_mut::<Press>();
        match event {
            // The lock toggle takes its own presses.
            iced::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left))
                if cursor.is_over(layout.bounds())
                    && !over_toggle(
                        &mut self.card,
                        &mut tree.children[0],
                        layout,
                        renderer,
                        cursor,
                    ) =>
            {
                *press = Press {
                    origin: cursor.position(),
                    moved: false,
                };
            }
            // The cursor, not the event, carries a scrolled list's content coordinates.
            iced::Event::Mouse(mouse::Event::CursorMoved { .. }) => {
                let at = cursor.land().position();
                if let (Some(origin), Some(at), false) = (press.origin, at, press.moved)
                    && origin.distance(at) > DRAG_THRESHOLD
                {
                    press.moved = true;
                    shell.publish(Message::CalendarGrab(self.uuid.clone()));
                }
            }
            iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                // The release ends every press; after a drag the button sees no click.
                let dragged = std::mem::take(press).moved;
                cursor = if dragged {
                    mouse::Cursor::Unavailable
                } else {
                    cursor
                };
            }
            _ => {}
        }
        self.card.as_widget_mut().update(
            &mut tree.children[0],
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            shell,
            viewport,
        );
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &Renderer,
    ) -> mouse::Interaction {
        if self.dragging {
            return mouse::Interaction::None;
        }
        (self.card.as_widget()).mouse_interaction(
            &tree.children[0],
            layout,
            cursor,
            viewport,
            renderer,
        )
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        if self.gliding {
            return;
        }
        (self.card.as_widget()).draw(
            &tree.children[0],
            renderer,
            theme,
            style,
            layout,
            cursor,
            viewport,
        );
    }
}

/// Whether `cursor` is over `card`'s lock toggle.
fn over_toggle(
    card: &mut Element<'_, Message>,
    tree: &mut Tree,
    layout: Layout<'_>,
    renderer: &Renderer,
    cursor: mouse::Cursor,
) -> bool {
    struct Find(Option<Rectangle>);
    impl Operation for Find {
        fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) {
            operate(self);
        }
        fn container(&mut self, id: Option<&Id>, bounds: Rectangle) {
            if id == Some(&Id::new(LOCK_TOGGLE)) {
                self.0 = Some(bounds);
            }
        }
    }
    let mut find = Find(None);
    card.as_widget_mut()
        .operate(tree, layout, renderer, &mut find);
    find.0.is_some_and(|bounds| cursor.is_over(bounds))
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
    // During reload the old sources are only for display, not for new requests.
    if !state.calendar_prepared || state.rows_generation != state.load_generation {
        return Task::none();
    }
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
    actual_http_url(value)?;
    let stored = rows
        .iter()
        .flat_map(|row| row.get("apparitions").and_then(Value::as_array))
        .flatten()
        .any(|apparition| apparition.get("url").and_then(Value::as_str) == Some(value));
    if !stored {
        return Err("URL is not stored on an apparition".into());
    }
    opener(value)
}

pub(super) fn system_open_url(value: &str) -> Result<(), String> {
    actual_http_url(value)?;
    #[cfg(target_os = "windows")]
    let result = std::process::Command::new("rundll32.exe")
        .arg("url.dll,FileProtocolHandler")
        .arg(value)
        .spawn();
    #[cfg(target_os = "macos")]
    let result = std::process::Command::new("open").arg(value).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let result = std::process::Command::new("xdg-open").arg(value).spawn();
    result
        .map(|_| ())
        .map_err(|error| format!("could not open actual URL: {error}"))
}

#[cfg(test)]
mod tests {
    use super::{Item, Look, board, frame, local_date, style};
    use crate::{calendar::timeline, config::Config};
    use chrono::{NaiveDate, TimeZone, Utc};
    use chrono_tz::Europe::Paris;
    use serde_json::json;

    #[test]
    fn selected_card_frame_precedence() {
        for (look, outline, fill) in [
            (Look::Over, style::DROP, Some(style::DROP_OVER)),
            (Look::Target, style::DROP, None),
            (Look::Refused, style::REFUSED, None),
        ] {
            assert_eq!(
                frame(Some(look), true, true, true),
                (Some(outline), fill),
                "{look:?}"
            );
        }
        assert_eq!(frame(None, true, true, true), (Some(style::ACCENT), None));
        assert_eq!(
            frame(None, false, true, true),
            (Some(style::SELECTED), None)
        );
        assert_eq!(
            frame(Some(Look::Plain), false, true, false),
            (Some(style::SELECTED), None)
        );
        assert_eq!(frame(None, false, false, true), (Some(style::MOVED), None));
        assert_eq!(frame(None, false, false, false), (None, None));
    }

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
            "apparitions":[{"platformName":"deviantart","state":"published_or_scheduled"}]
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

    /// Every publication shows exactly once, on a day or in the strip, whatever its platform
    /// entries, date or profile.
    #[test]
    fn every_row_lands_once_on_the_board_or_in_the_strip() {
        let mut config = Config::default();
        config.schedule.insert("timezone".into(), "UTC".into());
        let now = utc(2026, 1, 5, 12, 0);
        let unsent = json!([{"platformName": "deviantart", "state": "unpublished"}]);
        let mut rows = [
            row(1, Some(utc(2026, 1, 6, 20, 0)), false),
            row(2, None, false),
            row(3, Some(utc(2026, 1, 8, 9, 0)), false),
            row(4, None, false),
            row(5, Some(utc(2026, 1, 6, 20, 0)), false),
        ];
        rows[2]["apparitions"] = unsent.clone();
        rows[3]["apparitions"] = unsent;
        rows[4]["scheduleProfile"] = "unconfigured".into();
        let events = timeline(&rows).unwrap();
        let board = board(&rows, &events, &config, &Default::default(), now).unwrap();
        let on_days = board.days.values().flatten().flat_map(Item::cards);
        let mut shown = (on_days.map(|(_, row)| row["uuid"].as_str().unwrap()))
            .chain(board.strip.iter().map(|row| row["uuid"].as_str().unwrap()))
            .collect::<Vec<_>>();
        shown.sort();
        assert_eq!(shown, ["row-1", "row-2", "row-3", "row-4", "row-5"]);
    }

    /// A drop on a slot card or free place gives that place as the board counts it, in the
    /// slot's own profile; a day from today on without an upcoming slot gives the day; the strip
    /// unschedules a board card. A past day, a card that cannot be displaced, a strip card, a
    /// slot day's empty part and wherever the dragged card already is give nothing.
    #[test]
    fn a_drop_resolves_to_the_place_or_day_the_board_shows() {
        use super::{Spot, drop_target, refused};
        use crate::{
            scheduling::MoveTarget::{Day, Place},
            workflow::DateEdit::{Move, Unschedule},
        };
        let config = Config {
            schedule: toml::from_str(
                "timezone = 'UTC'\n\
                 [[profiles]]\nname = 'tue'\nday = 'tuesday'\nhour = 20\n\
                 [[profiles]]\nname = 'thu'\nday = 'thursday'\nhour = 18\nper_slot = 1",
            )
            .unwrap(),
            ..Config::default()
        };
        let now = utc(2026, 1, 5, 12, 0); // a Monday
        let tuesday = |day| utc(2026, 1, day, 20, 0);
        let queued = |n, at: Option<i64>, locked| {
            let mut row = row(n, at, locked);
            row["scheduleProfile"] = "tue".into();
            row
        };
        let mut sent = queued(6, Some(utc(2026, 1, 7, 10, 0)), true);
        sent["apparitions"] =
            json!([{"platformName": "deviantart", "state": "published_or_scheduled"}]);
        let rows = [
            queued(1, Some(tuesday(6)), false),
            queued(2, Some(tuesday(6)), false),
            queued(3, Some(tuesday(13)), true),
            queued(4, Some(tuesday(13)), false), // held
            queued(5, Some(tuesday(20)), false), // dragged
            sent,
            queued(7, Some(utc(2026, 1, 1, 9, 0)), true), // past
            queued(8, Some(utc(2026, 1, 9, 12, 0)), false), // loose
            queued(9, None, false),                       // strip
        ];
        let events = timeline(&rows).unwrap();
        let held = std::collections::HashSet::from(["row-4".to_owned()]);
        let board = board(&rows, &events, &config, &held, now).unwrap();
        let date = |d| NaiveDate::from_ymd_opt(2026, 1, d).unwrap();
        let card = |n| Spot::Card(format!("row-{n}"));
        let free = |at, profile: &str, index| Spot::Free {
            at,
            profile: profile.into(),
            index,
        };
        let place = |profile: &str, slot, place| {
            Some(Move(Place {
                profile: profile.into(),
                slot,
                place,
            }))
        };
        let target = |spot: &Spot| drop_target(&board, "row-5", spot, now, &held);
        assert_eq!(target(&card(1)), place("tue", tuesday(6), 0));
        assert_eq!(target(&card(2)), place("tue", tuesday(6), 1));
        assert_eq!(
            target(&free(tuesday(27), "tue", 1)),
            place("tue", tuesday(27), 1)
        );
        let thursday = utc(2026, 1, 8, 18, 0);
        assert_eq!(target(&free(thursday, "thu", 0)), place("thu", thursday, 0));
        for day in [5, 7, 9] {
            assert_eq!(
                target(&Spot::Day(date(day))),
                Some(Move(Day(date(day)))),
                "Jan {day}"
            );
        }
        assert_eq!(
            target(&card(8)),
            Some(Move(Day(date(9)))),
            "a loose card stands for its day"
        );
        assert_eq!(target(&Spot::Strip), Some(Unschedule), "a board card");
        let strip_card = drop_target(&board, "row-9", &Spot::Strip, now, &held);
        assert_eq!(strip_card, None, "a strip card is already in the strip");
        let nothing = [
            card(3),
            card(4),
            card(6),
            card(7),
            card(9),
            Spot::Day(date(1)),
            Spot::Day(date(6)),
            card(5),
            free(tuesday(20), "tue", 0),
        ];
        for spot in &nothing {
            assert_eq!(target(spot), None, "{spot:?}");
        }
        let on_its_day = drop_target(&board, "row-8", &Spot::Day(date(9)), now, &held);
        assert_eq!(on_its_day, None, "the dragged card is already on that day");
        let refusals = nothing.map(|spot| refused(&board, "row-5", &spot, now, &held));
        assert_eq!(
            refusals,
            [true, true, true, true, false, true, false, false, false]
        );
        assert!(!refused(&board, "row-9", &Spot::Strip, now, &held));
    }

    /// An unsent publication without a planned date has no event and shows in the strip,
    /// whatever its platforms; one with something sent stays on its submission day.
    #[test]
    fn an_unsent_row_without_a_planned_date_is_unscheduled_whatever_its_platforms() {
        let mut config = Config::default();
        config.schedule.insert("timezone".into(), "UTC".into());
        let now = utc(2026, 1, 5, 12, 0);
        let submitted = utc(2026, 1, 2, 9, 0);
        let mut unsent = row(1, None, false);
        unsent["submissionTimestamp"] = submitted.into();
        unsent["apparitions"] = json!([{"platformName": "deviantart", "state": "unpublished"}]);
        let mut sent = unsent.clone();
        sent["uuid"] = "row-2".into();
        sent["apparitions"][0]["state"] = "published_or_scheduled".into();
        let rows = [unsent, sent];
        let events = timeline(&rows).unwrap();
        assert_eq!(
            events
                .iter()
                .map(|e| (e.uuid.as_str(), e.timestamp))
                .collect::<Vec<_>>(),
            [("row-2", submitted)]
        );
        let board = board(&rows, &events, &config, &Default::default(), now).unwrap();
        let strip = board
            .strip
            .iter()
            .map(|row| &row["uuid"])
            .collect::<Vec<_>>();
        assert_eq!(strip, ["row-1"]);
    }

    #[test]
    fn a_move_summary_counts_the_others_and_names_the_new_profile() {
        use super::summary;
        assert_eq!(
            summary("Sea", "moved to Tue 8 Dec", 0, None),
            "Sea moved to Tue 8 Dec"
        );
        assert_eq!(
            summary("Sea", "moved to Tue 8 Dec", 1, None),
            "Sea moved to Tue 8 Dec; 1 other rescheduled"
        );
        assert_eq!(
            summary("Sea", "moved to Tue 8 Dec", 4, Some("thu")),
            "Sea moved to Tue 8 Dec; 4 others rescheduled. Tiers and price now follow thu"
        );
    }

    #[test]
    fn an_unschedule_summary_counts_the_others_it_moved_up() {
        use super::summary;
        let line = |others| summary("Forest Witch", "unscheduled", others, None);
        assert_eq!(line(0), "Forest Witch unscheduled");
        assert_eq!(line(1), "Forest Witch unscheduled; 1 other rescheduled");
        assert_eq!(line(2), "Forest Witch unscheduled; 2 others rescheduled");
    }

    /// A card held in the 40 px band below the list's top scrolls it 12 px up, in the band above
    /// its bottom 12 px down, never past either end. Between the bands, outside the list, or at
    /// the end it would scroll towards, it stays.
    #[test]
    fn a_dragged_card_at_the_list_edge_scrolls_it_a_step_toward_that_edge() {
        use super::autoscroll;
        let (top, bottom, end) = (100.0, 700.0, 2000.0);
        let at = |y, offset| autoscroll(y, top, bottom, offset, end);
        for y in [100.0, 139.0] {
            assert_eq!(at(y, 500.0), Some(488.0), "{y}");
        }
        for y in [661.0, 700.0] {
            assert_eq!(at(y, 500.0), Some(512.0), "{y}");
        }
        for y in [99.0, 140.0, 400.0, 660.0, 701.0] {
            assert_eq!(at(y, 500.0), None, "{y}");
        }
        assert_eq!(at(120.0, 5.0), Some(0.0));
        assert_eq!(at(120.0, 0.0), None, "at the first week");
        assert_eq!(at(680.0, 1995.0), Some(2000.0));
        assert_eq!(at(680.0, 2000.0), None, "at the last week");
    }

    /// The list's edge band starts below the drop zone lying over its top, and at the list's own
    /// top when the strip is above it or there is none.
    #[test]
    fn the_list_starts_below_the_drop_zone_over_its_top() {
        use super::uncovered;
        use iced::Rectangle;
        let rect = |y, height| Rectangle {
            x: 20.0,
            y,
            width: 800.0,
            height,
        };
        let list = rect(100.0, 600.0);
        assert_eq!(uncovered(list, None), list);
        assert_eq!(
            uncovered(list, Some(rect(40.0, 52.0))),
            list,
            "the strip above"
        );
        assert_eq!(uncovered(list, Some(rect(100.0, 48.0))), rect(148.0, 552.0));
    }

    /// A gliding card is drawn at its start, halfway at 150 ms (EaseInOut is symmetric) and at
    /// its end at 300 ms, when the glide stops animating. A board end out of the list's view is
    /// drawn flush inside the nearer edge, a strip end where it is; with both ends out of view,
    /// the card is not drawn.
    #[test]
    fn a_gliding_card_is_drawn_from_its_old_place_to_its_new_one_in_300_ms() {
        use super::{glide_animation, glide_rect};
        use iced::{Rectangle, time::Instant};
        use std::time::Duration;
        let rect = |x, y, height| Rectangle {
            x,
            y,
            width: 100.0,
            height,
        };
        // The list's visible bounds: y from 100 to 700.
        let list = Rectangle {
            x: 20.0,
            y: 100.0,
            width: 800.0,
            height: 600.0,
        };
        let start = Instant::now();
        let animation = glide_animation(start);
        let ms = |ms| start + Duration::from_millis(ms);
        let at = |from, to, ms_| glide_rect(from, to, list, &animation, ms(ms_));
        let near = |found: Option<Rectangle>, expected: Rectangle| {
            let found = found.unwrap();
            let gaps = [
                found.x - expected.x,
                found.y - expected.y,
                found.width - expected.width,
                found.height - expected.height,
            ];
            assert!(
                gaps.iter().all(|gap| gap.abs() < 0.01),
                "{found:?} {expected:?}"
            );
        };
        let board = |x, y| (rect(x, y, 150.0), true);
        let cases = [
            // Within view.
            (board(100.0, 200.0), board(300.0, 400.0)),
            // Leaving below: it ends flush at the bottom edge, 700 - 150.
            (board(100.0, 500.0), board(100.0, 900.0)),
            // Entering from above: it starts flush at the top edge.
            (board(300.0, -200.0), board(300.0, 400.0)),
            // From the strip above the list: its start is not clamped.
            ((rect(40.0, 20.0, 130.0), false), board(500.0, 300.0)),
        ];
        let drawn = [
            [
                (100.0, 200.0, 150.0),
                (200.0, 300.0, 150.0),
                (300.0, 400.0, 150.0),
            ],
            [
                (100.0, 500.0, 150.0),
                (100.0, 525.0, 150.0),
                (100.0, 550.0, 150.0),
            ],
            [
                (300.0, 100.0, 150.0),
                (300.0, 250.0, 150.0),
                (300.0, 400.0, 150.0),
            ],
            [
                (40.0, 20.0, 130.0),
                (270.0, 160.0, 140.0),
                (500.0, 300.0, 150.0),
            ],
        ];
        for ((from, to), expected) in cases.into_iter().zip(drawn) {
            for (ms_, (x, y, height)) in [0, 150, 300].into_iter().zip(expected) {
                near(at(from, to, ms_), rect(x, y, height));
            }
        }
        let (above, below) = (board(100.0, -300.0), board(100.0, 900.0));
        assert_eq!(at(above, below, 150), None, "both ends out of view");
        assert!(animation.is_animating(ms(150)));
        assert!(!animation.is_animating(ms(300)) && !animation.is_animating(ms(301)));
    }
}
