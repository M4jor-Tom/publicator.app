pub mod calendar;
pub mod describe;
pub mod drafts;
mod focus;
pub mod pick;
mod preview;
pub mod prompt;
pub mod publish;
pub mod schedule;
pub mod style;

use crate::{
    application::{Application as CoreApplication, BatchEvent},
    images::{BasenameIndex, Candidate},
    metadata::{GenerationRequest, LocalStatus, ModelOption, Source, VISION_MODELS},
    prompts::{PromptArchive, PromptMatch, SearchMatches},
    publish_journal::{AttemptState, AttemptStatus, ReconcileOutcome},
    publishing::{
        PublishCell, PublishCellOutcome, PublishCellState, PublishCompletion, pending_deviantart,
    },
    workflow::{self, MetadataPatch},
};
use iced::{
    Element, Length, Subscription, Task, Theme,
    keyboard::{Key, Modifiers, key::Named},
    widget::{button, column, container, row, text},
};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

use drafts::{Draft, Field, SentDraft};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Tab {
    Pick,
    Calendar,
}

impl Tab {
    const ALL: [(Self, &'static str); 2] = [(Self::Pick, "Pick"), (Self::Calendar, "Calendar")];

    /// The tab's list widget id: its unique label.
    fn scroll_id(self) -> &'static str {
        Self::ALL[self as usize].1
    }

    fn remember_scroll(self) -> Task<Message> {
        calendar::list_metrics(self).map(move |(_, y, _)| {
            Message::Scrolled(self, iced::widget::scrollable::AbsoluteOffset { x: 0.0, y })
        })
    }
}

/// Iced owns scrolling; reporting every offset would rebuild the whole tab on each wheel event.
/// Nothing optional may precede the list: `push` skips a `None`, which shifts the list's tree
/// slot and resets its scroll. Optional lines go inside a fixed header child, or [`floating`].
fn tab_scrollable<'a>(
    tab: Tab,
    content: impl Into<Element<'a, Message>>,
) -> iced::widget::Scrollable<'a, Message> {
    iced::widget::scrollable(content)
        .id(tab.scroll_id())
        .height(Length::Fill)
}

/// Floats `banner` over the top of `list`, in view however far it is scrolled.
fn floating<'a>(
    list: impl Into<Element<'a, Message>>,
    banner: Option<Element<'a, Message>>,
) -> Element<'a, Message> {
    iced::widget::stack![list.into()]
        .push(banner.map(iced::widget::opaque))
        .into()
}

fn calendar_keyboard_event(
    event: iced::Event,
    status: iced::event::Status,
    _window: iced::window::Id,
) -> Option<Message> {
    let iced::Event::Keyboard(iced::keyboard::Event::KeyPressed {
        key,
        modifiers,
        repeat: false,
        ..
    }) = event
    else {
        return None;
    };
    if matches!(key, Key::Named(Named::Tab))
        && (modifiers.is_empty() || modifiers == Modifiers::SHIFT)
    {
        return Some(Message::CalendarTab {
            reverse: modifiers.shift(),
        });
    }
    if status == iced::event::Status::Captured {
        return None;
    }
    match key {
        Key::Character(c) => letter_message(&c, status, modifiers),
        Key::Named(key) if modifiers.is_empty() => calendar_action_key(key),
        _ => None,
    }
}

fn calendar_action_key(key: Named) -> Option<Message> {
    match key {
        Named::Space | Named::Enter => Some(Message::CalendarOpenKey),
        Named::Escape => Some(Message::CalendarEscapeKey),
        _ => None,
    }
}

/// L and U, in either case and without Ctrl, Alt or Super, toggle the focused Calendar card's
/// lock and unschedule it; typed in a field, they stay there.
fn letter_message(
    letter: &str,
    status: iced::event::Status,
    modifiers: Modifiers,
) -> Option<Message> {
    let plain = !(modifiers.control() || modifiers.alt() || modifiers.logo());
    if !plain || status != iced::event::Status::Ignored {
        return None;
    }
    if letter.eq_ignore_ascii_case("l") {
        Some(Message::CalendarLockKey)
    } else if letter.eq_ignore_ascii_case("u") {
        Some(Message::CalendarUnscheduleKey)
    } else {
        None
    }
}

/// The item after `focus` in `items` (before it when `reverse`), wrapping; the first (last)
/// without a focus, and none when `items` is empty.
fn next_focus<T: Clone + PartialEq>(items: &[T], focus: Option<&T>, reverse: bool) -> Option<T> {
    let len = items.len();
    if len == 0 {
        return None;
    }
    let next = match (
        focus.and_then(|f| items.iter().position(|item| item == f)),
        reverse,
    ) {
        (Some(index), false) => (index + 1) % len,
        (Some(index), true) => (index + len - 1) % len,
        (None, false) => 0,
        (None, true) => len - 1,
    };
    Some(items[next].clone())
}

#[derive(Clone, Debug)]
pub struct UiOptions {
    /// Initial model selection; `None` selects the first supported vision model.
    pub openrouter_model: Option<ModelOption>,
    pub ai_timeout: Duration,
}

const WINDOW_WIDTH: f32 = 1100.0;

pub fn run(application: Arc<CoreApplication>, options: UiOptions) -> iced::Result {
    iced::application(
        move || App::new(application.clone(), options.clone()),
        App::update,
        App::view,
    )
    .subscription(App::subscription)
    .theme(app_theme)
    .window_size((WINDOW_WIDTH, 760.0))
    .centered()
    .exit_on_close_request(false)
    .run()
}

/// What a reload read off the UI thread: the store rows, and which of the candidates listed when
/// it started are gone from disk.
#[derive(Debug, Clone)]
pub struct Loaded {
    pub rows: Vec<Value>,
    pub missing: HashSet<PathBuf>,
}

/// Rows that no candidate check accompanies.
impl From<Vec<Value>> for Loaded {
    fn from(rows: Vec<Value>) -> Self {
        Self {
            rows,
            missing: HashSet::new(),
        }
    }
}

/// A publication's place in the latest generation run that covered it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GenerationState {
    Queued,
    Generating,
    Generated,
    Failed(String),
}

impl GenerationState {
    pub fn busy(&self) -> bool {
        matches!(self, Self::Queued | Self::Generating)
    }
}

/// The marked batch behind the summary line under "Generate missing (N)".
#[derive(Clone, Debug, PartialEq, Eq)]
enum BatchProgress {
    Running {
        ids: Vec<String>,
        /// The active record's index in `ids`, from its start event.
        active: Option<usize>,
        done: usize,
        failed: usize,
    },
    /// `ids` keep the finished batch's cards first until Refresh clears it.
    Finished {
        ids: Vec<String>,
        succeeded: usize,
        failed: usize,
    },
    Failed(String),
}

const WAIT_FOR_GENERATION: &str = "Wait for this image's generation to finish";

#[derive(Debug, Clone)]
pub enum Message {
    /// A store snapshot, stamped with the reload generation that requested it.
    LoadFinished(u64, Result<Loaded, String>),
    TabPressed(Tab),
    Navigate(Tab),
    Scrolled(Tab, iced::widget::scrollable::AbsoluteOffset),
    /// The window's new width.
    WindowResized(f32),
    Edited {
        uuid: String,
        field: Field,
        text: String,
    },
    DescriptionAction {
        uuid: String,
        action: iced::widget::text_editor::Action,
    },
    Tick,
    SaveFinished {
        uuid: String,
        sent: SentDraft,
        result: Result<(), String>,
    },
    CloseRequested,
    ConfirmDiscard,
    KeepEditing,
    Refresh,
    RetrySave,
    Search,
    SearchLimit(usize),
    SearchPath(String),
    PromptQueryChanged(String),
    PromptLineageChanged(String),
    SearchFinished {
        request_id: u64,
        result: Result<Vec<Candidate>, String>,
    },
    PromptSearchFinished {
        request_id: u64,
        result: Result<SearchMatches, String>,
    },
    PreviewFinished {
        source: std::path::PathBuf,
        result: Result<std::path::PathBuf, String>,
    },
    /// A thumbnail placeholder entered (`shown`) or left the visible part of its list.
    PreviewShown {
        key: String,
        shown: bool,
    },
    /// Shows a file over the whole window until `CloseViewer`.
    OpenViewer {
        path: PathBuf,
        publication: Option<String>,
    },
    CloseViewer,
    ViewerWheel,
    ViewerKey(Named, Modifiers, f32),
    Pick(Candidate),
    PickFinished(Result<(), String>),
    AskDelete(Candidate),
    ConfirmDelete,
    CancelDelete,
    WorkflowFinished {
        message: String,
        result: Result<(), String>,
        date_input: Option<(String, (String, String))>,
    },
    CustomDate {
        uuid: String,
        value: String,
    },
    CustomTime {
        uuid: String,
        value: String,
    },
    SaveCustomDate(String),
    PresetDate {
        uuid: String,
        profile: String,
    },
    SetLock {
        uuid: String,
        locked: bool,
    },
    /// The Calendar panel's Unschedule.
    Unschedule(String),
    AskDeletePublication(String),
    ConfirmDeletePublication,
    CancelDeletePublication,
    PublicationDeleted {
        uuid: String,
        result: Result<(), String>,
    },
    SaveDraft(String),
    GenerateOne(String),
    GenerateMarked,
    ConfirmLocalInstall,
    CancelLocalInstall,
    SelectSource(Source),
    SelectModel(ModelOption),
    GenerationProgress(BatchEvent),
    GenerationFinished {
        uuid: Option<String>,
        result: Result<(), String>,
    },
    LocalFitFinished {
        request_id: u64,
        model: ModelOption,
        selection: Option<String>,
        batch_selection: Option<Vec<String>>,
        generate: bool,
        result: Result<LocalStatus, String>,
    },
    SelectCell {
        key: String,
        selected: bool,
    },
    SelectColumn {
        platform: &'static str,
        selected: bool,
    },
    CalendarTab {
        reverse: bool,
    },
    CalendarTabFocused {
        reverse: bool,
        focused: bool,
    },
    CalendarOpenKey,
    CalendarEscapeKey,
    CalendarKey(Box<Message>),
    /// L: toggles the focused Calendar card's lock.
    CalendarLockKey,
    /// U: unschedules the focused Calendar card.
    CalendarUnscheduleKey,
    OptionPriceChanged {
        uuid: String,
        value: String,
    },
    OptionTierChanged {
        uuid: String,
        value: String,
        selected: bool,
    },
    OptionGalleryChanged {
        uuid: String,
        value: String,
        selected: bool,
    },
    SaveOptions(String),
    DiscardOptions(String),
    OptionsSaved {
        uuid: String,
        result: Result<(), String>,
    },
    PublishLocksFinished(Result<HashSet<String>, String>),
    PublishStatusesFinished(Result<Vec<AttemptStatus>, String>),
    PublishSelected,
    CancelAfterCurrent,
    ReconcileUrlChanged {
        attempt_id: String,
        value: String,
    },
    ReconcileAttempt {
        attempt_id: String,
        outcome: ReconcileOutcome,
    },
    ReconcileFinished {
        attempt_id: String,
        result: Result<(), String>,
    },
    OpenActualUrl(String),
    /// A publisher run's completion, stamped with the run that started it.
    PublishFinished(u64, PublishCompletion),
    PromptMatchesFinished(Vec<(PathBuf, PromptMatch)>),
    /// Calendar artwork and prompts, stamped with the reload generation of their rows.
    CalendarPrepared(u64, Result<calendar::Preparation, String>),
    /// A Calendar thumbnail, stamped with the reload generation of the rows it previews.
    CalendarPreviewFinished {
        generation: u64,
        uuid: String,
        result: Result<PathBuf, String>,
    },
    /// Select a Calendar card and show its panel; `None` closes the panel.
    SelectCalendarCard(Option<String>),
    /// A pressed Calendar card moved past the drag threshold.
    CalendarGrab(String),
    /// During a drag, the pointer entered (`true`) or left a drop spot.
    CalendarHover(calendar::Spot, bool),
    /// During a drag, the pointer's window position; none once it leaves the window.
    CalendarDragMoved(Option<iced::Point>),
    /// During a drag, whether the pointer is in an edge band of the list, where ticks scroll it.
    CalendarAtEdge(bool),
    /// During a drag, a tick that scrolls the list while the card is held at its edge.
    CalendarAutoscroll,
    /// During a drag, the button's release.
    CalendarDrop,
    /// A dropped move's reply: whether it reset DeviantArt options, or why it was refused.
    CalendarMoved(Result<bool, String>),
    /// While Calendar cards glide, a redraw at this instant.
    CalendarFrame(iced::time::Instant),
    /// Where the Calendar list and cards are drawn: at a drop (`true`), or on a glide's frame.
    CalendarDrawn(calendar::Drawn, bool),
    /// Show or hide a Pick card's prompt text (collapsed by default).
    TogglePickPrompt(PathBuf),
    UrlOpened {
        url: String,
        result: Result<(), String>,
    },
    CloseWait,
    CloseCancelPublish,
}

#[derive(Clone, Debug)]
struct PublishOptionsDraft {
    price: String,
    tiers: Vec<String>,
    galleries: Vec<String>,
    dirty: bool,
    error: Option<String>,
}

impl PublishOptionsDraft {
    fn validated(&self) -> Result<workflow::PlatformOptions, String> {
        Ok(workflow::PlatformOptions {
            price: Some(parse_option_price(&self.price)?),
            tiers: Some(self.tiers.clone()),
            galleries: Some(self.galleries.clone()),
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Navigation {
    Tab(Tab),
    Panel(Option<String>),
}

struct LocalInstallConsent {
    request_id: u64,
    model: ModelOption,
    selection: Option<String>,
    batch_selection: Option<Vec<String>>,
}

pub struct App {
    application: Arc<CoreApplication>,
    _options: UiOptions,
    active_tab: Tab,
    publications: Option<Vec<Value>>,
    load_error: Option<String>,
    search_authorized: bool,
    drafts: HashMap<String, Draft>,
    busy: bool,
    result: Option<String>,
    pending_navigation: Option<Navigation>,
    pending_close: bool,
    started: Instant,
    load_generation: u64,
    /// The generation of the accepted `LoadFinished` that last set `publications`.
    rows_generation: u64,
    search_request_id: u64,
    search_limit: usize,
    search_paths: Vec<String>,
    prompt_query: String,
    prompt_lineage: String,
    prompt_search: Option<SearchMatches>,
    candidates: Vec<Candidate>,
    previews: HashMap<std::path::PathBuf, Option<Result<std::path::PathBuf, String>>>,
    /// Per row UUID with a thumbnail: the file it previews from (`artwork::preview_source`).
    /// The image and optional publication description captured when a thumbnail is clicked.
    viewer: Option<(PathBuf, Option<String>)>,
    /// Preview keys (candidate paths, row UUIDs) whose placeholder is on screen.
    shown_previews: HashSet<String>,
    description_editors: HashMap<String, iced::widget::text_editor::Content>,

    pending_delete: Option<Candidate>,
    pending_publication_delete: Option<String>,
    scroll_offsets: HashMap<Tab, iced::widget::scrollable::AbsoluteOffset>,
    custom_dates: HashMap<String, (String, String)>,
    source: Source,
    model: ModelOption,
    window_width: f32,
    generation_states: HashMap<String, GenerationState>,
    batch: Option<BatchProgress>,
    pending_generation: Option<String>,
    pending_generation_install: bool,
    pending_generation_batch: Option<Vec<String>>,
    pending_local_consent: Option<LocalInstallConsent>,
    local_fit: Option<LocalStatus>,
    local_status_request: u64,
    publish_result: Option<String>,
    publish_diagnostic: Option<String>,
    publish_skips: Vec<String>,
    publish_cancel: Arc<std::sync::atomic::AtomicBool>,
    publish_active: bool,
    publish_run: u64,
    pending_publish: bool,
    publish_options: HashMap<String, PublishOptionsDraft>,
    publish_locks: Option<HashSet<String>>,
    publish_lock_error: Option<String>,
    publish_attempts: Vec<AttemptStatus>,
    publish_outcomes: HashMap<PublishCell, PublishCellOutcome>,
    reconcile_urls: HashMap<String, String>,
    prompt_archive: Option<Arc<PromptArchive>>,
    prompt_archive_error: Option<String>,
    prompt_matches: HashMap<PathBuf, PromptMatch>,
    /// Pick cards whose prompt text is shown.
    pick_prompts_open: HashSet<PathBuf>,
    calendar_preparing: bool,
    calendar_prepared: bool,
    calendar_error: Option<String>,
    /// Per row UUID: the file its artwork previews from and its recorded SHA-512
    /// (`artwork::preview_source`).
    calendar_artwork: HashMap<String, Result<(PathBuf, String), String>>,
    calendar_previews: HashMap<String, Option<Result<PathBuf, String>>>,
    /// The publication whose Calendar panel is open.
    calendar_selected: Option<String>,
    /// The Calendar card the keyboard focus outlines.
    calendar_focus: Option<String>,
    /// The Calendar card being dragged.
    calendar_drag: Option<calendar::Drag>,
    /// The dropped Calendar move, until the reload after it.
    calendar_move: Option<calendar::Move>,
    /// Per uuid the last move placed differently: the caption naming where it was.
    calendar_moved: HashMap<String, String>,
    /// The cards the last move placed differently, gliding to their new place.
    calendar_glide: Option<calendar::Glide>,
    /// The data directory's basename index, walked at most once per load (`artwork_index`).
    artwork_index: Arc<OnceLock<Result<BasenameIndex, String>>>,
    url_opener: fn(&str) -> Result<(), String>,
}

impl App {
    fn new(application: Arc<CoreApplication>, options: UiOptions) -> (Self, Task<Message>) {
        Self::new_with_url_opener(application, options, calendar::system_open_url)
    }

    fn new_with_url_opener(
        application: Arc<CoreApplication>,
        options: UiOptions,
        url_opener: fn(&str) -> Result<(), String>,
    ) -> (Self, Task<Message>) {
        let (prompt_archive, prompt_archive_error) =
            match application.store().config().prompts.as_ref() {
                Some(config) => {
                    match PromptArchive::from_config(&application.store().paths().data_dir, config)
                    {
                        Ok(Some(archive)) => (Some(Arc::new(archive)), None),
                        Ok(None) => (None, None),
                        Err(error) => (None, Some(error.to_string())),
                    }
                }
                None => (None, None),
            };
        let model = options
            .openrouter_model
            .clone()
            .unwrap_or_else(|| VISION_MODELS[0].clone());
        let app = Self {
            application: application.clone(),
            _options: options,
            active_tab: Tab::Pick,
            publications: None,
            load_error: None,
            search_authorized: false,
            drafts: HashMap::new(),
            busy: false,
            result: None,
            pending_navigation: None,
            pending_close: false,
            started: Instant::now(),
            load_generation: 0,
            rows_generation: 0,
            search_request_id: 0,
            search_limit: 25,
            search_paths: application.store().config().publicable.clone(),
            prompt_query: String::new(),
            prompt_lineage: String::new(),
            prompt_search: None,
            candidates: Vec::new(),
            previews: HashMap::new(),
            viewer: None,
            shown_previews: HashSet::new(),
            description_editors: HashMap::new(),
            pending_delete: None,
            pending_publication_delete: None,
            scroll_offsets: HashMap::new(),
            custom_dates: HashMap::new(),
            source: Source::OpenRouter,
            model,
            window_width: WINDOW_WIDTH,
            generation_states: HashMap::new(),
            batch: None,
            pending_generation: None,
            pending_generation_install: false,
            pending_generation_batch: None,
            pending_local_consent: None,
            local_fit: None,
            local_status_request: 0,
            publish_result: None,
            publish_diagnostic: None,
            publish_skips: Vec::new(),
            publish_cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            publish_active: false,
            publish_run: 0,
            pending_publish: false,
            publish_options: HashMap::new(),
            publish_locks: None,
            publish_lock_error: None,
            publish_attempts: Vec::new(),
            publish_outcomes: HashMap::new(),
            reconcile_urls: HashMap::new(),
            prompt_archive,
            prompt_archive_error,
            prompt_matches: HashMap::new(),
            pick_prompts_open: HashSet::new(),
            calendar_preparing: false,
            calendar_prepared: false,
            calendar_error: None,
            calendar_artwork: HashMap::new(),
            calendar_previews: HashMap::new(),
            calendar_selected: None,
            calendar_focus: None,
            calendar_drag: None,
            calendar_move: None,
            calendar_moved: HashMap::new(),
            calendar_glide: None,
            artwork_index: Default::default(),
            url_opener,
        };
        (app, Self::load_task(application, 0, None, Vec::new()))
    }

    pub fn from_application(
        application: Arc<CoreApplication>,
        options: UiOptions,
    ) -> (Self, Task<Message>) {
        Self::new(application, options)
    }

    pub fn from_application_with_url_opener(
        application: Arc<CoreApplication>,
        options: UiOptions,
        opener: fn(&str) -> Result<(), String>,
    ) -> (Self, Task<Message>) {
        Self::new_with_url_opener(application, options, opener)
    }

    pub fn search_limit(&self) -> usize {
        self.search_limit
    }
    pub fn search_paths(&self) -> &[String] {
        &self.search_paths
    }
    pub fn current_tab(&self) -> Tab {
        self.active_tab
    }
    pub fn local_fit_status(&self) -> Option<&LocalStatus> {
        self.local_fit.as_ref()
    }
    /// The header status line.
    pub fn status_message(&self) -> Option<&str> {
        self.result.as_deref()
    }
    pub fn generation_state(&self, uuid: &str) -> Option<&GenerationState> {
        self.generation_states.get(uuid)
    }
    fn generation_busy(&self, uuid: &str) -> bool {
        self.generation_state(uuid)
            .is_some_and(GenerationState::busy)
    }
    /// Refuses a user action on a card whose generation is queued or running, saying why.
    fn generation_blocked(&mut self, uuid: &str) -> bool {
        let busy = self.generation_busy(uuid);
        if busy {
            self.result = Some(WAIT_FOR_GENERATION.into());
        }
        busy
    }
    pub fn local_install_consent_pending(&self) -> bool {
        self.pending_local_consent.is_some()
    }
    pub fn publish_attempts(&self) -> &[AttemptStatus] {
        &self.publish_attempts
    }
    /// The saved candidate set; draft flushing and fresh-store admission still precede dispatch.
    pub fn publish_ready_count(&self) -> usize {
        self.ready_deviantart().count()
    }

    fn ready_deviantart(&self) -> impl Iterator<Item = &str> {
        let config = self.application.store().config();
        self.publications
            .iter()
            .flatten()
            .filter(|row| pending_deviantart(config, row))
            .filter_map(|row| row["uuid"].as_str())
    }

    /// The `<file> — skipped: <reasons>` lines of the last publish press.
    pub fn publish_skips(&self) -> &[String] {
        &self.publish_skips
    }
    pub fn prompt_match(&self, path: &Path) -> Option<&PromptMatch> {
        self.prompt_matches.get(path)
    }
    pub fn calendar_prepared(&self) -> bool {
        self.calendar_prepared
    }
    /// The file a row's Calendar artwork previews from and its recorded SHA-512.
    pub fn calendar_art(&self, uuid: &str) -> Option<(&Path, &str)> {
        let (path, sha512) = self.calendar_artwork.get(uuid)?.as_ref().ok()?;
        Some((path, sha512))
    }
    pub fn unresolved_publish_attempts(&self) -> impl Iterator<Item = &AttemptStatus> {
        self.publish_attempts
            .iter()
            .filter(|attempt| attempt.blocks_retry())
    }
    pub fn publish_cell_outcome(&self, uuid: &str) -> Option<PublishCellOutcome> {
        let row = self.publication(uuid)?;
        let apparition = row
            .get("apparitions")
            .and_then(Value::as_array)?
            .iter()
            .find(|app| app.get("platformName").and_then(Value::as_str) == Some("deviantart"))?;
        let cell = PublishCell {
            uuid: uuid.to_owned(),
            platform: "deviantart".into(),
        };
        let outcome = if let Some(attempt) = self.publish_attempts.iter().find(|attempt| {
            attempt.database_matches && attempt.uuid == uuid && attempt.blocks_retry()
        }) {
            let detail = blocked_attempt_detail(attempt);
            PublishCellOutcome {
                cell,
                state: PublishCellState::Unknown,
                detail: Some(detail),
            }
        } else if apparition.get("state").and_then(Value::as_str) == Some("published_or_scheduled")
        {
            PublishCellOutcome {
                cell,
                state: PublishCellState::Success,
                detail: None,
            }
        } else {
            self.pending_cell_outcome(cell)
        };
        Some(outcome)
    }

    fn pending_cell_outcome(&self, cell: PublishCell) -> PublishCellOutcome {
        let uuid = cell.uuid.as_str();
        if let Some(attempt) = self.publish_attempts.iter().find(|attempt| {
            attempt.database_matches
                && attempt.uuid == uuid
                && matches!(&attempt.state, AttemptState::SafeFailed { .. })
        }) {
            let detail = match &attempt.state {
                AttemptState::SafeFailed { error } => error.clone(),
                _ => unreachable!(),
            };
            PublishCellOutcome {
                cell,
                state: PublishCellState::SafeFailed,
                detail: Some(detail),
            }
        } else if self.publish_attempts.iter().any(|attempt| {
            attempt.uuid == uuid && matches!(&attempt.state, AttemptState::NotSubmitted)
        }) {
            PublishCellOutcome {
                cell,
                state: PublishCellState::ConfirmedNotSubmitted,
                detail: None,
            }
        } else if let Some(outcome) = self.publish_outcomes.get(&cell) {
            outcome.clone()
        } else {
            PublishCellOutcome {
                cell,
                state: PublishCellState::Unattempted,
                detail: None,
            }
        }
    }

    /// Loads the store and checks which `candidates` still exist; on Refresh, `invalidate` first
    /// makes the prompt archive rebuild its index on the next resolve (this waits for any
    /// in-flight rebuild, so it stays off the UI thread).
    fn load_task(
        application: Arc<CoreApplication>,
        generation: u64,
        invalidate: Option<Arc<PromptArchive>>,
        candidates: Vec<PathBuf>,
    ) -> Task<Message> {
        let lock_application = application.clone();
        Task::batch([
            Task::perform(
                async move {
                    tokio::task::spawn_blocking(move || {
                        if let Some(archive) = invalidate {
                            // A poisoned archive lock fails every later resolve too, and the
                            // cards report it there.
                            let _ = archive.invalidate();
                        }
                        let rows = application
                            .mutate(None, |store| store.read())
                            .map_err(|error| error.to_string())?;
                        let missing = candidates.into_iter().filter(|path| !path.exists());
                        Ok(Loaded {
                            rows,
                            missing: missing.collect(),
                        })
                    })
                    .await
                    .unwrap_or_else(|error| Err(format!("Could not load publications: {error}")))
                },
                move |result| Message::LoadFinished(generation, result),
            ),
            Self::publish_locks_task(lock_application),
        ])
    }

    fn next_search_request(&mut self) -> u64 {
        self.search_request_id = self.search_request_id.wrapping_add(1);
        self.search_request_id
    }

    fn reload_task(&mut self) -> Task<Message> {
        self.reload_invalidating(None)
    }

    fn reload_invalidating(&mut self, archive: Option<Arc<PromptArchive>>) -> Task<Message> {
        self.next_search_request();
        self.load_generation = self.load_generation.wrapping_add(1);
        self.calendar_previews.retain(|uuid, preview| {
            // Finished previews no longer have a viewport sensor. If replaced, their
            // new placeholder reports whether the card is still near the viewport.
            if preview.is_some() {
                self.shown_previews.remove(&calendar::preview_key(uuid));
            }
            matches!(preview, Some(Ok(_)))
        });
        let candidates = self.candidates.iter().map(|c| c.path.clone()).collect();
        Self::load_task(
            self.application.clone(),
            self.load_generation,
            archive,
            candidates,
        )
    }

    /// The one guard for reload and calendar replies: a completion stamped before the latest
    /// `reload_task` describes an older snapshot and must not replace newer rows or artwork.
    /// A calendar preparation or thumbnail carries the generation of the rows it read.
    /// A stale preparation cannot end preparation for newer rows.
    fn stale_load(&mut self, message: &Message) -> bool {
        let (Message::LoadFinished(generation, _)
        | Message::CalendarPrepared(generation, _)
        | Message::CalendarPreviewFinished { generation, .. }) = message
        else {
            return false;
        };
        if *generation == self.load_generation {
            return false;
        }
        if *generation == self.rows_generation && matches!(message, Message::CalendarPrepared(..)) {
            self.calendar_preparing = false;
        }
        true
    }

    fn publish_locks_task(application: Arc<CoreApplication>) -> Task<Message> {
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || {
                    let data_dir = application.store().paths().data_dir.clone();
                    let _lock = crate::publish_journal::publisher_lock(&data_dir)?;
                    crate::publish_journal::PublishJournal::new(&data_dir)?
                        .attempt_statuses_locked(application.store())
                })
                .await
                .unwrap_or_else(|error| Err(crate::error::Error::Config(error.to_string())))
                .map_err(|error| error.to_string())
            },
            Message::PublishStatusesFinished,
        )
    }

    pub fn update(&mut self, message: Message) -> Task<Message> {
        if self.stale_load(&message) {
            return Task::none();
        }
        match message {
            Message::LoadFinished(..)
            | Message::PublishLocksFinished(..)
            | Message::PublishStatusesFinished(..) => self.update_load(message),
            Message::TabPressed(..)
            | Message::Navigate(..)
            | Message::CloseRequested
            | Message::ConfirmDiscard
            | Message::KeepEditing
            | Message::Refresh
            | Message::RetrySave
            | Message::Tick => self.update_navigation(message),
            Message::CalendarTab { .. }
            | Message::CalendarTabFocused { .. }
            | Message::CalendarOpenKey
            | Message::CalendarEscapeKey
            | Message::CalendarKey(..)
            | Message::CalendarLockKey
            | Message::CalendarUnscheduleKey => self.update_keyboard(message),
            Message::SelectSource(..)
            | Message::SelectModel(..)
            | Message::ConfirmLocalInstall
            | Message::CancelLocalInstall
            | Message::LocalFitFinished { .. }
            | Message::GenerationProgress(..)
            | Message::GenerationFinished { .. } => self.update_generation(message),
            Message::SaveDraft(..)
            | Message::GenerateOne(..)
            | Message::GenerateMarked
            | Message::DescriptionAction { .. }
            | Message::Edited { .. }
            | Message::SaveFinished { .. } => self.update_metadata(message),
            Message::SelectCell { .. }
            | Message::SelectColumn { .. }
            | Message::PublishSelected
            | Message::CancelAfterCurrent
            | Message::CloseCancelPublish
            | Message::CloseWait
            | Message::PublishFinished(..) => self.update_selection(message),
            Message::Scrolled(..) | Message::WindowResized(..) => {
                self.update_viewport(message);
                Task::none()
            }
            message => self.update_workflow(message),
        }
    }

    fn update_viewport(&mut self, message: Message) {
        match message {
            Message::Scrolled(tab, offset) => {
                self.scroll_offsets.insert(tab, offset);
            }
            Message::WindowResized(width) => self.window_width = width,
            _ => unreachable!("message routed to viewport handler"),
        }
    }

    fn update_workflow(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::OptionPriceChanged { .. }
            | Message::OptionTierChanged { .. }
            | Message::OptionGalleryChanged { .. }
            | Message::SaveOptions(..)
            | Message::DiscardOptions(..)
            | Message::OptionsSaved { .. } => self.update_options(message),
            Message::ReconcileUrlChanged { .. }
            | Message::ReconcileAttempt { .. }
            | Message::ReconcileFinished { .. }
            | Message::OpenActualUrl(..)
            | Message::UrlOpened { .. } => self.update_reconciliation(message),
            Message::SearchLimit(..)
            | Message::SearchPath(..)
            | Message::PromptQueryChanged(..)
            | Message::PromptLineageChanged(..)
            | Message::TogglePickPrompt(..)
            | Message::Search => self.update_search(message),
            Message::SearchFinished { .. }
            | Message::PromptSearchFinished { .. }
            | Message::PromptMatchesFinished(..) => self.update_search_results(message),
            Message::PreviewFinished { .. }
            | Message::PreviewShown { .. }
            | Message::CalendarPrepared(..)
            | Message::CalendarPreviewFinished { .. }
            | Message::SelectCalendarCard(..)
            | Message::OpenViewer { .. }
            | Message::CloseViewer
            | Message::ViewerWheel
            | Message::ViewerKey(..) => self.update_previews(message),
            Message::Pick(..)
            | Message::PickFinished(..)
            | Message::AskDelete(..)
            | Message::ConfirmDelete
            | Message::CancelDelete
            | Message::WorkflowFinished { .. } => self.update_pick(message),
            Message::CustomDate { .. }
            | Message::CustomTime { .. }
            | Message::SaveCustomDate(..)
            | Message::PresetDate { .. }
            | Message::SetLock { .. }
            | Message::Unschedule(..)
            | Message::CalendarGrab(..)
            | Message::CalendarHover(..)
            | Message::CalendarDragMoved(..)
            | Message::CalendarAtEdge(..)
            | Message::CalendarAutoscroll
            | Message::CalendarDrop
            | Message::CalendarMoved(..)
            | Message::CalendarFrame(..)
            | Message::CalendarDrawn(..) => self.update_schedule(message),
            Message::AskDeletePublication(..)
            | Message::ConfirmDeletePublication
            | Message::CancelDeletePublication
            | Message::PublicationDeleted { .. } => self.update_publication_delete(message),
            Message::LoadFinished(..)
            | Message::PublishLocksFinished(..)
            | Message::PublishStatusesFinished(..)
            | Message::TabPressed(..)
            | Message::Navigate(..)
            | Message::Scrolled(..)
            | Message::WindowResized(..)
            | Message::CloseRequested
            | Message::ConfirmDiscard
            | Message::KeepEditing
            | Message::Refresh
            | Message::RetrySave
            | Message::Tick
            | Message::CalendarTab { .. }
            | Message::CalendarTabFocused { .. }
            | Message::CalendarOpenKey
            | Message::CalendarEscapeKey
            | Message::CalendarKey(..)
            | Message::CalendarLockKey
            | Message::CalendarUnscheduleKey
            | Message::SelectSource(..)
            | Message::SelectModel(..)
            | Message::ConfirmLocalInstall
            | Message::CancelLocalInstall
            | Message::LocalFitFinished { .. }
            | Message::GenerationProgress(..)
            | Message::GenerationFinished { .. }
            | Message::SaveDraft(..)
            | Message::GenerateOne(..)
            | Message::GenerateMarked
            | Message::DescriptionAction { .. }
            | Message::Edited { .. }
            | Message::SaveFinished { .. }
            | Message::SelectCell { .. }
            | Message::SelectColumn { .. }
            | Message::PublishSelected
            | Message::CancelAfterCurrent
            | Message::CloseCancelPublish
            | Message::CloseWait
            | Message::PublishFinished(..) => unreachable!("message handled by primary dispatcher"),
        }
    }

    fn update_load(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::LoadFinished(generation, Ok(loaded)) => {
                self.rows_generation = generation;
                let task = self.on_load_finished_loaded(loaded);
                calendar::mark_moved(self);
                return task;
            }
            Message::LoadFinished(_, Err(error)) => {
                self.next_search_request();
                self.publications = None;
                self.load_error = Some(error);
                self.search_authorized = false;
                calendar::mark_moved(self);
            }
            Message::PublishLocksFinished(Ok(uuids)) => {
                self.publish_locks = Some(uuids);
                self.publish_lock_error = None;
            }
            Message::PublishLocksFinished(Err(error)) => {
                self.publish_locks = None;
                self.publish_lock_error = Some(error);
            }
            Message::PublishStatusesFinished(Ok(attempts)) => {
                return self.on_publish_statuses_finished_ready(attempts);
            }
            Message::PublishStatusesFinished(Err(error)) => {
                return self.on_publish_statuses_finished_failed(error);
            }
            _ => unreachable!("message routed to load handler"),
        }
        Task::none()
    }

    fn refresh(&mut self) -> Task<Message> {
        if self.publish_active {
            // Receipt loading needs the publisher lock that the active delivery holds.
            self.result = Some("Publishing is active; refresh after it finishes.".into());
        } else if self.any_dirty() || self.publish_options.values().any(|options| options.dirty) {
            self.result = Some("Save or explicitly discard drafts before refresh.".into());
        } else {
            // Refresh re-derives what ordinary reloads keep: prompt labels (resolved again from
            // the invalidated archive once the reload lands) and unsaved custom date inputs.
            self.prompt_matches.clear();
            self.custom_dates.clear();
            self.publish_skips.clear();
            self.generation_states.retain(|_, state| state.busy());
            if !matches!(self.batch, Some(BatchProgress::Running { .. })) {
                self.batch = None;
            }
            return self.reload_invalidating(self.prompt_archive.clone());
        }
        Task::none()
    }

    /// Every close continuation exits here: an active publisher keeps the window open, with its
    /// wait/cancel row, until the durable outcome and process cleanup are handled.
    fn close_now(&mut self) -> Task<Message> {
        if self.publish_active {
            self.pending_close = true;
            self.result = Some(
                "Publishing is active. Wait or cancel after the current delivery before closing."
                    .into(),
            );
            return Task::none();
        }
        self.pending_close = false;
        iced::exit()
    }

    fn update_navigation(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::TabPressed(tab) => return self.navigate(tab, true),
            Message::Navigate(tab) => return self.navigate(tab, false),
            Message::CloseRequested => return self.on_close_requested(),
            Message::ConfirmDiscard => {
                self.drafts.clear();
                self.publish_options.clear();
                self.pending_publish = false;
                self.pending_navigation = None;
                return self.close_now();
            }
            Message::KeepEditing => self.pending_close = false,
            Message::Refresh => {
                calendar::end_glide(self);
                return self.refresh();
            }
            Message::RetrySave => return self.save_next_dirty(),
            Message::Tick => return self.autosave_due(),
            _ => unreachable!("message routed to navigation handler"),
        }
        Task::none()
    }

    fn update_keyboard(&mut self, message: Message) -> Task<Message> {
        if self.viewer.is_some() || self.active_tab != Tab::Calendar {
            return Task::none();
        }
        use iced::advanced::widget::{operate, operation::focusable};
        match message {
            Message::CalendarTab { reverse } => {
                operate(focusable::count()).map(move |count| Message::CalendarTabFocused {
                    reverse,
                    focused: count.focused.is_some(),
                })
            }
            Message::CalendarTabFocused { reverse, focused } => {
                self.tab_from_calendar_focus(reverse, focused)
            }
            Message::CalendarKey(message) => self.update_calendar_card_key(*message),
            message => operate(focusable::count()).then(move |count| {
                if count.focused.is_none() {
                    Task::done(Message::CalendarKey(Box::new(message.clone())))
                } else {
                    Task::none()
                }
            }),
        }
    }

    fn tab_from_calendar_focus(&mut self, reverse: bool, widget_focused: bool) -> Task<Message> {
        use iced::advanced::widget::{operate, operation::focusable};
        if !widget_focused
            && (!reverse || self.calendar_focus.is_some())
            && self.advance_card_focus(reverse)
        {
            return Task::none();
        }
        self.calendar_focus = None;
        let focus = if reverse {
            iced::widget::operation::focus_previous()
        } else {
            iced::widget::operation::focus_next()
        };
        focus
            .chain(focus::reveal())
            .chain(operate(focusable::count()).then(move |count| {
                if count.focused.is_some() {
                    Task::none()
                } else {
                    Task::done(Message::CalendarKey(Box::new(
                        Message::CalendarTabFocused {
                            reverse,
                            focused: false,
                        },
                    )))
                }
            }))
    }

    fn update_calendar_card_key(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::CalendarOpenKey => self
                .calendar_focus
                .clone()
                .map_or_else(Task::none, |uuid| self.select_calendar_card(Some(uuid))),
            Message::CalendarLockKey => calendar::lock_key(self),
            Message::CalendarUnscheduleKey => calendar::unschedule_key(self),
            Message::CalendarEscapeKey if self.calendar_drag.take().is_none() => {
                self.select_calendar_card(None)
            }
            Message::CalendarTabFocused { reverse, .. } => {
                self.advance_card_focus(reverse);
                Task::none()
            }
            _ => Task::none(),
        }
    }

    /// Cards retain their board order; traverse stock focusable controls at either end.
    fn advance_card_focus(&mut self, reverse: bool) -> bool {
        let cards = calendar::card_order(self, calendar::now());
        let end = if reverse { cards.first() } else { cards.last() };
        if end.is_some() && self.calendar_focus.as_ref() == end {
            self.calendar_focus = None;
        } else {
            self.calendar_focus = next_focus(&cards, self.calendar_focus.as_ref(), reverse);
        }
        self.calendar_focus.is_some()
    }

    fn select_source(&mut self, source: Source) -> Task<Message> {
        if self.pending_local_consent.is_some() || self.pending_generation.is_some() {
            return Task::none();
        }
        self.local_status_request = self.local_status_request.wrapping_add(1);
        self.source = source;
        self.local_fit = None;
        if source == Source::Local {
            return self.local_fit_task(None, None, false);
        }
        Task::none()
    }

    fn select_model(&mut self, model: ModelOption) -> Task<Message> {
        if self.pending_local_consent.is_some()
            || self.pending_generation.is_some()
            || !VISION_MODELS.contains(&model)
        {
            return Task::none();
        }
        self.local_status_request = self.local_status_request.wrapping_add(1);
        self.model = model;
        self.local_fit = None;
        if self.source == Source::Local {
            return self.local_fit_task(None, None, false);
        }
        Task::none()
    }

    fn update_generation(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::SelectSource(source) => return self.select_source(source),
            Message::SelectModel(model) => return self.select_model(model),
            Message::ConfirmLocalInstall => return self.on_confirm_local_install(),
            Message::CancelLocalInstall => {
                self.pending_local_consent = None;
                self.local_status_request = self.local_status_request.wrapping_add(1);
            }
            Message::LocalFitFinished {
                request_id,
                model,
                selection,
                batch_selection,
                generate,
                result,
            } => {
                return self.on_local_fit_finished(
                    request_id,
                    model,
                    selection,
                    batch_selection,
                    generate,
                    result,
                );
            }
            Message::GenerationProgress(event) => return self.on_generation_progress(event),
            Message::GenerationFinished { uuid, result } => {
                return self.on_generation_finished(uuid, result);
            }
            _ => unreachable!("message routed to generation handler"),
        }
        Task::none()
    }

    fn update_metadata(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::SaveDraft(uuid) => self.save_draft(&uuid),
            Message::GenerateOne(uuid) => self.request_generation(uuid),
            Message::GenerateMarked => self.request_batch_generation(),
            Message::DescriptionAction { uuid, action } => self.on_description_action(uuid, action),
            Message::Edited { uuid, field, text } => self.on_edited(uuid, field, text),
            Message::SaveFinished { uuid, sent, result } => {
                self.on_save_finished(uuid, sent, result)
            }
            _ => unreachable!("message routed to metadata handler"),
        }
    }

    fn update_selection(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::SelectCell { key, selected } => return self.on_select_cell(key, selected),
            Message::SelectColumn { platform, selected } => {
                return self.change_platform_selection(None, platform.to_owned(), selected);
            }
            Message::PublishSelected => return self.on_publish_selected(),
            Message::CancelAfterCurrent | Message::CloseCancelPublish => self
                .publish_cancel
                .store(true, std::sync::atomic::Ordering::SeqCst),
            Message::CloseWait => {}
            Message::PublishFinished(run, completion) => {
                return self.on_publish_finished(run, completion);
            }
            _ => unreachable!("message routed to selection handler"),
        }
        Task::none()
    }

    fn update_options(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::OptionPriceChanged { uuid, value } => {
                self.on_option_price_changed(uuid, value)
            }
            Message::OptionTierChanged {
                uuid,
                value,
                selected,
            } => self.on_option_tier_changed(uuid, value, selected),
            Message::OptionGalleryChanged {
                uuid,
                value,
                selected,
            } => self.on_option_gallery_changed(uuid, value, selected),
            Message::SaveOptions(uuid) => self.save_options_task(uuid),
            Message::DiscardOptions(uuid) => {
                if !self.option_controls_locked(&uuid)
                    && self.publish_options.remove(&uuid).is_some()
                {
                    self.result = Some("Discarded unsaved DeviantArt options".into());
                }
                Task::none()
            }
            Message::OptionsSaved { uuid, result } => self.on_options_saved(uuid, result),
            _ => unreachable!("message routed to options handler"),
        }
    }

    fn on_reconcile_finished(
        &mut self,
        attempt_id: String,
        result: Result<(), String>,
    ) -> Task<Message> {
        self.busy = false;
        self.publish_locks = None;
        self.publish_attempts.clear();
        self.publish_result = Some(match result {
            Ok(()) => format!("Reconciled publish attempt {attempt_id}"),
            Err(error) => format!("Reconciliation refused; receipt retained: {error}"),
        });
        self.reload_task()
    }

    fn update_reconciliation(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::ReconcileUrlChanged { attempt_id, value } => {
                self.reconcile_urls.insert(attempt_id, value);
            }
            Message::ReconcileAttempt {
                attempt_id,
                outcome,
            } => return self.on_reconcile_attempt(attempt_id, outcome),
            Message::ReconcileFinished { attempt_id, result } => {
                return self.on_reconcile_finished(attempt_id, result);
            }
            Message::OpenActualUrl(url) => return self.on_open_actual_url(url),
            Message::UrlOpened { url, result } => {
                self.result = Some(match result {
                    Ok(()) => format!("Opened actual URL: {url}"),
                    Err(error) => format!("Could not open actual URL: {error}"),
                });
            }
            _ => unreachable!("message routed to reconciliation handler"),
        }
        Task::none()
    }

    fn search_path(&mut self, path: String) -> Task<Message> {
        if self.search_paths.contains(&path) {
            self.next_search_request();
            self.search_paths.retain(|p| p != &path);
        } else if self.application.store().config().publicable.contains(&path) {
            self.next_search_request();
            self.search_paths.push(path);
        }
        Task::none()
    }

    fn search_limit_changed(&mut self, limit: usize) {
        if [0, 25, 50, 75, 100].contains(&limit) && self.search_limit != limit {
            self.next_search_request();
            self.search_limit = limit;
        }
    }

    fn update_search(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::SearchLimit(limit) => {
                self.search_limit_changed(limit);
            }
            Message::SearchPath(path) => return self.search_path(path),
            Message::PromptQueryChanged(query) => {
                if self.prompt_query != query {
                    self.next_search_request();
                    self.prompt_query = query;
                }
            }
            Message::PromptLineageChanged(lineage) => {
                if self.prompt_lineage != lineage {
                    self.next_search_request();
                    self.prompt_lineage = lineage;
                }
            }
            Message::TogglePickPrompt(path) => toggle(&mut self.pick_prompts_open, path),
            Message::Search => return self.on_search(),
            _ => unreachable!("message routed to search handler"),
        }
        Task::none()
    }

    fn update_search_results(&mut self, message: Message) -> Task<Message> {
        let request_id = match &message {
            Message::SearchFinished { request_id, .. }
            | Message::PromptSearchFinished { request_id, .. } => Some(*request_id),
            _ => None,
        };
        if request_id.is_some_and(|request_id| !self.search_result_current(request_id)) {
            return Task::none();
        }
        match message {
            Message::SearchFinished { result, .. } => self.search_finished(result),
            Message::PromptSearchFinished { result, .. } => self.prompt_search_finished(result),
            Message::PromptMatchesFinished(matches) => {
                self.prompt_matches.extend(matches);
                Task::none()
            }
            _ => unreachable!("message routed to search results handler"),
        }
    }

    fn search_finished(&mut self, result: Result<Vec<Candidate>, String>) -> Task<Message> {
        match result {
            Ok(candidates) => self.on_search_finished_ready(candidates),
            Err(error) => {
                self.result = Some(format!("Search failed: {error}"));
                Task::none()
            }
        }
    }

    fn prompt_search_finished(&mut self, result: Result<SearchMatches, String>) -> Task<Message> {
        match result {
            Ok(matches) => self.on_prompt_search_finished_ready(matches),
            Err(error) => {
                self.result = Some(format!("Prompt search failed: {error}"));
                Task::none()
            }
        }
    }

    fn search_result_current(&self, request_id: u64) -> bool {
        request_id == self.search_request_id && self.search_authorized
    }

    fn on_preview_shown(&mut self, key: String, shown: bool) -> Task<Message> {
        if !shown {
            self.shown_previews.remove(&key);
            return Task::none();
        }
        self.shown_previews.insert(key);
        // Each loader takes only its own keys: candidate paths or Calendar cards.
        Task::batch([pick::preview_tasks(self), calendar::preview_tasks(self)])
    }

    fn update_viewer(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::OpenViewer { path, publication } => {
                let description = publication
                    .as_deref()
                    .and_then(|uuid| self.description_for(uuid))
                    .filter(|description| !description.trim().is_empty())
                    .map(str::to_owned);
                self.viewer = Some((path, description));
                iced::advanced::widget::operate(
                    iced::advanced::widget::operation::focusable::unfocus(),
                )
            }
            Message::CloseViewer => {
                self.viewer = None;
                Task::none()
            }
            Message::ViewerKey(key, modifiers, height) => {
                self.update_viewer_key(key, modifiers, height)
            }
            _ => Task::none(),
        }
    }

    fn update_viewer_key(
        &mut self,
        key: Named,
        modifiers: Modifiers,
        height: f32,
    ) -> Task<Message> {
        let Some((_, description)) = &self.viewer else {
            return Task::none();
        };
        if key == Named::Escape && modifiers.is_empty() {
            return self.update_viewer(Message::CloseViewer);
        }
        if description.is_none() {
            return Task::none();
        }
        style::scroll_viewer(key, modifiers, height)
    }

    fn description_for(&self, uuid: &str) -> Option<&str> {
        self.drafts
            .get(uuid)
            .map(Draft::description)
            .or_else(|| self.publication(uuid)?.get("description")?.as_str())
    }

    fn update_previews(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::CalendarPrepared(_, Ok(prepared)) => {
                self.calendar_preparing = false;
                self.calendar_prepared = true;
                self.calendar_error = None;
                self.calendar_previews.retain(|uuid, _| {
                    let old = self.calendar_artwork.get(uuid);
                    matches!(old, Some(Ok(_))) && old == prepared.artwork.get(uuid)
                });
                self.calendar_artwork = prepared.artwork;
                self.prompt_matches.extend(prepared.prompts);
                return calendar::preview_tasks(self);
            }
            Message::CalendarPrepared(_, Err(error)) => {
                self.calendar_preparing = false;
                self.calendar_prepared = true;
                self.calendar_error = Some(error);
                self.calendar_artwork.clear();
                self.calendar_previews.clear();
            }
            Message::CalendarPreviewFinished { uuid, result, .. } => {
                self.calendar_previews.insert(uuid, Some(result));
                return calendar::preview_tasks(self);
            }
            Message::SelectCalendarCard(uuid) => return self.select_calendar_card(uuid),
            // Each finished preview frees a slot: keep filling the on-screen placeholders.
            Message::PreviewFinished { source, result } => {
                self.previews.insert(source, Some(result));
                return pick::preview_tasks(self);
            }
            Message::PreviewShown { key, shown } => return self.on_preview_shown(key, shown),
            Message::OpenViewer { .. }
            | Message::CloseViewer
            | Message::ViewerWheel
            | Message::ViewerKey(..) => {
                return self.update_viewer(message);
            }
            _ => unreachable!("message routed to previews handler"),
        }
        Task::none()
    }

    fn select_calendar_card(&mut self, uuid: Option<String>) -> Task<Message> {
        if self.calendar_selected != uuid
            && let Some(current) = self.calendar_selected.as_deref()
        {
            let options_dirty = self.has_dirty_options(current);
            if options_dirty || self.drafts.get(current).is_some_and(Draft::is_dirty) {
                let metadata_saving = self.drafts.values().any(Draft::is_saving);
                if self.busy && !metadata_saving {
                    self.result =
                        Some("Wait for the current operation before leaving this card".into());
                    return Task::none();
                }
                let current = current.to_owned();
                self.pending_navigation = Some(Navigation::Panel(uuid));
                if options_dirty && !self.busy {
                    return self.save_options_task(current);
                }
                return self.continue_after_drafts();
            }
        }
        self.show_calendar_card(uuid)
    }

    fn show_calendar_card(&mut self, uuid: Option<String>) -> Task<Message> {
        let changed = self.calendar_selected != uuid;
        self.calendar_selected = uuid;
        let thumbnails = calendar::preview_tasks(self);
        if changed && self.calendar_selected.is_some() {
            Task::batch([
                thumbnails,
                iced::widget::operation::scroll_to(
                    calendar::PANEL_SCROLL,
                    iced::widget::scrollable::AbsoluteOffset::<f32>::default(),
                ),
            ])
        } else {
            thumbnails
        }
    }

    fn on_workflow_finished(
        &mut self,
        message: String,
        result: Result<(), String>,
        date_input: Option<(String, (String, String))>,
    ) -> Task<Message> {
        self.busy = false;
        match result {
            Ok(()) => {
                if let Some((uuid, input)) = date_input {
                    self.clear_saved_date_input(&uuid, &input);
                }
                self.result = Some(message);
                return self.reload_task();
            }
            Err(error) => self.result = Some(format!("{message}: {error}")),
        }
        Task::none()
    }

    fn clear_saved_date_input(&mut self, uuid: &str, input: &(String, String)) {
        if self.custom_dates.get(uuid) == Some(input) {
            self.custom_dates.remove(uuid);
        }
    }

    fn update_pick(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Pick(candidate) => return pick::pick_task(self, candidate),
            Message::PickFinished(Ok(())) => {
                self.busy = false;
                self.result = Some("Picked candidate".into());
                return self.reload_task();
            }
            Message::PickFinished(Err(error)) => {
                self.busy = false;
                self.result = Some(format!("Pick failed: {error}"));
            }
            Message::AskDelete(candidate) => {
                if self
                    .candidates
                    .iter()
                    .any(|authorized| authorized == &candidate)
                {
                    self.pending_delete = Some(candidate);
                }
            }
            Message::ConfirmDelete => return pick::delete_task(self),
            Message::CancelDelete => self.pending_delete = None,
            Message::WorkflowFinished {
                message,
                result,
                date_input,
            } => return self.on_workflow_finished(message, result, date_input),
            _ => unreachable!("message routed to pick handler"),
        }
        Task::none()
    }

    fn update_schedule(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::CustomDate { uuid, value } => {
                let initial = self
                    .publication(&uuid)
                    .map(|row| schedule::date_parts(self, row))
                    .unwrap_or_default();
                let (date, _) = self.custom_dates.entry(uuid).or_insert(initial);
                *date = value;
            }
            Message::CustomTime { uuid, value } => {
                let initial = self
                    .publication(&uuid)
                    .map(|row| schedule::date_parts(self, row))
                    .unwrap_or_default();
                let (_, time) = self.custom_dates.entry(uuid).or_insert(initial);
                *time = value;
            }
            Message::SaveCustomDate(uuid) => return schedule::custom_task(self, uuid),
            Message::PresetDate { uuid, profile } => {
                return schedule::date_task(self, uuid, workflow::DateEdit::Preset(profile));
            }
            Message::SetLock { uuid, locked } => {
                let edit = if locked {
                    workflow::DateEdit::Lock
                } else {
                    workflow::DateEdit::Unlock
                };
                return schedule::date_task(self, uuid, edit);
            }
            Message::Unschedule(uuid) => return calendar::unschedule(self, uuid),
            // Calendar drags edit dates too.
            message @ (Message::CalendarGrab(..)
            | Message::CalendarHover(..)
            | Message::CalendarDragMoved(..)
            | Message::CalendarAtEdge(..)
            | Message::CalendarAutoscroll
            | Message::CalendarDrop
            | Message::CalendarMoved(..)
            | Message::CalendarFrame(..)
            | Message::CalendarDrawn(..)) => return calendar::update_drag(self, message),
            _ => unreachable!("message routed to schedule handler"),
        }
        Task::none()
    }

    fn update_publication_delete(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::AskDeletePublication(uuid) if self.generation_blocked(&uuid) => {}
            Message::AskDeletePublication(uuid) => self.pending_publication_delete = Some(uuid),
            Message::ConfirmDeletePublication => return schedule::delete_task(self),
            Message::CancelDeletePublication => self.pending_publication_delete = None,
            Message::PublicationDeleted { uuid, result } => {
                if result.is_ok() {
                    // The confirmed deletion discards the row's unsaved input with it.
                    self.drafts.remove(&uuid);
                    self.description_editors.remove(&uuid);
                    self.custom_dates.remove(&uuid);
                    self.publish_options.remove(&uuid);
                }
                return self.on_workflow_finished("Deleted publication".into(), result, None);
            }
            _ => unreachable!("message routed to publication delete handler"),
        }
        Task::none()
    }

    /// Clean draft fields take the authoritative stored text, and drafts with nothing unsaved or
    /// in flight are dropped, so a reload never keeps showing an older presentation copy.
    fn rebase_drafts(&mut self, rows: &[Value]) {
        self.drafts.retain(|uuid, draft| {
            if let Some(row) = rows
                .iter()
                .find(|row| row.get("uuid").and_then(Value::as_str) == Some(uuid.as_str()))
            {
                let workflow::Metadata { title, description } = workflow::Metadata::of(row);
                draft.rebase(title, description);
            }
            draft.is_dirty() || draft.is_saving()
        });
    }

    fn on_load_finished_loaded(&mut self, Loaded { rows, missing }: Loaded) -> Task<Message> {
        self.rebase_drafts(&rows);
        pick::retain_offerable(&mut self.candidates, &rows, &missing);
        self.description_editors.retain(|uuid, _| {
            rows.iter()
                .any(|row| row.get("uuid").and_then(Value::as_str) == Some(uuid))
        });
        for row in &rows {
            let Some(uuid) = row.get("uuid").and_then(Value::as_str) else {
                continue;
            };
            let description = row.get("description").and_then(Value::as_str).unwrap_or("");
            let editor = self
                .description_editors
                .entry(uuid.to_owned())
                .or_insert_with(|| iced::widget::text_editor::Content::with_text(description));
            if !self
                .drafts
                .get(uuid)
                .is_some_and(|draft| draft.is_field_dirty(Field::Description))
            {
                *editor = iced::widget::text_editor::Content::with_text(description);
            }
        }
        self.publications = Some(rows);
        // The Calendar panel and focus follow their publication through a reload.
        for kept in [&mut self.calendar_selected, &mut self.calendar_focus] {
            if kept.as_deref().is_some_and(|uuid| {
                !self
                    .publications
                    .iter()
                    .flatten()
                    .any(|row| row.get("uuid").and_then(Value::as_str) == Some(uuid))
            }) {
                *kept = None;
            }
        }
        self.load_error = None;
        self.search_authorized = true;
        self.calendar_preparing = false;
        self.calendar_prepared = false;
        self.calendar_error = None;
        self.artwork_index = Default::default();
        let shown = match self.active_tab {
            Tab::Calendar => calendar::prepare_task(self),
            Tab::Pick => Task::none(),
        };
        // Candidates without a label (cleared by Refresh) resolve again, after its invalidation.
        Task::batch([shown, prompt_tasks(self)])
    }

    fn close_after_status_refresh(&mut self) -> Task<Message> {
        if self.pending_close {
            return self.continue_after_drafts();
        }
        Task::none()
    }

    fn on_publish_statuses_finished_ready(
        &mut self,
        attempts: Vec<AttemptStatus>,
    ) -> Task<Message> {
        self.publish_locks = Some(
            attempts
                .iter()
                .filter(|attempt| attempt.database_matches && attempt.blocks_retry())
                .map(|attempt| attempt.uuid.clone())
                .collect(),
        );
        self.publish_lock_error = None;
        self.publish_attempts = attempts;
        self.close_after_status_refresh()
    }

    fn on_publish_statuses_finished_failed(&mut self, error: String) -> Task<Message> {
        self.publish_locks = None;
        self.publish_lock_error = Some(error);
        self.publish_attempts.clear();
        self.close_after_status_refresh()
    }

    fn on_confirm_local_install(&mut self) -> Task<Message> {
        if let Some(consent) = self.pending_local_consent.take()
            && consent.request_id == self.local_status_request
            && self.source == Source::Local
            && self.model == consent.model
        {
            if let Some(batch_selection) = consent.batch_selection {
                if self.marked_generation_ids() == batch_selection {
                    return self.flush_then_generate(
                        consent.selection,
                        true,
                        Some(batch_selection),
                    );
                }
                self.pending_local_consent = None;
                self.result =
                    Some("Marked batch changed while local install consent was pending".into());
                return Task::none();
            } else {
                return self.flush_then_generate(consent.selection, true, None);
            }
        }
        Task::none()
    }

    fn local_fit_current(&self, request_id: u64, model: &ModelOption) -> bool {
        request_id == self.local_status_request
            && self.source == Source::Local
            && &self.model == model
    }

    fn on_local_fit_finished(
        &mut self,
        request_id: u64,
        model: ModelOption,
        selection: Option<String>,
        batch_selection: Option<Vec<String>>,
        generate: bool,
        result: Result<LocalStatus, String>,
    ) -> Task<Message> {
        if !self.local_fit_current(request_id, &model) {
            return Task::none();
        }
        match result {
            Ok(status) => {
                let needs_consent = crate::metadata::consent_required(&status);
                let can_generate = status.fit.fit && status.available;
                self.local_fit = Some(status);
                if generate && needs_consent {
                    self.pending_local_consent = Some(LocalInstallConsent {
                        request_id,
                        model,
                        selection,
                        batch_selection,
                    });
                } else if generate && can_generate {
                    return self.flush_then_generate(selection, false, batch_selection);
                }
            }
            Err(error) => {
                self.local_fit = None;
                self.result = Some(format!("Could not assess local model fit: {error}"));
            }
        }
        Task::none()
    }

    fn on_generation_progress(&mut self, event: BatchEvent) -> Task<Message> {
        let Some(BatchProgress::Running {
            ids,
            active,
            done,
            failed,
        }) = &mut self.batch
        else {
            return Task::none();
        };
        match event {
            BatchEvent::Admitted(admitted) => {
                for id in ids.iter().filter(|id| !admitted.contains(id)) {
                    self.generation_states.remove(id);
                }
                for id in &admitted {
                    self.generation_states
                        .insert(id.clone(), GenerationState::Queued);
                }
                *ids = admitted;
            }
            BatchEvent::Started(uuid) => {
                *active = ids.iter().position(|id| *id == uuid);
                self.generation_states
                    .insert(uuid, GenerationState::Generating);
            }
            BatchEvent::Finished(record) => {
                let state = match record.error {
                    Some(error) => {
                        *failed += 1;
                        GenerationState::Failed(error)
                    }
                    None => {
                        *done += 1;
                        GenerationState::Generated
                    }
                };
                self.generation_states.insert(record.uuid, state);
                return self.reload_task();
            }
        }
        Task::none()
    }

    /// Ends a run, touching only the cards it covered: a single generation's card, or the
    /// batch's admitted cards, whose unfinished ones lose their state when the batch aborts.
    fn on_generation_finished(
        &mut self,
        uuid: Option<String>,
        result: Result<(), String>,
    ) -> Task<Message> {
        if let Some(uuid) = uuid {
            let state = match result {
                Ok(()) => GenerationState::Generated,
                Err(error) => GenerationState::Failed(error),
            };
            self.generation_states.insert(uuid, state);
        } else if let Some(BatchProgress::Running {
            ids, done, failed, ..
        }) = self.batch.take()
        {
            for id in &ids {
                if self.generation_busy(id) {
                    self.generation_states.remove(id);
                }
            }
            self.batch = Some(match result {
                Ok(()) => BatchProgress::Finished {
                    ids,
                    succeeded: done,
                    failed,
                },
                Err(error) => BatchProgress::Failed(error),
            });
        }
        self.busy = false;
        self.reload_task()
    }

    fn on_description_action(
        &mut self,
        uuid: String,
        action: iced::widget::text_editor::Action,
    ) -> Task<Message> {
        if self.generation_busy(&uuid) {
            if action.is_edit() {
                self.result = Some(WAIT_FOR_GENERATION.into());
            }
            return Task::none();
        }
        let Some(editor) = self.description_editors.get_mut(&uuid) else {
            return Task::none();
        };
        let changed = action.is_edit();
        editor.perform(action);
        if !changed {
            return Task::none();
        }
        let text = editor.text();
        self.update(Message::Edited {
            uuid,
            field: Field::Description,
            text,
        })
    }

    fn on_edited(&mut self, uuid: String, field: Field, text: String) -> Task<Message> {
        if self.generation_blocked(&uuid) {
            return Task::none();
        }
        let current = self
            .drafts
            .get(&uuid)
            .map(|draft| (draft.title().to_owned(), draft.description().to_owned()))
            .or_else(|| {
                let saved = workflow::Metadata::of(self.publication(&uuid)?);
                Some((saved.title, saved.description))
            });
        if let Some((title, description)) = current {
            let draft = self
                .drafts
                .entry(uuid)
                .or_insert_with(|| Draft::new(title, description));
            draft.edit(field, text, self.started.elapsed().as_millis() as u64);
        }
        Task::none()
    }

    fn draft_action_pending(&self) -> bool {
        self.pending_navigation.is_some() || self.pending_publish || self.pending_close
    }

    fn continue_after_drafts(&mut self) -> Task<Message> {
        // Metadata can become dirty while options are saving. Check both draft types again
        // after each completion before resuming the requested action.
        if self.busy {
            return Task::none();
        }
        if self.any_dirty() {
            return self.save_next_dirty();
        }
        if self.draft_action_pending() && self.publish_options.values().any(|options| options.dirty)
        {
            return self.save_next_options();
        }
        if let Some(destination) = self.pending_navigation.take() {
            return self.finish_navigation(destination);
        }
        if self.pending_publish {
            self.pending_publish = false;
            return self.publish_selected_task();
        }
        if self.pending_close {
            return self.close_now();
        }
        Task::none()
    }

    fn on_save_finished(
        &mut self,
        uuid: String,
        sent: SentDraft,
        result: Result<(), String>,
    ) -> Task<Message> {
        // The store now holds exactly the sent text: patch the row rather than reload, which
        // would move a clean editor's cursor, reload thumbnails and end the move markers.
        if result.is_ok()
            && let Some(row) = (self.publications.iter_mut().flatten())
                .find(|row| row.get("uuid").and_then(Value::as_str) == Some(&uuid))
        {
            for (key, field) in [("title", &sent.title), ("description", &sent.description)] {
                if let Some(field) = field {
                    row[key] = field.text.clone().into();
                }
            }
        }
        if let Some(draft) = self.drafts.get_mut(&uuid) {
            match result {
                Ok(()) => {
                    draft.saved(&sent);
                    self.result = Some(format!("Saved metadata for {uuid}"));
                }
                Err(error) => {
                    draft.failed(&sent);
                    self.result = Some(format!("Save failed for {uuid}: {error}"));
                    self.pending_navigation = None;
                    self.pending_publish = false;
                    self.pending_generation = None;
                    self.pending_generation_batch = None;
                    self.pending_close = false;
                    self.busy = false;
                    return Task::none();
                }
            }
        }
        self.continue_after_metadata_save()
    }

    fn continue_after_metadata_save(&mut self) -> Task<Message> {
        self.busy = false;
        if self.drafts.values().any(Draft::is_saving) {
            return Task::none();
        }
        if self.any_dirty() {
            return self.save_next_dirty();
        }
        if let Some(uuid) = self.pending_generation.take() {
            let install = std::mem::take(&mut self.pending_generation_install);
            let batch = self.pending_generation_batch.take();
            return self.start_generation((!uuid.is_empty()).then_some(uuid), install, batch);
        }
        self.continue_after_drafts()
    }

    fn on_select_cell(&mut self, key: String, selected: bool) -> Task<Message> {
        let Some((uuid, platform)) = key.rsplit_once(':') else {
            return Task::none();
        };
        self.change_platform_selection(Some(uuid.to_owned()), platform.to_owned(), selected)
    }

    fn publish_admission_error(&self) -> Option<&str> {
        if self.publish_active {
            Some("Publishing is already active")
        } else if self.busy {
            Some("Another operation is in progress")
        } else if self.publish_locks.is_none() || self.publish_lock_error.is_some() {
            Some(
                self.publish_lock_error
                    .as_deref()
                    .unwrap_or("Checking unresolved publish attempts"),
            )
        } else if self.unresolved_publish_attempts().next().is_some()
            || self
                .publish_locks
                .as_ref()
                .is_some_and(|locks| !locks.is_empty())
        {
            Some("Reconcile unresolved attempts before retrying")
        } else if !self
            .publications
            .as_deref()
            .unwrap_or_default()
            .iter()
            .any(|row| publish::checked_deviantart(self.application.store().config(), row))
        {
            Some("No pending registered deliveries selected")
        } else {
            None
        }
    }

    fn publish_disabled(&self) -> bool {
        self.publish_admission_error().is_some()
    }

    fn on_publish_selected(&mut self) -> Task<Message> {
        self.publish_skips.clear();
        if let Some(error) = self.publish_admission_error() {
            self.publish_result = Some(error.to_owned());
            return Task::none();
        }
        if self.any_dirty() {
            self.pending_publish = true;
            return self.save_next_dirty();
        }
        if self.publish_options.values().any(|options| options.dirty) {
            self.pending_publish = true;
            return self.save_next_options();
        }
        self.publish_selected_task()
    }

    fn on_publish_finished(&mut self, run: u64, completion: PublishCompletion) -> Task<Message> {
        // Only the active run's first completion ends its lease; a duplicate changes nothing.
        if !self.publish_active || run != self.publish_run {
            return Task::none();
        }
        self.publish_active = false;
        self.publish_diagnostic = completion.diagnostics;
        match completion.result {
            Ok(report) => {
                self.publish_outcomes = report
                    .outcomes
                    .iter()
                    .cloned()
                    .map(|outcome| (outcome.cell.clone(), outcome))
                    .collect();
                self.publish_result = Some(format!(
                    "Published {}; failed {}; unknown {}; unattempted{}{}",
                    report.published,
                    report.failed,
                    report.unknown,
                    report.unattempted,
                    report
                        .error
                        .map(|error| format!(" — {error}"))
                        .unwrap_or_default()
                ));
            }
            Err(error) => {
                self.publish_result = Some(format!("Publishing stopped: {error}"));
            }
        }
        self.publish_locks = None;
        self.publish_lock_error = Some("Refreshing publication and receipt state".into());
        self.reload_task()
    }

    fn on_option_price_changed(&mut self, uuid: String, value: String) -> Task<Message> {
        if self.options_locked(&uuid) {
            return Task::none();
        }
        self.ensure_publish_options(&uuid);
        if let Some(options) = self.publish_options.get_mut(&uuid) {
            options.price = value;
            options.dirty = true;
            options.error = None;
        }
        Task::none()
    }

    fn on_option_tier_changed(
        &mut self,
        uuid: String,
        value: String,
        selected: bool,
    ) -> Task<Message> {
        if self.options_locked(&uuid) || !self.application.store().config().tiers.contains(&value) {
            return Task::none();
        }
        self.ensure_publish_options(&uuid);
        if let Some(options) = self.publish_options.get_mut(&uuid) {
            set_option(&mut options.tiers, value, selected);
            options.dirty = true;
            options.error = None;
        }
        Task::none()
    }

    fn on_option_gallery_changed(
        &mut self,
        uuid: String,
        value: String,
        selected: bool,
    ) -> Task<Message> {
        if self.options_locked(&uuid)
            || !self.application.store().config().galleries.contains(&value)
        {
            return Task::none();
        }
        self.ensure_publish_options(&uuid);
        if let Some(options) = self.publish_options.get_mut(&uuid) {
            set_option(&mut options.galleries, value, selected);
            options.dirty = true;
            options.error = None;
        }
        Task::none()
    }

    fn on_options_saved(&mut self, uuid: String, result: Result<(), String>) -> Task<Message> {
        self.busy = false;
        if let Some(options) = self.publish_options.get_mut(&uuid) {
            match result {
                Ok(()) => {
                    let saved = options.validated();
                    self.publish_options.remove(&uuid);
                    if let Ok(saved) = saved {
                        self.remember_saved_options(&uuid, saved);
                    }
                    self.result = Some(format!("Saved publishing options for {uuid}"));
                }
                Err(error) => {
                    options.error = Some(error.clone());
                    self.result = Some(format!("Publishing options were not saved: {error}"));
                    self.pending_publish = false;
                    self.pending_navigation = None;
                    self.pending_close = false;
                    return Task::none();
                }
            }
        }
        if self.draft_action_pending() {
            return self.continue_after_drafts();
        }
        if self.publish_options.values().any(|options| options.dirty) {
            return self.save_next_options();
        }
        self.reload_task()
    }

    // Keep options current even if a subsequent metadata save fails before the reload.
    fn remember_saved_options(&mut self, uuid: &str, saved: workflow::PlatformOptions) {
        let pending = self
            .publications
            .iter_mut()
            .flatten()
            .find(|row| row["uuid"].as_str() == Some(uuid))
            .and_then(|row| row.get_mut("apparitions")?.as_array_mut())
            .and_then(|entries| {
                entries.iter_mut().find(|entry| {
                    entry["platformName"] == "deviantart" && entry["state"] == "unpublished"
                })
            });
        if let Some(entry) = pending {
            workflow::apply_options(entry, saved);
        }
    }

    fn on_reconcile_attempt(
        &mut self,
        attempt_id: String,
        outcome: ReconcileOutcome,
    ) -> Task<Message> {
        if self.publish_active || self.busy {
            return Task::done(Message::ReconcileFinished {
                attempt_id,
                result: Err("reconciliation is busy".into()),
            });
        }
        if !self
            .publish_attempts
            .iter()
            .any(|attempt| attempt.attempt_id == attempt_id && attempt.blocks_retry())
        {
            return Task::done(Message::ReconcileFinished {
                attempt_id,
                result: Err("publish attempt is no longer unresolved".into()),
            });
        }
        self.busy = true;
        self.publish_result = Some("Reconciling the verified publishing outcome…".into());
        let application = self.application.clone();
        let reconcile_id = attempt_id.clone();
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || {
                    let journal = crate::publish_journal::PublishJournal::new(
                        &application.store().paths().data_dir,
                    )?;
                    journal.reconcile(application.store(), &reconcile_id, outcome)
                })
                .await
                .unwrap_or_else(|error| Err(crate::error::Error::Config(error.to_string())))
                .map_err(|error| error.to_string())
            },
            move |result| Message::ReconcileFinished { attempt_id, result },
        )
    }

    fn on_open_actual_url(&mut self, url: String) -> Task<Message> {
        let opener = self.url_opener;
        let application = self.application.clone();
        let result_url = url.clone();
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || {
                    let rows = application
                        .store()
                        .read()
                        .map_err(|error| error.to_string())?;
                    calendar::open_stored_actual_url_with(&rows, &url, opener)
                })
                .await
                .unwrap_or_else(|error| Err(format!("could not open actual URL: {error}")))
            },
            move |result| Message::UrlOpened {
                url: result_url,
                result,
            },
        )
    }

    fn on_close_requested(&mut self) -> Task<Message> {
        if self.publish_active {
            return self.close_now();
        }
        if self.any_dirty() {
            self.pending_close = true;
            self.result = Some("Saving drafts before close…".into());
            return self.continue_after_drafts();
        }
        if self.publish_options.values().any(|options| options.dirty) {
            self.pending_close = true;
            return self.continue_after_drafts();
        }
        self.close_now()
    }

    fn on_search(&mut self) -> Task<Message> {
        if self.search_authorized {
            let request_id = self.next_search_request();
            if self.prompt_archive.is_some()
                && (!self.prompt_query.trim().is_empty() || !self.prompt_lineage.trim().is_empty())
            {
                return pick::prompt_search_task(self, request_id);
            }
            return pick::search_task(self, request_id);
        }
        Task::none()
    }

    fn on_search_finished_ready(&mut self, candidates: Vec<Candidate>) -> Task<Message> {
        self.prompt_search = None;
        self.set_candidates(candidates);
        self.result = Some(
            if self.candidates.len() == self.search_limit && self.search_limit > 0 {
                format!(
                    "Found at least {} candidates; search limit reached",
                    self.search_limit
                )
            } else {
                format!("Found {} candidates", self.candidates.len())
            },
        );
        Task::batch([pick::preview_tasks(self), prompt_tasks(self)])
    }

    fn on_prompt_search_finished_ready(&mut self, matches: SearchMatches) -> Task<Message> {
        let candidates = matches
            .exact
            .iter()
            .chain(&matches.maybe)
            .cloned()
            .collect();
        let summary = format!(
            "Prompt search: {} exact, {} lineage hints; {} nearest prompts skipped{}",
            matches.exact.len(),
            matches.maybe.len(),
            matches.skipped,
            if matches.truncated {
                "; results capped, narrow the query or lineage"
            } else {
                ""
            }
        );
        self.prompt_search = Some(matches);
        self.set_candidates(candidates);
        self.result = Some(summary);
        Task::batch([pick::preview_tasks(self), prompt_tasks(self)])
    }

    fn set_candidates(&mut self, candidates: Vec<Candidate>) {
        self.candidates = candidates;
        self.pending_delete = None;
        self.previews.clear();
    }

    fn navigate(&mut self, tab: Tab, remember_scroll: bool) -> Task<Message> {
        if tab == self.active_tab {
            return Task::none();
        }
        if self.any_dirty() {
            self.pending_navigation = Some(Navigation::Tab(tab));
            return self.save_next_dirty();
        }
        if self.publish_options.values().any(|options| options.dirty) {
            self.pending_navigation = Some(Navigation::Tab(tab));
            return self.save_next_options();
        }
        if remember_scroll {
            return self.finish_navigation(Navigation::Tab(tab));
        }
        self.activate_tab(tab)
    }

    fn finish_navigation(&mut self, destination: Navigation) -> Task<Message> {
        match destination {
            // Only sample when ready to leave: users can scroll during a save, and a failed
            // save must cancel navigation. Chain so a missing list doesn't trap the user.
            Navigation::Tab(tab) => self
                .active_tab
                .remember_scroll()
                .chain(Task::done(Message::Navigate(tab))),
            Navigation::Panel(uuid) => self.show_calendar_card(uuid),
        }
    }

    fn activate_tab(&mut self, tab: Tab) -> Task<Message> {
        calendar::end_glide(self);
        self.active_tab = tab;
        // The new tab's placeholders report themselves; the old tab's never report hiding.
        self.shown_previews.clear();
        let first_calendar = tab == Tab::Calendar && !self.scroll_offsets.contains_key(&tab);
        let offset = self.scroll_offsets.get(&tab).copied().unwrap_or_default();
        let scroll = iced::widget::operation::scroll_to(tab.scroll_id(), offset);
        match tab {
            Tab::Calendar if first_calendar => Task::batch([
                calendar::prepare_task(self),
                scroll,
                calendar::today_week_offset().then(|y| {
                    let offset = iced::widget::scrollable::AbsoluteOffset { x: 0.0, y };
                    // Mark the first opening even if the user never scrolls.
                    Task::batch([
                        iced::widget::operation::scroll_to(Tab::Calendar.scroll_id(), offset),
                        Task::done(Message::Scrolled(Tab::Calendar, offset)),
                    ])
                }),
            ]),
            Tab::Calendar => Task::batch([calendar::prepare_task(self), scroll]),
            _ => scroll,
        }
    }

    fn change_platform_selection(
        &mut self,
        uuid: Option<String>,
        platform: String,
        selected: bool,
    ) -> Task<Message> {
        if self.selection_locked(uuid.as_deref()) {
            self.publish_result = Some("Platform selection is locked by an active operation, unavailable publish status, or an unresolved attempt".into());
            return Task::none();
        }
        let dirty_options = self.dirty_option_ids();
        let application = self.application.clone();
        self.busy = true;
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || {
                    application.mutate(uuid.as_deref(), |store| {
                        workflow::select_guarded(
                            store,
                            uuid.as_deref(),
                            &platform,
                            selected,
                            &dirty_options,
                        )
                    })
                })
                .await
                .unwrap_or_else(|error| Err(crate::error::Error::Config(error.to_string())))
                .map_err(|error| error.to_string())
            },
            |result| Message::WorkflowFinished {
                message: if result.is_ok() {
                    "Saved platform selection"
                } else {
                    "Could not save platform selection"
                }
                .into(),
                result,
                date_input: None,
            },
        )
    }

    fn has_dirty_options(&self, uuid: &str) -> bool {
        self.publish_options
            .get(uuid)
            .is_some_and(|options| options.dirty)
    }

    fn dirty_option_ids(&self) -> HashSet<String> {
        self.publish_options
            .iter()
            .filter(|(_, options)| options.dirty)
            .map(|(uuid, _)| uuid.clone())
            .collect()
    }

    fn selection_locked(&self, uuid: Option<&str>) -> bool {
        self.busy
            || self.publish_active
            || self.publish_locks.is_none()
            || self.publish_lock_error.is_some()
            || uuid.is_some_and(|uuid| {
                self.publish_locks
                    .as_ref()
                    .is_some_and(|locks| locks.contains(uuid))
            })
    }

    fn option_controls_locked(&self, uuid: &str) -> bool {
        // A date save can reset profile defaults. Do not edit a draft from its old rows.
        self.rows_generation != self.load_generation || self.selection_locked(Some(uuid))
    }

    fn options_locked(&self, uuid: &str) -> bool {
        self.option_controls_locked(uuid)
            || !self.publication(uuid).is_some_and(|row| {
                matches!(
                    publish::delivery(self.application.store().config(), row, "deviantart"),
                    publish::Delivery::Pending(Some(_))
                )
            })
    }

    fn ensure_publish_options(&mut self, uuid: &str) {
        if self.publish_options.contains_key(uuid) {
            return;
        }
        let Some(row) = self.publication(uuid) else {
            return;
        };
        let apparition = row
            .get("apparitions")
            .and_then(Value::as_array)
            .and_then(|apps| {
                apps.iter().find(|app| {
                    app.get("platformName").and_then(Value::as_str) == Some("deviantart")
                })
            });
        let draft = PublishOptionsDraft {
            price: apparition
                .and_then(|app| app.get("priceIfNotFree"))
                .and_then(Value::as_f64)
                .map(|price| price.to_string())
                .unwrap_or_default(),
            tiers: apparition
                .and_then(|app| app.get("tiers"))
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
            galleries: apparition
                .and_then(|app| app.get("galleries"))
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
            dirty: false,
            error: None,
        };
        self.publish_options.insert(uuid.to_owned(), draft);
    }

    fn save_next_options(&mut self) -> Task<Message> {
        let uuid = self
            .publish_options
            .iter()
            .find(|(_, options)| options.dirty)
            .map(|(uuid, _)| uuid.clone());
        uuid.map(|uuid| self.save_options_task(uuid))
            .unwrap_or_else(Task::none)
    }

    fn mark_options_save_error(&mut self, uuid: &str, error: &str) {
        if let Some(options) = self.publish_options.get_mut(uuid) {
            options.error = Some(error.into());
        }
        self.pending_publish = false;
        self.pending_navigation = None;
    }

    fn options_save_error(&mut self, uuid: String, error: String) -> Task<Message> {
        self.mark_options_save_error(&uuid, &error);
        Task::done(Message::OptionsSaved {
            uuid,
            result: Err(error),
        })
    }

    fn options_lock_error(&self, uuid: &str) -> Option<String> {
        if self.publish_locks.is_none() || self.publish_lock_error.is_some() {
            return Some(
                self.publish_lock_error
                    .clone()
                    .unwrap_or_else(|| "Checking unresolved publish attempts".into()),
            );
        }
        self.publish_locks
            .as_ref()
            .is_some_and(|locks| locks.contains(uuid))
            .then(|| "Unresolved publish attempt must be reconciled before editing options".into())
    }

    fn save_options_task(&mut self, uuid: String) -> Task<Message> {
        if self.busy {
            self.mark_options_save_error(&uuid, "Another operation is in progress");
            return Task::none();
        }
        if self.publish_active {
            return self.options_save_error(uuid, "Publishing options are busy".into());
        }
        let Some(options) = self.publish_options.get(&uuid) else {
            return Task::none();
        };
        if !options.dirty {
            return Task::none();
        }
        let options = match options.validated() {
            Ok(options) => options,
            Err(error) => return self.options_save_error(uuid, error),
        };
        if let Some(error) = self.options_lock_error(&uuid) {
            return self.options_save_error(uuid, error);
        }
        self.busy = true;
        let application = self.application.clone();
        let save_uuid = uuid.clone();
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || {
                    application.mutate(Some(&save_uuid), |store| {
                        crate::workflow::save_options(store, &save_uuid, options)
                    })
                })
                .await
                .unwrap_or_else(|error| Err(crate::error::Error::Config(error.to_string())))
                .map_err(|error| error.to_string())
            },
            move |result| Message::OptionsSaved { uuid, result },
        )
    }

    fn publish_selected_task(&mut self) -> Task<Message> {
        if let Some(error) = self.publish_admission_error() {
            self.publish_result = Some(error.to_owned());
            return Task::none();
        }
        let rows = self.publications.as_deref().unwrap_or_default();
        let config = self.application.store().config();
        self.publish_skips = rows
            .iter()
            .filter_map(|row| publish::skip_line(config, row))
            .collect();
        let cells: Vec<_> = self
            .ready_deviantart()
            .map(|uuid| PublishCell {
                uuid: uuid.to_owned(),
                platform: "deviantart".into(),
            })
            .collect();
        if cells.is_empty() {
            // Nothing checked is ready: the skip lines alone answer the press.
            self.publish_result = None;
            self.publish_diagnostic = None;
            return Task::none();
        }
        self.publish_cancel
            .store(false, std::sync::atomic::Ordering::SeqCst);
        self.publish_active = true;
        self.publish_run = self.publish_run.wrapping_add(1);
        let run = self.publish_run;
        self.publish_outcomes.clear();
        self.publish_diagnostic = None;
        let application = self.application.clone();
        let cancel = self.publish_cancel.clone();
        Task::perform(
            async move {
                application
                    .publish_selected_with_diagnostics(cells, cancel)
                    .await
            },
            move |completion| Message::PublishFinished(run, completion),
        )
    }

    fn autosave_due(&mut self) -> Task<Message> {
        if self.busy {
            return Task::none();
        }
        let now = self.started.elapsed().as_millis() as u64;
        if let Some((uuid, sent)) = self
            .drafts
            .iter_mut()
            .find_map(|(uuid, draft)| draft.due(now).then(|| (uuid.clone(), draft.begin_save())))
        {
            return self.save_task(uuid, sent);
        }
        Task::none()
    }

    fn save_next_dirty(&mut self) -> Task<Message> {
        if self.busy {
            return Task::none();
        }
        if let Some((uuid, sent)) = self.drafts.iter_mut().find_map(|(uuid, draft)| {
            (draft.is_dirty() && !draft.is_saving()).then(|| (uuid.clone(), draft.begin_save()))
        }) {
            return self.save_task(uuid, sent);
        }
        Task::none()
    }

    fn save_task(&mut self, uuid: String, sent: SentDraft) -> Task<Message> {
        self.busy = true;
        let application = self.application.clone();
        let patch = MetadataPatch {
            title: sent.title.as_ref().map(|field| field.text.clone()),
            description: sent.description.as_ref().map(|field| field.text.clone()),
        };
        let save_uuid = uuid.clone();
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || {
                    application
                        .mutate(Some(&save_uuid), |store| {
                            workflow::save_metadata(store, &save_uuid, &patch)
                        })
                        .map_err(|error| error.to_string())
                })
                .await
                .unwrap_or_else(|error| Err(format!("Could not save metadata: {error}")))
            },
            move |result| Message::SaveFinished { uuid, sent, result },
        )
    }

    /// The user's Save draft, refused on a card whose generation is queued or running.
    fn save_draft(&mut self, uuid: &str) -> Task<Message> {
        if self.generation_blocked(uuid) {
            return Task::none();
        }
        self.save_uuid(uuid)
    }

    fn save_uuid(&mut self, uuid: &str) -> Task<Message> {
        if self.generation_busy(uuid) {
            return Task::none();
        }
        let Some(draft) = self.drafts.get_mut(uuid) else {
            return Task::none();
        };
        // One flush per draft: its completion saves any newer revision, so the newest lands last.
        if !draft.is_dirty() || draft.is_saving() {
            return Task::none();
        }
        let sent = draft.begin_save();
        self.save_task(uuid.to_owned(), sent)
    }

    fn request_generation(&mut self, uuid: String) -> Task<Message> {
        if self.pending_local_consent.is_some() || self.generation_blocked(&uuid) {
            return Task::none();
        }
        if self.source == Source::Local {
            return self.local_fit_task(Some(uuid), None, true);
        }
        if self.drafts.get(&uuid).is_some_and(Draft::is_dirty) {
            self.pending_generation_install = false;
            self.pending_generation = Some(uuid.clone());
            return self.save_uuid(&uuid);
        }
        self.start_generation(Some(uuid), false, None)
    }

    fn request_batch_generation(&mut self) -> Task<Message> {
        if matches!(self.batch, Some(BatchProgress::Running { .. })) {
            self.result = Some("A batch generation is already running".into());
            return Task::none();
        }
        if self.pending_local_consent.is_some() {
            return Task::none();
        }
        let ids = self.marked_generation_ids();
        if ids.is_empty() {
            return Task::none();
        }
        if self.source == Source::Local {
            return self.local_fit_task(None, Some(ids), true);
        }
        if ids
            .iter()
            .any(|id| self.drafts.get(id).is_some_and(Draft::is_dirty))
        {
            self.pending_generation_install = false;
            self.pending_generation = Some(String::new());
            return self.save_next_dirty();
        }
        self.start_generation(None, false, None)
    }

    fn marked_generation_ids(&self) -> Vec<String> {
        self.publications
            .as_deref()
            .unwrap_or_default()
            .iter()
            .filter(|row| crate::model::needs_generation(row))
            .filter_map(|row| row.get("uuid").and_then(Value::as_str).map(str::to_owned))
            .collect()
    }

    fn local_fit_task(
        &mut self,
        selection: Option<String>,
        batch_selection: Option<Vec<String>>,
        generate: bool,
    ) -> Task<Message> {
        self.local_status_request = self.local_status_request.wrapping_add(1);
        let request_id = self.local_status_request;
        let application = self.application.clone();
        let model = self.model.clone();
        let message_model = model.clone();
        let timeout = self._options.ai_timeout;
        Task::perform(
            async move {
                application
                    .local_status(&model, timeout)
                    .await
                    .map_err(|e| e.to_string())
            },
            move |result| Message::LocalFitFinished {
                request_id,
                model: message_model,
                selection,
                batch_selection,
                generate,
                result,
            },
        )
    }

    fn flush_then_generate(
        &mut self,
        selection: Option<String>,
        install_missing: bool,
        batch_selection: Option<Vec<String>>,
    ) -> Task<Message> {
        if let Some(uuid) = selection.as_deref() {
            if self.drafts.get(uuid).is_some_and(Draft::is_dirty) {
                self.pending_generation = Some(uuid.to_owned());
                self.pending_generation_install = install_missing;
                self.pending_generation_batch = batch_selection;
                return self.save_uuid(uuid);
            }
        } else if self.any_dirty() {
            self.pending_generation = Some(String::new());
            self.pending_generation_install = install_missing;
            self.pending_generation_batch = batch_selection;
            return self.save_next_dirty();
        }
        self.start_generation(selection, install_missing, batch_selection)
    }

    fn start_generation(
        &mut self,
        selection: Option<String>,
        install_missing: bool,
        batch_selection: Option<Vec<String>>,
    ) -> Task<Message> {
        let request = GenerationRequest {
            source: self.source,
            model: self.model.clone(),
            timeout: self._options.ai_timeout,
            install_missing,
        };
        let application = self.application.clone();
        self.busy = true;
        if let Some(uuid) = selection {
            self.generation_states
                .insert(uuid.clone(), GenerationState::Generating);
            let completion_uuid = uuid.clone();
            return Task::perform(
                async move {
                    application
                        .generate_one(&uuid, request)
                        .await
                        .map(|_| ())
                        .map_err(|error| error.to_string())
                },
                move |result| Message::GenerationFinished {
                    uuid: Some(completion_uuid),
                    result,
                },
            );
        }
        // Cards another run holds keep their state; admission narrows the rest to the batch.
        let ids: Vec<String> = self
            .marked_generation_ids()
            .into_iter()
            .filter(|id| !self.generation_busy(id))
            .collect();
        for id in &ids {
            self.generation_states
                .insert(id.clone(), GenerationState::Queued);
        }
        self.batch = Some(BatchProgress::Running {
            ids,
            active: None,
            done: 0,
            failed: 0,
        });
        Task::run(
            iced::stream::channel(1, async move |mut output| {
                use iced::futures::{SinkExt, StreamExt, channel::mpsc};
                let (events, mut received) = mpsc::unbounded();
                let generation = application.generate_marked_with_events(
                    &request,
                    batch_selection.as_deref(),
                    move |event| {
                        let _ = events.unbounded_send(event);
                    },
                );
                // The callback's sender drops with the finished generation, ending `forward`.
                let forward = async {
                    while let Some(event) = received.next().await {
                        let _ = output.send(Message::GenerationProgress(event)).await;
                    }
                };
                let (result, ()) = iced::futures::join!(generation, forward);
                let _ = output
                    .send(Message::GenerationFinished {
                        uuid: None,
                        result: result.map(|_| ()).map_err(|error| error.to_string()),
                    })
                    .await;
            }),
            std::convert::identity,
        )
    }

    fn any_dirty(&self) -> bool {
        self.drafts.values().any(Draft::is_dirty)
    }

    fn publication(&self, uuid: &str) -> Option<&Value> {
        self.publications
            .as_ref()?
            .iter()
            .find(|row| row.get("uuid").and_then(Value::as_str) == Some(uuid))
    }

    fn subscription(&self) -> Subscription<Message> {
        let ticks = if !self.busy
            && self
                .drafts
                .values()
                .any(|draft| draft.pending_edit_ms().is_some())
        {
            iced::time::every(Duration::from_millis(50))
        } else if self.active_tab == Tab::Calendar {
            // Calendar's days, slots and past cards depend on the clock, in whole seconds.
            iced::time::every(Duration::from_secs(1))
        } else {
            Subscription::none()
        };
        Subscription::batch([
            ticks.map(|_| Message::Tick),
            iced::window::close_requests().map(|_| Message::CloseRequested),
            iced::window::resize_events().map(|(_, size)| Message::WindowResized(size.width)),
            if self.viewer.is_none() && self.active_tab == Tab::Calendar {
                iced::event::listen_with(calendar_keyboard_event)
            } else {
                Subscription::none()
            },
            calendar::drag_subscription(self),
            calendar::glide_subscription(self),
        ])
    }

    fn loaded_view(&self) -> Element<'_, Message> {
        let mut header = row![text("Publish next").font(style::BOLD)]
            .spacing(8)
            .align_y(iced::Alignment::Center);
        for (tab, label) in Tab::ALL {
            let label = if tab == Tab::Pick {
                format!("{label} ({})", self.candidates.len())
            } else {
                label.to_owned()
            };
            let control = button(text(label)).style(style::tab(tab == self.active_tab));
            header = header.push(if tab == self.active_tab {
                control
            } else {
                control.on_press(Message::TabPressed(tab))
            });
        }
        if let Some(result) = &self.result {
            header = header.push(text(result));
        }
        let mut content = column![match self.active_tab {
            Tab::Pick => pick::view(self),
            Tab::Calendar => calendar::view(self),
        }]
        .spacing(16)
        .height(Length::Fill);
        if self.pending_close && self.publish_active {
            content = content.push(text("Publishing remains active until its durable outcome and process cleanup are handled."));
            content = content.push(
                row![
                    button("Wait for publishing").on_press(Message::CloseWait),
                    button("Cancel after current delivery").on_press(Message::CloseCancelPublish),
                ]
                .spacing(8),
            );
        }
        let footer = row![
            button("Refresh").on_press_maybe((!self.publish_active).then_some(Message::Refresh)),
            button("Retry save").on_press(Message::RetrySave),
            button("Keep editing").on_press(Message::KeepEditing),
            button("Discard drafts and close").on_press(Message::ConfirmDiscard),
        ]
        .spacing(8);
        let page = column![
            container(header.wrap())
                .padding(12)
                .width(Length::Fill)
                .style(style::header),
            container(content).padding(20).height(Length::Fill),
            container(footer)
                .padding(8)
                .width(Length::Fill)
                .style(style::header),
        ];
        // The page keeps its tree slot whether or not the viewer covers it, so no scroll resets.
        let viewer = self
            .viewer
            .as_ref()
            .map(|(path, description)| style::art_viewer(path, description.as_deref()));
        // A dragged Calendar card's copy follows the pointer in window coordinates.
        iced::widget::stack![floating(page, viewer)]
            .push(calendar::glide_copies(self))
            .push(calendar::drag_copy(self))
            .into()
    }

    fn view(&self) -> Element<'_, Message> {
        if let Some(error) = &self.load_error {
            return container(
                column![text("Unable to load publications"), text(error)].spacing(12),
            )
            .padding(24)
            .into();
        }
        let Some(_) = &self.publications else {
            return container(text("Loading publications…")).padding(24).into();
        };
        if !self.search_authorized {
            return container(text("Loading publications…")).padding(24).into();
        }
        self.loaded_view()
    }
}

pub(super) fn prompt_tasks(state: &App) -> Task<Message> {
    if state.prompt_archive.is_none() && state.prompt_archive_error.is_none() {
        return Task::none();
    }
    let paths = state
        .candidates
        .iter()
        .map(|candidate| candidate.path.clone())
        .filter(|path| !state.prompt_matches.contains_key(path))
        .collect::<Vec<_>>();
    if paths.is_empty() {
        return Task::none();
    }
    let failed_paths = paths.clone();
    let archive = state.prompt_archive.clone();
    let archive_error = state.prompt_archive_error.clone();
    Task::perform(
        async move {
            tokio::task::spawn_blocking(move || {
                resolve_prompt_matches(archive.as_deref(), archive_error.as_deref(), paths)
            })
            .await
            .unwrap_or_else(|error| {
                failed_paths
                    .into_iter()
                    .map(|path| {
                        (
                            path,
                            PromptMatch::Unknown(format!("prompt resolution failed: {error}")),
                        )
                    })
                    .collect()
            })
        },
        Message::PromptMatchesFinished,
    )
}

/// The load's basename index, walked on first use; blocks, so call it from a blocking task.
pub(super) fn artwork_index<'a>(
    index: &'a OnceLock<Result<BasenameIndex, String>>,
    data_dir: &Path,
) -> Result<&'a BasenameIndex, String> {
    index
        .get_or_init(|| {
            crate::images::index_by_basename(data_dir).map_err(|error| error.to_string())
        })
        .as_ref()
        .map_err(Clone::clone)
}

pub(super) fn resolve_prompt_matches(
    archive: Option<&PromptArchive>,
    archive_error: Option<&str>,
    paths: Vec<PathBuf>,
) -> Vec<(PathBuf, PromptMatch)> {
    let mut seen = HashSet::new();
    paths
        .into_iter()
        .filter(|path| seen.insert(path.clone()))
        .map(|path| {
            let result = match (archive, archive_error) {
                (Some(archive), _) => archive.resolve_path(&path),
                (None, Some(error)) => return (path, PromptMatch::Unknown(error.to_owned())),
                (None, None) => {
                    return (
                        path,
                        PromptMatch::Unknown("prompt archive is not configured".into()),
                    );
                }
            };
            let prompt = result.unwrap_or_else(|error| {
                PromptMatch::Unknown(format!("prompt resolution failed: {error}"))
            });
            (path, prompt)
        })
        .collect()
}

fn app_theme(_: &App) -> Theme {
    static THEME: std::sync::LazyLock<Theme> = std::sync::LazyLock::new(style::theme);
    THEME.clone()
}

fn set_option(options: &mut Vec<String>, value: String, selected: bool) {
    if selected && !options.contains(&value) {
        options.push(value);
    } else if !selected {
        options.retain(|option| option != &value);
    }
}

fn parse_option_price(price: &str) -> Result<Option<f64>, String> {
    if price.trim().is_empty() {
        return Ok(None);
    }
    match price.trim().parse::<f64>() {
        Ok(price) if price.is_finite() && price >= 0.0 => Ok(Some(price)),
        _ => Err("Price must be blank or a finite nonnegative number".into()),
    }
}

fn blocked_attempt_detail(attempt: &AttemptStatus) -> String {
    if !attempt.database_matches {
        "receipt belongs to a different publication database".into()
    } else if let Some(error) = &attempt.current_error {
        format!("{}: {error}", attempt.reason())
    } else if attempt.current_matches == Some(false) {
        format!(
            "{}; approved snapshot differs from current publication",
            attempt.reason()
        )
    } else {
        match &attempt.state {
            AttemptState::Unknown { error } => error.clone(),
            _ => attempt.reason().into(),
        }
    }
}

/// Remove `key` from `set` if present, else insert it.
fn toggle<T: Eq + std::hash::Hash>(set: &mut HashSet<T>, key: T) {
    if !set.remove(&key) {
        set.insert(key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::{Config, Paths, PromptConfig, PromptGrammar},
        metadata::{Endpoints, MetadataClient},
        store::Store,
    };
    use iced_runtime::{Action, futures::futures::StreamExt};

    fn app() -> (App, tempfile::TempDir) {
        let root = tempfile::tempdir().unwrap();
        let (mut app, _task) = offline_app(root.path(), &[], Config::default());
        app.publications = Some(Vec::new());
        app.search_authorized = true;
        app.publish_locks = Some(HashSet::new());
        (app, root)
    }

    async fn run_task(task: Task<Message>) -> Vec<Message> {
        let Some(mut actions) = iced_runtime::task::into_stream(task) else {
            return Vec::new();
        };
        let mut messages = Vec::new();
        while let Some(action) = actions.next().await {
            match action {
                Action::Output(message) => messages.push(message),
                Action::Exit => panic!("unexpected exit"),
                _ => {}
            }
        }
        messages
    }

    async fn dispatch(app: &mut App, task: Task<Message>) -> Vec<Message> {
        let mut pending = run_task(task).await;
        let mut messages = Vec::new();
        while !pending.is_empty() {
            let mut next = Vec::new();
            for message in pending {
                next.extend(run_task(app.update(message.clone())).await);
                messages.push(message);
            }
            pending = next;
        }
        messages
    }

    fn key_event(key: Named, modifiers: iced::keyboard::Modifiers) -> iced::Event {
        iced::Event::Keyboard(iced::keyboard::Event::KeyPressed {
            key: Key::Named(key),
            modified_key: Key::Named(key),
            physical_key: iced::keyboard::key::Physical::Code(iced::keyboard::key::Code::Tab),
            location: iced::keyboard::Location::Standard,
            modifiers,
            text: None,
            repeat: false,
        })
    }

    #[test]
    fn tabs_read_pick_calendar_and_scroll_by_their_labels() {
        let labels = Tab::ALL.map(|(_, label)| label);
        assert_eq!(labels, ["Pick", "Calendar"]);
        for (tab, label) in Tab::ALL {
            assert_eq!(tab.scroll_id(), label);
        }
    }

    async fn headless_renderer() -> iced::Renderer {
        <iced::Renderer as iced_runtime::core::renderer::Headless>::new(
            iced::Font::DEFAULT,
            iced::Pixels(16.0),
            Some("tiny-skia"),
        )
        .await
        .unwrap()
    }

    #[tokio::test(flavor = "current_thread")]
    async fn wheel_scrolls_the_list_without_rebuilding_the_tab() {
        use iced::mouse::{Cursor, Event, ScrollDelta};
        use iced_runtime::{
            core::{Size, clipboard},
            user_interface::{Cache, UserInterface},
        };
        let mut renderer = headless_renderer().await;
        for (tab, _) in Tab::ALL {
            let list = tab_scrollable(tab, iced::widget::space().width(200).height(800));
            let size = Size::new(200.0, 100.0);
            let mut ui = UserInterface::build(list, size, Cache::new(), &mut renderer);
            let wheel = Event::WheelScrolled {
                delta: ScrollDelta::Lines { x: 0.0, y: -1.0 },
            };
            let mut messages = Vec::new();
            let (_, status) = ui.update(
                &[iced::Event::Mouse(wheel)],
                Cursor::Available(iced::Point::new(20.0, 20.0)),
                &mut renderer,
                &mut clipboard::Null,
                &mut messages,
            );
            assert_eq!(status, [iced::event::Status::Captured]);
            assert!(messages.is_empty(), "{tab:?}: {messages:?}");

            let mut actions = iced_runtime::task::into_stream(tab.remember_scroll()).unwrap();
            while let Some(action) = actions.next().await {
                match action {
                    Action::Widget(mut operation) => {
                        ui.operate(&renderer, operation.as_mut());
                        let _ = operation.finish();
                    }
                    Action::Output(message) => messages.push(message),
                    _ => {}
                }
            }
            assert!(
                matches!(&messages[..], [Message::Scrolled(id, at)] if *id == tab && at.y > 0.0)
            );
        }
    }

    #[test]
    fn autosave_timer_runs_only_for_pending_edits() {
        let (mut app, _root) = app();
        let idle = app.subscription().units();
        dirty_draft(&mut app);
        assert_eq!(app.subscription().units(), idle + 1);
        let draft = app.drafts.get_mut("id").unwrap();
        let sent = draft.begin_save();
        draft.failed(&sent);
        assert!(app.any_dirty());
        assert_eq!(app.subscription().units(), idle, "wait for explicit retry");
    }

    #[test]
    fn viewer_opens_and_closes_on_the_same_tab() {
        let (mut app, _root) = app();
        app.active_tab = Tab::Pick;
        let _ = app.update(Message::OpenViewer {
            path: PathBuf::from("/art/a.png"),
            publication: None,
        });
        assert_eq!(app.viewer, Some((PathBuf::from("/art/a.png"), None)));
        let _ = app.update(Message::CloseViewer);
        assert!(app.viewer.is_none());
        assert_eq!(app.active_tab, Tab::Pick);
    }

    #[test]
    fn viewer_text_belongs_to_the_clicked_publication_and_prefers_its_draft() {
        let (mut app, _root) = app();
        app.publications = Some(vec![
            serde_json::json!({"uuid": "one", "description": "First description"}),
            serde_json::json!({"uuid": "two", "description": "Second description"}),
        ]);
        let _ = app.update(Message::Edited {
            uuid: "two".into(),
            field: Field::Description,
            text: "Edited second description".into(),
        });
        for (uuid, expected) in [
            (Some("one"), Some("First description")),
            (Some("two"), Some("Edited second description")),
            (None, None),
        ] {
            let _ = app.update(Message::OpenViewer {
                path: "/art/same.png".into(),
                publication: uuid.map(str::to_owned),
            });
            assert_eq!(app.viewer.as_ref().unwrap().1.as_deref(), expected);
        }
    }

    #[test]
    fn viewer_shows_the_original_or_a_video_thumbnail() {
        let thumb = Path::new("/cache/t.png");
        for (original, shown) in [
            ("/art/a.png", "/art/a.png"),
            ("/art/v.mp4", "/cache/t.png"),
            ("/art/v.MP4", "/cache/t.png"),
        ] {
            assert_eq!(
                style::viewer_file(Path::new(original), thumb),
                Path::new(shown)
            );
        }
    }

    #[test]
    fn disabled_prompt_feature_does_not_resolve_cards_as_unknown() {
        let (mut app, root) = app();
        app.candidates.push(Candidate {
            path: root.path().join("plain.png"),
            sha512: "0".repeat(128),
        });
        assert!(iced_runtime::task::into_stream(prompt_tasks(&app)).is_none());
        assert!(app.prompt_matches.is_empty());
    }

    #[test]
    fn calendar_panel_renders_the_prompt_its_apparitions_share() {
        use crate::prompts::PromptVersion;

        let (mut app, _root) = app();
        let artwork = app.application.store().paths().data_dir.join("shared.png");
        app.prompt_matches.insert(
            artwork,
            PromptMatch::Exact(PromptVersion {
                digest: "shared-digest".into(),
                text: "Shared historical prompt".into(),
                paths: vec!["lineage/prompt.txt".into()],
                committed: 1,
            }),
        );
        let publication = serde_json::json!({
            "uuid":"shared-prompt", "title":"Shared title",
            "description":"Description", "submissionTimestamp":1,
            "files":[{"basename":"shared.png"}],
            "apparitions":[
                {"platformName":"deviantart","state":"published_or_scheduled"},
                {"platformName":"pixiv","state":"published_or_scheduled"}
            ]
        });
        let rows = [publication];
        let events = crate::calendar::timeline(&rows).unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(
            calendar::cards(&rows, &events).len(),
            1,
            "one card for both"
        );
        assert!(calendar::prompt_view(&app, &rows[0]).is_some());
    }

    /// A reload drops candidates it shows were picked (now referenced) or deleted, so the
    /// Pick list never offers them again.
    #[tokio::test(flavor = "current_thread")]
    async fn reload_removes_picked_and_deleted_candidates_from_the_pick_list() {
        let (mut app, root) = app();
        let candidate = |name: &str, bytes: &[u8]| {
            let path = root.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            Candidate {
                sha512: crate::images::file_sha512(&path).unwrap(),
                path,
            }
        };
        let (picked, deleted, kept) = (
            candidate("picked.png", b"picked"),
            candidate("deleted.png", b"deleted"),
            candidate("kept.png", b"kept"),
        );
        app.candidates = vec![picked.clone(), deleted.clone(), kept.clone()];
        std::fs::remove_file(&deleted.path).unwrap();
        let row = serde_json::json!({
            "uuid": uuid(1), "title": "Title", "description": "Description",
            "submissionTimestamp": 1_700_002_800,
            "files": [{"basename": "elsewhere.png", "sha512sum": picked.sha512}],
            "apparitions": []
        });
        replace_rows(&app, vec![row]);
        let reload = app.reload_task();
        dispatch(&mut app, reload).await;
        assert_eq!(app.candidates, [kept]);
    }

    #[test]
    fn reverse_search_completions_cannot_restore_stale_candidates_or_errors() {
        let (mut app, root) = app();
        let prompt_config = PromptConfig {
            repo: "missing-prompts".into(),
            filename: r"(?P<version>.+)".into(),
            version_hash: "sha256".into(),
        };
        app.prompt_archive = Some(Arc::new(
            crate::prompts::PromptArchive::new(root.path(), &prompt_config).unwrap(),
        ));
        let stale = Candidate {
            path: root.path().join("stale.png"),
            sha512: "a".repeat(128),
        };

        let _ = app.update(Message::PromptQueryChanged("old prompt".into()));
        let _old_prompt_search = app.update(Message::Search);
        let old_request = app.search_request_id;
        let _ = app.update(Message::PromptQueryChanged(String::new()));
        let _new_regular_search = app.update(Message::Search);
        let current_request = app.search_request_id;
        assert!(current_request > old_request);

        let _ = app.update(Message::SearchFinished {
            request_id: current_request,
            result: Ok(Vec::new()),
        });
        let current_result = app.result.clone();
        let _ = app.update(Message::PromptSearchFinished {
            request_id: old_request,
            result: Ok(SearchMatches {
                exact: vec![stale.clone()],
                ..SearchMatches::default()
            }),
        });
        let _ = app.update(Message::SearchFinished {
            request_id: old_request,
            result: Err("stale regular-search error".into()),
        });
        assert!(app.candidates.is_empty());
        assert!(app.prompt_search.is_none());
        assert_eq!(app.result, current_result);

        let _ = app.update(Message::LoadFinished(
            0,
            Err("search authorization revoked".into()),
        ));
        let _ = app.update(Message::SearchFinished {
            request_id: current_request,
            result: Ok(vec![stale]),
        });
        assert!(app.candidates.is_empty());
        assert_eq!(
            app.load_error.as_deref(),
            Some("search authorization revoked")
        );
    }

    #[test]
    fn prompt_search_summary_explains_when_results_are_capped() {
        let (mut app, _root) = app();
        let _ = app.update(Message::PromptSearchFinished {
            request_id: app.search_request_id,
            result: Ok(SearchMatches {
                skipped: 3,
                truncated: true,
                ..SearchMatches::default()
            }),
        });
        assert_eq!(
            app.result.as_deref(),
            Some(
                "Prompt search: 0 exact, 0 lineage hints; 3 nearest prompts skipped; results capped, narrow the query or lineage"
            )
        );
    }

    #[test]
    fn missing_configured_prompt_repo_disables_archive_without_config_error() {
        let root = tempfile::tempdir().unwrap();
        let config = Config {
            prompts: Some(PromptConfig {
                repo: "missing/archive".into(),
                filename: r"(?P<lineage>.+)_(?P<version>[a-f0-9]+)\.png".into(),
                version_hash: "sha1".into(),
            }),
            ..Config::default()
        };
        let (app, _) = offline_app(root.path(), &[], config);
        assert!(app.prompt_archive.is_none());
        assert!(app.prompt_archive_error.is_none());
        assert!(app.prompt_query.is_empty());
        assert!(app.prompt_lineage.is_empty());
        assert!(!root.path().join("missing/archive").exists());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn pick_prompt_search_filters_exact_text_and_orders_lineage_hints() {
        async fn completion(task: Task<Message>) -> Message {
            let mut actions = iced_runtime::task::into_stream(task).expect("search task");
            while let Some(action) = actions.next().await {
                if let Action::Output(message) = action {
                    return message;
                }
            }
            panic!("search task produced no result");
        }

        let root = tempfile::tempdir().unwrap();
        prompt_archive(root.path(), "An archived moonlit garden");
        let images_dir = root.path().join("picked");
        std::fs::create_dir_all(&images_dir).unwrap();
        let prompt_config = archive_config();
        let digest = PromptGrammar::compile(&prompt_config)
            .unwrap()
            .digest(b"An archived moonlit garden")
            .unwrap();
        let exact_path = images_dir.join(format!("prompt.txt_{digest}.png"));
        let hinted_path = images_dir.join(format!("prompt.txt_{}.png", "f".repeat(40)));
        std::fs::write(&exact_path, b"exact image").unwrap();
        std::fs::write(&hinted_path, b"unarchived image").unwrap();
        std::fs::write(images_dir.join("plain.png"), b"unknown image").unwrap();

        let config = Config {
            publicable: vec!["picked".into()],
            prompts: Some(prompt_config),
            ..Config::default()
        };
        let (mut app, _) = offline_app(root.path(), &[], config);
        let _ = app.update(Message::LoadFinished(0, Ok(Vec::new().into())));
        let _ = app.update(Message::PromptQueryChanged("MOONLIT".into()));
        let result = completion(app.update(Message::Search)).await;
        let Message::PromptSearchFinished {
            result: Ok(matches),
            ..
        } = result
        else {
            panic!("exact query should complete as prompt search");
        };
        assert_eq!(matches.exact.len(), 1);
        assert_eq!(matches.exact[0].path, exact_path);
        assert!(matches.maybe.is_empty());
        assert_eq!(matches.skipped, 1);
        let _ = app.update(Message::PromptSearchFinished {
            request_id: app.search_request_id,
            result: Ok(matches),
        });
        assert_eq!(app.prompt_query, "MOONLIT");
        assert_eq!(
            app.candidates,
            vec![app.prompt_search.as_ref().unwrap().exact[0].clone()]
        );

        let _ = app.update(Message::PromptQueryChanged(String::new()));
        let _ = app.update(Message::PromptLineageChanged("lineage/prompt.txt".into()));
        let result = completion(app.update(Message::Search)).await;
        let Message::PromptSearchFinished {
            result: Ok(matches),
            ..
        } = result
        else {
            panic!("lineage query should complete as prompt search");
        };
        assert_eq!(matches.exact.len(), 1);
        assert_eq!(matches.maybe.len(), 1);
        assert_eq!(matches.maybe[0].path, hinted_path);
        assert_eq!(matches.skipped, 0);
        let _ = app.update(Message::PromptSearchFinished {
            request_id: app.search_request_id,
            result: Ok(matches),
        });
        assert_eq!(
            app.candidates
                .iter()
                .map(|candidate| candidate.path.clone())
                .collect::<Vec<_>>(),
            [exact_path, hinted_path]
        );
        assert!(
            app.result
                .as_deref()
                .unwrap()
                .contains("1 exact, 1 lineage hints")
        );
        let _: Element<'_, Message> = pick::view(&app);
    }

    #[test]
    fn unresolved_rows_lock_their_cells_but_not_unrelated_selection() {
        let (mut app, _root) = app();
        assert!(!app.selection_locked(None));
        app.publish_locks = Some(HashSet::from(["unresolved".into()]));
        assert!(!app.selection_locked(None));
        assert!(app.selection_locked(Some("unresolved")));
        assert!(!app.selection_locked(Some("other")));
    }

    fn dirty_draft(app: &mut App) {
        let mut draft = Draft::new("Old title".into(), "Old description".into());
        draft.edit(Field::Title, "Edited title".into(), 1);
        app.drafts.insert("id".into(), draft);
    }

    fn sent() -> SentDraft {
        SentDraft {
            title: Some(drafts::SentField {
                revision: 1,
                text: "Edited title".into(),
            }),
            description: None,
        }
    }

    #[tokio::test]
    async fn phase_switch_waits_for_successful_flush_and_keeps_scroll_during_save() {
        let (mut app, _root) = app();
        app.active_tab = Tab::Calendar;
        dirty_draft(&mut app);
        let _task = app.update(Message::TabPressed(Tab::Pick));
        assert_eq!(app.active_tab, Tab::Calendar);
        assert!(app.busy);
        let task = app.update(Message::SaveFinished {
            uuid: "id".into(),
            sent: sent(),
            result: Ok(()),
        });
        let list = iced::Rectangle::with_size(iced::Size::new(800.0, 600.0));
        on_list(&mut app, task, list, 250.0, 900.0).await;
        assert_eq!(app.scroll_offsets[&Tab::Calendar].y, 250.0);
        assert_eq!(app.active_tab, Tab::Pick);
        assert!(!app.any_dirty());
        assert_eq!(
            app.drafts.get("id").unwrap().last_sent(Field::Title),
            Some("Edited title")
        );
    }

    #[tokio::test]
    async fn tab_press_during_a_failing_save_does_not_retry_it() {
        let (mut app, _root) = app();
        dirty_draft(&mut app);
        let _save = app.save_next_dirty();
        let press = app.update(Message::TabPressed(Tab::Calendar));
        let _task = app.update(Message::SaveFinished {
            uuid: "id".into(),
            sent: sent(),
            result: Err("disk full".into()),
        });
        for message in run_task(press).await {
            let _ = app.update(message);
        }
        assert!(!app.busy, "no new save after failure");
        assert_eq!(app.active_tab, Tab::Pick);
        assert!(app.any_dirty());
        assert_eq!(app.pending_navigation, None);
    }

    #[test]
    fn failed_close_save_does_not_exit_or_discard_draft() {
        let (mut app, _root) = app();
        dirty_draft(&mut app);
        let _task = app.update(Message::CloseRequested);
        let _task = app.update(Message::SaveFinished {
            uuid: "id".into(),
            sent: sent(),
            result: Err("disk full".into()),
        });
        assert!(!app.pending_close);
        assert!(app.any_dirty());
        assert!(app.result.as_deref().unwrap().contains("Save failed"));
    }

    #[test]
    fn refresh_is_blocked_while_drafts_are_dirty() {
        let (mut app, _root) = app();
        dirty_draft(&mut app);
        let _task = app.update(Message::Refresh);
        assert!(app.publications.is_some());
        assert!(app.result.as_deref().unwrap().contains("discard"));
    }

    #[test]
    fn malformed_publications_show_error_instead_of_empty_queue() {
        let (mut app, _root) = app();
        let _task = app.update(Message::LoadFinished(0, Err("malformed JSON".into())));
        assert!(app.publications.is_none());
        assert_eq!(app.load_error.as_deref(), Some("malformed JSON"));
        assert!(!app.search_authorized);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn typed_uncertainty_with_worker_stderr_refreshes_receipt_and_store_through_ui() {
        let (root, application) =
            crate::publishing::timeout_tests::publisher_fixture(2, "Description");
        let data_dir = root.path();
        let calls = data_dir.join("calls.log");
        let worker = data_dir.join("worker.sh");
        crate::executable_fixture::write_executable(
            &worker,
            &format!(
                r#"#!/bin/sh
[ "$1" = "--check-steps" ] && exit 0
while IFS= read -r line; do
  kind=$(printf '%s' "$line" | jq -r .type)
  case "$kind" in
    open) echo '{{"protocol":1,"type":"ready"}}' ;;
    submit)
      uuid=$(printf '%s' "$line" | jq -r .uuid)
      attempt=$(printf '%s' "$line" | jq -r .attempt_id)
      echo "$uuid" >> '{}'
      printf 'simulated worker stderr\n' >&2
      printf '{{"protocol":1,"type":"scheduled","attempt_id":"%s","uuid":"%s","url":"https://example.test/%s"}}\n' "$attempt" "$uuid" "$uuid"
      ;;
    close) exit 0 ;;
  esac
done
"#,
                calls.display()
            ),
        );
        let application = Arc::new(
            application.with_publisher(crate::publishing::Publisher::new(
                worker,
                data_dir.join("skill.md"),
            )),
        );
        let (mut app, init) = App::from_application(
            application,
            UiOptions {
                openrouter_model: None,
                ai_timeout: Duration::from_secs(1),
            },
        );
        dispatch(&mut app, init).await;
        crate::store::fail_next_commit_for_test(crate::store::CommitFailureForTest::AfterRename);
        let task = app.update(Message::PublishSelected);
        let messages = dispatch(&mut app, task).await;
        let completion = messages
            .iter()
            .find_map(|message| match message {
                Message::PublishFinished(_, completion) => Some(completion),
                _ => None,
            })
            .expect("Publisher result reaches native App consumer");
        assert!(
            completion
                .result
                .as_ref()
                .unwrap_err()
                .contains("may be visible but is not confirmed durable")
        );
        assert_eq!(
            completion.diagnostics.as_deref(),
            Some("simulated worker stderr")
        );
        assert_eq!(std::fs::read_to_string(calls).unwrap().lines().count(), 1);
        assert_eq!(
            app.application.store().read().unwrap()[0]["apparitions"][0]["state"],
            "published_or_scheduled"
        );
        assert_eq!(
            app.application.store().read().unwrap()[1]["apparitions"][0]["state"],
            "unpublished"
        );
        assert!(matches!(
            app.publish_attempts()[0].state,
            AttemptState::ScheduledUnapplied { .. }
        ));
        assert_eq!(
            app.publish_cell_outcome("00000000-0000-4000-8000-000000000001")
                .unwrap()
                .state,
            PublishCellState::Unknown
        );
        let receipt: Value = serde_json::from_slice(
            &std::fs::read(data_dir.join(format!(
                ".publicator/publish/{}/receipt.json",
                app.publish_attempts()[0].attempt_id
            )))
            .unwrap(),
        )
        .unwrap();
        assert_eq!(receipt["terminal"]["type"], "scheduled");
        assert_eq!(receipt["applied"], false);
        assert!(
            app.publish_result
                .as_deref()
                .unwrap()
                .contains("may be visible but is not confirmed durable")
        );
        assert_eq!(
            app.publish_diagnostic.as_deref(),
            Some("simulated worker stderr")
        );
    }

    fn uuid(n: u64) -> String {
        format!("00000000-0000-4000-8000-{n:012}")
    }

    use crate::git_fixture::git;

    /// `root/archive`, a Git prompt archive whose HEAD holds `lineage/prompt.txt` = `prompt`.
    fn prompt_archive(root: &Path, prompt: &str) -> PathBuf {
        let dir = root.join("archive");
        std::fs::create_dir_all(dir.join("lineage")).unwrap();
        git(&dir, &["init", "-q"]);
        std::fs::write(dir.join("lineage/prompt.txt"), prompt).unwrap();
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-qm", "fixture"]);
        dir
    }

    fn archive_config() -> PromptConfig {
        PromptConfig {
            repo: "archive".into(),
            filename: r"(?P<lineage>[^_]+)_(?P<version>[a-f0-9]{40})\.png".into(),
            version_hash: "sha1".into(),
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn refresh_invalidates_the_prompt_archive_and_resolves_shown_candidates_again() {
        let root = tempfile::tempdir().unwrap();
        let archive_dir = prompt_archive(root.path(), "archived at HEAD");
        let digest = PromptGrammar::compile(&archive_config())
            .unwrap()
            .digest(b"loose prompt")
            .unwrap();
        let candidate = Candidate {
            path: root.path().join(format!("prompt.txt_{digest}.png")),
            sha512: "0".repeat(128),
        };
        // A reload keeps only candidates still on disk.
        std::fs::write(&candidate.path, b"candidate").unwrap();
        let config = Config {
            prompts: Some(archive_config()),
            ..Config::default()
        };
        let (mut app, init) = offline_app(root.path(), &[], config);
        dispatch(&mut app, init).await;
        let request_id = app.search_request_id;
        let search = Message::SearchFinished {
            request_id,
            result: Ok(vec![candidate.clone()]),
        };
        send(&mut app, search).await;
        let exact = |app: &App| {
            matches!(
                app.prompt_matches.get(&candidate.path),
                Some(PromptMatch::Exact(_))
            )
        };
        assert!(app.prompt_matches.contains_key(&candidate.path) && !exact(&app));

        // HEAD is unchanged, so only an explicit Refresh sees a blob that no ref reaches.
        std::fs::write(archive_dir.join("loose.txt"), "loose prompt").unwrap();
        git(&archive_dir, &["hash-object", "-w", "loose.txt"]);
        send(&mut app, Message::Refresh).await;
        assert!(exact(&app), "{:?}", app.prompt_matches.get(&candidate.path));
    }

    /// A row whose `{n}.png` exists in `root` with its real hash, as generation needs.
    fn art_row(root: &Path, n: u64) -> Value {
        let image = root.join(format!("{n}.png"));
        crate::image_fixture::solid_image(&image, "white", 4, 3);
        serde_json::json!({
            "uuid": uuid(n), "title": "Title", "description": "Description",
            "submissionTimestamp": 1_700_002_800,
            "files": [{"basename": format!("{n}.png"), "sha512sum": crate::images::file_sha512(&image).unwrap()}],
            "apparitions": []
        })
    }

    /// An App over `rows` and `config` in `root` with its unpolled startup task; providers sit on
    /// a closed port.
    fn offline_app(root: &Path, rows: &[Value], config: Config) -> (App, Task<Message>) {
        let paths = Paths::resolve(Some(root)).unwrap();
        let store = Arc::new(Store::new(paths, config).unwrap());
        std::fs::write(&store.paths().json, serde_json::to_vec(rows).unwrap()).unwrap();
        let closed = || "http://127.0.0.1:1".to_owned();
        let metadata = MetadataClient::new(
            reqwest::Client::new(),
            Endpoints {
                openrouter: closed(),
                ollama: closed(),
            },
            "llmfit".into(),
        )
        .with_openrouter_key("fixture");
        App::new(
            Arc::new(CoreApplication::new(store, metadata)),
            UiOptions {
                openrouter_model: None,
                ai_timeout: Duration::from_secs(5),
            },
        )
    }

    async fn loaded_offline_app(root: &Path, rows: &[Value]) -> App {
        let (mut app, init) = offline_app(root, rows, Config::default());
        dispatch(&mut app, init).await;
        app
    }

    fn edit(app: &mut App, uuid: &str, field: Field, text: &str) {
        let _ = app.update(Message::Edited {
            uuid: uuid.into(),
            field,
            text: text.into(),
        });
    }

    async fn send(app: &mut App, message: Message) -> Vec<Message> {
        let task = app.update(message);
        dispatch(app, task).await
    }

    /// What the Calendar panel shows: the draft when one exists, else the loaded row.
    fn shown(app: &App, uuid: &str) -> (String, String) {
        app.drafts
            .get(uuid)
            .map(|draft| (draft.title().to_owned(), draft.description().to_owned()))
            .unwrap_or_else(|| pair(app.publication(uuid).unwrap()))
    }

    fn stored(app: &App, uuid: &str) -> (String, String) {
        let rows = app.application.store().read().unwrap();
        pair(rows.iter().find(|row| row["uuid"] == uuid).unwrap())
    }

    fn pair(row: &Value) -> (String, String) {
        let saved = workflow::Metadata::of(row);
        (saved.title, saved.description)
    }

    #[tokio::test(flavor = "current_thread")]
    async fn reload_shows_stored_metadata_for_clean_drafts_and_keeps_unsaved_input() {
        use serde_json::json;
        let root = tempfile::tempdir().unwrap();
        let rows = [1, 2, 3].map(|n| art_row(root.path(), n));
        let mut app = loaded_offline_app(root.path(), &rows).await;
        let [one, two, three] = [1, 2, 3].map(uuid);
        for id in [&one, &two, &three] {
            edit(&mut app, id, Field::Title, "Saved manually");
            send(&mut app, Message::SaveDraft(id.clone())).await;
            assert_eq!(stored(&app, id).0, "Saved manually");
        }
        app.application
            .store()
            .mutate(|rows| {
                rows[0]["title"] = json!("Another writer");
                Ok(())
            })
            .unwrap();
        send(&mut app, Message::Refresh).await;
        assert!(
            app.drafts.is_empty(),
            "clean drafts are not presentation copies"
        );
        assert_eq!(shown(&app, &one), stored(&app, &one));

        // A failed generation writes nothing and reloads while other drafts hold input.
        edit(&mut app, &one, Field::Title, "In flight");
        let held = app.update(Message::SaveDraft(one.clone()));
        edit(&mut app, &two, Field::Description, "Unsaved");
        app.application
            .store()
            .mutate(|rows| {
                rows[1]["title"] = json!("Newer stored title");
                Ok(())
            })
            .unwrap();
        let before = stored(&app, &three);
        let generated = send(&mut app, Message::GenerateOne(three.clone())).await;
        assert!(
            generated.iter().any(|message| matches!(
                message,
                Message::GenerationFinished { result: Err(_), .. }
            ))
        );
        assert_eq!(stored(&app, &three), before);
        assert_eq!(shown(&app, &three), stored(&app, &three));
        assert_eq!(
            shown(&app, &two),
            ("Newer stored title".into(), "Unsaved".into())
        );
        assert!(app.drafts[&two].is_field_dirty(Field::Description));
        assert_eq!(shown(&app, &one).0, "In flight");
        assert!(app.drafts[&one].is_saving());

        dispatch(&mut app, held).await;
        assert_eq!(stored(&app, &one).0, "In flight");
        assert_eq!(
            stored(&app, &two),
            ("Newer stored title".into(), "Unsaved".into())
        );
        send(&mut app, Message::Refresh).await;
        assert!(app.drafts.is_empty());
        for id in [&one, &two, &three] {
            assert_eq!(shown(&app, id), stored(&app, id));
        }
    }

    /// Whether a task ends the application, as `close_now` does.
    async fn exits(task: Task<Message>) -> bool {
        let Some(mut actions) = iced_runtime::task::into_stream(task) else {
            return false;
        };
        while let Some(action) = actions.next().await {
            if matches!(action, Action::Exit) {
                return true;
            }
        }
        false
    }

    #[tokio::test(flavor = "current_thread")]
    async fn close_after_a_failed_then_retried_save_saves_the_newer_edit_before_exiting() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let mut app = loaded_offline_app(root.path(), &[art_row(root.path(), 1)]).await;
        let id = uuid(1);
        let writable = |mode| {
            std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(mode)).unwrap()
        };
        edit(&mut app, &id, Field::Title, "Kept through failure");
        writable(0o555);
        send(&mut app, Message::SaveDraft(id.clone())).await;
        writable(0o755);
        assert!(app.result.as_deref().unwrap().starts_with("Save failed"));
        assert_eq!(stored(&app, &id).0, "Title");
        send(&mut app, Message::RetrySave).await;
        assert_eq!(stored(&app, &id).0, "Kept through failure");

        edit(&mut app, &id, Field::Title, "Saved by close");
        let save = app.update(Message::CloseRequested);
        assert!(app.pending_close);
        let finished = run_task(save).await;
        assert_eq!(stored(&app, &id).0, "Saved by close");
        assert_eq!(finished.len(), 1);
        let close = app.update(finished.into_iter().next().unwrap());
        assert!(exits(close).await, "close waits for the save, then exits");
    }

    fn calendar_row(n: u64, basename: &str) -> Value {
        serde_json::json!({
            "uuid": uuid(n), "title": "Title", "description": "Description",
            "submissionTimestamp": 1_700_002_800,
            "files": [{"basename": basename, "sha512sum": "0".repeat(128)}],
            "apparitions": [{"platformName": "deviantart", "state": "unpublished"}]
        })
    }

    fn replace_rows(app: &App, rows: Vec<Value>) {
        app.application
            .store()
            .mutate(|saved| {
                *saved = rows;
                Ok(())
            })
            .unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn replies_from_before_the_latest_reload_cannot_replace_newer_rows_or_calendar() {
        let root = tempfile::tempdir().unwrap();
        let (mut app, init) = offline_app(
            root.path(),
            &[calendar_row(1, "old.png")],
            Config::default(),
        );
        let startup = run_task(init).await;
        for message in startup.clone() {
            let _ = app.update(message);
        }
        assert!(app.publications.is_some(), "the startup load is accepted");
        let old_prepared = run_task(app.update(Message::Navigate(Tab::Calendar))).await;
        assert!(app.calendar_preparing);

        replace_rows(&app, vec![calendar_row(2, "new.png")]);
        send(&mut app, Message::Refresh).await;
        assert!(app.calendar_artwork.contains_key(&uuid(2)));
        for message in startup.into_iter().chain(old_prepared).filter(|message| {
            matches!(
                message,
                Message::LoadFinished(..) | Message::CalendarPrepared(..)
            )
        }) {
            assert!(iced_runtime::task::into_stream(app.update(message)).is_none());
        }
        assert_eq!(
            app.publications.as_ref().unwrap()[0]["files"][0]["basename"],
            "new.png"
        );
        assert_eq!(app.calendar_artwork.keys().collect::<Vec<_>>(), [&uuid(2)]);
        let data_dir = &app.application.store().paths().data_dir;
        assert!(!app.prompt_matches.contains_key(&data_dir.join("old.png")));
        assert!(app.prompt_matches.contains_key(&data_dir.join("new.png")));
        assert!(app.calendar_prepared && !app.calendar_preparing);
    }

    /// Pick prompt text starts hidden; each card's toggle opens and closes only that card.
    #[tokio::test(flavor = "current_thread")]
    async fn pick_prompts_start_closed_and_toggle_per_card() {
        let root = tempfile::tempdir().unwrap();
        let mut app = loaded_offline_app(root.path(), &[]).await;
        let (one, two) = (root.path().join("one.png"), root.path().join("two.png"));
        assert!(app.pick_prompts_open.is_empty());
        let _ = app.update(Message::TogglePickPrompt(one.clone()));
        assert!(app.pick_prompts_open.contains(&one) && !app.pick_prompts_open.contains(&two));
        let _ = app.update(Message::TogglePickPrompt(one.clone()));
        assert!(app.pick_prompts_open.is_empty());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn calendar_reload_keeps_loaded_previews_after_deviantart_tick() {
        let root = tempfile::tempdir().unwrap();
        let rows = [1, 2].map(|n| art_row(root.path(), n));
        let [panel, card] = [1, 2].map(uuid);
        let mut app = loaded_offline_app(root.path(), &rows).await;
        send(&mut app, Message::Navigate(Tab::Calendar)).await;
        send(&mut app, Message::SelectCalendarCard(Some(panel.clone()))).await;
        send(
            &mut app,
            Message::PreviewShown {
                key: calendar::preview_key(&card),
                shown: true,
            },
        )
        .await;
        let previews = app.calendar_previews.clone();
        let artwork = app.calendar_artwork.clone();
        for id in [&panel, &card] {
            assert!(matches!(previews.get(id), Some(Some(Ok(_)))));
            assert!(app.calendar_art(id).is_some());
        }
        let unchanged = |app: &App| {
            assert_eq!(app.calendar_selected.as_ref(), Some(&panel));
            assert_eq!(app.calendar_previews, previews);
            assert_eq!(app.calendar_artwork, artwork);
        };

        assert_eq!(
            app.publication(&panel).unwrap()["apparitions"],
            serde_json::json!([])
        );
        let tick = app.update(Message::SelectCell {
            key: format!("{panel}:deviantart"),
            selected: true,
        });
        unchanged(&app);
        let mut saved = run_task(tick).await;
        assert!(matches!(
            saved.as_slice(),
            [Message::WorkflowFinished { result: Ok(()), .. }]
        ));
        let reload = app.update(saved.pop().unwrap());
        unchanged(&app);

        let mut prepared = Vec::new();
        for message in run_task(reload).await {
            let next = app.update(message);
            unchanged(&app);
            prepared.extend(run_task(next).await);
        }
        assert_eq!(
            app.publication(&panel).unwrap()["apparitions"][0]["platformName"],
            "deviantart",
            "the tick landed in the loaded rows"
        );
        assert!(matches!(
            prepared.as_slice(),
            [Message::CalendarPrepared(_, Ok(_))]
        ));
        let thumbnails = app.update(prepared.pop().unwrap());
        unchanged(&app);
        assert!(
            run_task(thumbnails).await.is_empty(),
            "no previews requeued"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn calendar_reload_replaces_changed_previews() {
        use crate::images::{file_sha512, thumb_name};
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let mut rows = (1..=6).map(|n| art_row(dir, n)).collect::<Vec<_>>();
        let original = dir.join("1.png");
        crate::image_fixture::solid_image(&original, "red", 4, 3);
        let path_hash = file_sha512(&original).unwrap();
        rows[0]["files"][0]["sha512sum"] = path_hash.clone().into();
        let [moved, edited, unchanged, missing, removed, unshown] = [1, 2, 3, 4, 5, 6].map(uuid);
        let mut app = loaded_offline_app(dir, &rows).await;
        send(&mut app, Message::Navigate(Tab::Calendar)).await;
        let visibility = |id: &str, shown| Message::PreviewShown {
            key: calendar::preview_key(id),
            shown,
        };
        for id in [&moved, &edited, &unchanged, &missing, &removed] {
            send(&mut app, visibility(id, true)).await;
            assert!(matches!(app.calendar_previews.get(id), Some(Some(Ok(_)))));
        }
        let before = app.calendar_previews.clone();
        // Finished thumbnails have no hide sensor when their cards scroll out of view.
        assert!(app.shown_previews.contains(&calendar::preview_key(&edited)));

        let relocated = dir.join("moved/1.png");
        std::fs::create_dir(relocated.parent().unwrap()).unwrap();
        std::fs::rename(&original, &relocated).unwrap();
        let edited_path = dir.join("2.png");
        crate::image_fixture::solid_image(&edited_path, "blue", 4, 3);
        let new_hash = file_sha512(&edited_path).unwrap();
        rows[1]["files"][0]["sha512sum"] = new_hash.clone().into();
        std::fs::remove_file(dir.join("4.png")).unwrap();
        rows.remove(4);
        replace_rows(&app, rows);

        let reload = app.update(Message::Refresh);
        assert!(
            run_task(app.update(visibility(&unshown, true)))
                .await
                .is_empty()
        );
        let _ = app.update(visibility(&unshown, false));
        let mut prepared = Vec::new();
        for message in run_task(reload).await {
            prepared.extend(run_task(app.update(message)).await);
        }
        assert_eq!(app.calendar_previews, before);
        for id in [&missing, &removed] {
            assert!(run_task(app.update(visibility(id, true))).await.is_empty());
        }
        assert_eq!(
            app.calendar_art(&moved),
            Some((original.as_path(), path_hash.as_str()))
        );
        for id in [&unshown, &moved] {
            let select = app.update(Message::SelectCalendarCard(Some(id.clone())));
            assert!(run_task(select).await.is_empty());
            assert_eq!(
                app.calendar_previews, before,
                "no scheduling before preparation"
            );
        }

        // Force a cache miss so this path-only replacement must read the relocated file.
        let old_moved = before[&moved].as_ref().unwrap().as_ref().unwrap();
        std::fs::remove_file(old_moved).unwrap();
        assert!(matches!(
            prepared.as_slice(),
            [Message::CalendarPrepared(_, Ok(_))]
        ));
        let replacement = app.update(prepared.pop().unwrap());
        assert_eq!(
            app.calendar_art(&moved),
            Some((relocated.as_path(), path_hash.as_str()))
        );
        assert_eq!(
            app.calendar_art(&edited),
            Some((edited_path.as_path(), new_hash.as_str()))
        );
        assert_eq!(app.calendar_previews.len(), 2);
        assert_eq!(app.calendar_previews.get(&moved), Some(&None));
        assert_eq!(app.calendar_previews[&unchanged], before[&unchanged]);
        assert!(matches!(app.calendar_artwork.get(&missing), Some(Err(_))));
        assert!(!app.calendar_artwork.contains_key(&removed));
        let mut replaced = run_task(replacement).await;
        assert!(matches!(replaced.as_slice(),
            [Message::CalendarPreviewFinished { uuid, result: Ok(path), .. }]
            if uuid == &moved && path == old_moved));
        assert!(
            run_task(app.update(replaced.pop().unwrap()))
                .await
                .is_empty()
        );

        let replaced = send(&mut app, visibility(&edited, true)).await;
        let new_thumb = dir
            .join(".thumbs")
            .join(thumb_name(&edited_path, &new_hash).unwrap());
        assert!(matches!(replaced.as_slice(),
            [Message::CalendarPreviewFinished { uuid, result: Ok(path), .. }]
            if uuid == &edited && path == &new_thumb));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn calendar_reload_discards_retained_previews_if_preparation_fails() {
        let root = tempfile::tempdir().unwrap();
        let mut app = loaded_offline_app(root.path(), &[art_row(root.path(), 1)]).await;
        send(&mut app, Message::Navigate(Tab::Calendar)).await;
        send(&mut app, Message::SelectCalendarCard(Some(uuid(1)))).await;
        assert!(matches!(app.calendar_previews[&uuid(1)], Some(Ok(_))));
        let reload = app.update(Message::Refresh);
        for message in run_task(reload).await {
            let _ = app.update(message);
        }
        assert!(matches!(app.calendar_previews[&uuid(1)], Some(Ok(_))));
        let failed = Message::CalendarPrepared(app.load_generation, Err("index failed".into()));
        assert!(send(&mut app, failed).await.is_empty());
        assert!(app.calendar_previews.is_empty() && app.calendar_artwork.is_empty());
        assert_eq!(app.calendar_error.as_deref(), Some("index failed"));
    }

    /// A Calendar thumbnail requested before a Refresh cannot fill the reloaded Calendar's slot,
    /// which the reload's own preparation then requests again.
    #[tokio::test(flavor = "current_thread")]
    async fn calendar_preview_from_before_a_reload_cannot_fill_the_reloaded_slot() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("art.png"), "not the recorded content").unwrap();
        let mut app = loaded_offline_app(root.path(), &[calendar_row(1, "art.png")]).await;
        for message in run_task(app.update(Message::Navigate(Tab::Calendar))).await {
            assert!(
                run_task(app.update(message)).await.is_empty(),
                "no card shown yet"
            );
        }
        let old_preview = run_task(app.update(Message::PreviewShown {
            key: calendar::preview_key(&uuid(1)),
            shown: true,
        }))
        .await;
        assert!(matches!(
            old_preview[..],
            [Message::CalendarPreviewFinished { .. }]
        ));

        let reload = app.update(Message::Refresh);
        assert!(app.calendar_previews.is_empty(), "the reload cleared it");
        let mut reloaded = Vec::new();
        for message in run_task(reload).await {
            reloaded.extend(run_task(app.update(message)).await);
        }
        for message in &old_preview {
            assert!(run_task(app.update(message.clone())).await.is_empty());
        }
        assert!(
            app.calendar_previews.is_empty(),
            "the old thumbnail is dropped"
        );
        for message in reloaded {
            let _ = app.update(message);
        }
        for message in old_preview {
            assert!(run_task(app.update(message)).await.is_empty());
        }
        assert_eq!(app.calendar_previews.get(&uuid(1)), Some(&None));
    }

    /// A preparation that read the rows a pending reload replaces cannot overwrite that reload's
    /// own preparation, even when it finishes last.
    #[tokio::test(flavor = "current_thread")]
    async fn calendar_preparation_of_replaced_rows_is_dropped_after_the_reload_prepares() {
        let root = tempfile::tempdir().unwrap();
        let mut app = loaded_offline_app(root.path(), &[calendar_row(1, "old.png")]).await;
        replace_rows(&app, vec![calendar_row(2, "new.png")]);
        let reload = run_task(app.update(Message::Refresh)).await;
        let old_prepared = run_task(app.update(Message::Navigate(Tab::Calendar))).await;
        let mut prepared = Vec::new();
        for message in reload {
            prepared.extend(run_task(app.update(message)).await);
        }
        assert!(app.calendar_preparing);
        for message in old_prepared {
            assert!(iced_runtime::task::into_stream(app.update(message)).is_none());
        }
        assert!(
            app.calendar_preparing,
            "the current preparation is still out"
        );
        for message in prepared {
            send(&mut app, message).await;
        }
        assert_eq!(app.calendar_artwork.keys().collect::<Vec<_>>(), [&uuid(2)]);
        assert!(app.calendar_prepared && !app.calendar_preparing);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn stale_calendar_preparation_ends_preparing_without_extending_prompts() {
        let root = tempfile::tempdir().unwrap();
        let mut app = loaded_offline_app(root.path(), &[calendar_row(1, "old.png")]).await;
        let old_prepared = run_task(app.update(Message::Navigate(Tab::Calendar))).await;
        std::fs::write(&app.application.store().paths().json, "{").unwrap();
        let reload = send(&mut app, Message::Refresh).await;
        assert!(
            reload
                .iter()
                .any(|message| matches!(message, Message::LoadFinished(1, Err(_))))
        );
        assert!(
            app.calendar_preparing,
            "the generation-0 preparation is still out"
        );
        for message in old_prepared {
            let _ = app.update(message);
        }
        assert!(!app.calendar_preparing);
        assert!(app.prompt_matches.is_empty() && app.calendar_artwork.is_empty());
    }

    /// Every cell of a week, blank ones included, is painted down to the week's tallest day;
    /// weeks without a tall day keep the 78 px minimum.
    #[tokio::test(flavor = "current_thread")]
    async fn calendar_week_cells_share_the_tallest_day_height() {
        use iced::{Color, Size};
        use iced_runtime::core::{Layout, layout::Limits, renderer, widget::Tree};
        let (app, _root) = app();
        // Six cards on Friday 3 November 2023, in the week after two blank cells.
        let rows = (1..=6)
            .map(|n| {
                let mut row = calendar_row(n, "art.png");
                row["apparitionTimestampIfDifferentThanSubmission"] = 1_699_012_800.into();
                row
            })
            .collect::<Vec<_>>();
        let events = crate::calendar::timeline(&rows).unwrap();
        let config = app.application.store().config();
        let board = calendar::board(&rows, &events, config, &HashSet::new(), 0).unwrap();
        let month = chrono::NaiveDate::from_ymd_opt(2023, 11, 1).unwrap();
        let mut view =
            calendar::month_view(&app, &board.days, month, None, 0, chrono_tz::UTC, None);
        let mut renderer = headless_renderer().await;
        let mut tree = Tree::new(&view);
        let limits = Limits::new(Size::ZERO, Size::new(700.0, f32::INFINITY));
        let node = view.as_widget_mut().layout(&mut tree, &renderer, &limits);
        let size = node.size();
        view.as_widget().draw(
            &tree,
            &mut renderer,
            &Theme::Dark,
            &renderer::Style {
                text_color: Color::WHITE,
            },
            Layout::new(&node),
            iced::mouse::Cursor::Unavailable,
            &iced::Rectangle::with_size(size),
        );
        let unpainted = Color::from_rgb8(255, 0, 255);
        let (width, height) = (size.width as u32, size.height as u32);
        let pixels =
            renderer::Headless::screenshot(&mut renderer, Size::new(width, height), 1.0, unpainted);
        // The month is its title, the weekday names, then its weeks.
        let weeks = Layout::new(&node)
            .children()
            .nth(2)
            .unwrap()
            .children()
            .collect::<Vec<_>>();
        let heights = weeks
            .iter()
            .map(|week| week.bounds().height)
            .collect::<Vec<_>>();
        assert!(heights[0] > 100.0, "the six-card week grows: {heights:?}");
        assert!(heights[1..].iter().all(|&h| h == 78.0), "{heights:?}");
        for (index, week) in weeks.iter().enumerate() {
            let bounds = week.bounds();
            let y = (bounds.y + bounds.height - 3.0) as u32;
            for column in 0..7 {
                let x = (bounds.x + (column as f32 + 0.5) * bounds.width / 7.0) as u32;
                let at = ((y * width + x) * 4) as usize;
                assert_ne!(
                    pixels[at..at + 3],
                    [255, 0, 255],
                    "week {index} column {column} is blank above its bottom"
                );
            }
        }
    }

    #[tokio::test]
    async fn calendar_panel_date_input_ends_at_a_successful_save_or_refresh() {
        let root = tempfile::tempdir().unwrap();
        let row = art_row(root.path(), 1);
        let (mut app, init) = offline_app(root.path(), &[row], Config::default());
        dispatch(&mut app, init).await;
        let [first, second] = [1, 2].map(uuid);
        for id in [&first, &second] {
            let _ = app.update(Message::CustomDate {
                uuid: id.clone(),
                value: "2027-01-01".into(),
            });
        }
        let preset = Message::PresetDate {
            uuid: first.clone(),
            profile: "default".into(),
        };
        let saving = app.update(preset.clone());
        assert!(app.custom_dates.contains_key(&first));
        let _ = app.update(Message::CustomTime {
            uuid: first.clone(),
            value: "04:05".into(),
        });
        dispatch(&mut app, saving).await;
        assert_eq!(app.custom_dates[&first].1, "04:05", "keep newer input");
        send(&mut app, preset).await;
        assert!(!app.custom_dates.contains_key(&first));
        assert!(app.custom_dates.contains_key(&second));

        app.prompt_matches.insert(
            root.path().join("art.png"),
            PromptMatch::Unknown("resolved before refresh".into()),
        );
        let _refresh = app.update(Message::Refresh);
        assert!(app.custom_dates.is_empty());
        assert!(
            app.prompt_matches.is_empty(),
            "Refresh resolves prompts again"
        );
    }

    /// 2026-12-01T00:00:00 Europe/Paris.
    const INCLUSION_START: i64 = 1_796_079_600;

    /// An app over `rows`, publish status loaded, whose DeviantArt and SubscribeStar
    /// `inclusion_start_date` is `INCLUSION_START` where asked.
    fn start_date_app(
        rows: &[Value],
        deviantart: bool,
        subscribestar: bool,
    ) -> (App, tempfile::TempDir) {
        let root = tempfile::tempdir().unwrap();
        let start = |set: bool| set.then_some(INCLUSION_START);
        let config = Config {
            deviantart_inclusion_start: start(deviantart),
            subscribestar: Some(crate::config::SubscribeStarConfig {
                base_url: "https://example.test".into(),
                tiers: vec![],
                tags: vec![],
                profile_tiers: Default::default(),
                inclusion_start: start(subscribestar),
            }),
            ..Config::default()
        };
        let (mut app, _task) = offline_app(root.path(), rows, config);
        app.publications = Some(rows.to_vec());
        app.publish_locks = Some(HashSet::new());
        (app, root)
    }

    fn planned_row(n: u64, at: i64, apparitions: Value) -> Value {
        serde_json::json!({
            "uuid": uuid(n), "title": "Title", "description": "Description",
            "submissionTimestamp": at, "apparitionTimestampIfDifferentThanSubmission": at,
            "files": [], "apparitions": apparitions,
        })
    }

    /// The issue's rows: sent to DeviantArt on 24 November 2026, and planned for 8 December.
    fn november_and_december() -> [Value; 2] {
        [
            planned_row(
                1,
                1_795_546_800,
                serde_json::json!([{"platformName":"deviantart","state":"published_or_scheduled","url":"https://example.test/november"}]),
            ),
            planned_row(
                2,
                1_796_756_400,
                serde_json::json!([{"platformName":"deviantart","state":"unpublished"}]),
            ),
        ]
    }

    #[test]
    fn calendar_panel_keeps_sent_entries_and_omits_unowed_pending_entries() {
        let mut rows = november_and_december();
        rows[0]["apparitions"].as_array_mut().unwrap().extend([
            serde_json::json!({"platformName":"subscribestar","state":"unpublished"}),
            serde_json::json!({"platformName":"pixiv","state":"published_or_scheduled"}),
        ]);
        let (app, _root) = start_date_app(&rows, true, true);
        let config = app.application.store().config();
        let entries = publish::listed_apparitions(config, &rows[0]);
        assert_eq!(
            entries
                .iter()
                .map(|app| publish::platform_name(app))
                .collect::<Vec<_>>(),
            ["deviantart", "pixiv"]
        );
        assert!(matches!(
            publish::delivery(config, &rows[0], "deviantart"),
            publish::Delivery::Locked
        ));
        assert!(matches!(
            publish::delivery(config, &rows[0], "subscribestar"),
            publish::Delivery::NotOwed
        ));
        assert_eq!(
            publish::stored_actual_url(entries[0]),
            Some("https://example.test/november")
        );
        assert_eq!(publish::stored_actual_url(entries[1]), None);
        assert_eq!(publish::column_selections(&app, "deviantart"), [true]);
        assert_eq!(publish::column_selections(&app, "subscribestar"), [false]);
    }

    #[test]
    fn a_checked_deviantart_cell_before_the_start_neither_enables_publish_nor_skips() {
        let mut early = planned_row(
            1,
            INCLUSION_START - 1,
            serde_json::json!([{"platformName":"deviantart","state":"unpublished"}]),
        );
        early["title"] = serde_json::json!("");
        let (mut app, _root) = start_date_app(std::slice::from_ref(&early), true, false);
        assert_eq!(
            publish::skip_line(&Config::default(), &early).as_deref(),
            Some("00000000-0000-4000-8000-000000000001 — skipped: no title")
        );
        assert_eq!(
            publish::skip_line(app.application.store().config(), &early),
            None
        );
        let refusal = Some("No pending registered deliveries selected");
        assert_eq!(app.publish_admission_error(), refusal);
        let task = app.update(Message::PublishSelected);
        assert!(iced_runtime::task::into_stream(task).is_none());
        assert!(app.publish_skips().is_empty());
        assert!(!app.publish_active);
        assert_eq!(app.publish_result.as_deref(), refusal);
    }

    /// Every Calendar badge: description, each platform’s status or ‘off’ in panel
    /// order, nothing for a platform not owed an unsent entry, and the lock.
    #[test]
    fn calendar_badges_cover_every_state_in_publish_order() {
        use calendar::Tone::{Accent, Bad, Good, Muted, Warn};
        let at = INCLUSION_START + 86_400;
        let pending_da = serde_json::json!([{"platformName":"deviantart","state":"unpublished"}]);
        let mut incomplete = planned_row(2, at, pending_da.clone());
        incomplete["title"] = "".into();
        let mixed = serde_json::json!([
            {"platformName":"historical-platform","state":"unpublished"},
            {"platformName":"pixiv","state":"published_or_scheduled"},
            {"platformName":"subscribestar","state":"unpublished"},
            {"platformName":"deviantart","state":"published_or_scheduled"},
        ]);
        let mut manual = planned_row(6, at, serde_json::json!([]));
        manual["scheduleIsManual"] = true.into();
        let early = serde_json::json!([
            {"platformName":"deviantart","state":"unpublished"},
            {"platformName":"subscribestar","state":"published_or_scheduled"},
        ]);
        let rows = [
            planned_row(1, at, pending_da.clone()),
            incomplete,
            planned_row(3, at, mixed),
            planned_row(4, at, pending_da.clone()),
            planned_row(5, at, pending_da),
            manual,
            planned_row(7, INCLUSION_START - 1, early),
            planned_row(8, INCLUSION_START - 1, serde_json::json!([])),
        ];
        let (mut app, _root) = start_date_app(&rows, true, true);
        for (n, state) in [
            (4, PublishCellState::SafeFailed),
            (5, PublishCellState::Unknown),
        ] {
            let cell = PublishCell {
                uuid: uuid(n),
                platform: "deviantart".into(),
            };
            let outcome = PublishCellOutcome {
                cell: cell.clone(),
                state,
                detail: None,
            };
            app.publish_outcomes.insert(cell, outcome);
        }
        let badges = |row| calendar::badges(&app, row);
        let texts = |row| badges(row).into_iter().map(|b| b.text).collect::<Vec<_>>();
        let tones = |row| badges(row).into_iter().map(|b| b.tone).collect::<Vec<_>>();
        assert_eq!(texts(&rows[0]), ["D+", "DA*", "SSo"]);
        assert_eq!(tones(&rows[0]), [Good, Accent, Muted]);
        assert_eq!(texts(&rows[1]), ["D-", "DA!", "SSo"]);
        assert_eq!(tones(&rows[1]), [Bad, Warn, Muted]);
        assert_eq!(texts(&rows[2]), ["D+", "DA+", "SS*", "HI*", "PX+", "lock"]);
        assert_eq!(tones(&rows[2]), [Good, Good, Accent, Accent, Good, Muted]);
        assert_eq!(texts(&rows[3]), ["D+", "DAx", "SSo"]);
        assert_eq!(texts(&rows[4]), ["D+", "DA?", "SSo"]);
        assert_eq!(tones(&rows[3])[1], Bad);
        assert_eq!(tones(&rows[4])[1], Bad);
        assert_eq!(texts(&rows[5]), ["D+", "DAo", "SSo", "lock"]);
        assert_eq!(
            texts(&rows[6]),
            ["D+", "SS+", "lock"],
            "sent shows; unsent not owed does not"
        );
        assert_eq!(
            texts(&rows[7]),
            ["D+"],
            "no off badge for a platform not owed"
        );
    }

    /// Calendar thumbnails start only for shown Calendar keys, at most 4 at once, and each one
    /// finishing starts the next shown one; Pick never takes a Calendar key.
    #[test]
    fn calendar_previews_load_only_shown_cards_four_at_a_time() {
        let (mut app, root) = app();
        app.publications = Some((1..=7).map(|n| calendar_row(n, "art.png")).collect());
        for n in 1..=7 {
            let art = (root.path().join("art.png"), "0".repeat(128));
            app.calendar_artwork.insert(uuid(n), Ok(art));
        }
        app.active_tab = Tab::Calendar;
        app.calendar_prepared = true;
        for n in 1..=6 {
            let key = calendar::preview_key(&uuid(n));
            let _ = app.update(Message::PreviewShown { key, shown: true });
        }
        let started = |app: &App| {
            let mut ids = app.calendar_previews.keys().cloned().collect::<Vec<_>>();
            ids.sort();
            ids
        };
        let in_flight = |app: &App| {
            app.calendar_previews
                .values()
                .filter(|p| p.is_none())
                .count()
        };
        assert_eq!(started(&app), (1..=4).map(uuid).collect::<Vec<_>>());
        assert!(
            app.previews.is_empty(),
            "the Pick loader ignores Calendar keys"
        );
        for n in 1..=2 {
            let _ = app.update(Message::CalendarPreviewFinished {
                generation: app.load_generation,
                uuid: uuid(n),
                result: Err("finished".into()),
            });
            assert_eq!(in_flight(&app), 4);
        }
        assert_eq!(started(&app), (1..=6).map(uuid).collect::<Vec<_>>());
        let _ = app.update(Message::CalendarPreviewFinished {
            generation: app.load_generation,
            uuid: uuid(3),
            result: Err("finished".into()),
        });
        assert_eq!(in_flight(&app), 3, "the unshown card never loads");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn leaving_a_calendar_panel_flushes_its_options_before_navigation() {
        let [tue, _] = drag_slots();
        let rows = [
            drag_row(1, "First", "tue", Some(tue[0])),
            drag_row(2, "Second", "tue", Some(tue[1])),
        ];
        let id = uuid(1);
        for (requested, expected) in [
            (Message::SelectCalendarCard(Some(uuid(2))), Some(uuid(2))),
            (Message::SelectCalendarCard(None), None),
            (
                Message::CalendarKey(Box::new(Message::CalendarEscapeKey)),
                None,
            ),
        ] {
            let root = tempfile::tempdir().unwrap();
            let mut app = drag_app(root.path(), &rows).await;
            let json = app.application.store().paths().json.clone();
            let before = std::fs::read(&json).unwrap();
            send(&mut app, Message::SelectCalendarCard(Some(id.clone()))).await;
            let price = |value: &str| Message::OptionPriceChanged {
                uuid: id.clone(),
                value: value.into(),
            };
            send(&mut app, price("not a price")).await;
            let messages = send(&mut app, requested.clone()).await;
            assert!(
                messages
                    .iter()
                    .any(|message| matches!(message, Message::OptionsSaved { result: Err(_), .. }))
            );
            assert_eq!(app.calendar_selected, Some(id.clone()));
            assert_eq!(app.publish_options[&id].price, "not a price");
            assert!(app.publish_options[&id].error.is_some());
            assert!(app.pending_navigation.is_none());
            assert_eq!(std::fs::read(&json).unwrap(), before);

            // Valid options do not allow leaving a failed metadata save. The committed
            // options remain visible even though the panel's reload never ran.
            send(&mut app, price("5")).await;
            edit(&mut app, &id, Field::Title, &"x".repeat(51));
            send(&mut app, requested.clone()).await;
            assert_eq!(app.calendar_selected, Some(id.clone()));
            assert!(app.status_message().unwrap().starts_with("Save failed"));
            assert_eq!(app.drafts[&id].title(), "x".repeat(51));
            assert_eq!(
                app.publication(&id).unwrap()["apparitions"][0]["priceIfNotFree"],
                5.0
            );
            assert_eq!(stored(&app, &id).0, "First");

            send(&mut app, price("7.5")).await;
            edit(&mut app, &id, Field::Title, "Revised before leaving");
            let save = app.update(requested);
            assert_eq!(
                app.calendar_selected,
                Some(id.clone()),
                "wait for durable save"
            );
            dispatch(&mut app, save).await;
            assert_eq!(app.calendar_selected, expected);
            assert!(!app.publish_options.contains_key(&id));
            assert_eq!(
                app.publication(&id).unwrap()["apparitions"][0]["priceIfNotFree"],
                7.5
            );
            let persisted = app.application.store().read().unwrap();
            assert_eq!(persisted[0]["apparitions"][0]["priceIfNotFree"], 7.5);
            assert_eq!(persisted[0]["title"], "Revised before leaving");
            assert_eq!(persisted[1], rows[1], "only the old panel's row was edited");
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn leaving_a_calendar_panel_flushes_metadata_without_an_options_draft() {
        let id = uuid(1);
        for (request, destination) in [
            (Message::SelectCalendarCard(Some(uuid(2))), Some(uuid(2))),
            (Message::SelectCalendarCard(None), None),
            (
                Message::CalendarKey(Box::new(Message::CalendarEscapeKey)),
                None,
            ),
        ] {
            let root = tempfile::tempdir().unwrap();
            let rows = [calendar_row(1, "a.png"), calendar_row(2, "b.png")];
            let mut app = loaded_offline_app(root.path(), &rows).await;
            app.active_tab = Tab::Calendar;
            send(&mut app, Message::SelectCalendarCard(Some(id.clone()))).await;
            let path = app.application.store().paths().json.clone();
            let before = std::fs::read(&path).unwrap();
            let invalid = "x".repeat(51);
            edit(&mut app, &id, Field::Title, &invalid);
            send(&mut app, request.clone()).await;
            assert_eq!(app.calendar_selected, Some(id.clone()));
            assert_eq!(app.drafts[&id].title(), invalid);
            assert!(
                app.status_message()
                    .unwrap()
                    .contains("title exceeds 50 characters")
            );
            assert!(app.pending_navigation.is_none());
            assert_eq!(std::fs::read(&path).unwrap(), before);
            assert!(app.publish_options.is_empty());

            edit(&mut app, &id, Field::Title, "Saved before leaving");
            // Escape must also work if the metadata save has already started.
            let saving = if matches!(request, Message::CalendarKey(_)) {
                let saving = app.update(Message::SaveDraft(id.clone()));
                assert!(run_task(app.update(request)).await.is_empty());
                saving
            } else {
                app.update(request)
            };
            assert_eq!(app.calendar_selected, Some(id.clone()));
            dispatch(&mut app, saving).await;
            assert_eq!(stored(&app, &id).0, "Saved before leaving");
            assert_eq!(app.calendar_selected, destination);
            assert!(!app.any_dirty());
        }
    }

    /// Escape closes the viewer opened from the panel, then the panel; Close closes it too.
    #[test]
    fn calendar_escape_closes_the_viewer_before_the_panel() {
        let (mut app, _root) = app();
        app.publications = Some(vec![calendar_row(1, "art.png")]);
        app.active_tab = Tab::Calendar;
        let _ = app.update(Message::SelectCalendarCard(Some(uuid(1))));
        assert_eq!(app.calendar_selected, Some(uuid(1)));
        let _ = app.update(Message::OpenViewer {
            path: "/art/a.png".into(),
            publication: Some(uuid(1)),
        });
        // The listener is off while the viewer is open: a stray Escape changes nothing.
        let _ = app.update(Message::CalendarKey(Box::new(Message::CalendarEscapeKey)));
        assert!(app.viewer.is_some());
        let _ = app.update(Message::ViewerKey(Named::Escape, Modifiers::NONE, 760.0));
        assert!(app.viewer.is_none());
        assert_eq!(app.calendar_selected, Some(uuid(1)), "the panel stays");
        let _ = app.update(Message::CalendarKey(Box::new(Message::CalendarEscapeKey)));
        assert_eq!(app.calendar_selected, None);
        let _ = app.update(Message::SelectCalendarCard(Some(uuid(1))));
        let _ = app.update(Message::SelectCalendarCard(None));
        assert_eq!(app.calendar_selected, None, "Close");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn calendar_selection_survives_a_refresh_only_while_its_publication_exists() {
        let root = tempfile::tempdir().unwrap();
        let rows = [calendar_row(1, "a.png"), calendar_row(2, "b.png")];
        let mut app = loaded_offline_app(root.path(), &rows).await;
        let _ = app.update(Message::SelectCalendarCard(Some(uuid(1))));
        send(&mut app, Message::Refresh).await;
        assert_eq!(app.calendar_selected, Some(uuid(1)));
        replace_rows(&app, vec![calendar_row(2, "b.png")]);
        send(&mut app, Message::Refresh).await;
        assert_eq!(app.calendar_selected, None);
    }

    /// On the Calendar, Tab and Shift+Tab move the card focus in board order and Enter opens
    /// the focused card's panel.
    #[test]
    fn calendar_tab_moves_card_focus_in_board_order_and_enter_opens_it() {
        let window = iced::window::Id::unique();
        assert!(matches!(
            calendar_keyboard_event(
                key_event(Named::Enter, iced::keyboard::Modifiers::NONE),
                iced::event::Status::Ignored,
                window,
            ),
            Some(Message::CalendarOpenKey)
        ));
        let (mut app, _root) = app();
        let planned = |n, basename, at: i64| {
            let mut row = calendar_row(n, basename);
            row["apparitionTimestampIfDifferentThanSubmission"] = at.into();
            row
        };
        let later = planned(1, "a.png", 1_700_100_000);
        app.publications = Some(vec![later, planned(2, "b.png", 1_700_002_800)]);
        app.active_tab = Tab::Calendar;
        let mut focus = |reverse| {
            app.advance_card_focus(reverse);
            app.calendar_focus.clone()
        };
        assert_eq!(
            [focus(false), focus(false), focus(false), focus(true)],
            [Some(uuid(2)), Some(uuid(1)), None, Some(uuid(1))]
        );
        let _ = app.update(Message::CalendarKey(Box::new(Message::CalendarOpenKey)));
        assert_eq!(app.calendar_selected, Some(uuid(1)));
    }

    /// Tab visits the Unscheduled strip in stored order, then the board in on-screen order: a
    /// day's items by time and a slot's cards in place order, locked before the queue.
    #[test]
    fn calendar_card_order_is_the_strip_then_the_board_with_slot_cards_in_place_order() {
        let root = tempfile::tempdir().unwrap();
        let mut config = Config::default();
        config.schedule.insert("timezone".into(), "UTC".into());
        let (mut app, _task) = offline_app(root.path(), &[], config);
        let now = 1_767_614_400; // Monday 5 January 2026, 12:00 UTC
        let slot = 1_767_729_600; // Tuesday 6 January 2026, 20:00 UTC: `default`'s next slot
        let row = |n, at: Option<i64>, locked: bool| {
            let mut row = calendar_row(n, "art.png");
            row["scheduleIsManual"] = locked.into();
            row["scheduleProfile"] = "default".into();
            match at {
                Some(at) => row["apparitionTimestampIfDifferentThanSubmission"] = at.into(),
                None => row["apparitions"] = serde_json::json!([]),
            }
            row
        };
        app.publications = Some(vec![
            row(1, Some(slot), false),
            row(2, Some(slot), true),
            row(3, None, false),
            row(4, Some(slot - 5 * 3600), true),
            row(5, None, false),
        ]);
        assert_eq!(calendar::card_order(&app, now), [3, 5, 4, 2, 1].map(uuid));
    }

    /// A Calendar row titled `title` in `profile`'s queue at `at`, or undated and locked in the
    /// Unscheduled strip without one.
    fn drag_row(n: u64, title: &str, profile: &str, at: Option<i64>) -> Value {
        let mut row = calendar_row(n, "art.png");
        row["title"] = title.into();
        row["scheduleProfile"] = profile.into();
        row["scheduleIsManual"] = at.is_none().into();
        match at {
            Some(at) => {
                row["apparitionTimestampIfDifferentThanSubmission"] = at.into();
                row["apparitions"][0]["tiers"] = serde_json::json!(["Basic"]);
            }
            None => row["apparitions"] = serde_json::json!([]),
        }
        row
    }

    /// In UTC: `tue` and `thu`, one place each, with different DeviantArt defaults.
    fn drag_config() -> Config {
        Config {
            tiers: vec!["Basic".into(), "Premium".into()],
            galleries: vec!["Source".into(), "Destination".into()],
            schedule: toml::from_str(
                "timezone = 'UTC'\n\
                 [[profiles]]\nname = 'tue'\nday = 'tuesday'\nhour = 20\nper_slot = 1\n\
                 default_tiers = ['Basic']\ndefault_galleries = ['Source']\n\
                 [[profiles]]\nname = 'thu'\nday = 'thursday'\nhour = 18\nper_slot = 1\n\
                 default_tiers = ['Premium']\ndefault_galleries = ['Destination']\ndefault_price = 5",
            )
            .unwrap(),
            ..Config::default()
        }
    }

    /// Each `drag_config` profile's upcoming slots, now.
    fn drag_slots() -> [Vec<i64>; 2] {
        let config = drag_config();
        let zone = crate::scheduling::timezone(&config).unwrap();
        let profiles = crate::scheduling::profiles(&config).unwrap();
        let now = calendar::now();
        [0, 1].map(|n| crate::scheduling::slots(&profiles[n], zone, now).unwrap())
    }

    /// A loaded app on the Calendar over `rows` in `drag_config`.
    async fn drag_app(root: &Path, rows: &[Value]) -> App {
        let (mut app, init) = offline_app(root, rows, drag_config());
        dispatch(&mut app, init).await;
        app.active_tab = Tab::Calendar;
        app
    }

    /// Drops `uuid` on `spot`; returns the move's task.
    fn drop_on(app: &mut App, n: u64, spot: calendar::Spot) -> Task<Message> {
        app.calendar_drag = Some(calendar::Drag {
            uuid: uuid(n),
            over: Some(spot),
            cursor: None,
            edge: false,
        });
        app.update(Message::CalendarDrop)
    }

    fn free(at: i64, profile: &str) -> calendar::Spot {
        calendar::Spot::Free {
            at,
            profile: profile.into(),
            index: 0,
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_profile_change_requires_resolving_its_own_unsaved_options() {
        let [tue, thu] = drag_slots();
        for drag in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let mut row = drag_row(1, "First", "tue", Some(tue[0]));
            row["apparitions"][0]["priceIfNotFree"] = 2.5.into();
            row["apparitions"][0]["galleries"] = serde_json::json!(["Source"]);
            let mut app = drag_app(root.path(), &[row]).await;
            let id = uuid(1);
            let change_profile = |app: &mut App| {
                if drag {
                    drop_on(app, 1, free(thu[0], "thu"))
                } else {
                    app.update(Message::PresetDate {
                        uuid: id.clone(),
                        profile: "thu".into(),
                    })
                }
            };
            let store = app.application.store().clone();
            let before = std::fs::read(&store.paths().json).unwrap();
            send(&mut app, Message::SelectCalendarCard(Some(id.clone()))).await;
            send(
                &mut app,
                Message::OptionPriceChanged {
                    uuid: id.clone(),
                    value: "7.5".into(),
                },
            )
            .await;
            let typed = ("2031-02-03".into(), "04:05".into());
            app.custom_dates.insert(id.clone(), typed.clone());
            let blocked = change_profile(&mut app);
            dispatch(&mut app, blocked).await;
            assert_eq!(std::fs::read(&store.paths().json).unwrap(), before);
            assert_eq!(
                app.custom_dates.get(&id),
                Some(&typed),
                "refused profile change erased date input (drag={drag})"
            );
            assert!(
                app.status_message()
                    .unwrap()
                    .contains("Save or discard unsaved DeviantArt options")
            );
            assert_eq!(app.publish_options[&id].price, "7.5");
            assert_eq!(app.calendar_selected, Some(id.clone()));

            let resolve = if drag {
                Message::DiscardOptions(id.clone())
            } else {
                Message::SaveOptions(id.clone())
            };
            send(&mut app, resolve).await;
            let moved = change_profile(&mut app);
            dispatch(&mut app, moved).await;
            assert!(!app.custom_dates.contains_key(&id));
            let bytes = std::fs::read(&store.paths().json).unwrap();
            send(&mut app, Message::SaveOptions(id.clone())).await;
            assert_eq!(std::fs::read(&store.paths().json).unwrap(), bytes);
            let row = app.publication(&id).unwrap();
            assert_eq!(row["scheduleProfile"], "thu");
            assert_eq!(row["apparitions"][0]["priceIfNotFree"], 5.0);
            assert_eq!(
                row["apparitions"][0]["tiers"],
                serde_json::json!(["Premium"])
            );
            assert_eq!(
                row["apparitions"][0]["galleries"],
                serde_json::json!(["Destination"])
            );
        }
    }

    fn day_of(at: i64, format: &str) -> String {
        chrono::DateTime::from_timestamp(at, 0)
            .unwrap()
            .format(format)
            .to_string()
    }

    /// A sent row and a row a send holds cannot be dragged and the status line says why; a
    /// locked unsent row and a strip row can.
    #[test]
    fn only_unsent_unheld_calendar_cards_can_be_dragged() {
        let (mut app, _root) = app();
        let mut sent = calendar_row(1, "sent.png");
        sent["apparitions"][0]["state"] = "published_or_scheduled".into();
        let mut locked = calendar_row(3, "locked.png");
        locked["scheduleIsManual"] = true.into();
        let strip = drag_row(4, "Strip", "default", None);
        app.publications = Some(vec![sent, calendar_row(2, "held.png"), locked, strip]);
        app.publish_locks = Some(HashSet::from([uuid(2)]));
        app.active_tab = Tab::Calendar;
        let mut grab = |n| {
            app.calendar_drag = None;
            app.result = None;
            let _ = app.update(Message::CalendarGrab(uuid(n)));
            (app.calendar_drag.is_some(), app.result.clone())
        };
        assert_eq!(
            grab(1),
            (
                false,
                Some("Title cannot move: something was sent for it".into())
            )
        );
        assert_eq!(
            grab(2),
            (
                false,
                Some("Title cannot move: a send in flight or unresolved holds it".into())
            )
        );
        assert_eq!(grab(3), (true, None));
        assert_eq!(grab(4), (true, None));
    }

    /// What a Calendar card alone publishes for `gestures`, each an event with the pointer at
    /// its point, a card's width from the left.
    async fn card_gestures(app: &App, n: u64, gestures: &[(f32, iced::Event)]) -> Vec<Message> {
        gestures_on(app, n, false, gestures).await.unwrap()
    }

    /// What a Calendar card alone publishes for `gestures`, each an event with the pointer at
    /// its point below the card's top, half a card's width from the left; `on_toggle`, below
    /// its lock toggle's centre instead, and none without a toggle.
    async fn gestures_on(
        app: &App,
        n: u64,
        on_toggle: bool,
        gestures: &[(f32, iced::Event)],
    ) -> Option<Vec<Message>> {
        use iced::advanced::widget::{Id, Operation};
        use iced_runtime::{
            core::{Size, clipboard},
            user_interface::{Cache, UserInterface},
        };
        struct Toggle(Option<iced::Rectangle>);
        impl Operation for Toggle {
            fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) {
                operate(self);
            }
            fn container(&mut self, id: Option<&Id>, bounds: iced::Rectangle) {
                if id == Some(&Id::new("calendar-lock-toggle")) {
                    self.0 = Some(bounds);
                }
            }
        }
        let mut renderer = headless_renderer().await;
        let row = app.publication(&uuid(n)).unwrap();
        let card = calendar::card_view(app, &uuid(n), row, None, false, None);
        let size = Size::new(100.0, 300.0);
        let mut ui = UserInterface::build(card, size, Cache::new(), &mut renderer);
        let mut toggle = Toggle(None);
        ui.operate(&renderer, &mut toggle);
        let origin = match (on_toggle, toggle.0) {
            (false, _) => iced::Point::new(50.0, 0.0),
            (true, Some(bounds)) => bounds.center(),
            (true, None) => return None,
        };
        let mut messages = Vec::new();
        for (y, event) in gestures {
            let cursor = iced::mouse::Cursor::Available(origin + iced::Vector::new(0.0, *y));
            let events = [event.clone()];
            ui.update(
                &events,
                cursor,
                &mut renderer,
                &mut clipboard::Null,
                &mut messages,
            );
        }
        messages.retain(|message| {
            matches!(
                message,
                Message::SelectCalendarCard(_) | Message::CalendarGrab(_) | Message::SetLock { .. }
            )
        });
        Some(messages)
    }

    /// A press and release without movement selects the card, draggable or not, and writes
    /// nothing; moved past the threshold, it asks to be dragged instead of selecting.
    #[tokio::test(flavor = "current_thread")]
    async fn a_calendar_card_click_selects_and_a_move_past_the_threshold_drags() {
        use iced::mouse::{Button, Event::*};
        let root = tempfile::tempdir().unwrap();
        let mut sent = calendar_row(2, "sent.png");
        sent["apparitions"][0]["state"] = "published_or_scheduled".into();
        let mut app = loaded_offline_app(root.path(), &[calendar_row(1, "a.png"), sent]).await;
        app.active_tab = Tab::Calendar;
        let before = std::fs::read(&app.application.store().paths().json).unwrap();
        let press = iced::Event::Mouse(ButtonPressed(Button::Left));
        let release = iced::Event::Mouse(ButtonReleased(Button::Left));
        let moved = |y| {
            let position = iced::Point::new(50.0, y);
            iced::Event::Mouse(CursorMoved { position })
        };
        for n in [1, 2] {
            let click = [(10.0, press.clone()), (10.0, release.clone())];
            let messages = card_gestures(&app, n, &click).await;
            assert!(
                matches!(&messages[..], [Message::SelectCalendarCard(Some(id))] if *id == uuid(n)),
                "{messages:?}"
            );
            for message in messages {
                let _ = app.update(message);
            }
            assert_eq!(app.calendar_selected, Some(uuid(n)));
            assert!(!app.busy && app.calendar_drag.is_none());
        }
        let wobble = [
            (10.0, press.clone()),
            (13.0, moved(13.0)),
            (13.0, release.clone()),
        ];
        let messages = card_gestures(&app, 1, &wobble).await;
        assert!(
            matches!(&messages[..], [Message::SelectCalendarCard(_)]),
            "{messages:?}"
        );
        let drag = [(10.0, press), (20.0, moved(20.0)), (20.0, release)];
        let messages = card_gestures(&app, 1, &drag).await;
        assert!(
            matches!(&messages[..], [Message::CalendarGrab(id)] if *id == uuid(1)),
            "{messages:?}"
        );
        let after = std::fs::read(&app.application.store().paths().json).unwrap();
        assert_eq!(before, after);
    }

    /// While a save or a publish run is under way, no drag starts and the status line says
    /// why; one that becomes busy during a drag drops nothing.
    #[test]
    fn a_calendar_drag_waits_for_a_save_or_a_publish_run() {
        let (mut app, _root) = app();
        app.publications = Some(vec![calendar_row(1, "a.png")]);
        app.active_tab = Tab::Calendar;
        let before = std::fs::read(&app.application.store().paths().json).unwrap();
        app.busy = true;
        let _ = app.update(Message::CalendarGrab(uuid(1)));
        assert!(app.calendar_drag.is_none());
        let save = "Wait for the current save to finish before moving a card";
        assert_eq!(app.status_message(), Some(save));
        app.busy = false;
        app.publish_active = true;
        let _ = app.update(Message::CalendarGrab(uuid(1)));
        assert!(app.calendar_drag.is_none());
        let publish = "Publishing is active; move cards after it finishes";
        assert_eq!(app.status_message(), Some(publish));

        app.publish_active = false;
        let _ = app.update(Message::CalendarGrab(uuid(1)));
        assert!(app.calendar_drag.is_some());
        app.busy = true;
        let day = chrono::NaiveDate::from_ymd_opt(2099, 1, 1).unwrap();
        let drop = drop_on(&mut app, 1, calendar::Spot::Day(day));
        assert!(iced_runtime::task::into_stream(drop).is_none());
        assert!(app.calendar_drag.is_none() && app.calendar_move.is_none());
        assert_eq!(app.status_message(), Some(save));
        let after = std::fs::read(&app.application.store().paths().json).unwrap();
        assert_eq!(before, after);
    }

    /// Escape during a drag cancels only the drag; the next one closes the panel.
    #[test]
    fn escape_cancels_a_calendar_drag_before_the_panel() {
        let (mut app, _root) = app();
        app.publications = Some(vec![calendar_row(1, "a.png")]);
        app.active_tab = Tab::Calendar;
        let _ = app.update(Message::SelectCalendarCard(Some(uuid(1))));
        let _ = app.update(Message::CalendarGrab(uuid(1)));
        assert!(app.calendar_drag.is_some());
        let _ = app.update(Message::CalendarKey(Box::new(Message::CalendarEscapeKey)));
        assert!(app.calendar_drag.is_none());
        assert_eq!(app.calendar_selected, Some(uuid(1)), "the panel stays");
        let _ = app.update(Message::CalendarKey(Box::new(Message::CalendarEscapeKey)));
        assert_eq!(app.calendar_selected, None);
    }

    /// Runs `task`, answering its widget operations as the Calendar list laid out at `list` and
    /// scrolled to `offset` of `end` would, and sends `app` its messages. Returns where the list
    /// ends up and the offset stored, if any.
    async fn on_list(
        app: &mut App,
        task: Task<Message>,
        list: iced::Rectangle,
        offset: f32,
        end: f32,
    ) -> (f32, Option<f32>) {
        use iced::widget::scrollable::{AbsoluteOffset, RelativeOffset};
        /// The list's offset, and how far it can scroll.
        struct List(f32, f32);
        impl iced::advanced::widget::operation::Scrollable for List {
            fn snap_to(&mut self, _: RelativeOffset<Option<f32>>) {}
            fn scroll_to(&mut self, _: AbsoluteOffset<Option<f32>>) {}
            fn scroll_by(&mut self, by: AbsoluteOffset, _: iced::Rectangle, _: iced::Rectangle) {
                self.0 = (self.0 + by.y).clamp(0.0, self.1);
            }
        }
        let (mut state, mut stored) = (List(offset, end), None);
        let Some(mut actions) = iced_runtime::task::into_stream(task) else {
            return (offset, None);
        };
        let id = iced::advanced::widget::Id::new(Tab::Calendar.scroll_id());
        let content = iced::Rectangle {
            height: list.height + end,
            ..list
        };
        while let Some(action) = actions.next().await {
            match action {
                Action::Widget(mut operation) => {
                    let translation = iced::Vector::new(0.0, state.0);
                    operation.scrollable(Some(&id), list, content, translation, &mut state);
                    let _ = operation.finish();
                }
                Action::Output(message) => {
                    if let Message::Scrolled(Tab::Calendar, at) = message {
                        stored = Some(at.y);
                    }
                    let _ = app.update(message);
                }
                _ => {}
            }
        }
        (state.0, stored)
    }

    /// One drag tick over the Calendar list laid out at `list` and scrolled to `offset` of
    /// `end`: where it scrolled the list and the offset it stored, or none when it scrolled
    /// nothing.
    async fn autoscroll_tick(
        app: &mut App,
        list: iced::Rectangle,
        offset: f32,
        end: f32,
    ) -> Option<(f32, f32)> {
        let task = app.update(Message::CalendarAutoscroll);
        let (at, stored) = on_list(app, task, list, offset, end).await;
        Some((at, stored?))
    }

    /// A drag tick with the pointer in the list's 40 px top or bottom band scrolls it 12 px that
    /// way, as far as the list goes, and stores the offset like a user scroll. Elsewhere in the
    /// list, beside or above it, at the end it would scroll towards, with the pointer gone from
    /// the window, after Escape, a drop or a drop refused while a save runs, a tick asks
    /// nothing.
    #[tokio::test(flavor = "current_thread")]
    async fn a_calendar_drag_tick_scrolls_only_with_the_pointer_in_an_edge_band() {
        let (mut app, _root) = app();
        app.publications = Some(vec![calendar_row(1, "a.png")]);
        app.active_tab = Tab::Calendar;
        let list =
            iced::Rectangle::new(iced::Point::new(20.0, 100.0), iced::Size::new(800.0, 600.0));
        let hold = |app: &mut App, x, y| {
            app.calendar_drag = Some(calendar::Drag {
                uuid: uuid(1),
                over: None,
                cursor: Some(iced::Point::new(x, y)),
                edge: false,
            });
        };
        let scrolled = |offset: f32| Some((offset, offset));
        hold(&mut app, 400.0, 690.0);
        let tick = autoscroll_tick(&mut app, list, 500.0, 2000.0).await;
        assert_eq!(tick, scrolled(512.0));
        assert_eq!(app.scroll_offsets[&Tab::Calendar].y, 512.0, "stored");
        let tick = autoscroll_tick(&mut app, list, 1995.0, 2000.0).await;
        assert_eq!(tick, scrolled(2000.0));
        assert_eq!(autoscroll_tick(&mut app, list, 2000.0, 2000.0).await, None);
        hold(&mut app, 400.0, 110.0);
        let tick = autoscroll_tick(&mut app, list, 500.0, 2000.0).await;
        assert_eq!(tick, scrolled(488.0));
        assert_eq!(autoscroll_tick(&mut app, list, 0.0, 2000.0).await, None);
        for (x, y) in [(400.0, 400.0), (900.0, 690.0), (400.0, 60.0)] {
            hold(&mut app, x, y);
            let tick = autoscroll_tick(&mut app, list, 500.0, 2000.0).await;
            assert_eq!(tick, None, "{x},{y}");
        }

        hold(&mut app, 400.0, 690.0);
        let _ = app.update(Message::CalendarDragMoved(None));
        let tick = autoscroll_tick(&mut app, list, 500.0, 2000.0).await;
        assert_eq!(tick, None, "left");
        let back = Message::CalendarDragMoved(Some(iced::Point::new(400.0, 690.0)));
        let _ = app.update(back);
        let tick = autoscroll_tick(&mut app, list, 500.0, 2000.0).await;
        assert!(tick.is_some(), "back in the window");
        let _ = app.update(Message::CalendarKey(Box::new(Message::CalendarEscapeKey)));
        let tick = autoscroll_tick(&mut app, list, 500.0, 2000.0).await;
        assert_eq!(tick, None, "Escape");
        hold(&mut app, 400.0, 690.0);
        let _ = app.update(Message::CalendarDrop);
        let tick = autoscroll_tick(&mut app, list, 500.0, 2000.0).await;
        assert_eq!(tick, None, "dropped");
        hold(&mut app, 400.0, 690.0);
        app.busy = true;
        let _ = app.update(Message::CalendarDrop);
        assert!(app.calendar_drag.is_none(), "a refused drop ends the drag");
        let tick = autoscroll_tick(&mut app, list, 500.0, 2000.0).await;
        assert_eq!(tick, None, "refused");
    }

    /// Drag ticks run only while the pointer is in an edge band: moving into one starts them,
    /// and moving out, reaching the end of the list or leaving the window stops them.
    #[tokio::test(flavor = "current_thread")]
    async fn calendar_drag_ticks_run_only_with_the_pointer_in_an_edge_band() {
        let (mut app, _root) = app();
        app.publications = Some(vec![calendar_row(1, "a.png")]);
        app.active_tab = Tab::Calendar;
        let list = iced::Rectangle::new(iced::Point::ORIGIN, iced::Size::new(800.0, 600.0));
        let _ = app.update(Message::CalendarGrab(uuid(1)));
        let ticking = |app: &App| app.calendar_drag.as_ref().unwrap().edge;
        let point = |y| Message::CalendarDragMoved(Some(iced::Point::new(400.0, y)));
        for (y, edge) in [(590.0, true), (300.0, false), (10.0, true)] {
            let task = app.update(point(y));
            on_list(&mut app, task, list, 500.0, 2000.0).await;
            assert_eq!(ticking(&app), edge, "{y}");
        }
        autoscroll_tick(&mut app, list, 0.0, 2000.0).await;
        assert!(!ticking(&app), "at the first week");
        let task = app.update(point(590.0));
        on_list(&mut app, task, list, 500.0, 2000.0).await;
        assert!(ticking(&app));
        let _ = app.update(Message::CalendarDragMoved(None));
        assert!(!ticking(&app), "out of the window");
    }

    /// After a scroll step, the hover messages it causes move the target: a release then drops
    /// on the spot now under the pointer, not the one before the step.
    #[tokio::test(flavor = "current_thread")]
    async fn a_drop_after_a_calendar_scroll_step_goes_to_the_newly_hovered_spot() {
        let root = tempfile::tempdir().unwrap();
        let [tue, _] = drag_slots();
        let rows = [
            drag_row(1, "First", "tue", Some(tue[0])),
            drag_row(2, "Second", "tue", Some(tue[1])),
        ];
        let mut app = drag_app(root.path(), &rows).await;
        let list = iced::Rectangle::new(iced::Point::ORIGIN, iced::Size::new(800.0, 600.0));
        app.calendar_drag = Some(calendar::Drag {
            uuid: uuid(1),
            over: Some(free(tue[2], "tue")),
            cursor: Some(iced::Point::new(400.0, 590.0)),
            edge: true,
        });
        assert!(autoscroll_tick(&mut app, list, 0.0, 5000.0).await.is_some());
        for (spot, inside) in [(free(tue[2], "tue"), false), (free(tue[5], "tue"), true)] {
            let _ = app.update(Message::CalendarHover(spot, inside));
        }
        send(&mut app, Message::CalendarDrop).await;
        let stored = app.application.store().read().unwrap();
        let first = stored.iter().find(|row| row["uuid"] == uuid(1)).unwrap();
        assert_eq!(
            first["apparitionTimestampIfDifferentThanSubmission"],
            tue[5]
        );
    }

    /// A move's reply after a newer reload request marks nothing, but still frees the app and
    /// reloads the store it changed.
    #[tokio::test(flavor = "current_thread")]
    async fn a_calendar_move_reply_after_a_newer_reload_marks_nothing() {
        let root = tempfile::tempdir().unwrap();
        let [tue, _] = drag_slots();
        let rows = [
            drag_row(1, "First", "tue", Some(tue[0])),
            drag_row(2, "Second", "tue", Some(tue[1])),
        ];
        let mut app = drag_app(root.path(), &rows).await;
        let typed = ("2031-02-03".to_owned(), "04:05".to_owned());
        app.custom_dates.insert(uuid(2), typed);
        let task = drop_on(&mut app, 2, free(tue[3], "tue"));
        assert!(app.busy);
        assert!(
            app.custom_dates.contains_key(&uuid(2)),
            "the move has not saved yet"
        );
        send(&mut app, Message::Refresh).await;
        assert!(
            app.custom_dates.is_empty(),
            "Refresh still clears date input"
        );
        let refreshed = app.load_generation;
        let later = ("2032-05-04".into(), "08:09".into());
        app.custom_dates.insert(uuid(2), later.clone());
        dispatch(&mut app, task).await;
        assert_eq!(app.custom_dates.get(&uuid(2)), Some(&later));
        assert!(!app.busy && app.calendar_moved.is_empty() && app.calendar_move.is_none());
        assert!(app.calendar_glide.is_none(), "nothing glides");
        assert_eq!(app.load_generation, refreshed + 1, "the reply reloads");
        let shown = &app.publication(&uuid(2)).unwrap();
        assert_eq!(
            shown["apparitionTimestampIfDifferentThanSubmission"],
            tue[3]
        );
        assert!(
            app.status_message()
                .is_none_or(|status| !status.contains("moved to"))
        );
    }

    /// Sends the frame that ends the glide, 300 ms after its start.
    async fn end_glide(app: &mut App) {
        let start = app.calendar_glide.as_ref().expect("a glide").at;
        send(
            app,
            Message::CalendarFrame(start + Duration::from_millis(300)),
        )
        .await;
    }

    /// The reload after a move marks every card it placed differently, a strip row's "from
    /// Unscheduled" included, once they glide into place, and sums the move up. Selecting keeps
    /// the markers; another reload or the next drop clears them.
    #[tokio::test(flavor = "current_thread")]
    async fn calendar_move_markers_last_until_the_next_reload_or_drop() {
        let root = tempfile::tempdir().unwrap();
        let [tue, thu] = drag_slots();
        let rows = [
            drag_row(1, "First", "tue", Some(tue[0])),
            drag_row(2, "Second", "tue", Some(tue[1])),
            drag_row(3, "Strip", "tue", None),
        ];
        let mut app = drag_app(root.path(), &rows).await;
        let task = drop_on(&mut app, 3, free(tue[2], "tue"));
        dispatch(&mut app, task).await;
        end_glide(&mut app).await;
        let marked = HashMap::from([(uuid(3), "from Unscheduled".to_owned())]);
        assert_eq!(app.calendar_moved, marked);
        let to = day_of(tue[2], "%a %-d %b");
        assert_eq!(app.status_message(), Some(&*format!("Strip moved to {to}")));
        send(&mut app, Message::SelectCalendarCard(Some(uuid(1)))).await;
        assert_eq!(app.calendar_moved, marked, "selecting keeps the markers");
        send(&mut app, Message::Refresh).await;
        assert!(app.calendar_moved.is_empty(), "another reload clears them");

        let task = drop_on(&mut app, 1, free(thu[1], "thu"));
        dispatch(&mut app, task).await;
        end_glide(&mut app).await;
        let from = |at| format!("from {}", day_of(at, "%a %-d"));
        let marked = HashMap::from([(uuid(1), from(tue[0])), (uuid(2), from(tue[1]))]);
        assert_eq!(app.calendar_moved, marked);
        let to = day_of(thu[1], "%a %-d %b");
        let summary =
            format!("First moved to {to}; 1 other rescheduled. Tiers and price now follow thu");
        assert_eq!(app.status_message(), Some(&*summary));
        let moved = app.publication(&uuid(1)).unwrap();
        assert_eq!(
            moved["apparitions"][0]["tiers"],
            serde_json::json!(["Premium"])
        );
        assert_eq!(moved["apparitions"][0]["priceIfNotFree"], 5.0);

        let _next = drop_on(&mut app, 2, free(tue[3], "tue"));
        assert!(app.calendar_moved.is_empty(), "the next drop clears them");
    }

    /// The two-card cascade the markers test makes: First dropped on Thursday's second slot,
    /// which moves Second up into First's place. Returns the markers it gives.
    async fn cascade(app: &mut App) -> HashMap<String, String> {
        let [tue, thu] = drag_slots();
        let task = drop_on(app, 1, free(thu[1], "thu"));
        dispatch(app, task).await;
        let from = |at| format!("from {}", day_of(at, "%a %-d"));
        HashMap::from([(uuid(1), from(tue[0])), (uuid(2), from(tue[1]))])
    }

    /// When a move's reload lands, exactly the cards it placed differently glide for 300 ms
    /// with no markers, while the status line already sums the move up. The frame at 300 ms
    /// ends the glide and shows the markers; the glide writes nothing.
    #[tokio::test(flavor = "current_thread")]
    async fn a_calendar_move_glides_its_moved_cards_then_marks_them() {
        let root = tempfile::tempdir().unwrap();
        let [tue, _] = drag_slots();
        let mut locked = drag_row(3, "Locked", "tue", Some(tue[5]));
        locked["scheduleIsManual"] = true.into();
        let rows = [
            drag_row(1, "First", "tue", Some(tue[0])),
            drag_row(2, "Second", "tue", Some(tue[1])),
            locked,
        ];
        let mut app = drag_app(root.path(), &rows).await;
        let marked = cascade(&mut app).await;
        let json = app.application.store().paths().json.clone();
        let stored = std::fs::read(&json).unwrap();
        let glide = app.calendar_glide.as_ref().expect("a glide");
        assert_eq!(glide.markers, marked, "exactly the moved cards glide");
        assert!(app.calendar_moved.is_empty(), "no marker while they glide");
        assert!(app.status_message().unwrap().starts_with("First moved to"));
        let start = glide.at;
        send(
            &mut app,
            Message::CalendarFrame(start + Duration::from_millis(150)),
        )
        .await;
        assert!(app.calendar_glide.is_some(), "still gliding at 150 ms");
        assert!(app.calendar_moved.is_empty());
        send(
            &mut app,
            Message::CalendarFrame(start + Duration::from_millis(300)),
        )
        .await;
        assert!(
            app.calendar_glide.is_none(),
            "ended at 300 ms: no more frames"
        );
        assert_eq!(app.calendar_moved, marked);
        assert_eq!(
            std::fs::read(&json).unwrap(),
            stored,
            "the glide writes nothing"
        );
    }

    /// A drop, a Refresh or a tab change ends a glide at once with its markers. A drop that
    /// moves a card then clears them, as does the Refresh's reload; a tab change keeps them.
    #[tokio::test(flavor = "current_thread")]
    async fn a_calendar_glide_ends_at_a_drop_a_refresh_or_a_tab_change() {
        let root = tempfile::tempdir().unwrap();
        let [tue, _] = drag_slots();
        let rows = [
            drag_row(1, "First", "tue", Some(tue[0])),
            drag_row(2, "Second", "tue", Some(tue[1])),
        ];
        let mut app = drag_app(root.path(), &rows).await;
        cascade(&mut app).await;
        let next = drop_on(&mut app, 2, free(tue[3], "tue"));
        assert!(app.calendar_glide.is_none(), "a drop ends the glide");
        assert!(
            app.calendar_moved.is_empty(),
            "and the move clears the markers"
        );

        dispatch(&mut app, next).await;
        let marked = app
            .calendar_glide
            .as_ref()
            .expect("a glide")
            .markers
            .clone();
        let refresh = app.update(Message::Refresh);
        assert!(app.calendar_glide.is_none(), "Refresh ends the glide");
        assert_eq!(app.calendar_moved, marked);
        dispatch(&mut app, refresh).await;
        assert!(
            app.calendar_moved.is_empty(),
            "its reload clears the markers"
        );

        let task = drop_on(&mut app, 1, free(tue[4], "tue"));
        dispatch(&mut app, task).await;
        let marked = app
            .calendar_glide
            .as_ref()
            .expect("a glide")
            .markers
            .clone();
        send(&mut app, Message::Navigate(Tab::Pick)).await;
        assert!(app.calendar_glide.is_none(), "a tab change ends the glide");
        assert_eq!(app.calendar_moved, marked, "and keeps the markers");
    }

    /// A move the operation refuses leaves the store as it was, marks nothing and says why.
    #[tokio::test(flavor = "current_thread")]
    async fn a_refused_calendar_move_changes_nothing_and_says_why() {
        let root = tempfile::tempdir().unwrap();
        // Midnight slots are never later today, so today is a day without an upcoming slot.
        let mut config = drag_config();
        config.schedule = toml::from_str("timezone = 'UTC'\nday = 'monday'\nhour = 0").unwrap();
        let now = calendar::now();
        let today = chrono::DateTime::from_timestamp(now, 0)
            .unwrap()
            .date_naive();
        let midnight = |date: chrono::NaiveDate| date.and_hms_opt(0, 0, 0).unwrap().and_utc();
        let tomorrow = midnight(today.succ_opt().unwrap()).timestamp();
        let mut row = drag_row(1, "Late", "default", Some(tomorrow));
        row["scheduleIsManual"] = true.into();
        let (mut app, init) = offline_app(root.path(), &[row], config);
        dispatch(&mut app, init).await;
        app.active_tab = Tab::Calendar;
        let before = std::fs::read(&app.application.store().paths().json).unwrap();
        let task = drop_on(&mut app, 1, calendar::Spot::Day(today));
        dispatch(&mut app, task).await;
        let after = std::fs::read(&app.application.store().paths().json).unwrap();
        assert_eq!(before, after);
        assert!(app.calendar_moved.is_empty() && !app.busy);
        assert!(app.calendar_glide.is_none(), "nothing glides");
        let status = app.status_message().unwrap();
        assert!(
            status.starts_with("Could not move Late: ") && status.contains("into the past"),
            "{status}"
        );
    }

    /// Lock keeps the card's date and shows its badge; Unlock puts a locked card back at the end
    /// of its queue, where the next free slot is.
    #[tokio::test(flavor = "current_thread")]
    async fn calendar_panel_lock_and_unlock_flip_the_store_and_unlock_rejoins_the_queue() {
        let root = tempfile::tempdir().unwrap();
        let [tue, _] = drag_slots();
        let mut locked = drag_row(1, "Locked", "tue", Some(tue[3]));
        locked["scheduleIsManual"] = true.into();
        let rows = [locked, drag_row(2, "Queue", "tue", Some(tue[0]))];
        let mut app = drag_app(root.path(), &rows).await;
        let stored = |app: &App, n| {
            let rows = app.application.store().read().unwrap();
            let row = rows.iter().find(|row| row["uuid"] == uuid(n)).unwrap();
            let at = &row["apparitionTimestampIfDifferentThanSubmission"];
            (row["scheduleIsManual"].as_bool(), at.as_i64())
        };
        let lock = |n, locked| Message::SetLock {
            uuid: uuid(n),
            locked,
        };
        let has_lock_badge = |app: &App, n| {
            let row = app.publication(&uuid(n)).unwrap();
            calendar::badges(app, row)
                .iter()
                .any(|badge| badge.text == "lock")
        };
        assert!(!has_lock_badge(&app, 2));
        send(&mut app, lock(2, true)).await;
        assert_eq!(stored(&app, 2), (Some(true), Some(tue[0])));
        assert!(has_lock_badge(&app, 2), "the badge follows the reload");
        assert_eq!(app.status_message(), Some("Saved schedule date"));
        send(&mut app, lock(1, false)).await;
        assert_eq!(stored(&app, 1), (Some(false), Some(tue[1])));
        assert!(!has_lock_badge(&app, 1));
        assert!(app.calendar_moved.is_empty(), "a panel save marks no move");
    }

    /// Lock on an undated card, and every control while a save or publish run is under way,
    /// write nothing; the status line says why.
    #[tokio::test(flavor = "current_thread")]
    async fn calendar_panel_refusals_leave_the_store_byte_identical_and_say_why() {
        let root = tempfile::tempdir().unwrap();
        let mut strip = drag_row(1, "Strip", "tue", None);
        strip["scheduleIsManual"] = false.into();
        let mut app = drag_app(root.path(), &[strip]).await;
        let json = app.application.store().paths().json.clone();
        let before = std::fs::read(&json).unwrap();
        send(
            &mut app,
            Message::SetLock {
                uuid: uuid(1),
                locked: true,
            },
        )
        .await;
        let status = app.status_message().unwrap();
        assert!(
            status.starts_with("Could not save the date: ") && status.contains("cannot be locked"),
            "{status}"
        );
        assert!(!app.busy);
        let _ = app.update(Message::CustomDate {
            uuid: uuid(1),
            value: "2031-02-03".into(),
        });
        let save = "Wait for the current save to finish before moving a card";
        let publish = "Publishing is active; move cards after it finishes";
        for (busy, publish_active, wait) in [(true, false, save), (false, true, publish)] {
            (app.busy, app.publish_active) = (busy, publish_active);
            for message in [
                Message::PresetDate {
                    uuid: uuid(1),
                    profile: "thu".into(),
                },
                Message::SaveCustomDate(uuid(1)),
                Message::SetLock {
                    uuid: uuid(1),
                    locked: true,
                },
            ] {
                app.result = None;
                let task = app.update(message);
                assert!(iced_runtime::task::into_stream(task).is_none());
                assert_eq!(app.status_message(), Some(wait));
            }
        }
        assert!(
            app.custom_dates.contains_key(&uuid(1)),
            "a refusal keeps the input"
        );
        assert_eq!(std::fs::read(&json).unwrap(), before);
    }

    #[test]
    fn calendar_panel_offers_no_controls_on_a_sent_publication() {
        let (app, _root) = app();
        let unsent = calendar_row(1, "a.png");
        let mut sent = calendar_row(2, "b.png");
        sent["apparitions"][0]["state"] = "published_or_scheduled".into();
        assert!(schedule::panel_controls(&app, &unsent).is_some());
        assert!(schedule::panel_controls(&app, &sent).is_none());
    }

    /// A row's stored lock and planned date.
    fn stored_lock(app: &App, n: u64) -> (Option<bool>, Option<i64>) {
        let rows = app.application.store().read().unwrap();
        let row = rows.iter().find(|row| row["uuid"] == uuid(n)).unwrap();
        let at = &row["apparitionTimestampIfDifferentThanSubmission"];
        (row["scheduleIsManual"].as_bool(), at.as_i64())
    }

    /// The letter L or U, `text` in either case, pressed with `modifiers`, as a key repeat or
    /// not.
    fn letter_key(text: &str, modifiers: Modifiers, repeat: bool) -> iced::Event {
        use iced::keyboard::key::{Code, Physical};
        let code = if text.eq_ignore_ascii_case("u") {
            Code::KeyU
        } else {
            Code::KeyL
        };
        iced::Event::Keyboard(iced::keyboard::Event::KeyPressed {
            key: Key::Character(text.into()),
            modified_key: Key::Character(text.into()),
            physical_key: Physical::Code(code),
            location: iced::keyboard::Location::Standard,
            modifiers,
            text: Some(text.into()),
            repeat,
        })
    }

    /// What pressing `letter` does on the board: the listener's message, sent.
    async fn press(app: &mut App, letter: &str) {
        let window = iced::window::Id::unique();
        let event = letter_key(letter, Modifiers::NONE, false);
        let message = calendar_keyboard_event(event, iced::event::Status::Ignored, window);
        send(app, Message::CalendarKey(Box::new(message.unwrap()))).await;
    }

    /// A click on an unsent card's lock toggle locks it at its date, and on the locked card
    /// unlocks it back into its queue; neither selects the card, and a press on the toggle never
    /// drags it, even moved past the threshold. A sent card shows its lock badge, no toggle.
    #[tokio::test(flavor = "current_thread")]
    async fn a_calendar_card_lock_toggle_flips_the_lock_without_selecting_or_dragging() {
        use iced::mouse::{Button, Event::*};
        let root = tempfile::tempdir().unwrap();
        let [tue, _] = drag_slots();
        let mut sent = drag_row(3, "Sent", "tue", Some(tue[0]));
        sent["apparitions"][0]["state"] = "published_or_scheduled".into();
        let rows = [
            drag_row(1, "First", "tue", Some(tue[0])),
            drag_row(2, "Second", "tue", Some(tue[1])),
            sent,
        ];
        let mut app = drag_app(root.path(), &rows).await;
        let press = iced::Event::Mouse(ButtonPressed(Button::Left));
        let release = iced::Event::Mouse(ButtonReleased(Button::Left));
        let click = [(0.0, press.clone()), (0.0, release.clone())];
        for lock in [true, false] {
            let messages = gestures_on(&app, 2, true, &click).await.unwrap();
            assert!(
                matches!(&messages[..], [Message::SetLock { uuid: id, locked }]
                    if *id == uuid(2) && *locked == lock),
                "{messages:?}"
            );
            send(&mut app, messages.into_iter().next().unwrap()).await;
            assert_eq!(stored_lock(&app, 2), (Some(lock), Some(tue[1])));
            assert_eq!(app.status_message(), Some("Saved schedule date"));
        }
        assert_eq!(app.calendar_selected, None, "the toggle opens no panel");
        assert!(app.calendar_moved.is_empty(), "a lock marks no move");

        // Up onto the card's thumbnail, past the drag threshold.
        let position = iced::Point::new(50.0, 0.0);
        let pulled = [
            (0.0, press),
            (-20.0, iced::Event::Mouse(CursorMoved { position })),
            (-20.0, release),
        ];
        let messages = gestures_on(&app, 1, true, &pulled).await.unwrap();
        assert!(messages.is_empty(), "{messages:?}");
        let sent = gestures_on(&app, 3, true, &click).await;
        assert!(sent.is_none(), "a sent card has no toggle");
        let row = app.publication(&uuid(3)).unwrap();
        let badges = calendar::badges(&app, row);
        assert!(badges.iter().any(|badge| badge.text == "lock"));
    }

    /// L on the focused card locks it at its date and L again unlocks it, Shift and Caps Lock
    /// included; with Ctrl, Alt or Super, as a repeat or captured by a field it never reaches
    /// the board. Without a focused card or on another tab it changes nothing.
    #[tokio::test(flavor = "current_thread")]
    async fn l_toggles_the_focused_calendar_cards_lock() {
        let root = tempfile::tempdir().unwrap();
        let [tue, _] = drag_slots();
        let rows = [drag_row(1, "First", "tue", Some(tue[0]))];
        let mut app = drag_app(root.path(), &rows).await;
        app.calendar_focus = Some(uuid(1));
        press(&mut app, "l").await;
        assert_eq!(stored_lock(&app, 1), (Some(true), Some(tue[0])));
        press(&mut app, "l").await;
        assert_eq!(stored_lock(&app, 1), (Some(false), Some(tue[0])));

        let window = iced::window::Id::unique();
        let ignored = iced::event::Status::Ignored;
        for upper in [
            letter_key("L", Modifiers::SHIFT, false),
            letter_key("L", Modifiers::NONE, false),
        ] {
            let message = calendar_keyboard_event(upper, ignored, window);
            assert!(matches!(message, Some(Message::CalendarLockKey)));
        }
        for modifiers in [Modifiers::CTRL, Modifiers::ALT, Modifiers::LOGO] {
            assert!(
                calendar_keyboard_event(letter_key("l", modifiers, false), ignored, window)
                    .is_none()
            );
        }
        assert!(
            calendar_keyboard_event(letter_key("l", Modifiers::NONE, true), ignored, window)
                .is_none()
        );
        let captured = iced::event::Status::Captured;
        let typed = letter_key("l", Modifiers::NONE, false);
        assert!(calendar_keyboard_event(typed, captured, window).is_none());

        let json = app.application.store().paths().json.clone();
        let before = std::fs::read(&json).unwrap();
        app.calendar_focus = None;
        press(&mut app, "l").await;
        app.calendar_focus = Some(uuid(1));
        app.active_tab = Tab::Pick;
        press(&mut app, "l").await;
        assert_eq!(std::fs::read(&json).unwrap(), before);
        assert_eq!(
            app.status_message(),
            Some("Saved schedule date"),
            "no new status"
        );
    }

    /// Seeds an unresolved receipt for row `n`, optionally belonging to another database.
    fn hold(app: &App, n: u64, database: Option<std::path::PathBuf>) -> String {
        use crate::{
            publish_journal::{PublishJournal, pending_approval},
            publish_protocol::{PublishJob, ScheduleParts},
        };
        use chrono::{Datelike, Timelike};
        let store = app.application.store();
        let (mut approved, artwork) = pending_approval(store, &uuid(n)).unwrap().unwrap();
        if let Some(database) = database {
            approved.database_path = database;
        }
        let at = chrono::DateTime::from_timestamp(approved.schedule_epoch, 0).unwrap();
        let job = PublishJob {
            protocol: 1,
            attempt_id: format!("00000000-0000-4000-8000-{:012}", 900 + n),
            uuid: uuid(n),
            image_path: artwork.path,
            title: approved.title.clone(),
            description: approved.description.clone(),
            tags: approved.tags.clone(),
            schedule: ScheduleParts {
                epoch: approved.schedule_epoch,
                timezone: "UTC".into(),
                year: at.year(),
                month: at.month(),
                day: at.day(),
                hour: at.hour(),
                minute: at.minute(),
            },
            price: approved.price,
            tiers: approved.tiers.clone(),
            galleries: approved.galleries.clone(),
        };
        let journal = PublishJournal::new(&store.paths().data_dir).unwrap();
        journal.begin(&job, &approved).unwrap();
        job.attempt_id
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_foreign_receipt_blocks_publish_but_not_its_local_uuid_collision() {
        let root = tempfile::tempdir().unwrap();
        let config = Config {
            tags: Some("tags.txt".into()),
            ..drag_config()
        };
        std::fs::write(root.path().join("tags.txt"), "one\n").unwrap();
        let id = uuid(1);
        let mut row = art_row(root.path(), 1);
        row["apparitionTimestampIfDifferentThanSubmission"] = drag_slots()[0][0].into();
        row["apparitions"] =
            serde_json::json!([{"platformName": "deviantart", "state": "unpublished"}]);
        let (mut app, init) = offline_app(root.path(), &[row], config);
        dispatch(&mut app, init).await;
        let foreign = std::fs::canonicalize(root.path())
            .unwrap()
            .join("foreign.json");
        std::fs::write(&foreign, "[]").unwrap();
        let attempt_id = hold(&app, 1, Some(foreign));
        let receipt = root
            .path()
            .join(format!(".publicator/publish/{attempt_id}/receipt.json"));
        let receipt_before = std::fs::read(&receipt).unwrap();
        send(&mut app, Message::Refresh).await;
        assert_eq!(app.unresolved_publish_attempts().count(), 1);
        assert!(!app.publish_attempts()[0].database_matches);
        assert!(!app.selection_locked(Some(&id)));
        assert_eq!(app.publish_ready_count(), 1);
        assert_eq!(
            app.publish_admission_error(),
            Some("Reconcile unresolved attempts before retrying")
        );
        assert_ne!(
            app.publish_cell_outcome(&id).unwrap().state,
            PublishCellState::Unknown
        );
        assert!(send(&mut app, Message::PublishSelected).await.is_empty());

        send(
            &mut app,
            Message::OptionPriceChanged {
                uuid: id.clone(),
                value: "3".into(),
            },
        )
        .await;
        send(&mut app, Message::SaveOptions(id.clone())).await;
        assert_eq!(
            app.publication(&id).unwrap()["apparitions"][0]["priceIfNotFree"],
            3.0
        );
        send(
            &mut app,
            Message::SelectCell {
                key: format!("{id}:deviantart"),
                selected: false,
            },
        )
        .await;
        assert_eq!(app.publish_ready_count(), 0);
        send(
            &mut app,
            Message::SelectColumn {
                platform: "deviantart",
                selected: true,
            },
        )
        .await;
        assert_eq!(app.publish_ready_count(), 1);
        assert!(app.publish_disabled());

        let store = app.application.store().clone();
        let before = std::fs::read(&store.paths().json).unwrap();
        let result = send(
            &mut app,
            Message::ReconcileAttempt {
                attempt_id,
                outcome: ReconcileOutcome::NotSubmitted,
            },
        )
        .await;
        assert!(result.iter().any(|message| matches!(message, Message::ReconcileFinished { result: Err(error), .. } if error.contains("different publication database"))));
        assert_eq!(std::fs::read(&store.paths().json).unwrap(), before);
        assert_eq!(std::fs::read(&receipt).unwrap(), receipt_before);
    }

    /// The Calendar over a sent card 1 "Sent", card 2 held by an unresolved attempt, an undated
    /// unlocked card 3 "Undated" and an undated locked card 4 "Strip", all on `tue`.
    async fn held_card_app(root: &Path) -> App {
        let [tue, _] = drag_slots();
        let mut sent = drag_row(1, "Sent", "tue", Some(tue[0]));
        sent["apparitions"][0]["state"] = "published_or_scheduled".into();
        let mut held = art_row(root, 2);
        held["scheduleProfile"] = "tue".into();
        held["apparitionTimestampIfDifferentThanSubmission"] = tue[1].into();
        held["apparitions"] = serde_json::json!([{"platformName": "deviantart",
            "state": "unpublished", "tiers": ["Basic"], "galleries": []}]);
        let mut undated = drag_row(3, "Undated", "tue", None);
        undated["scheduleIsManual"] = false.into();
        let locked = drag_row(4, "Strip", "tue", None);
        let rows = [sent, held, undated, locked];
        // A publish attempt needs the tags it sends.
        std::fs::write(root.join("tags.txt"), "one\n").unwrap();
        let config = Config {
            tags: Some("tags.txt".into()),
            ..drag_config()
        };
        let (mut app, init) = offline_app(root, &rows, config);
        dispatch(&mut app, init).await;
        app.active_tab = Tab::Calendar;
        hold(&app, 2, None);
        app
    }

    /// `letter` on row `n`'s card: the status line, which starts with `wait`; the store is
    /// `before`.
    async fn refused(app: &mut App, n: u64, letter: &str, wait: &str, before: &[u8]) -> String {
        app.result = None;
        app.calendar_focus = Some(uuid(n));
        press(app, letter).await;
        let status = app.status_message().unwrap_or_default().to_owned();
        assert!(status.starts_with(wait), "{status}");
        let json = &app.application.store().paths().json;
        assert_eq!(std::fs::read(json).unwrap(), before, "{status}");
        status
    }

    /// The card lock refusals write nothing and say why in the panel's words: L on a sent card,
    /// a held card, a save or a publish run under way, and Lock on an undated card. Unlocking a
    /// locked undated card returns it to its queue.
    #[tokio::test(flavor = "current_thread")]
    async fn calendar_card_lock_refusals_leave_the_store_byte_identical_and_say_why() {
        let root = tempfile::tempdir().unwrap();
        let mut app = held_card_app(root.path()).await;
        let before = std::fs::read(&app.application.store().paths().json).unwrap();
        let sent = "Sent cannot be unlocked: something was sent for it";
        refused(&mut app, 1, "l", sent, &before).await;
        let status = refused(&mut app, 2, "l", "Could not save the date: ", &before).await;
        assert!(status.contains("unresolved publish attempt"), "{status}");
        let status = refused(&mut app, 3, "l", "Could not save the date: ", &before).await;
        assert!(status.contains("cannot be locked"), "{status}");
        let save = "Wait for the current save to finish before moving a card";
        let publish = "Publishing is active; move cards after it finishes";
        for (busy, publish_active, wait) in [(true, false, save), (false, true, publish)] {
            (app.busy, app.publish_active) = (busy, publish_active);
            refused(&mut app, 4, "l", wait, &before).await;
        }
        (app.busy, app.publish_active) = (false, false);
        app.calendar_focus = Some(uuid(4));
        press(&mut app, "l").await;
        let (locked, at) = stored_lock(&app, 4);
        assert!(
            locked == Some(false) && at.is_some(),
            "not back in its queue: {at:?}"
        );
    }

    /// Whether row `n` is stored unscheduled.
    fn stored_unscheduled(app: &App, n: u64) -> bool {
        let rows = app.application.store().read().unwrap();
        let row = rows.iter().find(|row| row["uuid"] == uuid(n)).unwrap();
        crate::scheduling::is_unscheduled(row)
    }

    /// U on the focused card unschedules it, its panel open, in either case: the reload marks
    /// what it placed differently and sums it up at once, nothing glides and the panel stays on
    /// the card. With Ctrl, Alt or Super, as a repeat or captured by a field it never reaches the
    /// board; on an unscheduled card, without a focused card or on another tab it changes
    /// nothing.
    #[tokio::test(flavor = "current_thread")]
    async fn u_unschedules_the_focused_calendar_card_at_once() {
        let root = tempfile::tempdir().unwrap();
        let [tue, _] = drag_slots();
        let rows = [
            drag_row(1, "First", "tue", Some(tue[0])),
            drag_row(2, "Second", "tue", Some(tue[1])),
        ];
        let mut app = drag_app(root.path(), &rows).await;
        let _ = app.update(Message::SelectCalendarCard(Some(uuid(1))));
        app.calendar_focus = Some(uuid(1));
        press(&mut app, "u").await;
        assert!(stored_unscheduled(&app, 1));
        assert_eq!(stored_lock(&app, 2), (Some(false), Some(tue[0])));
        assert!(app.calendar_glide.is_none(), "nothing glides");
        let from = |at| format!("from {}", day_of(at, "%a %-d"));
        let marked = HashMap::from([(uuid(1), from(tue[0])), (uuid(2), from(tue[1]))]);
        assert_eq!(app.calendar_moved, marked);
        let summary = "First unscheduled; 1 other rescheduled";
        assert_eq!(app.status_message(), Some(summary));
        assert_eq!(app.calendar_selected, Some(uuid(1)), "the panel stays");

        let window = iced::window::Id::unique();
        let ignored = iced::event::Status::Ignored;
        for upper in [
            letter_key("U", Modifiers::SHIFT, false),
            letter_key("U", Modifiers::NONE, false),
        ] {
            let message = calendar_keyboard_event(upper, ignored, window);
            assert!(matches!(message, Some(Message::CalendarUnscheduleKey)));
        }
        for modifiers in [Modifiers::CTRL, Modifiers::ALT, Modifiers::LOGO] {
            let event = letter_key("u", modifiers, false);
            assert!(calendar_keyboard_event(event, ignored, window).is_none());
        }
        let repeat = letter_key("u", Modifiers::NONE, true);
        assert!(calendar_keyboard_event(repeat, ignored, window).is_none());
        let typed = letter_key("u", Modifiers::NONE, false);
        let captured = iced::event::Status::Captured;
        assert!(calendar_keyboard_event(typed, captured, window).is_none());

        let json = app.application.store().paths().json.clone();
        let before = std::fs::read(&json).unwrap();
        press(&mut app, "u").await;
        assert_eq!(app.calendar_moved, marked, "an unscheduled card");
        app.calendar_focus = Some(uuid(2));
        app.active_tab = Tab::Pick;
        press(&mut app, "u").await;
        app.active_tab = Tab::Calendar;
        app.calendar_focus = None;
        press(&mut app, "u").await;
        assert_eq!(std::fs::read(&json).unwrap(), before);
        assert_eq!(app.status_message(), Some(summary), "no new status");
    }

    /// A board card dropped on the strip is unscheduled: the reload glides what it placed
    /// differently, then marks it, and sums it up. A strip card released on the strip writes
    /// nothing.
    #[tokio::test(flavor = "current_thread")]
    async fn a_board_card_dropped_on_the_strip_is_unscheduled() {
        let root = tempfile::tempdir().unwrap();
        let [tue, _] = drag_slots();
        let rows = [
            drag_row(1, "First", "tue", Some(tue[0])),
            drag_row(2, "Second", "tue", Some(tue[1])),
            drag_row(3, "Strip", "tue", None),
        ];
        let mut app = drag_app(root.path(), &rows).await;
        let json = app.application.store().paths().json.clone();
        let before = std::fs::read(&json).unwrap();
        let task = drop_on(&mut app, 3, calendar::Spot::Strip);
        assert!(iced_runtime::task::into_stream(task).is_none());
        assert!(app.calendar_move.is_none() && app.calendar_moved.is_empty());
        assert_eq!(std::fs::read(&json).unwrap(), before);

        let task = drop_on(&mut app, 1, calendar::Spot::Strip);
        dispatch(&mut app, task).await;
        assert!(stored_unscheduled(&app, 1));
        let glide = app.calendar_glide.as_ref().expect("a glide");
        let from = |at| format!("from {}", day_of(at, "%a %-d"));
        let marked = HashMap::from([(uuid(1), from(tue[0])), (uuid(2), from(tue[1]))]);
        assert_eq!(glide.markers, marked);
        let summary = "First unscheduled; 1 other rescheduled";
        assert_eq!(app.status_message(), Some(summary));
        end_glide(&mut app).await;
        assert_eq!(app.calendar_moved, marked);
    }

    /// Unschedule refusals write nothing and say why: U on a sent card, a held card, a save, a
    /// generation or a publish run under way, the publisher lock held elsewhere and a publish run
    /// in the application. Unscheduled, a card's Unschedule does nothing.
    #[tokio::test(flavor = "current_thread")]
    async fn calendar_unschedule_refusals_leave_the_store_byte_identical_and_say_why() {
        let root = tempfile::tempdir().unwrap();
        let mut app = held_card_app(root.path()).await;
        let before = std::fs::read(&app.application.store().paths().json).unwrap();
        let sent = "Sent cannot be unscheduled: something was sent for it";
        refused(&mut app, 1, "u", sent, &before).await;
        let status = refused(&mut app, 2, "u", "Could not unschedule ", &before).await;
        assert!(status.contains("unresolved publish attempt"), "{status}");
        let save = "Wait for the current save to finish before moving a card";
        let publish = "Publishing is active; move cards after it finishes";
        for (busy, publish_active, wait) in [(true, false, save), (false, true, publish)] {
            (app.busy, app.publish_active) = (busy, publish_active);
            refused(&mut app, 4, "u", wait, &before).await;
        }
        (app.busy, app.publish_active) = (true, false);
        app.generation_states
            .insert(uuid(3), GenerationState::Generating);
        let generation = "Wait for generation to finish before moving a card";
        refused(&mut app, 4, "u", generation, &before).await;
        (app.busy, app.generation_states) = (false, HashMap::new());

        let data_dir = app.application.store().paths().data_dir.clone();
        let lock = crate::publish_journal::publisher_lock(&data_dir).unwrap();
        let status = refused(&mut app, 4, "u", "Could not unschedule Strip: ", &before).await;
        assert!(status.contains("busy"), "{status}");
        drop(lock);
        let application = app.application.clone();
        let lease = application.begin_publishing().unwrap();
        let status = refused(&mut app, 4, "u", "Could not unschedule Strip: ", &before).await;
        assert!(status.contains("being processed"), "{status}");
        drop(lease);

        send(&mut app, Message::Unschedule(uuid(4))).await;
        assert!(stored_unscheduled(&app, 4));
        let unscheduled = std::fs::read(&app.application.store().paths().json).unwrap();
        let status = app.status_message().map(str::to_owned);
        let task = app.update(Message::Unschedule(uuid(4)));
        assert!(iced_runtime::task::into_stream(task).is_none());
        let json = &app.application.store().paths().json;
        assert_eq!(std::fs::read(json).unwrap(), unscheduled);
        assert_eq!(app.status_message().map(str::to_owned), status);
    }

    /// While a generation runs, single or batch, a drag and the panel's date controls are
    /// refused naming the generation, not a save; a real save keeps its own wording.
    #[test]
    fn a_calendar_move_during_a_generation_says_to_wait_for_it() {
        let (mut app, _root) = app();
        app.publications = Some(vec![calendar_row(1, "a.png"), calendar_row(2, "b.png")]);
        app.active_tab = Tab::Calendar;
        let before = std::fs::read(&app.application.store().paths().json).unwrap();
        let generation = "Wait for generation to finish before moving a card";
        let save = "Wait for the current save to finish before moving a card";
        let running = BatchProgress::Running {
            ids: vec![uuid(2)],
            active: None,
            done: 0,
            failed: 0,
        };
        // Generate on card 2 only, then a batch still preparing, with no card queued yet.
        for batched in [false, true] {
            app.busy = true;
            app.generation_states.clear();
            app.batch = batched.then(|| running.clone());
            if !batched {
                app.generation_states
                    .insert(uuid(2), GenerationState::Generating);
            }
            for message in [
                Message::CalendarGrab(uuid(1)),
                Message::SetLock {
                    uuid: uuid(1),
                    locked: true,
                },
            ] {
                app.result = None;
                let task = app.update(message);
                assert!(iced_runtime::task::into_stream(task).is_none());
                assert!(app.calendar_drag.is_none());
                assert_eq!(app.status_message(), Some(generation));
            }
        }
        (app.batch, app.busy) = (None, true);
        app.generation_states.clear();
        let _ = app.update(Message::CalendarGrab(uuid(1)));
        assert_eq!(app.status_message(), Some(save), "a save keeps its wording");
        let after = std::fs::read(&app.application.store().paths().json).unwrap();
        assert_eq!(before, after);
    }

    /// Delete… asks first: Cancel writes nothing, a queued generation refuses, and Confirm
    /// removes the entry and its unsaved input; the panel closes and the artwork stays.
    #[tokio::test(flavor = "current_thread")]
    async fn calendar_panel_closes_after_a_confirmed_delete() {
        let root = tempfile::tempdir().unwrap();
        let rows = [art_row(root.path(), 1), art_row(root.path(), 2)];
        let mut app = loaded_offline_app(root.path(), &rows).await;
        app.active_tab = Tab::Calendar;
        let json = app.application.store().paths().json.clone();
        let before = std::fs::read(&json).unwrap();
        let _ = app.update(Message::SelectCalendarCard(Some(uuid(1))));
        let _ = app.update(Message::CustomDate {
            uuid: uuid(1),
            value: "2031-02-03".into(),
        });
        let _ = app.update(Message::AskDeletePublication(uuid(1)));
        let _ = app.update(Message::CancelDeletePublication);
        assert!(
            send(&mut app, Message::ConfirmDeletePublication)
                .await
                .is_empty()
        );
        app.generation_states
            .insert(uuid(1), GenerationState::Queued);
        let _ = app.update(Message::AskDeletePublication(uuid(1)));
        assert_eq!(app.pending_publication_delete, None);
        assert_eq!(app.status_message(), Some(WAIT_FOR_GENERATION));
        assert_eq!(std::fs::read(&json).unwrap(), before);

        app.generation_states.clear();
        let _ = app.update(Message::AskDeletePublication(uuid(1)));
        assert!(schedule::delete_banner(&app).is_some());
        send(&mut app, Message::ConfirmDeletePublication).await;
        let stored = app.application.store().read().unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0]["uuid"], uuid(2));
        assert_eq!(app.calendar_selected, None);
        assert!(app.custom_dates.is_empty());
        assert!(root.path().join("1.png").exists(), "the artwork stays");
    }

    #[test]
    fn calendar_panel_describes_only_an_unsent_publication() {
        let (app, _root) = app();
        let unsent = calendar_row(1, "a.png");
        let mut sent = calendar_row(2, "b.png");
        sent["apparitions"][0]["state"] = "published_or_scheduled".into();
        assert!(describe::panel_fields(&app, &unsent).is_some());
        assert!(describe::panel_fields(&app, &sent).is_none());
    }

    /// Undelivered `art_row`s, blank for those in `blank`.
    fn describe_rows(root: &Path, count: u64, blank: &[u64]) -> Vec<Value> {
        (1..=count)
            .map(|n| {
                let mut row = art_row(root, n);
                if blank.contains(&n) {
                    (row["title"], row["description"]) = ("".into(), "".into());
                }
                row
            })
            .collect()
    }

    fn first_badge(app: &App, n: u64) -> calendar::Badge {
        calendar::badges(app, app.publication(&uuid(n)).unwrap()).remove(0)
    }

    /// A panel edit lands through the draft; the row is patched in place, so the badge and the
    /// missing count follow without a reload, and the cursor, thumbnails and markers stay.
    #[tokio::test(flavor = "current_thread")]
    async fn calendar_panel_save_updates_badges_and_count_without_a_reload() {
        use iced::widget::text_editor::{Action, Edit};
        let root = tempfile::tempdir().unwrap();
        let mut app =
            loaded_offline_app(root.path(), &describe_rows(root.path(), 2, &[1, 2])).await;
        app.active_tab = Tab::Calendar;
        let id = uuid(1);
        let _ = app.update(Message::SelectCalendarCard(Some(id.clone())));
        app.calendar_moved.insert(uuid(2), "from Tue 8".into());
        let thumb = Some(Ok(root.path().join("thumb.png")));
        app.calendar_previews.insert(id.clone(), thumb.clone());
        let missing = app.marked_generation_ids().len();
        assert_eq!(first_badge(&app, 1).text, "D-");
        edit(&mut app, &id, Field::Title, "Sea queen");
        let paste = Edit::Paste(Arc::new("Described".into()));
        let _ = app.update(Message::DescriptionAction {
            uuid: id.clone(),
            action: Action::Edit(paste),
        });
        let cursor = app.description_editors[&id].cursor();
        let messages = send(&mut app, Message::SaveDraft(id.clone())).await;
        assert!(
            !(messages.iter()).any(|message| matches!(message, Message::LoadFinished(..))),
            "{messages:?}"
        );
        assert_eq!(stored(&app, &id), ("Sea queen".into(), "Described".into()));
        assert_eq!(first_badge(&app, 1).text, "D+");
        assert_eq!(app.marked_generation_ids().len(), missing - 1);
        assert_eq!(app.description_editors[&id].text(), "Described");
        assert_eq!(app.description_editors[&id].cursor(), cursor);
        assert_eq!(
            app.calendar_moved.get(&uuid(2)).map(String::as_str),
            Some("from Tue 8")
        );
        assert_eq!(app.calendar_previews.get(&id), Some(&thumb));
        assert_eq!(app.calendar_selected, Some(id));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn calendar_description_badge_shows_the_generation_state_until_refresh() {
        use calendar::Tone::{Accent, Bad, Good, Muted};
        let root = tempfile::tempdir().unwrap();
        let mut app = loaded_offline_app(root.path(), &describe_rows(root.path(), 4, &[4])).await;
        let states = [
            GenerationState::Queued,
            GenerationState::Generating,
            GenerationState::Generated,
            GenerationState::Failed("offline".into()),
        ];
        for (n, state) in (1..).zip(states) {
            app.generation_states.insert(uuid(n), state);
        }
        let badge = |app: &App, n| {
            let badge = first_badge(app, n);
            (badge.text, badge.tone)
        };
        let shown = |app: &App| (1..=4).map(|n| badge(app, n)).collect::<Vec<_>>();
        let expected = [("AI.", Muted), ("AI~", Accent), ("AI+", Good), ("AIx", Bad)];
        assert_eq!(
            shown(&app),
            expected.map(|(text, tone)| (text.to_owned(), tone))
        );
        send(&mut app, Message::Refresh).await;
        let expected = [("AI.", Muted), ("AI~", Accent), ("D+", Good), ("D-", Bad)];
        assert_eq!(
            shown(&app),
            expected.map(|(text, tone)| (text.to_owned(), tone))
        );
    }

    /// From the panel, a queued or generating card refuses every edit, save, generation and
    /// delete with the wait message, and a second batch says one is running; nothing is written.
    #[tokio::test(flavor = "current_thread")]
    async fn calendar_panel_busy_refusals_leave_the_store_unchanged() {
        use iced::widget::text_editor::{Action, Edit};
        let root = tempfile::tempdir().unwrap();
        let mut app = loaded_offline_app(root.path(), &describe_rows(root.path(), 2, &[])).await;
        app.active_tab = Tab::Calendar;
        let id = uuid(1);
        let _ = app.update(Message::SelectCalendarCard(Some(id.clone())));
        let json = app.application.store().paths().json.clone();
        let before = std::fs::read(&json).unwrap();
        for state in [GenerationState::Queued, GenerationState::Generating] {
            app.generation_states.insert(id.clone(), state);
            for message in [
                Message::Edited {
                    uuid: id.clone(),
                    field: Field::Title,
                    text: "Refused".into(),
                },
                Message::DescriptionAction {
                    uuid: id.clone(),
                    action: Action::Edit(Edit::Insert('x')),
                },
                Message::SaveDraft(id.clone()),
                Message::GenerateOne(id.clone()),
                Message::AskDeletePublication(id.clone()),
            ] {
                app.result = None;
                let task = app.update(message);
                assert!(iced_runtime::task::into_stream(task).is_none());
                assert_eq!(app.status_message(), Some(WAIT_FOR_GENERATION));
            }
        }
        assert!(app.drafts.is_empty());
        assert_eq!(app.description_editors[&id].text(), "Description");
        assert_eq!(app.pending_publication_delete, None);
        app.batch = Some(BatchProgress::Running {
            ids: vec![id],
            active: Some(0),
            done: 0,
            failed: 0,
        });
        let task = app.update(Message::GenerateMarked);
        assert!(iced_runtime::task::into_stream(task).is_none());
        assert_eq!(
            app.status_message(),
            Some("A batch generation is already running")
        );
        assert_eq!(std::fs::read(&json).unwrap(), before);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn calendar_panel_delete_discards_the_unsaved_draft() {
        let root = tempfile::tempdir().unwrap();
        let mut app = loaded_offline_app(root.path(), &describe_rows(root.path(), 2, &[])).await;
        app.active_tab = Tab::Calendar;
        let id = uuid(1);
        let _ = app.update(Message::SelectCalendarCard(Some(id.clone())));
        edit(&mut app, &id, Field::Title, "Unsaved");
        let _ = app.update(Message::AskDeletePublication(id.clone()));
        send(&mut app, Message::ConfirmDeletePublication).await;
        let json = app.application.store().paths().json.clone();
        let rows = app.application.store().read().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["uuid"], uuid(2));
        assert!(!app.drafts.contains_key(&id));
        assert!(!app.description_editors.contains_key(&id));
        let deleted = std::fs::read(&json).unwrap();
        tokio::time::sleep(Duration::from_millis(drafts::DEBOUNCE_MS + 50)).await;
        assert!(send(&mut app, Message::Tick).await.is_empty());
        assert_eq!(std::fs::read(&json).unwrap(), deleted);
    }

    #[test]
    fn calendar_generate_missing_counts_and_starts_nothing_at_zero() {
        let (mut app, _root) = app();
        let mut blank_title = calendar_row(1, "a.png");
        blank_title["title"] = "".into();
        let mut blank_description = calendar_row(2, "b.png");
        blank_description["description"] = " ".into();
        let mut sent_blank = calendar_row(3, "c.png");
        sent_blank["title"] = "".into();
        sent_blank["apparitions"][0]["state"] = "published_or_scheduled".into();
        let complete = calendar_row(4, "d.png");
        app.publications = Some(vec![blank_title, blank_description, sent_blank.clone()]);
        assert_eq!(app.marked_generation_ids(), [uuid(1), uuid(2)]);
        app.publications = Some(vec![sent_blank, complete]);
        assert!(app.marked_generation_ids().is_empty());
        let json = app.application.store().paths().json.clone();
        let before = std::fs::read(&json).unwrap();
        let task = app.update(Message::GenerateMarked);
        assert!(iced_runtime::task::into_stream(task).is_none());
        assert!(app.batch.is_none() && !app.busy);
        assert_eq!(std::fs::read(&json).unwrap(), before);
    }

    /// A panel field query: runs `task`, answering its focus query as the panel field with id
    /// `focused` would, or as a board without one; returns what it produced.
    async fn with_panel_field(task: Task<Message>, focused: Option<&'static str>) -> Vec<Message> {
        struct Field;
        impl iced::advanced::widget::operation::Focusable for Field {
            fn is_focused(&self) -> bool {
                true
            }
            fn focus(&mut self) {}
            fn unfocus(&mut self) {}
        }
        let mut actions = iced_runtime::task::into_stream(task).expect("a focus query");
        let mut messages = Vec::new();
        while let Some(action) = actions.next().await {
            match action {
                Action::Widget(mut operation) => {
                    if let Some(focused) = focused {
                        let id = iced::advanced::widget::Id::new(focused);
                        operation.focusable(Some(&id), iced::Rectangle::default(), &mut Field);
                    }
                    let _ = operation.finish();
                }
                Action::Output(message) => messages.push(message),
                _ => {}
            }
        }
        messages
    }

    /// Typing in a panel field leaves the panel and the card focus alone: a key the field
    /// captured does nothing, and Tab and Enter ask first whether a field has the focus. With
    /// none, Tab moves the focus and Escape closes the panel as before.
    #[tokio::test(flavor = "current_thread")]
    async fn calendar_panel_typed_keys_leave_the_panel_and_the_card_focus() {
        let (mut app, _root) = app();
        app.publications = Some(vec![calendar_row(1, "a.png"), calendar_row(2, "b.png")]);
        app.active_tab = Tab::Calendar;
        let _ = app.update(Message::SelectCalendarCard(Some(uuid(1))));
        app.calendar_focus = Some(uuid(1));
        let unchanged = |app: &App| {
            assert_eq!(app.calendar_selected, Some(uuid(1)));
            assert_eq!(app.calendar_focus, Some(uuid(1)));
        };
        let window = iced::window::Id::unique();
        for key in [
            Named::Backspace,
            Named::ArrowLeft,
            Named::Space,
            Named::Escape,
        ] {
            let event = key_event(key, Modifiers::NONE);
            let captured = calendar_keyboard_event(event, iced::event::Status::Captured, window);
            assert!(captured.is_none(), "{key:?}");
            unchanged(&app);
        }
        // The date field, and the title and description fields above it.
        for field in [
            schedule::DATE_INPUT,
            describe::TITLE_INPUT,
            describe::DESCRIPTION_EDITOR,
        ] {
            for key in [
                Message::CalendarOpenKey,
                Message::CalendarLockKey,
                Message::CalendarUnscheduleKey,
            ] {
                let task = app.update(key);
                assert!(with_panel_field(task, Some(field)).await.is_empty());
                unchanged(&app);
            }
        }
        let task = app.update(Message::CalendarTab { reverse: false });
        for message in with_panel_field(task, None).await {
            let _ = app.update(message);
        }
        assert_eq!(
            app.calendar_focus,
            Some(uuid(2)),
            "Tab with no field focused"
        );
        let _ = app.update(Message::CalendarKey(Box::new(Message::CalendarEscapeKey)));
        assert_eq!(app.calendar_selected, None, "Escape with no field focused");
    }
}
