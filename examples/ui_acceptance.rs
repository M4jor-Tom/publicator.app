#[path = "../tests/common/executable.rs"]
mod executable_fixture;
use executable_fixture::write_executable;
#[cfg(test)]
use executable_fixture::write_executable_observed;
#[path = "../tests/common/git.rs"]
mod git_fixture;
use git_fixture::{git, git_command};

use chrono::{Datelike, TimeZone, Timelike};
use publicator::{
    application::Application,
    config::{Config, Paths, PromptConfig, PromptGrammar, SubscribeStarConfig},
    metadata::{Endpoints, MetadataClient},
    publish_journal::{PublishJournal, pending_approval},
    publish_protocol::{PublishJob, ScheduleParts, WorkerEvent},
    publishing::Publisher,
    store::Store,
    ui::{self, UiOptions},
};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

#[cfg(test)]
use std::process::{Command, Stdio};

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(default)]
struct FixtureSettings {
    installed_models: Vec<String>,
    ollama_available: bool,
    fit_level: String,
    fit_reason: String,
    openrouter_delay_ms: u64,
    local_delay_ms: u64,
    openrouter_failures: usize,
    local_failures: usize,
    /// Holds the Nth `/api/chat` reply (0: none) until `local-chat-release` exists.
    local_hold: usize,
    ai_timeout_ms: u64,
    worker_outcomes: Vec<String>,
    worker_gate: bool,
    deviantart_start_at_first_date: bool,
    tiers: Vec<String>,
    galleries: Vec<String>,
}

impl Default for FixtureSettings {
    fn default() -> Self {
        Self {
            installed_models: vec!["gemma4:31b".into()],
            ollama_available: true,
            fit_level: "Good".into(),
            fit_reason: "Disposable fixture reports a suitable host.".into(),
            openrouter_delay_ms: 0,
            local_delay_ms: 0,
            openrouter_failures: 0,
            local_failures: 0,
            local_hold: 0,
            ai_timeout_ms: 3000,
            worker_outcomes: vec!["failed".into(), "scheduled".into(), "unknown".into()],
            worker_gate: false,
            deviantart_start_at_first_date: false,
            tiers: vec!["Fixture Basic".into(), "Fixture Premium".into()],
            galleries: vec!["Fixture Gallery A".into(), "Fixture Gallery B".into()],
        }
    }
}

#[derive(Default)]
struct FakeCallState {
    sequence: usize,
    openrouter_failures: usize,
    local_failures: usize,
    local_chats: usize,
}

fn arg(name: &str) -> PathBuf {
    let mut args = std::env::args_os().skip(1);
    while let Some(key) = args.next() {
        if key == name {
            return args.next().map(PathBuf::from).unwrap_or_else(|| usage());
        }
    }
    usage()
}

fn usage() -> ! {
    eprintln!(
        "usage: ui_acceptance --fixture-dir DIR --scenario empty|history|mixed|reopen|publish|publish-selection|publish-start-date|calendar|calendar-plans|calendar-board|calendar-frame-comparison|calendar-slots|calendar-drag|calendar-drag-dated|prompt-search|prompt-search-missing-archive|gallery"
    );
    std::process::exit(2)
}

fn image(path: &Path, color: [u8; 3]) {
    image::RgbImage::from_pixel(480, 300, image::Rgb(color))
        .save(path)
        .expect("write disposable image fixture");
}

/// A row with complete metadata, an automatic date suggestion and no platform; `blank`,
/// `pinned` and `pending` adjust it.
fn row(uuid: u64, color: [u8; 3], dir: &Path) -> Value {
    let name = format!("{uuid}.png");
    let path = dir.join(&name);
    image(&path, color);
    json!({
        "uuid": format!("00000000-0000-4000-8000-{uuid:012}"),
        "title": "Fixture title",
        "description": "Fixture description",
        "submissionTimestamp": 1_700_000_000,
        "apparitionTimestampIfDifferentThanSubmission": 1_700_002_800 + uuid as i64 * 86400,
        "files": [{"basename": name, "sha512sum": publicator::images::file_sha512(&path).unwrap()}],
        "apparitions": []
    })
}

/// `row` awaiting metadata: a blank title and description.
fn blank(mut row: Value) -> Value {
    row["title"] = json!("");
    row["description"] = json!("");
    row
}

/// `row` whose date the user kept: repacking does not move it.
fn pinned(mut row: Value) -> Value {
    row["scheduleIsManual"] = json!(true);
    row
}

/// `row` with a pending DeviantArt target; complete and dated, it is sendable.
fn pending(mut row: Value) -> Value {
    row["apparitions"] =
        json!([{"platformName":"deviantart","state":"unpublished","tiers":[],"galleries":[]}]);
    pinned(row)
}

/// A dated row whose DeviantArt delivery already succeeded.
fn delivered(uuid: u64, color: [u8; 3], dir: &Path) -> Value {
    let mut row = pending(row(uuid, color, dir));
    row["apparitions"] = json!([{"platformName":"deviantart","state":"published_or_scheduled","url":"https://example.test/fixture/{uuid}"}]);
    row
}

fn fixture_rows(scenario: &str, dir: &Path) -> Vec<Value> {
    let mut rows = match scenario {
        "empty" => Vec::new(),
        "history" => vec![delivered(1, [80, 140, 210], dir)],
        "publish-selection" => {
            let mut picked = blank(row(20, [220, 80, 80], dir));
            picked["apparitions"] = json!([{"platformName":"subscribestar","state":"unpublished"}]);
            vec![
                picked,
                pinned(blank(row(21, [80, 180, 110], dir))),
                pending(row(22, [100, 100, 220], dir)),
                delivered(23, [220, 180, 50], dir),
            ]
        }
        "publish" => {
            let mut history = pending(row(22, [220, 180, 50], dir));
            history["apparitions"] = json!([
                {
                    "platformName": "deviantart",
                    "state": "published_or_scheduled",
                    "url": "https://example.test/historical/22"
                },
                {"platformName": "historical-platform", "state": "unpublished"}
            ]);
            vec![
                pending(row(20, [100, 100, 220], dir)),
                pending(row(21, [150, 100, 30], dir)),
                history,
            ]
        }
        "mixed" | "reopen" => {
            for (name, color) in [
                ("candidate-a.png", [140, 20, 120]),
                ("candidate-b.png", [40, 120, 210]),
                ("candidate-c.png", [190, 90, 10]),
                ("candidate-d.png", [15, 150, 160]),
                ("candidate-e.png", [190, 30, 50]),
                ("candidate-f.png", [20, 60, 170]),
            ] {
                image(&dir.join(name), color);
            }
            vec![
                row(10, [220, 80, 80], dir),
                pinned(blank(row(11, [80, 180, 110], dir))),
                pending(row(12, [100, 100, 220], dir)),
                delivered(13, [220, 180, 50], dir),
                pending(row(14, [150, 100, 30], dir)),
                pinned(blank(row(15, [60, 30, 190], dir))),
            ]
        }
        _ => usage(),
    };
    if matches!(scenario, "publish" | "publish-selection") {
        let today = chrono::Utc::now()
            .date_naive()
            .and_hms_opt(9, 0, 0)
            .unwrap()
            .and_utc()
            .timestamp();
        for (index, row) in rows.iter_mut().enumerate() {
            row["apparitionTimestampIfDifferentThanSubmission"] =
                json!(today + index as i64 * 3_600);
        }
    }
    rows
}

/// The issue's second example: only SubscribeStar starts on 2026-12-01T00:00:00 Europe/Paris.
/// A row sent to DeviantArt on 24 November, one planned for 8 December, and one from 23
/// November with an existing unsent SubscribeStar entry, which stays hidden.
fn publish_start_date_fixture(art: &Path) -> (Vec<Value>, Config) {
    let planned = |mut row: Value, at: i64| {
        row["apparitionTimestampIfDifferentThanSubmission"] = json!(at);
        row
    };
    let mut early = pinned(row(32, [60, 30, 190], art));
    early["apparitions"] = json!([{"platformName":"subscribestar","state":"unpublished"}]);
    (
        vec![
            planned(delivered(30, [220, 180, 50], art), 1_795_546_800),
            planned(pending(row(31, [100, 100, 220], art)), 1_796_756_400),
            planned(early, 1_795_460_400),
        ],
        Config {
            publicable: vec!["art".into()],
            subscribestar: Some(SubscribeStarConfig {
                base_url: "https://example.test".into(),
                tiers: Vec::new(),
                tags: Vec::new(),
                profile_tiers: Default::default(),
                inclusion_start: Some(1_796_079_600),
            }),
            ..Config::default()
        },
    )
}

fn initialize_prompt_archive(archive: &Path) {
    git(archive, &["init", "-q"]);
    git(archive, &["add", "--all"]);
    commit_prompt_archive_if_changed(archive);
}

fn prompt_search_fixture(dir: &Path) -> (Vec<Value>, Config) {
    let archive = dir.join("prompt-archive");
    let picked = dir.join("pick");
    fs::create_dir_all(archive.join("lineage")).unwrap();
    fs::create_dir_all(&picked).unwrap();
    let prompt = "MOONLIT EXACT PROMPT — <literal> 雪";
    fs::write(archive.join("lineage/prompt.txt"), prompt).unwrap();
    initialize_prompt_archive(&archive);
    let prompt_config = PromptConfig {
        repo: "prompt-archive".into(),
        filename: r"(?P<lineage>[^_]+)_(?P<version>[0-9a-f]{40})\.png".into(),
        version_hash: "sha1".into(),
    };
    let digest = PromptGrammar::compile(&prompt_config)
        .unwrap()
        .digest(prompt.as_bytes())
        .unwrap();
    for (name, color) in [
        (format!("prompt.txt_{digest}.png"), [50, 160, 210]),
        (format!("prompt.txt_{}.png", "f".repeat(40)), [210, 110, 50]),
        ("plain.png".into(), [100, 120, 180]),
    ] {
        image(&picked.join(name), color);
    }
    (
        Vec::new(),
        Config {
            publicable: vec!["pick".into()],
            prompts: Some(prompt_config),
            ..Config::default()
        },
    )
}

fn prompt_search_missing_archive_fixture(dir: &Path) -> (Vec<Value>, Config) {
    let picked = dir.join("pick");
    fs::create_dir_all(&picked).unwrap();
    image(&picked.join("plain.png"), [100, 120, 180]);
    (
        Vec::new(),
        Config {
            publicable: vec!["pick".into()],
            prompts: Some(PromptConfig {
                repo: "missing-prompt-archive".into(),
                filename: r"(?P<lineage>[^_]+)_(?P<version>[0-9a-f]{40})\.png".into(),
                version_hash: "sha1".into(),
            }),
            ..Config::default()
        },
    )
}

/// Cards per long list in the `gallery` scenario: more than one viewport in every tab.
const GALLERY_CARDS: usize = 32;
/// Candidates in the gallery's second search root.
const GALLERY_EXTRA: usize = 4;

/// Every list holds more distinguishable cards than one viewport, with long prompt
/// panels, long Unicode/newline/literal-markup metadata, plural options and named presets.
/// `gallery-fixture-manifest.json` maps each basename to its solid colour for pixel identity.
fn gallery_fixture(dir: &Path) -> (Vec<Value>, Config) {
    let (art, more) = (dir.join("art"), dir.join("more"));
    let archive = dir.join("prompt-archive");
    for path in [&art, &more, &archive] {
        fs::create_dir_all(path).unwrap();
    }
    let prompt = (0..8)
        .map(|line| format!("GALLERY PROMPT LINE {line} — <literal markup> & 雪 ünïcödé, long enough to wrap inside a card"))
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(archive.join("gallery.txt"), &prompt).unwrap();
    initialize_prompt_archive(&archive);
    let prompts = PromptConfig {
        repo: "prompt-archive".into(),
        filename: r"(?P<lineage>[a-z]+)-[0-9]+_(?P<version>[0-9a-f]{40})\.png".into(),
        version_hash: "sha1".into(),
    };
    let digest = PromptGrammar::compile(&prompts)
        .unwrap()
        .digest(prompt.as_bytes())
        .unwrap();
    let mut manifest = Vec::new();
    // A second, smaller root lets Pick search a subset of the configured roots.
    for index in 0..GALLERY_CARDS + GALLERY_EXTRA {
        let (root, lineage) = if index < GALLERY_CARDS {
            (&art, "gallery")
        } else {
            (&more, "more")
        };
        let (name, color) = (
            format!("{lineage}-{index:02}_{digest}.png"),
            gallery_color(index),
        );
        image(&root.join(&name), color);
        manifest.push(json!({"basename": name, "rgb": color}));
    }
    let mut rows = Vec::new();
    // Rows awaiting metadata come first; the Calendar shows every undelivered row.
    for (kind, count) in [
        ("undescribed", GALLERY_CARDS),
        ("suggested", 12),
        ("pending", GALLERY_CARDS),
        ("delivered", 4),
    ] {
        for _ in 0..count {
            let color = gallery_color(manifest.len());
            let uuid = 20_000 + rows.len() as u64;
            let mut row = match kind {
                "undescribed" => pinned(row(uuid, color, &art)),
                "suggested" => row(uuid, color, &art),
                "pending" => pending(row(uuid, color, &art)),
                _ => delivered(uuid, color, &art),
            };
            gallery_metadata(&mut row, rows.len(), kind == "undescribed");
            manifest.push(json!({"basename": row["files"][0]["basename"], "rgb": color}));
            rows.push(row);
        }
    }
    fs::write(
        dir.join("gallery-fixture-manifest.json"),
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();
    let config = Config {
        publicable: vec!["art".into(), "more".into()],
        prompts: Some(prompts),
        schedule: toml::toml! {
            [[profiles]]
            name = "Weekday evening"
            day = "wednesday"
            hour = 18

            [[profiles]]
            name = "Weekend morning"
            day = "saturday"
            hour = 9
        },
        ..Config::default()
    };
    (rows, config)
}

/// A 6×6×4 colour grid: neighbours differ by at least 40 in one channel and none is UI grey.
fn gallery_color(index: usize) -> [u8; 3] {
    const LEVELS: [u8; 6] = [40, 80, 120, 160, 200, 240];
    const BLUES: [u8; 4] = [60, 110, 170, 230];
    [
        LEVELS[index % 6],
        LEVELS[index / 6 % 6],
        BLUES[index / 36 % 4],
    ]
}

/// Odd `undescribed` rows get blank metadata; the rest carry long Unicode, newlines and literal
/// markup (titles stay within the 50-character limit) and plural publish options.
fn gallery_metadata(row: &mut Value, index: usize, undescribed: bool) {
    if undescribed && index % 2 == 1 {
        *row = blank(row.take());
        return;
    }
    row["title"] = json!(format!("Gallery {index:03} <b>雪</b> & ünïcödé"));
    row["description"] = json!(format!(
        "Line one of {index} — 雪の夜 <i>not markup</i> &amp; **not bold**\nLine two keeps\ttabs and [brackets](not-a-link)\n\nLine four after a blank line — {}",
        "long text ".repeat(12)
    ));
    if row["apparitions"][0]["platformName"] == "deviantart" {
        row["apparitions"][0]["tiers"] = json!(["Fixture Basic", "Fixture Premium"]);
        row["apparitions"][0]["galleries"] = json!(["Fixture Gallery B"]);
    }
}

fn calendar_fixture(dir: &Path) -> (Vec<Value>, Config) {
    let history = dir.join("history-art");
    let pick = dir.join("pick");
    let archive = dir.join("prompt-archive");
    for path in [&history, &pick, &archive] {
        fs::create_dir_all(path).unwrap();
    }
    let prompt_config = PromptConfig {
        repo: "prompt-archive".into(),
        filename: r"(?P<lineage>exact|nearest|unknown)_[^_]+_(?P<version>[0-9a-f]{40})\.png".into(),
        version_hash: "sha1".into(),
    };
    let exact_text = (0..12)
        .map(|line| format!("EXACT ARCHIVED PROMPT LINE {line:02} — literal <fixture> 雪"))
        .collect::<Vec<_>>()
        .join("\n");
    for (path, body) in [
        (archive.join("archive/exact"), exact_text.clone()),
        (
            archive.join("archive/lineage-a/nearest"),
            "NEAREST CANDIDATE A\narchived prompt text <candidate>".into(),
        ),
        (
            archive.join("archive/lineage-b/nearest"),
            "NEAREST CANDIDATE B\nall candidate lineages remain visible".into(),
        ),
    ] {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }
    initialize_prompt_archive(&archive);
    let exact_digest = PromptGrammar::compile(&prompt_config)
        .unwrap()
        .digest(exact_text.as_bytes())
        .unwrap();
    let identities = [
        ("exact", exact_digest.as_str()),
        ("nearest", "ffffffffffffffffffffffffffffffffffffffff"),
        ("unknown", "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee"),
    ];
    let mut color_index = 0usize;
    for (branch, digest) in identities {
        let color = fixture_color(color_index);
        color_index += 1;
        image(&pick.join(format!("{branch}_pick_{digest}.png")), color);
    }

    let zone: chrono_tz::Tz = "Pacific/Kiritimati".parse().unwrap();
    let local_now = chrono::Utc::now().with_timezone(&zone);
    let current_month = local_now.date_naive().with_day(1).unwrap();
    let (mut rows, mut manifest, mut color_index, mut uuid) =
        calendar_history(&history, &identities, current_month, zone, color_index);

    let current_day = local_now.date_naive();
    for (name, apparitions) in [
        (
            "historical",
            json!([{"platformName":"historical-picked","state":"unpublished"}]),
        ),
        (
            "undescribed",
            json!([{"platformName":"historical-scheduled","state":"unpublished"}]),
        ),
        (
            "pending",
            json!([{"platformName":"deviantart","state":"unpublished","tiers":[],"galleries":[]}]),
        ),
        (
            "delivered",
            json!([{"platformName":"deviantart","state":"published_or_scheduled","url":"https://example.test/calendar-jump-delivered"}]),
        ),
    ] {
        let timestamp = fixture_timestamp(zone, current_day, 14 + rows.len() as u32 % 4, 0);
        let color = fixture_color(color_index);
        color_index += 1;
        let basename = format!("calendar-jump-{name}.png");
        let path = history.join(&basename);
        image(&path, color);
        let title = format!("Calendar jump target {name}");
        let mut row =
            calendar_publication(uuid, &title, timestamp, &basename, Some(&path), apparitions);
        if name == "undescribed" {
            row = blank(row);
        }
        rows.push(row);
        manifest.push(json!({"uuid":format!("00000000-0000-4000-8000-{uuid:012}"),"title":title,"basename":basename,"rgb":color,"timestamp":timestamp,"prompt":"unmatched"}));
        uuid += 1;
    }
    let missing_timestamp = fixture_timestamp(zone, current_day, 19, 0);
    rows.push(calendar_publication(
        uuid,
        "Missing artwork historical event",
        missing_timestamp,
        "missing-calendar-art.png",
        None,
        json!([
            {"platformName":"historical-missing-a","state":"published_or_scheduled"},
            {"platformName":"historical-missing-b","state":"unpublished"}
        ]),
    ));
    manifest.push(json!({"uuid":format!("00000000-0000-4000-8000-{uuid:012}"),"title":"Missing artwork historical event","basename":"missing-calendar-art.png","rgb":null,"timestamp":missing_timestamp,"prompt":"missing"}));
    fs::write(
        dir.join("calendar-fixture-manifest.json"),
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();

    let mut config = Config {
        publicable: vec!["pick".into()],
        prompts: Some(prompt_config),
        ..Config::default()
    };
    config.schedule.insert(
        "timezone".into(),
        toml::Value::String("Pacific/Kiritimati".into()),
    );
    (rows, config)
}

fn calendar_plans_fixture(art: &Path) -> (Vec<Value>, Config) {
    let zone = chrono_tz::Pacific::Kiritimati;
    let today = chrono::Utc::now().with_timezone(&zone).date_naive();
    let past = today - chrono::Days::new(7);
    let future = today + chrono::Days::new(7);
    let mixed = json!([
        {"platformName":"historical-pixiv","state":"unpublished"},
        {"platformName":"deviantart","state":"published_or_scheduled","url":"https://example.test/confirmed"}
    ]);
    let sent = json!([{"platformName":"deviantart","state":"published_or_scheduled","url":"https://example.test/past"}]);
    let rows = [
        ("Past deliveries", past, 12, sent),
        ("Future plan", future, 11, json!([])),
        ("Future deliveries", future, 12, mixed),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, (title, day, hour, apparitions))| {
        let basename = format!("plan-fixture-{index}.png");
        let path = art.join(&basename);
        image(&path, fixture_color(index));
        calendar_publication(
            index as u64 + 1,
            title,
            fixture_timestamp(zone, day, hour, 0),
            &basename,
            Some(&path),
            apparitions,
        )
    })
    .collect();
    let mut config = Config {
        publicable: vec!["art".into()],
        ..Config::default()
    };
    config
        .schedule
        .insert("timezone".into(), toml::Value::String(zone.to_string()));
    (rows, config)
}

/// The board rows whose DeviantArt attempt `seed_board_attempts` records as failed / unknown.
const BOARD_FAILED: u64 = 5;
const BOARD_UNKNOWN: u64 = 6;

/// Every Calendar badge state on today's date, one card each, in this order: a row SubscribeStar
/// is not owed (no SS badge), then ready (SS off), sent (DA, SS ready, Pixiv), incomplete without
/// a lock, failed, unknown, and missing artwork. The first two are the day's side-by-side pair.
fn calendar_board_fixture(art: &Path, zone: chrono_tz::Tz) -> (Vec<Value>, Config) {
    let today = chrono::Utc::now().with_timezone(&zone).date_naive();
    let pending =
        || json!({"platformName":"deviantart","state":"unpublished","tiers":[],"galleries":[]});
    let rows = [
        ("not-owed", json!([pending(), {"platformName":"subscribestar","state":"unpublished"}])),
        ("ready", json!([pending()])),
        (
            "sent",
            json!([
                {"platformName":"deviantart","state":"published_or_scheduled","url":"https://example.test/board-sent"},
                {"platformName":"subscribestar","state":"unpublished"},
                {"platformName":"pixiv","state":"published_or_scheduled"}
            ]),
        ),
        ("incomplete", json!([pending()])),
        ("failed", json!([pending()])),
        ("unknown", json!([pending()])),
        (
            "missing",
            json!([{"platformName":"deviantart","state":"published_or_scheduled"}]),
        ),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, (name, apparitions))| {
        let basename = format!("board-{index}-{name}.png");
        let path = art.join(&basename);
        if name != "missing" {
            // fixture_color(0) is a near-black grey.
            image(&path, fixture_color(index + 1));
        }
        let timestamp = fixture_timestamp(zone, today, 7 + index as u32, 0);
        let title = format!("Board {name}");
        let mut row = calendar_publication(
            index as u64 + 1,
            &title,
            timestamp,
            &basename,
            (name != "missing").then_some(path.as_path()),
            apparitions,
        );
        if name == "incomplete" {
            row = blank(row);
            row["scheduleIsManual"] = json!(false);
        }
        row
    })
    .collect();
    let mut config = Config {
        publicable: vec!["art".into()],
        subscribestar: Some(SubscribeStarConfig {
            base_url: "https://example.test".into(),
            tiers: Vec::new(),
            tags: Vec::new(),
            profile_tiers: Default::default(),
            // After the first row: SubscribeStar is owed every later one.
            inclusion_start: Some(fixture_timestamp(zone, today, 7, 0) + 1800),
        }),
        ..Config::default()
    };
    config
        .schedule
        .insert("timezone".into(), toml::Value::String(zone.to_string()));
    (rows, config)
}

/// Two ordinary frames and a pair for the selected/moved comparison after a real drag.
fn calendar_frame_comparison_fixture(art: &Path) -> (Vec<Value>, Config) {
    let now = chrono::Utc::now();
    // Keep 23:00 today a valid drop time regardless of when the replay starts.
    let zone = if now.hour() < 12 {
        chrono_tz::UTC
    } else {
        chrono_tz::Pacific::Kiritimati
    };
    let tomorrow = now.with_timezone(&zone).date_naive().succ_opt().unwrap();
    let (mut rows, mut config) = calendar_board_fixture(art, zone);
    rows.truncate(4);
    rows[1]["apparitionTimestampIfDifferentThanSubmission"] =
        fixture_timestamp(zone, tomorrow, 23, 0).into();
    rows[3]["scheduleIsManual"] = true.into();
    let slot_day = tomorrow.format("%A").to_string();
    config.schedule.insert("day".into(), slot_day.into());
    (rows, config)
}

/// The `calendar-slots` profiles: Tuesday, Thursday (a name long enough to wrap in its day
/// column) and Saturday, two places each.
const SLOT_PROFILES: &str = r#"
[[profiles]]
name = "tuesday"
day = "tuesday"
hour = 20
per_slot = 2

[[profiles]]
name = "thursday_profile_with_a_name_long_enough_to_wrap"
day = "thursday"
hour = 18
per_slot = 2

[[profiles]]
name = "saturday"
day = "saturday"
hour = 10
per_slot = 2
"#;

/// The `calendar-slots` rows, each image `slots-<n>-<name>.png`, all after every profile's
/// first upcoming slot so none turns past during a run. In week W, the first from Tuesday's
/// second slot whose Tuesday and Saturday share a month: Tuesday's full slot, a queue member
/// stored before a locked row, with a locked 15:30 card the same day; Thursday's slot with one
/// card and one free place; Saturday's slot fully free. The next Tuesday's slot holds three
/// locked cards. Two platformless rows have no date: the Unscheduled strip.
fn calendar_slots_fixture(art: &Path) -> (Vec<Value>, Config) {
    let zone = chrono_tz::Pacific::Kiritimati;
    let mut config = Config {
        publicable: vec!["art".into()],
        ..Config::default()
    };
    config
        .schedule
        .insert("timezone".into(), toml::Value::String(zone.to_string()));
    config
        .schedule
        .extend(toml::from_str::<toml::Table>(SLOT_PROFILES).unwrap());
    let now = chrono::Utc::now().timestamp();
    let slots = publicator::scheduling::profiles(&config)
        .unwrap()
        .iter()
        .map(|profile| publicator::scheduling::slots(profile, zone, now).unwrap())
        .collect::<Vec<_>>();
    let date = |at: i64| {
        chrono::DateTime::from_timestamp(at, 0)
            .unwrap()
            .with_timezone(&zone)
            .date_naive()
    };
    let week = (1..)
        .find(|&week| {
            let tuesday = date(slots[0][week]);
            (tuesday + chrono::Days::new(4)).month() == tuesday.month()
        })
        .unwrap();
    let full = slots[0][week];
    let thursday = date(full) + chrono::Days::new(2);
    let partly = *slots[1].iter().find(|&&at| date(at) == thursday).unwrap();
    let over = slots[0][week + 1];
    let tuesday = "tuesday";
    let roles = [
        ("full-queue", Some(full), false, tuesday),
        ("full-locked", Some(full), true, tuesday),
        (
            "custom",
            Some(fixture_timestamp(zone, date(full), 15, 30)),
            true,
            tuesday,
        ),
        (
            "partly",
            Some(partly),
            false,
            "thursday_profile_with_a_name_long_enough_to_wrap",
        ),
        ("over-1", Some(over), true, tuesday),
        ("over-2", Some(over), true, tuesday),
        ("over-3", Some(over), true, tuesday),
        ("unscheduled-1", None, false, tuesday),
        ("unscheduled-2", None, false, tuesday),
    ];
    let rows = role_rows(art, ("slots", "Slots"), &roles, now, |_, _| json!([]));
    (rows, config)
}

/// A fixture row's role: its name, planned time (none: no planned date), lock and profile.
type Role<'a> = (&'a str, Option<i64>, bool, &'a str);

/// One row per role, in order, numbered from 1: image `<prefix>-<n>-<role>.png` in its own
/// fixture colour, titled `<title> <role>`, submitted the day before its time (`now` without
/// one), with the apparitions `apparitions` gives its profile and whether it is dated.
fn role_rows(
    art: &Path,
    (prefix, title): (&str, &str),
    roles: &[Role],
    now: i64,
    apparitions: impl Fn(&str, bool) -> Value,
) -> Vec<Value> {
    (roles.iter().enumerate())
        .map(|(index, &(name, at, locked, profile))| {
            let basename = format!("{prefix}-{}-{name}.png", index + 1);
            let path = art.join(&basename);
            // fixture_color(0) is a near-black grey.
            image(&path, fixture_color(index + 1));
            let mut row = calendar_publication(
                index as u64 + 1,
                &format!("{title} {name}"),
                at.unwrap_or(now),
                &basename,
                Some(&path),
                apparitions(profile, at.is_some()),
            );
            row["scheduleIsManual"] = json!(locked);
            row["scheduleProfile"] = json!(profile);
            if at.is_none() {
                row.as_object_mut()
                    .unwrap()
                    .shift_remove("apparitionTimestampIfDifferentThanSubmission");
            }
            row
        })
        .collect()
}

/// The `calendar-drag` profiles: Tuesday's queue with two places a slot, and Thursday with
/// one. Each gives DeviantArt its own default tier; Thursday adds a price.
const DRAG_PROFILES: &str = r#"
[[profiles]]
name = "tuesday"
day = "tuesday"
hour = 20
per_slot = 2
default_tiers = ["Fixture Basic"]

[[profiles]]
name = "thursday"
day = "thursday"
hour = 18
per_slot = 1
default_tiers = ["Fixture Premium"]
default_price = 5
"#;

/// The `calendar-drag` rows, each image `drag-<n>-<role>.png`, each dated row with an unsent
/// DeviantArt target holding its profile's defaults. Outcomes do not depend on when a run
/// starts: each profile's first upcoming slot is full of locked rows, and the queue sits
/// where repacking puts it from Tuesday's second slot on, so a first slot passing during a
/// run moves nothing and every drop lands from the second week on. Tuesday's second slot
/// holds queue-1 and queue-2; its third a locked row, then queue-3; its fourth queue-4 and a
/// free place; its fifth and later are free, beyond the queue. Thursday's second slot is free.
/// Mondays and Wednesdays have no slot. A platformless locked row has no date: the
/// Unscheduled strip (an unlocked one would join the queue at the first move's repack).
fn calendar_drag_fixture(art: &Path) -> (Vec<Value>, Config) {
    let zone = chrono_tz::Pacific::Kiritimati;
    let mut config = Config {
        publicable: vec!["art".into()],
        // `main` sets these again; the profiles' default tiers must be configured ones.
        tiers: FixtureSettings::default().tiers,
        ..Config::default()
    };
    config
        .schedule
        .insert("timezone".into(), toml::Value::String(zone.to_string()));
    config
        .schedule
        .extend(toml::from_str::<toml::Table>(DRAG_PROFILES).unwrap());
    let now = chrono::Utc::now().timestamp();
    let slots = publicator::scheduling::profiles(&config)
        .unwrap()
        .iter()
        .map(|profile| publicator::scheduling::slots(profile, zone, now).unwrap())
        .collect::<Vec<_>>();
    let (tuesday, thursday) = (&slots[0], &slots[1]);
    let roles = [
        ("first-1", Some(tuesday[0]), true, "tuesday"),
        ("first-2", Some(tuesday[0]), true, "tuesday"),
        ("thursday-first", Some(thursday[0]), true, "thursday"),
        ("queue-1", Some(tuesday[1]), false, "tuesday"),
        ("queue-2", Some(tuesday[1]), false, "tuesday"),
        ("locked", Some(tuesday[2]), true, "tuesday"),
        ("queue-3", Some(tuesday[2]), false, "tuesday"),
        ("queue-4", Some(tuesday[3]), false, "tuesday"),
        ("unscheduled", None, true, "tuesday"),
    ];
    let rows = role_rows(art, ("drag", "Drag"), &roles, now, |profile, dated| {
        let deviantart = match profile {
            "thursday" => json!({"platformName": "deviantart", "state": "unpublished",
                "tiers": ["Fixture Premium"], "priceIfNotFree": 5.0}),
            _ => json!({"platformName": "deviantart", "state": "unpublished",
                "tiers": ["Fixture Basic"]}),
        };
        if dated {
            json!([deviantart])
        } else {
            json!([])
        }
    });
    (rows, config)
}

/// `calendar-drag` without its undated row: the Unscheduled strip is empty.
fn calendar_drag_dated_fixture(art: &Path) -> (Vec<Value>, Config) {
    let (mut rows, config) = calendar_drag_fixture(art);
    rows.retain(|row| row["apparitionTimestampIfDifferentThanSubmission"].is_i64());
    (rows, config)
}

/// Records a safe failure and an unknown outcome for two pending board rows through the
/// durable journal's own API; no worker runs and nothing is sent.
fn seed_board_attempts(store: &Store) {
    let zone = chrono_tz::Pacific::Kiritimati;
    let journal = PublishJournal::new(&store.paths().data_dir).unwrap();
    for n in [BOARD_FAILED, BOARD_UNKNOWN] {
        let uuid = format!("00000000-0000-4000-8000-{n:012}");
        let attempt_id = format!("00000000-0000-4000-8000-{:012}", 900 + n);
        let (approved, artwork) = pending_approval(store, &uuid).unwrap().unwrap();
        let local = chrono::DateTime::from_timestamp(approved.schedule_epoch, 0)
            .unwrap()
            .with_timezone(&zone);
        let job = PublishJob {
            protocol: 1,
            attempt_id: attempt_id.clone(),
            uuid: uuid.clone(),
            image_path: artwork.path,
            title: approved.title.clone(),
            description: approved.description.clone(),
            tags: approved.tags.clone(),
            schedule: ScheduleParts {
                epoch: approved.schedule_epoch,
                timezone: zone.to_string(),
                year: local.year(),
                month: local.month(),
                day: local.day(),
                hour: chrono::Timelike::hour(&local),
                minute: 0,
            },
            price: approved.price,
            tiers: approved.tiers.clone(),
            galleries: approved.galleries.clone(),
        };
        journal.begin(&job, &approved).unwrap();
        let error = "fixture outcome".to_owned();
        journal
            .terminal(&if n == BOARD_FAILED {
                WorkerEvent::Failed {
                    protocol: 1,
                    attempt_id,
                    uuid,
                    error,
                }
            } else {
                WorkerEvent::Unknown {
                    protocol: 1,
                    attempt_id,
                    uuid,
                    error,
                }
            })
            .unwrap();
    }
}

fn calendar_history(
    history: &Path,
    identities: &[(&str, &str)],
    current_month: chrono::NaiveDate,
    zone: chrono_tz::Tz,
    mut color_index: usize,
) -> (Vec<Value>, Vec<Value>, usize, u64) {
    let mut rows = Vec::new();
    let mut manifest = Vec::new();
    let mut uuid = 10_000u64;
    for months_back in (0..=5).rev() {
        let month = calendar_month_offset(current_month, -months_back);
        let cluster = if months_back == 0 {
            month
        } else {
            month.with_day(10).unwrap()
        };
        for (branch_index, (branch, digest)) in identities.iter().enumerate() {
            let time = if months_back == 0 {
                (0, 15 + branch_index as u32 * 20)
            } else {
                (8 + branch_index as u32, 0)
            };
            let timestamp = fixture_timestamp(zone, cluster, time.0, time.1);
            let color = fixture_color(color_index);
            color_index += 1;
            let basename = format!("{branch}_calendar{uuid}_{digest}.png");
            let path = history.join(&basename);
            image(&path, color);
            let (title, apparitions) =
                calendar_history_label(months_back == 0 && branch_index == 0, branch, uuid);
            rows.push(calendar_publication(
                uuid,
                &title,
                timestamp,
                &basename,
                Some(&path),
                apparitions,
            ));
            manifest.push(json!({"uuid":format!("00000000-0000-4000-8000-{uuid:012}"),"title":title,"basename":basename,"rgb":color,"timestamp":timestamp,"prompt":branch}));
            uuid += 1;
        }
        let date = month.with_day(24).unwrap();
        let timestamp = fixture_timestamp(zone, date, 12, 0);
        let color = fixture_color(color_index);
        color_index += 1;
        let basename = format!("exact_calendar{uuid}_{}.png", identities[0].1);
        let path = history.join(&basename);
        image(&path, color);
        let title = format!("Calendar later-month event {uuid}");
        rows.push(calendar_publication(
            uuid,
            &title,
            timestamp,
            &basename,
            Some(&path),
            json!([{"platformName":"historical-pixiv","state":"published_or_scheduled"}]),
        ));
        manifest.push(json!({"uuid":format!("00000000-0000-4000-8000-{uuid:012}"),"title":title,"basename":basename,"rgb":color,"timestamp":timestamp,"prompt":"exact"}));
        uuid += 1;
    }

    (rows, manifest, color_index, uuid)
}

fn calendar_history_label(boundary: bool, branch: &str, uuid: u64) -> (String, Value) {
    if boundary {
        (
            "Timezone boundary exact apparition".into(),
            json!([
                {"platformName":"deviantart","state":"published_or_scheduled","url":"https://example.test/calendar-actual"},
                {"platformName":"historical-pixiv","state":"unpublished"}
            ]),
        )
    } else {
        (
            format!("Calendar {branch} history {uuid}"),
            json!([{"platformName":format!("history-{branch}"),"state":"published_or_scheduled"}]),
        )
    }
}

fn fixture_color(index: usize) -> [u8; 3] {
    [
        30 + (index * 71 % 190) as u8,
        30 + (index * 109 % 190) as u8,
        30 + (index * 43 % 190) as u8,
    ]
}

fn calendar_month_offset(month: chrono::NaiveDate, offset: i32) -> chrono::NaiveDate {
    let ordinal = month.year() * 12 + month.month0() as i32 + offset;
    chrono::NaiveDate::from_ymd_opt(ordinal.div_euclid(12), ordinal.rem_euclid(12) as u32 + 1, 1)
        .unwrap()
}

fn fixture_timestamp(zone: chrono_tz::Tz, date: chrono::NaiveDate, hour: u32, minute: u32) -> i64 {
    zone.from_local_datetime(&date.and_hms_opt(hour, minute, 0).unwrap())
        .single()
        .unwrap()
        .timestamp()
}

/// A complete row pinned at `timestamp`.
fn calendar_publication(
    uuid: u64,
    title: &str,
    timestamp: i64,
    basename: &str,
    path: Option<&Path>,
    apparitions: Value,
) -> Value {
    json!({
        "uuid": format!("00000000-0000-4000-8000-{uuid:012}"),
        "title": title,
        "description": "Fixture description",
        "scheduleIsManual": true,
        "submissionTimestamp": timestamp - 86400,
        "apparitionTimestampIfDifferentThanSubmission": timestamp,
        "files": [{"basename": basename, "sha512sum": path.map(|path| publicator::images::file_sha512(path).unwrap()).unwrap_or_else(|| "0".repeat(128))}],
        "apparitions": apparitions,
    })
}

/// Commits what is staged, if anything; a Git error is never taken for "no changes".
fn commit_prompt_archive_if_changed(archive: &Path) {
    let diff = git_command(archive)
        .args(["diff", "--cached", "--quiet", "--exit-code"])
        .output()
        .expect("check staged prompt archive changes");
    match diff.status.code() {
        Some(0) => {}
        Some(1) => {
            git(
                archive,
                &["commit", "-qm", "archive disposable calendar prompts"],
            );
        }
        code => panic!(
            "check staged prompt archive changes exited {code:?}: {}",
            String::from_utf8_lossy(&diff.stderr)
        ),
    }
}

fn initialize_publications_if_absent(path: &Path, rows: &[Value]) -> std::io::Result<()> {
    let bytes = serde_json::to_vec_pretty(rows).expect("serialize fixture rows");
    let mut file = match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => return Ok(()),
        Err(error) => return Err(error),
    };
    file.write_all(&bytes)
}

fn load_fixture_settings(dir: &Path) -> FixtureSettings {
    let path = dir.join("native-fixture.json");
    let settings: FixtureSettings = match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes).expect("parse fixture settings"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => FixtureSettings::default(),
        Err(error) => panic!("read fixture settings: {error}"),
    };
    // The fake executables read this file directly: persist the defaults a partial file omits.
    fs::write(&path, serde_json::to_vec_pretty(&settings).unwrap())
        .expect("write fixture settings");
    settings
}

fn write_llmfit(path: &Path, settings_path: &Path) {
    let settings_path = serde_json::to_string(&settings_path.to_string_lossy().as_ref()).unwrap();
    write_executable(
        path,
        &format!(
            r#"#!/usr/bin/env python3
import json, pathlib, sys
settings = json.loads(pathlib.Path({settings_path}).read_text())
models = ["google/gemma-4-26B-A4B-it", "google/gemma-4-31B-it"]
print(json.dumps(dict(models=[dict(name=name, fit_level=settings["fit_level"], notes=[settings["fit_reason"]]) for name in models])))
"#
        ),
    );
}

fn write_worker(path: &Path) {
    write_executable(
        path,
        r#"#!/bin/sh
if [ "$1" = "--check-steps" ]; then exit 0; fi
dir=$(dirname -- "$0")
settings="$dir/native-fixture.json"
calls="$dir/worker-calls.jsonl"
while IFS= read -r line; do
  kind=$(printf '%s' "$line" | jq -r .type)
  case "$kind" in
    open) echo '{"protocol":1,"type":"ready"}' ;;
    submit)
      printf '%s\n' "$line" >> "$calls"
      count=$(wc -l < "$calls")
      attempt=$(printf '%s' "$line" | jq -r .attempt_id)
      uuid=$(printf '%s' "$line" | jq -r .uuid)
      outcome=$(jq -r --argjson count "$count" '.worker_outcomes[$count - 1] // "unknown"' "$settings")
      if [ "$(jq -r '.worker_gate // false' "$settings")" = true ]; then
        release="$dir/worker-$count-release"
        printf '%s\n' "$$" > "$dir/worker-$count-pgid"
        touch "$dir/worker-$count-started"
        attempts=0
        # A missing release must not strand the development fixture worker forever.
        while [ ! -e "$release" ] && [ "$attempts" -lt 1200 ]; do
          sleep 0.05
          attempts=$((attempts + 1))
        done
        if [ ! -e "$release" ]; then outcome=unknown; fi
      fi
      case "$outcome" in
        failed) printf '{"protocol":1,"type":"failed","attempt_id":"%s","uuid":"%s","error":"fixture failure"}\n' "$attempt" "$uuid" ;;
        scheduled) printf '{"protocol":1,"type":"scheduled","attempt_id":"%s","uuid":"%s","url":"https://example.test/fixture/%s"}\n' "$attempt" "$uuid" "$uuid" ;;
        *) printf '{"protocol":1,"type":"unknown","attempt_id":"%s","uuid":"%s","error":"disposable fixture ambiguity"}\n' "$attempt" "$uuid" ;;
      esac
      ;;
    close) touch "$dir/worker-cleaned"; exit 0 ;;
  esac
done
"#,
    );
}

fn http_fixture(
    dir: &Path,
    settings: FixtureSettings,
) -> (String, Arc<AtomicBool>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind local HTTP fixture");
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = stop.clone();
    let log = dir.join("http-calls.jsonl");
    let settings = Arc::new(settings);
    let calls = Arc::new(Mutex::new(FakeCallState {
        openrouter_failures: settings.openrouter_failures,
        local_failures: settings.local_failures,
        ..FakeCallState::default()
    }));
    let task_settings = settings.clone();
    let task_calls = calls.clone();
    let task = thread::spawn(move || {
        while !stopped.load(Ordering::Acquire) {
            match listener.accept() {
                Ok((mut stream, _)) => respond(&mut stream, &log, &task_settings, &task_calls),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("fixture listener failed: {error}"),
            }
        }
    });
    (endpoint, stop, task)
}

fn read_request(stream: &TcpStream) -> std::io::Result<(String, String, Vec<u8>)> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request_line = String::new();
    reader.read_line(&mut request_line)?;
    let content_length = read_content_length(&mut reader)?;
    let mut body = vec![0; content_length.min(32 * 1024 * 1024)];
    reader.read_exact(&mut body)?;
    let mut parts = request_line.split_whitespace();
    Ok((
        parts.next().unwrap_or_default().to_owned(),
        parts.next().unwrap_or_default().to_owned(),
        body,
    ))
}

fn read_content_length(reader: &mut impl BufRead) -> std::io::Result<usize> {
    let mut content_length = 0usize;
    loop {
        let mut header = String::new();
        reader.read_line(&mut header)?;
        if header == "\r\n" || header == "\n" || header.is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            content_length = value.trim().parse().unwrap_or(0);
        }
    }
    Ok(content_length)
}

fn metadata_content(sequence: usize) -> String {
    serde_json::json!({
        "title": format!("Fixture generated {sequence}"),
        "description": format!("Fixture metadata response {sequence}. This is a disposable local response.")
    })
    .to_string()
}

fn fake_response(
    method: &str,
    path: &str,
    request_body: &[u8],
    settings: &FixtureSettings,
    calls: &Mutex<FakeCallState>,
) -> (u16, Value, String) {
    let parsed = serde_json::from_slice::<Value>(request_body).unwrap_or(Value::Null);
    let model = parsed.get("model").and_then(Value::as_str);
    // Which artwork a local chat describes: its image's centre colour, as in the manifest.
    let image_rgb = parsed
        .pointer("/messages/0/images/0")
        .and_then(Value::as_str)
        .and_then(|image| openssl::base64::decode_block(image).ok())
        .and_then(|bytes| image::load_from_memory(&bytes).ok())
        .map(|image| {
            let image = image.to_rgb8();
            image.get_pixel(image.width() / 2, image.height() / 2).0
        });
    response_delay(path, settings);
    let mut state = calls.lock().unwrap();
    state.sequence += 1;
    let sequence = state.sequence;
    let failed = response_failed(path, &mut state);
    let (status, response) = response_payload(method, path, settings, sequence, failed);
    let record = serde_json::json!({
        "sequence": sequence,
        "method": method,
        "path": path,
        "model": model,
        "image_rgb": image_rgb,
        "body_bytes": request_body.len(),
        "status": status
    });
    let log = serde_json::to_string(&record).unwrap();
    drop(state);
    (status, response, log)
}

fn response_delay(path: &str, settings: &FixtureSettings) {
    let delay = if path == "/chat/completions" {
        settings.openrouter_delay_ms
    } else if path == "/api/chat" {
        settings.local_delay_ms
    } else {
        0
    };
    if delay > 0 {
        thread::sleep(Duration::from_millis(delay));
    }
}

fn response_failed(path: &str, state: &mut FakeCallState) -> bool {
    match path {
        "/chat/completions" if state.openrouter_failures > 0 => {
            state.openrouter_failures -= 1;
            true
        }
        "/api/chat" if state.local_failures > 0 => {
            state.local_failures -= 1;
            true
        }
        _ => false,
    }
}

fn response_payload(
    method: &str,
    path: &str,
    settings: &FixtureSettings,
    sequence: usize,
    failed: bool,
) -> (u16, Value) {
    match (method, path) {
        ("GET", "/api/tags") if !settings.ollama_available => (
            503,
            serde_json::json!({"error":{"message":"fixture Ollama unavailable"}}),
        ),
        ("GET", "/api/tags") => (
            200,
            serde_json::json!({"models": settings.installed_models.iter().map(|name| serde_json::json!({"name":name})).collect::<Vec<_>>() }),
        ),
        ("GET", "/models") => (
            200,
            serde_json::json!({"data":[{
                "id":"google/gemma-4-26b-a4b-it:free",
                "architecture":{"input_modalities":["text","image"]},
                "pricing":{"prompt":"0","completion":"0"},
                "supported_parameters":["response_format"]
            }]}),
        ),
        ("POST", "/chat/completions") => openrouter_response(sequence, failed),
        ("POST", "/api/pull") => (200, serde_json::json!({"status":"success"})),
        ("POST", "/api/chat") => local_response(sequence, failed),
        _ => (
            404,
            serde_json::json!({"error":{"message":"unknown fixture route"}}),
        ),
    }
}

fn openrouter_response(sequence: usize, failed: bool) -> (u16, Value) {
    if failed {
        (
            503,
            json!({"error":{"message":"disposable OpenRouter fixture failure"}}),
        )
    } else {
        (
            200,
            json!({"choices":[{"message":{"content":metadata_content(sequence)}}]}),
        )
    }
}

fn local_response(sequence: usize, failed: bool) -> (u16, Value) {
    if failed {
        (
            503,
            json!({"error":{"message":"disposable Ollama fixture failure"}}),
        )
    } else {
        (
            200,
            json!({"message":{"content":metadata_content(sequence)}}),
        )
    }
}

fn respond(
    stream: &mut TcpStream,
    log: &Path,
    settings: &FixtureSettings,
    calls: &Mutex<FakeCallState>,
) {
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let (method, path, request_body) = match read_request(stream) {
        Ok(request) => request,
        Err(error) => {
            eprintln!("fixture request read failed: {error}");
            return;
        }
    };
    if path == "/api/chat" {
        let mut state = calls.lock().unwrap();
        state.local_chats += 1;
        let held = state.local_chats == settings.local_hold;
        drop(state);
        if held {
            hold_reply(log.parent().unwrap());
        }
    }
    let (status, response, record) = fake_response(&method, &path, &request_body, settings, calls);
    let response = response.to_string();
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
        .unwrap();
    writeln!(file, "{record}").unwrap();
    let reason = if status == 200 {
        "OK"
    } else if status == 503 {
        "Service Unavailable"
    } else {
        "Not Found"
    };
    write!(stream, "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}", response.len()).unwrap();
}

/// Announces the held reply and waits for the replay's release, at most 60 s so a missing
/// release cannot strand the fixture.
fn hold_reply(dir: &Path) {
    fs::write(dir.join("local-chat-held"), "held").unwrap();
    let release = dir.join("local-chat-release");
    for _ in 0..1200 {
        if release.exists() {
            return;
        }
        thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use publicator::metadata::VISION_MODELS;

    #[test]
    fn missing_archive_pick_fixture_keeps_valid_prompt_config_without_creating_repo() {
        let dir = tempfile::tempdir().unwrap();
        let (_, config) = prompt_search_missing_archive_fixture(dir.path());
        let prompt = config.prompts.as_ref().unwrap();
        assert!(PromptGrammar::compile(prompt).is_ok());
        assert!(!dir.path().join(&prompt.repo).exists());
    }

    #[test]
    fn calendar_board_fixture_is_schema_valid_and_seeds_a_failed_and_an_unknown_attempt() {
        use publicator::publish_journal::AttemptState;
        let dir = tempfile::tempdir().unwrap();
        let art = dir.path().join("art");
        fs::create_dir_all(&art).unwrap();
        fs::write(dir.path().join("tags.txt"), "fixture-tag\n").unwrap();
        let (rows, mut config) = calendar_board_fixture(&art, chrono_tz::Pacific::Kiritimati);
        config.tags = Some("tags.txt".into());
        let paths = Paths::resolve(Some(dir.path())).unwrap();
        initialize_publications_if_absent(&paths.json, &rows).unwrap();
        let store = Store::new(paths, config).unwrap();
        assert_eq!(store.read().unwrap().len(), 7);
        seed_board_attempts(&store);
        let mut statuses = PublishJournal::new(dir.path())
            .unwrap()
            .attempt_statuses_locked(&store)
            .unwrap();
        statuses.sort_by(|a, b| a.uuid.cmp(&b.uuid));
        assert!(matches!(
            &statuses[..],
            [failed, unknown]
                if failed.uuid.ends_with("000000000005")
                    && matches!(failed.state, AttemptState::SafeFailed { .. })
                    && unknown.uuid.ends_with("000000000006")
                    && matches!(unknown.state, AttemptState::Unknown { .. })
        ));
    }

    /// A fixture's rows and config, after checking that the store accepts its rows unchanged
    /// and that every image has its own colour.
    fn stored_fixture(fixture: fn(&Path) -> (Vec<Value>, Config)) -> (Vec<Value>, Config) {
        let dir = tempfile::tempdir().unwrap();
        let art = dir.path().join("art");
        fs::create_dir_all(&art).unwrap();
        let (rows, config) = fixture(&art);
        let paths = Paths::resolve(Some(dir.path())).unwrap();
        initialize_publications_if_absent(&paths.json, &rows).unwrap();
        let store = Store::new(paths, config.clone()).unwrap();
        assert_eq!(store.read().unwrap(), rows);
        let colors = (1..=rows.len())
            .map(|n| {
                let name = rows[n - 1]["files"][0]["basename"].as_str().unwrap();
                image::open(art.join(name))
                    .unwrap()
                    .to_rgb8()
                    .get_pixel(0, 0)
                    .0
            })
            .collect::<std::collections::HashSet<_>>();
        assert_eq!(colors.len(), rows.len(), "every image has its own colour");
        (rows, config)
    }

    /// The rows sit where `calendar_slots_fixture` says, as `scheduling` reads them.
    #[test]
    fn calendar_slots_fixture_is_schema_valid_with_every_slot_state_and_distinct_colours() {
        use publicator::{calendar, scheduling};
        let (rows, config) = stored_fixture(calendar_slots_fixture);

        let zone = scheduling::timezone(&config).unwrap();
        let profiles = scheduling::profiles(&config).unwrap();
        let weekdays = profiles.iter().map(|p| p.weekday);
        assert_eq!(weekdays.collect::<std::collections::HashSet<_>>().len(), 3);
        assert!(profiles[1].name.len() > 40, "a name that wraps in a day");
        let now = chrono::Utc::now().timestamp();
        let slots = profiles
            .iter()
            .map(|profile| scheduling::slots(profile, zone, now).unwrap())
            .collect::<Vec<_>>();
        let events = calendar::timeline(&rows).unwrap();
        let at = |n: usize| {
            let uuid = format!("00000000-0000-4000-8000-{n:012}");
            events
                .iter()
                .find(|event| event.uuid == uuid)
                .map(|e| e.timestamp)
        };
        let local = |ts: i64| {
            chrono::DateTime::from_timestamp(ts, 0)
                .unwrap()
                .with_timezone(&zone)
        };
        let at_instant = |ts: i64| events.iter().filter(|e| e.timestamp == ts).count();
        let reserved = |n: usize| {
            scheduling::holds_reserved_place(&rows[n - 1], &profiles, &Default::default())
        };
        // Full: the queue member is stored first, the locked row takes the first place.
        let full = at(1).unwrap();
        assert!(slots[0][1..].contains(&full));
        assert_eq!((at(2), at_instant(full)), (Some(full), 2));
        assert_eq!((reserved(1), reserved(2)), (false, true));
        // Custom: 15:30 on the full slot's day.
        let custom = local(at(3).unwrap());
        assert_eq!(custom.date_naive(), local(full).date_naive());
        assert_eq!(custom.format("%H:%M").to_string(), "15:30");
        // Partly free, two days later, and the fully free Saturday of the same week and month.
        let partly = at(4).unwrap();
        assert!(slots[1][1..].contains(&partly) && at_instant(partly) == 1);
        let saturday = local(full).date_naive() + chrono::Days::new(4);
        assert_eq!(saturday.month(), local(full).month());
        let free = *slots[2]
            .iter()
            .find(|&&ts| local(ts).date_naive() == saturday)
            .unwrap();
        assert!(free != slots[2][0] && at_instant(free) == 0);
        // Over capacity: three locked rows in the next Tuesday slot.
        let over = at(5).unwrap();
        assert_eq!(
            slots[0].iter().position(|&ts| ts == over),
            slots[0].iter().position(|&ts| ts == full).map(|i| i + 1)
        );
        assert_eq!(
            (at(6), at(7), at_instant(over)),
            (Some(over), Some(over), 3)
        );
        assert!((5..=7).all(reserved) && profiles[0].per_slot == 2);
        // Strip: no event for the two platformless rows.
        assert_eq!((at(8), at(9)), (None, None));
        assert!(rows[7..].iter().all(|row| row["apparitions"] == json!([])));
        // No row on a first upcoming slot; the last month shown has no publication.
        let firsts = slots.iter().map(|s| s[0]).collect::<Vec<_>>();
        assert!(
            events
                .iter()
                .all(|event| !firsts.contains(&event.timestamp))
        );
        let last = *calendar::months(&events, zone, now)
            .unwrap()
            .last()
            .unwrap();
        assert!(
            events
                .iter()
                .all(|event| local(event.timestamp).date_naive() < last)
        );
    }

    /// The rows sit where `calendar_drag_fixture` says, already packed as `scheduling` packs
    /// them, so the outcome of a drop does not depend on when it happens.
    #[test]
    fn calendar_drag_fixture_is_schema_valid_packed_with_free_places_and_distinct_colours() {
        use publicator::{calendar, scheduling};
        let (rows, config) = stored_fixture(calendar_drag_fixture);
        let profiles = scheduling::profiles(&config).unwrap();
        assert_ne!(profiles[0].default_tiers, profiles[1].default_tiers);
        let prices = (profiles[0].default_price, profiles[1].default_price);
        assert_eq!(prices, (None, Some(5.0)));
        let now = chrono::Utc::now().timestamp();
        let mut packed = rows.clone();
        scheduling::repack(&mut packed, &config, now, &Default::default()).unwrap();
        assert_eq!(
            packed, rows,
            "every row already sits where repacking puts it"
        );

        let zone = scheduling::timezone(&config).unwrap();
        let slots = (profiles.iter())
            .map(|profile| scheduling::slots(profile, zone, now).unwrap())
            .collect::<Vec<_>>();
        let row_of = |role: &str| {
            let suffix = format!("-{role}.png");
            let found = rows.iter().find(|row| {
                (row["files"][0]["basename"].as_str()).is_some_and(|name| name.ends_with(&suffix))
            });
            found.unwrap()
        };
        let planned =
            |role: &str| row_of(role)["apparitionTimestampIfDifferentThanSubmission"].as_i64();
        let locked = |role: &str| row_of(role)["scheduleIsManual"] == true;
        let at = |ts: i64| {
            (rows.iter())
                .filter(|row| row["apparitionTimestampIfDifferentThanSubmission"] == ts)
                .count()
        };
        // Each first upcoming slot is full of locked rows.
        assert!(
            ["first-1", "first-2", "thursday-first"]
                .map(locked)
                .iter()
                .all(|&l| l)
        );
        assert_eq!((at(slots[0][0]), at(slots[1][0])), (2, 1));
        // The queue from Tuesday's second slot, the locked row inside it, then free places.
        let queue = ["queue-1", "queue-2", "queue-3", "queue-4"];
        assert!(queue.iter().all(|&name| !locked(name)));
        assert_eq!(
            queue.map(planned),
            [1, 1, 2, 3].map(|week| Some(slots[0][week]))
        );
        assert_eq!(
            (planned("locked"), locked("locked")),
            (Some(slots[0][2]), true)
        );
        assert_eq!(
            (at(slots[0][3]), at(slots[0][4]), at(slots[1][1])),
            (1, 0, 0)
        );
        // Monday and Wednesday of the locked row's week hold no slot.
        let date = |ts: i64| {
            chrono::DateTime::from_timestamp(ts, 0)
                .unwrap()
                .with_timezone(&zone)
                .date_naive()
        };
        let tuesday = date(slots[0][2]);
        let slot_days = slots
            .iter()
            .flatten()
            .map(|&ts| date(ts))
            .collect::<Vec<_>>();
        for day in [tuesday.pred_opt().unwrap(), tuesday.succ_opt().unwrap()] {
            assert!(!slot_days.contains(&day), "{day} holds a slot");
        }
        // Every dated row has an unsent DeviantArt target with its profile's tiers; one
        // platformless row has no event: the strip.
        let events = calendar::timeline(&rows).unwrap();
        for row in &rows {
            let dated = events.iter().any(|event| event.uuid == row["uuid"]);
            let tiers = &row["apparitions"][0]["tiers"];
            let profile = profiles.iter().find(|p| row["scheduleProfile"] == *p.name);
            let defaults = json!(profile.unwrap().default_tiers);
            assert!(
                !dated || (row["apparitions"][0]["state"] == "unpublished" && *tiers == defaults)
            );
            assert_eq!(
                dated,
                !row["files"][0]["basename"]
                    .as_str()
                    .unwrap()
                    .ends_with("-unscheduled.png")
            );
        }
    }

    #[test]
    fn calendar_fixture_is_schema_valid_and_shares_exact_nearest_unknown_prompts_with_pick() {
        let dir = tempfile::tempdir().unwrap();
        let (rows, config) = calendar_fixture(dir.path());
        let store = Store::new(Paths::resolve(Some(dir.path())).unwrap(), config.clone()).unwrap();
        store
            .mutate(|saved| {
                *saved = rows.clone();
                Ok(())
            })
            .unwrap();
        let saved = store.read().unwrap();
        let undescribed = saved.iter().find(|row| row["title"] == "").unwrap();
        assert_eq!(undescribed["apparitions"][0]["state"], "unpublished");
        let events = publicator::calendar::timeline(&saved).unwrap();
        assert!(events.len() >= 31);
        assert!(
            events
                .iter()
                .any(|event| { event.basename.as_deref() == Some("missing-calendar-art.png") })
        );
        let zone = publicator::scheduling::timezone(&config).unwrap();
        assert_eq!(zone, "Pacific/Kiritimati".parse().unwrap());
        let boundary = events
            .iter()
            .find(|event| event.title == "Timezone boundary exact apparition")
            .unwrap();
        let local = chrono::DateTime::<chrono::Utc>::from_timestamp(boundary.timestamp, 0)
            .unwrap()
            .with_timezone(&zone);
        assert_eq!(local.date_naive().day(), 1);
        assert_ne!(
            local.date_naive().month(),
            local.with_timezone(&chrono::Utc).month()
        );

        let archive =
            publicator::prompts::PromptArchive::new(dir.path(), config.prompts.as_ref().unwrap())
                .unwrap();
        let find = |folder: &str, prefix: &str| {
            fs::read_dir(dir.path().join(folder))
                .unwrap()
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .find(|path| {
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with(prefix))
                })
                .unwrap()
        };
        assert!(matches!(
            archive.resolve_path(&find("history-art", "exact_calendar")),
            Ok(publicator::prompts::PromptMatch::Exact(_))
        ));
        let nearest = archive
            .resolve_path(&find("history-art", "nearest_calendar"))
            .unwrap();
        assert!(matches!(
            &nearest,
            publicator::prompts::PromptMatch::Nearest(lineages)
                if lineages.len() == 2
                    && lineages.iter().any(|lineage| lineage.path == "archive/lineage-a/nearest")
                    && lineages.iter().any(|lineage| lineage.path == "archive/lineage-b/nearest")
        ));
        assert!(matches!(
            archive.resolve_path(&find("history-art", "unknown_calendar")),
            Ok(publicator::prompts::PromptMatch::Unknown(_))
        ));
        let candidates = publicator::images::find_candidates(
            &store,
            &publicator::images::Search {
                limit: 25,
                paths: vec!["pick".into()],
            },
        )
        .unwrap();
        assert_eq!(candidates.len(), 3);
        for candidate in &candidates {
            let branch = candidate
                .path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .split('_')
                .next()
                .unwrap()
                .to_owned();
            let calendar_path = find("history-art", &format!("{branch}_calendar"));
            assert_eq!(
                std::mem::discriminant(&archive.resolve_path(&candidate.path).unwrap()),
                std::mem::discriminant(&archive.resolve_path(&calendar_path).unwrap())
            );
        }
    }

    #[test]
    fn gallery_fixture_is_valid_with_distinct_colours_and_exact_prompts_beyond_a_viewport() {
        let dir = tempfile::tempdir().unwrap();
        let (rows, mut config) = gallery_fixture(dir.path());
        // main() takes plural options from the fixture settings.
        let settings = FixtureSettings::default();
        (config.tiers, config.galleries) = (settings.tiers, settings.galleries);
        let store = Store::new(Paths::resolve(Some(dir.path())).unwrap(), config.clone()).unwrap();
        store
            .mutate(|saved| {
                *saved = rows.clone();
                Ok(())
            })
            .unwrap();
        assert_eq!(publicator::scheduling::profiles(&config).unwrap().len(), 2);
        let manifest: Vec<Value> = serde_json::from_slice(
            &fs::read(dir.path().join("gallery-fixture-manifest.json")).unwrap(),
        )
        .unwrap();
        let colours: std::collections::HashSet<_> = manifest
            .iter()
            .map(|entry| entry["rgb"].to_string())
            .collect();
        assert_eq!(colours.len(), manifest.len());
        assert_eq!(manifest.len(), GALLERY_CARDS + GALLERY_EXTRA + rows.len());
        let archive =
            publicator::prompts::PromptArchive::new(dir.path(), config.prompts.as_ref().unwrap())
                .unwrap();
        let candidates = publicator::images::find_candidates(
            &store,
            &publicator::images::Search {
                limit: 100,
                paths: config.publicable.clone(),
            },
        )
        .unwrap();
        assert_eq!(candidates.len(), GALLERY_CARDS + GALLERY_EXTRA);
        for candidate in &candidates {
            assert!(matches!(
                archive.resolve_path(&candidate.path),
                Ok(publicator::prompts::PromptMatch::Exact(_))
            ));
        }
    }

    #[test]
    fn executable_fixture_survives_a_concurrent_fork_before_exec() {
        use std::os::{
            fd::AsRawFd,
            unix::{fs::PermissionsExt, net::UnixStream, process::CommandExt},
        };

        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("script.sh");
        let (mut parent, child_gate) = UnixStream::pair().unwrap();
        parent
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        child_gate
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut forked = None;
        write_executable_observed(&script, "#!/bin/sh\nprintf fixture-ok\n", || {
            forked = Some(thread::spawn(move || {
                let fd = child_gate.as_raw_fd();
                let mut command = Command::new("true");
                // Only async-signal-safe syscalls run between fork and exec.
                unsafe {
                    command.pre_exec(move || {
                        let mut byte = 1u8;
                        if libc::write(fd, (&byte as *const u8).cast(), 1) != 1 {
                            return Err(std::io::Error::last_os_error());
                        }
                        if libc::read(fd, (&mut byte as *mut u8).cast(), 1) != 1 {
                            return Err(std::io::Error::last_os_error());
                        }
                        Ok(())
                    });
                }
                let status = command.status().unwrap();
                assert!(status.success());
            }));
            parent
                .read_exact(&mut [0])
                .expect("child reached pre-exec gate");
        });
        let result = Command::new(&script).output();
        // Release the forked process even if script execution failed.
        parent.write_all(&[1]).unwrap();
        forked.unwrap().join().unwrap();
        let output =
            result.expect("no writable script descriptor may survive in a concurrent child");
        assert!(output.status.success());
        assert_eq!(output.stdout, b"fixture-ok");
        assert_eq!(
            fs::metadata(script).unwrap().permissions().mode() & 0o777,
            0o755
        );
    }

    #[test]
    fn fixture_worker_outcomes_are_configurable_for_retry_and_reconciliation() {
        let dir = tempfile::tempdir().unwrap();
        let settings = FixtureSettings {
            worker_outcomes: vec![
                "scheduled".into(),
                "failed".into(),
                "scheduled".into(),
                "unknown".into(),
            ],
            ..FixtureSettings::default()
        };
        fs::write(
            dir.path().join("native-fixture.json"),
            serde_json::to_vec(&settings).unwrap(),
        )
        .unwrap();
        let worker = dir.path().join("worker.sh");
        write_worker(&worker);
        let mut child = Command::new(&worker)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        writeln!(stdin, "{{\"type\":\"open\"}}").unwrap();
        for suffix in 1..=4 {
            writeln!(
                stdin,
                "{{\"type\":\"submit\",\"attempt_id\":\"00000000-0000-4000-8000-{suffix:012}\",\"uuid\":\"00000000-0000-4000-8000-{suffix:012}\"}}"
            )
            .unwrap();
        }
        writeln!(stdin, "{{\"type\":\"close\"}}").unwrap();
        drop(stdin);
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        let events = String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(events[0]["type"], "ready");
        let protocol_events = events[1..]
            .iter()
            .cloned()
            .map(serde_json::from_value::<publicator::publish_protocol::WorkerEvent>)
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(protocol_events.len(), 4);
        assert_eq!(
            events[1..]
                .iter()
                .map(|event| event["type"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["scheduled", "failed", "scheduled", "unknown"]
        );
        assert_eq!(
            events[1..]
                .iter()
                .map(|event| event["attempt_id"].as_str().unwrap())
                .collect::<Vec<_>>(),
            (1..=4)
                .map(|suffix| format!("00000000-0000-4000-8000-{suffix:012}"))
                .collect::<Vec<_>>()
        );
        assert_eq!(
            fs::read_to_string(dir.path().join("worker-calls.jsonl"))
                .unwrap()
                .lines()
                .count(),
            4
        );
    }

    #[test]
    fn publish_fixture_has_two_registered_targets_and_unregistered_history() {
        let dir = tempfile::tempdir().unwrap();
        let rows = fixture_rows("publish", dir.path());
        assert_eq!(rows.len(), 3);
        assert_eq!(
            rows.iter()
                .filter(|row| {
                    row["apparitions"].as_array().unwrap().iter().any(|app| {
                        app["platformName"] == "deviantart" && app["state"] == "unpublished"
                    })
                })
                .count(),
            2
        );
        assert_eq!(
            rows[2]["apparitions"][1]["platformName"],
            "historical-platform"
        );
        assert_eq!(rows[2]["apparitions"][1]["state"], "unpublished");
    }

    #[test]
    fn calendar_fixture_reinitialization_preserves_saved_publication_manifest_and_archive() {
        let dir = tempfile::tempdir().unwrap();
        let (rows, _) = calendar_fixture(dir.path());
        let publications = dir.path().join("publications.json");
        initialize_publications_if_absent(&publications, &rows).unwrap();
        let saved = serde_json::json!({"human_edit":"keep me"});
        fs::write(&publications, serde_json::to_vec(&saved).unwrap()).unwrap();
        let manifest = fs::read(dir.path().join("calendar-fixture-manifest.json")).unwrap();
        let archive = dir.path().join("prompt-archive");
        let head = git(&archive, &["rev-parse", "HEAD"]);
        assert_eq!(git(&archive, &["status", "--porcelain"]), "");

        let (second_rows, _) = calendar_fixture(dir.path());
        initialize_publications_if_absent(&publications, &second_rows).unwrap();
        assert_eq!(
            fs::read(&publications).unwrap(),
            serde_json::to_vec(&saved).unwrap()
        );
        assert_eq!(
            fs::read(dir.path().join("calendar-fixture-manifest.json")).unwrap(),
            manifest
        );
        assert_eq!(git(&archive, &["rev-parse", "HEAD"]), head);
        assert_eq!(git(&archive, &["status", "--porcelain"]), "");
    }

    #[test]
    #[should_panic(expected = "check staged prompt archive changes exited")]
    fn prompt_archive_setup_reports_git_errors_instead_of_treating_them_as_no_changes() {
        let dir = tempfile::tempdir().unwrap();
        commit_prompt_archive_if_changed(dir.path());
    }

    #[test]
    fn fixture_initialization_preserves_existing_publication_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("publications.json");
        let seed = vec![json!({"seed": true})];
        initialize_publications_if_absent(&path, &seed).unwrap();
        fs::write(&path, b"saved fixture edit").unwrap();
        initialize_publications_if_absent(&path, &seed).unwrap();
        assert_eq!(fs::read(path).unwrap(), b"saved fixture edit");
    }

    #[test]
    fn fake_metadata_response_is_a_valid_pair_and_logs_model_order() {
        let settings = FixtureSettings::default();
        let calls = Mutex::new(FakeCallState::default());
        let request = serde_json::json!({"model":"openrouter/fake-model"}).to_string();
        let (status, response, record) = fake_response(
            "POST",
            "/chat/completions",
            request.as_bytes(),
            &settings,
            &calls,
        );
        let content = response
            .pointer("/choices/0/message/content")
            .unwrap()
            .as_str()
            .unwrap();
        let metadata = publicator::metadata::parse_metadata(content).unwrap();
        assert_eq!(status, 200);
        assert_eq!(metadata.title, "Fixture generated 1");
        assert_eq!(
            serde_json::from_str::<Value>(&record).unwrap()["model"],
            "openrouter/fake-model"
        );
    }

    #[test]
    fn fixture_worker_gate_holds_submit_until_explicit_release_and_records_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("native-fixture.json"),
            serde_json::json!({
                "worker_gate": true,
                "worker_outcomes": ["scheduled"]
            })
            .to_string(),
        )
        .unwrap();
        let worker = dir.path().join("worker.sh");
        write_worker(&worker);
        let mut child = Command::new(&worker)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        writeln!(stdin, "{{\"type\":\"open\"}}").unwrap();
        let mut ready = String::new();
        stdout.read_line(&mut ready).unwrap();
        assert!(ready.contains("ready"));
        writeln!(
            stdin,
            "{{\"type\":\"submit\",\"attempt_id\":\"attempt\",\"uuid\":\"uuid\"}}"
        )
        .unwrap();

        let started = dir.path().join("worker-1-started");
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !started.exists() && std::time::Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(started.exists(), "submit reached the fixture gate");
        assert!(
            child.try_wait().unwrap().is_none(),
            "worker remains active at gate"
        );
        assert!(!dir.path().join("worker-cleaned").exists());

        fs::write(dir.path().join("worker-1-release"), "release").unwrap();
        let mut terminal = String::new();
        stdout.read_line(&mut terminal).unwrap();
        assert!(terminal.contains("scheduled"));
        writeln!(stdin, "{{\"type\":\"close\"}}").unwrap();
        drop(stdin);
        assert!(child.wait().unwrap().success());
        assert!(dir.path().join("worker-cleaned").exists());
    }

    #[test]
    fn fixture_failure_is_bounded_to_the_configured_number_of_requests() {
        let settings = FixtureSettings {
            openrouter_failures: 1,
            ..FixtureSettings::default()
        };
        let calls = Mutex::new(FakeCallState {
            openrouter_failures: 1,
            ..FakeCallState::default()
        });
        let request = serde_json::json!({"model":"fake"}).to_string();
        let (first, _, _) = fake_response(
            "POST",
            "/chat/completions",
            request.as_bytes(),
            &settings,
            &calls,
        );
        let (second, body, _) = fake_response(
            "POST",
            "/chat/completions",
            request.as_bytes(),
            &settings,
            &calls,
        );
        assert_eq!(first, 503);
        assert_eq!(second, 200);
        assert_eq!(
            publicator::metadata::parse_metadata(
                body.pointer("/choices/0/message/content")
                    .unwrap()
                    .as_str()
                    .unwrap()
            )
            .unwrap()
            .title,
            "Fixture generated 2"
        );
    }

    #[tokio::test]
    async fn fixture_llmfit_emits_the_native_status_parser_shape() {
        let dir = tempfile::tempdir().unwrap();
        let settings_path = dir.path().join("native-fixture.json");
        let settings = FixtureSettings::default();
        fs::write(&settings_path, serde_json::to_vec(&settings).unwrap()).unwrap();
        let program = dir.path().join("llmfit");
        write_llmfit(&program, &settings_path);
        let client = MetadataClient::new(reqwest::Client::new(), Endpoints::default(), program);
        let fit = client.local_fit(&VISION_MODELS[0]).await.unwrap();
        assert!(fit.fit);
        assert_eq!(fit.level, "Good");
        assert_eq!(fit.reason, settings.fit_reason);
    }
}

/// The fixture's store, its publications written only once; a fresh `calendar-board` also
/// gets its seeded publish attempts.
fn fixture_store(paths: Paths, config: Config, rows: &[Value], scenario: &str) -> Arc<Store> {
    let fresh = !paths.json.exists();
    initialize_publications_if_absent(&paths.json, rows).unwrap();
    let store = Arc::new(Store::new(paths, config).unwrap());
    if fresh && scenario == "calendar-board" {
        seed_board_attempts(&store);
    }
    store
}

/// A `calendar-*` scenario's rows and config, built in the art directory alone.
fn calendar_art_fixture(scenario: &str, art: &Path) -> (Vec<Value>, Config) {
    match scenario {
        "calendar-plans" => calendar_plans_fixture(art),
        "calendar-board" => calendar_board_fixture(art, chrono_tz::Pacific::Kiritimati),
        "calendar-frame-comparison" => calendar_frame_comparison_fixture(art),
        "calendar-slots" => calendar_slots_fixture(art),
        "calendar-drag" => calendar_drag_fixture(art),
        "calendar-drag-dated" => calendar_drag_dated_fixture(art),
        _ => usage(),
    }
}

/// The scenario's rows and config.
fn scenario_fixture(scenario: &str, dir: &Path, art: &Path) -> (Vec<Value>, Config) {
    match scenario {
        "calendar" => calendar_fixture(dir),
        calendar if calendar.starts_with("calendar-") => calendar_art_fixture(calendar, art),
        "publish-start-date" => publish_start_date_fixture(art),
        "prompt-search" => prompt_search_fixture(dir),
        "prompt-search-missing-archive" => prompt_search_missing_archive_fixture(dir),
        "gallery" => gallery_fixture(dir),
        seed => (
            fixture_rows(seed, art),
            Config {
                publicable: vec!["art".into()],
                ..Config::default()
            },
        ),
    }
}

fn main() -> iced::Result {
    let dir = arg("--fixture-dir");
    let scenario = arg("--scenario").to_string_lossy().into_owned();
    fs::create_dir_all(&dir).expect("create explicit disposable fixture directory");
    let art = dir.join("art");
    fs::create_dir_all(&art).unwrap();
    let settings_path = dir.join("native-fixture.json");
    let settings = load_fixture_settings(&dir);
    fs::write(dir.join("tags.txt"), "fixture-tag\n").unwrap();
    let (rows, mut config) = scenario_fixture(&scenario, &dir, &art);
    if settings.deviantart_start_at_first_date {
        config.deviantart_inclusion_start =
            rows.first().and_then(publicator::model::effective_schedule);
    }
    config.tags = Some("tags.txt".into());
    config.tiers = settings.tiers.clone();
    config.galleries = settings.galleries.clone();
    let paths = Paths::resolve(Some(&dir)).unwrap();
    let store = fixture_store(paths, config, &rows, &scenario);
    let ai_timeout = Duration::from_millis(settings.ai_timeout_ms);
    let (endpoint, stop_http, http_thread) = http_fixture(&dir, settings);
    let llmfit = dir.join("llmfit");
    write_llmfit(&llmfit, &settings_path);
    let worker = dir.join("worker.sh");
    write_worker(&worker);
    let skill = dir.join("skill.md");
    fs::write(&skill, "fixture skill: no remote publication").unwrap();
    let metadata = MetadataClient::new(
        reqwest::Client::new(),
        Endpoints {
            openrouter: endpoint.clone(),
            ollama: endpoint.clone(),
        },
        llmfit,
    )
    .with_openrouter_key("DUMMY_NATIVE_ACCEPTANCE_KEY");
    let application =
        Arc::new(Application::new(store, metadata).with_publisher(Publisher::new(worker, skill)));
    let result = ui::run(
        application,
        UiOptions {
            openrouter_model: None,
            ai_timeout,
        },
    );
    stop_http.store(true, Ordering::Release);
    let _ = TcpStream::connect(endpoint.trim_start_matches("http://"));
    let _ = http_thread.join();
    result
}
