use crate::{
    config::Config,
    error::{Error, Result},
    images::{Candidate, file_sha512, published_file_fields},
    model::{RECORDED_SHA512_KEYS, effective_schedule, has_delivery_success, validate_metadata},
    publish_journal::{PublishJournal, UnresolvedAttempt, publisher_lock},
    scheduling::{
        MoveTarget, is_unscheduled, move_publication, position_of, profiles, repack,
        resolve_wall_clock, to_queue_end, unlock, unschedule,
    },
    store::Store,
};
use chrono_tz::Tz;
use serde_json::{Value, json};
use std::collections::HashSet;

pub const SELECTION_PLATFORMS: [&str; 2] = ["deviantart", "subscribestar"];

/// Whether `platform` is owed the publication: it has no `inclusion_start_date`, the row has
/// no date, or the row's date (planned, else picked) is at or after that start.
pub fn owed(config: &Config, row: &Value, platform: &str) -> bool {
    let start = match platform {
        "deviantart" => config.deviantart_inclusion_start,
        "subscribestar" => config
            .subscribestar
            .as_ref()
            .and_then(|ss| ss.inclusion_start),
        _ => None,
    };
    start
        .zip(effective_schedule(row))
        .is_none_or(|(start, date)| date >= start)
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlatformOptions {
    pub price: Option<Option<f64>>,
    pub tiers: Option<Vec<String>>,
    pub galleries: Option<Vec<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DateEdit {
    Preset(String),
    Custom(String),
    Epoch(i64),
    Move(MoveTarget),
    Lock,
    Unlock,
    /// Removes the date, lock and profile: the publication goes to the Unscheduled strip.
    Unschedule,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Metadata {
    pub title: String,
    pub description: String,
}

impl Metadata {
    /// A row's saved title and description; an absent field reads as empty.
    pub fn of(row: &Value) -> Self {
        let field = |key| {
            row.get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        Self {
            title: field("title"),
            description: field("description"),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MetadataPatch {
    pub title: Option<String>,
    pub description: Option<String>,
}

fn find_mut<'a>(rows: &'a mut [Value], uuid: &str) -> Result<&'a mut Value> {
    let index = position_of(rows, uuid)?;
    Ok(&mut rows[index])
}

/// Shared mutations conservatively hold UUIDs named by any unresolved receipt.
pub(crate) fn with_held<R>(
    store: &Store,
    f: impl FnOnce(&HashSet<String>) -> Result<R>,
) -> Result<R> {
    with_held_where(store, |_| true, f)
}

/// Only selection and option controls distinguish a mismatched receipt from a local card lock.
fn with_local_held<R>(store: &Store, f: impl FnOnce(&HashSet<String>) -> Result<R>) -> Result<R> {
    with_held_where(
        store,
        |attempt| attempt.approved.database_path == store.paths().json,
        f,
    )
}

// The non-reentrant publisher lock covers the receipt read and mutation together.
fn with_held_where<R>(
    store: &Store,
    include: impl FnMut(&UnresolvedAttempt) -> bool,
    f: impl FnOnce(&HashSet<String>) -> Result<R>,
) -> Result<R> {
    let data_dir = &store.paths().data_dir;
    let _lock = publisher_lock(data_dir)?;
    let held = PublishJournal::new(data_dir)?
        .blocked_attempts_locked(store)?
        .into_iter()
        .filter(include)
        .map(|attempt| attempt.uuid)
        .collect();
    f(&held)
}

/// The row whose title, description and date may still change: none is delivered and no
/// unresolved attempt names it.
fn editable<'a>(
    rows: &'a mut [Value],
    uuid: &str,
    held: &HashSet<String>,
) -> Result<&'a mut Value> {
    let row = find_mut(rows, uuid)?;
    if has_delivery_success(row) {
        return Err(Error::InvalidState(
            "title, description and date are locked after delivery".into(),
        ));
    }
    if held.contains(uuid) {
        return Err(Error::ReconciliationRequired(
            "unresolved publish attempt blocks editing".into(),
        ));
    }
    Ok(row)
}

/// The schema allows an absent collection; it means no targets yet, exactly like `[]`.
fn apparitions_mut(pub_: &mut Value) -> Result<&mut Vec<Value>> {
    pub_.as_object_mut()
        .ok_or_else(|| Error::Validation("publication must be an object".into()))?
        .entry("apparitions")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or_else(|| Error::Validation("apparitions must be an array".into()))
}

fn schedule_zone(config: &Config) -> Result<Tz> {
    config
        .schedule
        .get("timezone")
        .and_then(toml::Value::as_str)
        .unwrap_or("Europe/Paris")
        .parse()
        .map_err(|_| Error::Config("schedule: invalid timezone".into()))
}

pub fn pick(store: &Store, candidate: &Candidate, now: i64) -> Result<String> {
    pick_with_hooks(store, candidate, now, || {}, || {})
}

fn pick_with_hooks(
    store: &Store,
    candidate: &Candidate,
    now: i64,
    after_hash: impl FnOnce(),
    before_commit: impl FnOnce(),
) -> Result<String> {
    let identity = crate::images::file_identity(&candidate.path)?;
    let sha = file_sha512(&candidate.path)?;
    if candidate.sha512.eq_ignore_ascii_case(&sha) {
        if crate::images::file_identity(&candidate.path)? != identity {
            return Err(Error::InvalidState(
                "candidate changed since discovery".into(),
            ));
        }
    } else {
        return Err(Error::Validation(
            "candidate content changed since discovery".into(),
        ));
    }
    after_hash();
    with_held(store, |held| {
        store.mutate(|rows| {
            if crate::images::file_identity(&candidate.path)? != identity {
                return Err(Error::InvalidState(
                    "candidate changed or disappeared since discovery".into(),
                ));
            }
            for row in rows.iter() {
                if published_file_fields(std::slice::from_ref(row), &RECORDED_SHA512_KEYS)
                    .any(|value| value.eq_ignore_ascii_case(&sha))
                {
                    return row.get("uuid").and_then(Value::as_str)
                        .map(str::to_owned).ok_or_else(|| Error::Validation("publication UUID missing".into()));
                }
            }
            let uuid = uuid::Uuid::new_v4().to_string();
            let profile = profiles(store.config())?.remove(0).name;
            rows.push(json!({
                "uuid": uuid, "title":"", "description":"",
                "submissionTimestamp":now,
                "files":[{"basename":candidate.path.file_name().and_then(|n| n.to_str()).unwrap_or_default(),"sha512sum":sha}],
                "apparitions":[], "scheduleProfile":profile
            }));
            repack(rows, store.config(), now, held)?;
            before_commit();
            Ok(uuid)
        })
    })
}

pub fn save_metadata(store: &Store, uuid: &str, patch: &MetadataPatch) -> Result<()> {
    with_held(store, |held| {
        store.mutate(|rows| {
            let row = editable(rows, uuid, held)?;
            if patch
                .title
                .as_ref()
                .is_some_and(|title| title.chars().count() > 50)
            {
                return Err(Error::Validation("title exceeds 50 characters".into()));
            }
            if let Some(title) = &patch.title {
                row["title"] = json!(title);
            }
            if let Some(description) = &patch.description {
                row["description"] = json!(description);
            }
            Ok(())
        })
    })
}

/// Writes `next` into each field still holding its `admitted` value, so an edit saved by another
/// writer during generation survives; with `blank_only`, fields nonblank at admission are kept too.
fn replace_admitted(row: &mut Value, admitted: &Metadata, next: [&str; 2], blank_only: bool) {
    for (key, before, value) in [
        ("title", &admitted.title, next[0]),
        ("description", &admitted.description, next[1]),
    ] {
        let unchanged = row.get(key).and_then(Value::as_str).unwrap_or_default() == before;
        if unchanged && (!blank_only || before.trim().is_empty()) {
            row[key] = json!(value);
        }
    }
}

/// Saves a single generation's pair over the fields still equal to `admitted`, so a newer edit
/// survives.
pub fn save_generated_pair(
    store: &Store,
    uuid: &str,
    admitted: &Metadata,
    pair: &Metadata,
) -> Result<()> {
    with_held(store, |held| {
        store.mutate(|rows| {
            let row = editable(rows, uuid, held)?;
            validate_metadata(&pair.title, &pair.description)?;
            replace_admitted(row, admitted, [&pair.title, &pair.description], false);
            Ok(())
        })
    })
}

/// Fills a batch record's fields that were blank in its `started` snapshot and are unchanged
/// since.
pub fn merge_generated_blanks(
    store: &Store,
    uuid: &str,
    started: &Metadata,
    pair: &Metadata,
) -> Result<()> {
    validate_metadata(&pair.title, &pair.description)?;
    with_held(store, |held| {
        store.mutate(|rows| {
            let row = editable(rows, uuid, held)?;
            replace_admitted(row, started, [&pair.title, &pair.description], true);
            Ok(())
        })
    })
}

/// Returns whether a profile change, by a move or a preset, reset unsent DeviantArt options.
/// Unscheduling an unscheduled publication writes nothing.
pub fn edit_date(store: &Store, uuid: &str, edit: DateEdit, now: i64) -> Result<bool> {
    edit_date_guarded(store, uuid, edit, now, &HashSet::new())
}

/// Refuse to reset defaults or hide an owed options draft, including through a queue repack.
pub(crate) fn edit_date_guarded(
    store: &Store,
    uuid: &str,
    edit: DateEdit,
    now: i64,
    dirty_options: &HashSet<String>,
) -> Result<bool> {
    with_held(store, |held| {
        // Every date writer holds the publisher lock, as this does: the row stays unscheduled.
        if edit == DateEdit::Unschedule {
            let rows = store.read()?;
            if is_unscheduled(&rows[position_of(&rows, uuid)?]) {
                return Ok(false);
            }
        }
        store.mutate(|rows| {
            let config = store.config();
            let before = editable(rows, uuid, held)?.get("scheduleProfile").cloned();
            let owed_drafts = owed_draft_ids(rows, config, dirty_options);
            let follows_profile = matches!(edit, DateEdit::Move(_) | DateEdit::Preset(_));
            apply_to_queue(rows, uuid, edit, config, now, held)?;
            let changed_profile =
                follows_profile && find_mut(rows, uuid)?.get("scheduleProfile") != before.as_ref();
            repack(rows, config, now, held)?;
            check_owed_drafts(rows, config, &owed_drafts)?;
            if changed_profile {
                reset_profile_options(find_mut(rows, uuid)?, config, dirty_options.contains(uuid))
            } else {
                Ok(false)
            }
        })
    })
}

fn owed_draft_ids<'a>(
    rows: &[Value],
    config: &Config,
    dirty: &'a HashSet<String>,
) -> HashSet<&'a str> {
    if dirty.is_empty() || config.deviantart_inclusion_start.is_none() {
        return HashSet::new();
    }
    rows.iter()
        .filter_map(|row| {
            let id = dirty.get(row["uuid"].as_str()?)?;
            owed(config, row, "deviantart").then_some(id.as_str())
        })
        .collect()
}

fn check_owed_drafts(rows: &[Value], config: &Config, owed_before: &HashSet<&str>) -> Result<()> {
    if !owed_before.is_empty()
        && rows.iter().any(|row| {
            row["uuid"]
                .as_str()
                .is_some_and(|id| owed_before.contains(id))
                && !owed(config, row, "deviantart")
        })
    {
        return Err(Error::InvalidState(
            "Save or discard unsaved DeviantArt options before moving an artwork before the platform's start date".into(),
        ));
    }
    Ok(())
}

fn apply_to_queue(
    rows: &mut Vec<Value>,
    uuid: &str,
    edit: DateEdit,
    config: &Config,
    now: i64,
    held: &HashSet<String>,
) -> Result<()> {
    match edit {
        DateEdit::Move(target) => move_publication(rows, uuid, &target, config, now, held),
        DateEdit::Unlock => unlock(rows, uuid, config, held),
        DateEdit::Unschedule => unschedule(rows, uuid),
        DateEdit::Preset(name) => preset(rows, uuid, &name, config, held),
        edit => apply_date_edit(find_mut(rows, uuid)?, edit, config),
    }
}

fn reset_profile_options(row: &mut Value, config: &Config, dirty: bool) -> Result<bool> {
    if dirty {
        return Err(Error::InvalidState(
            "Save or discard unsaved DeviantArt options before changing profile".into(),
        ));
    }
    reset_options(row, config)
}

/// Gives every unsent DeviantArt target the row's profile defaults, removing those it lacks.
fn reset_options(row: &mut Value, config: &Config) -> Result<bool> {
    let defaults = new_apparition("deviantart", row["scheduleProfile"].as_str(), config)?;
    let mut reset = false;
    let apps = row.get_mut("apparitions").and_then(Value::as_array_mut);
    for app in apps.into_iter().flatten().filter(|app| {
        app["platformName"] == "deviantart" && app["state"] != "published_or_scheduled"
    }) {
        for key in ["tiers", "galleries", "priceIfNotFree"] {
            match defaults.get(key) {
                Some(value) => app[key] = value.clone(),
                None => {
                    if let Some(object) = app.as_object_mut() {
                        object.shift_remove(key);
                    }
                }
            }
        }
        reset = true;
    }
    Ok(reset)
}

/// Clears the pin and puts the row at the end of profile `name`'s queue.
fn preset(
    rows: &mut Vec<Value>,
    uuid: &str,
    name: &str,
    config: &Config,
    held: &HashSet<String>,
) -> Result<()> {
    if !profiles(config)?.iter().any(|profile| profile.name == name) {
        return Err(Error::Validation(format!(
            "unknown schedule profile {name:?}"
        )));
    }
    let row = find_mut(rows, uuid)?;
    row["scheduleProfile"] = json!(name);
    row["scheduleIsManual"] = json!(false);
    row.as_object_mut()
        .unwrap()
        .shift_remove("apparitionTimestampIfDifferentThanSubmission");
    to_queue_end(rows, uuid, name, held)
}

fn apply_date_edit(row: &mut Value, edit: DateEdit, config: &Config) -> Result<()> {
    match edit {
        DateEdit::Custom(wall) => {
            let ts = resolve_wall_clock(&wall, schedule_zone(config)?)?;
            row["apparitionTimestampIfDifferentThanSubmission"] = json!(ts);
            row["scheduleIsManual"] = json!(true);
        }
        DateEdit::Epoch(ts) => {
            row["apparitionTimestampIfDifferentThanSubmission"] = json!(ts);
            row["scheduleIsManual"] = json!(true);
        }
        DateEdit::Lock => {
            if row
                .get("apparitionTimestampIfDifferentThanSubmission")
                .is_none()
            {
                return Err(Error::Validation(
                    "a publication without a planned date cannot be locked".into(),
                ));
            }
            row["scheduleIsManual"] = json!(true);
        }
        DateEdit::Preset(_) | DateEdit::Move(_) | DateEdit::Unlock | DateEdit::Unschedule => {
            unreachable!("edit_date applies them to the whole queue")
        }
    }
    Ok(())
}

/// `uuid: None` changes one whole column, skipping protected rows and cells and rows the
/// platform is not owed.
pub fn select(store: &Store, uuid: Option<&str>, platform: &str, selected: bool) -> Result<()> {
    select_guarded(store, uuid, platform, selected, &HashSet::new())
}

pub(crate) fn select_guarded(
    store: &Store,
    uuid: Option<&str>,
    platform: &str,
    selected: bool,
    dirty_options: &HashSet<String>,
) -> Result<()> {
    if !SELECTION_PLATFORMS.contains(&platform) {
        return Err(Error::Validation(format!(
            "unknown selection platform: {platform}"
        )));
    }
    with_local_held(store, |blocked| {
        if uuid.is_some_and(|uuid| blocked.contains(uuid)) {
            return Err(Error::ReconciliationRequired(
                "unresolved publish attempt blocks platform selection".into(),
            ));
        }
        store.mutate(|rows| {
            if let Some(uuid) = uuid {
                select_platform(
                    find_mut(rows, uuid)?,
                    platform,
                    selected,
                    true,
                    store.config(),
                    dirty_options,
                )?;
            } else {
                for row in rows {
                    if !row["uuid"].as_str().is_some_and(|id| blocked.contains(id)) {
                        select_platform(
                            row,
                            platform,
                            selected,
                            false,
                            store.config(),
                            dirty_options,
                        )?;
                    }
                }
            }
            Ok(())
        })
    })
}

fn select_platform(
    row: &mut Value,
    name: &str,
    selected: bool,
    explicit: bool,
    config: &Config,
    dirty_options: &HashSet<String>,
) -> Result<()> {
    if !owed(config, row, name) {
        return if explicit {
            Err(Error::InvalidState(format!(
                "{name} is not owed a publication before its start date"
            )))
        } else {
            Ok(())
        };
    }
    let existing = selected_index(row, name);
    if selected == existing.is_some() {
        return Ok(());
    }
    if let Some(index) = existing {
        return clear_selection(row, index, name, explicit, dirty_options);
    }
    let app = new_apparition(name, row["scheduleProfile"].as_str(), config)?;
    apparitions_mut(row)?.push(app);
    Ok(())
}

fn clear_selection(
    row: &mut Value,
    index: usize,
    platform: &str,
    explicit: bool,
    dirty: &HashSet<String>,
) -> Result<()> {
    if row["apparitions"][index]["state"] == "published_or_scheduled" {
        return if explicit {
            Err(Error::InvalidState("successful selection is locked".into()))
        } else {
            Ok(())
        };
    }
    if platform == "deviantart" && row["uuid"].as_str().is_some_and(|id| dirty.contains(id)) {
        return Err(Error::InvalidState(
            "Save or discard unsaved DeviantArt options before clearing selection".into(),
        ));
    }
    apparitions_mut(row)?.remove(index);
    Ok(())
}

fn selected_index(row: &Value, name: &str) -> Option<usize> {
    row["apparitions"]
        .as_array()?
        .iter()
        .position(|app| app["platformName"].as_str() == Some(name))
}

fn new_apparition(name: &str, profile_name: Option<&str>, config: &Config) -> Result<Value> {
    let mut app = json!({"platformName": name, "state": "unpublished"});
    if name == "deviantart"
        && let Some(profile) = profiles(config)?
            .into_iter()
            .find(|profile| Some(profile.name.as_str()) == profile_name)
    {
        if !profile.default_tiers.is_empty() {
            app["tiers"] = json!(profile.default_tiers);
        }
        if !profile.default_galleries.is_empty() {
            app["galleries"] = json!(profile.default_galleries);
        }
        if let Some(price) = profile.default_price {
            app["priceIfNotFree"] = json!(price);
        }
    }
    Ok(app)
}

pub fn save_options(store: &Store, uuid: &str, options: PlatformOptions) -> Result<()> {
    if options
        .price
        .flatten()
        .is_some_and(|price| !price.is_finite() || price < 0.0)
    {
        return Err(Error::Validation(
            "price must be a finite nonnegative number".into(),
        ));
    }
    with_local_held(store, |held| {
        if held.contains(uuid) {
            return Err(Error::ReconciliationRequired(
                "unresolved publish attempt blocks option edits".into(),
            ));
        }
        store.mutate(|rows| {
            let pub_ = find_mut(rows, uuid)?;
            if !owed(store.config(), pub_, "deviantart") {
                return Err(Error::InvalidState(
                    "DeviantArt is not owed a publication before its start date".into(),
                ));
            }
            let apps = apparitions_mut(pub_)?;
            let app = apps
                .iter_mut()
                .find(|app| app.get("platformName").and_then(Value::as_str) == Some("deviantart"))
                .ok_or_else(|| Error::InvalidState("undelivered selection required".into()))?;
            if app.get("state").and_then(Value::as_str) != Some("unpublished") {
                return Err(Error::InvalidState("undelivered selection required".into()));
            }
            apply_options(app, options);
            Ok(())
        })
    })
}

pub(crate) fn apply_options(app: &mut Value, options: PlatformOptions) {
    if let Some(price) = options.price {
        if let Some(price) = price {
            app["priceIfNotFree"] = json!(price);
        } else if let Some(object) = app.as_object_mut() {
            object.shift_remove("priceIfNotFree");
        }
    }
    if let Some(tiers) = options.tiers {
        app["tiers"] = json!(tiers);
    }
    if let Some(galleries) = options.galleries {
        app["galleries"] = json!(galleries);
    }
}

/// Removes an undelivered publication, so its artwork becomes a Pick candidate again, and
/// repacks the suggestions it no longer occupies. Delivered history is never deleted.
/// An unresolved attempt's receipt must stay reconcilable against its row, so that row is kept.
pub fn delete_publication(store: &Store, uuid: &str, now: i64) -> Result<()> {
    with_held(store, |held| {
        if held.contains(uuid) {
            return Err(Error::ReconciliationRequired(
                "unresolved publish attempt blocks deletion".into(),
            ));
        }
        store.mutate(|rows| {
            let row = find_mut(rows, uuid)?;
            if has_delivery_success(row) {
                return Err(Error::InvalidState(
                    "delivered publications cannot be deleted".into(),
                ));
            }
            rows.retain(|row| row.get("uuid").and_then(Value::as_str) != Some(uuid));
            repack(rows, store.config(), now, held)
        })
    })
}

#[cfg(test)]
mod pick_delete_race_tests {
    use super::pick_with_hooks;
    use crate::{
        config::{Config, Paths},
        error::Error,
        images::{Candidate, delete_candidate_with_hooks, file_sha512},
        store::Store,
    };
    use serde_json::json;
    use std::{fs, sync::mpsc, thread};

    fn fixture() -> (tempfile::TempDir, Store, Candidate) {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("art")).unwrap();
        let path = root.path().join("art/candidate.png");
        // Arbitrary bytes: this race test exercises hashing and locking, never decoding.
        fs::write(&path, b"disposable candidate").unwrap();
        let store = Store::new(
            Paths::resolve(Some(root.path())).unwrap(),
            Config {
                publicable: vec!["art".into()],
                ..Config::default()
            },
        )
        .unwrap();
        store
            .mutate(|rows| {
                rows.push(json!({
                    "uuid":"00000000-0000-4000-8000-000000000001",
                    "title":"Title", "description":"Description",
                    "submissionTimestamp":1700000000,
                    "files":[{"basename":"unrelated.png","sha512sum":"0".repeat(128)}],
                    "apparitions":[]
                }));
                Ok(())
            })
            .unwrap();
        let candidate = Candidate {
            path,
            sha512: file_sha512(&root.path().join("art/candidate.png")).unwrap(),
        };
        (root, store, candidate)
    }

    #[test]
    fn delete_finishing_before_pick_admission_prevents_missing_reference_and_keeps_fresh_edits() {
        let (_root, store, candidate) = fixture();
        let (hashed_tx, hashed_rx) = mpsc::channel();
        let (resume_tx, resume_rx) = mpsc::channel();
        let pick_store = store.clone();
        let pick_candidate = candidate.clone();
        let pick = thread::spawn(move || {
            pick_with_hooks(
                &pick_store,
                &pick_candidate,
                1_700_000_001,
                || {
                    hashed_tx.send(()).unwrap();
                    resume_rx.recv().unwrap();
                },
                || {},
            )
        });
        hashed_rx.recv().unwrap();

        delete_candidate_with_hooks(
            &store,
            std::slice::from_ref(&candidate),
            &candidate.path,
            || {},
            || {},
        )
        .unwrap();
        assert!(!candidate.path.exists());
        store
            .mutate(|rows| {
                rows[0]["description"] = json!("unrelated concurrent edit");
                Ok(())
            })
            .unwrap();
        resume_tx.send(()).unwrap();
        assert!(matches!(pick.join().unwrap(), Err(Error::Io(_))));
        let rows = store.read().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["description"], "unrelated concurrent edit");
    }

    #[test]
    fn pick_committing_before_delete_keeps_referenced_art_and_unrelated_rows() {
        let (_root, store, candidate) = fixture();
        let (admitted_tx, admitted_rx) = mpsc::channel();
        let (resume_pick_tx, resume_pick_rx) = mpsc::channel();
        let (hashed_delete_tx, hashed_delete_rx) = mpsc::channel();
        let (resume_delete_tx, resume_delete_rx) = mpsc::channel();
        let pick_store = store.clone();
        let pick_candidate = candidate.clone();
        let pick = thread::spawn(move || {
            pick_with_hooks(
                &pick_store,
                &pick_candidate,
                1_700_000_001,
                || {},
                || {
                    admitted_tx.send(()).unwrap();
                    resume_pick_rx.recv().unwrap();
                },
            )
        });
        admitted_rx.recv().unwrap();

        let delete_store = store.clone();
        let delete_candidate = candidate.clone();
        let delete = thread::spawn(move || {
            delete_candidate_with_hooks(
                &delete_store,
                std::slice::from_ref(&delete_candidate),
                &delete_candidate.path,
                || {
                    hashed_delete_tx.send(()).unwrap();
                    resume_delete_rx.recv().unwrap();
                },
                || {},
            )
        });
        hashed_delete_rx.recv().unwrap();
        resume_pick_tx.send(()).unwrap();
        assert!(pick.join().unwrap().is_ok());
        resume_delete_tx.send(()).unwrap();
        assert!(matches!(
            delete.join().unwrap(),
            Err(Error::InvalidState(_))
        ));
        assert!(candidate.path.exists());
        let rows = store.read().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["description"], "Description");
        assert_eq!(rows[1]["files"][0]["basename"], "candidate.png");
    }
}
