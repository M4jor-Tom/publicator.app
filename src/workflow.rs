use crate::{
    config::Config,
    error::{Error, Result},
    images::{Candidate, file_sha512, published_file_fields},
    model::{
        Phase, RECORDED_SHA512_KEYS, deliveries_complete, has_delivery_success, phase,
        validate_metadata,
    },
    publish_journal::{PublishJournal, publisher_lock},
    scheduling::{profiles, repack, resolve_wall_clock},
    store::Store,
};
use chrono_tz::Tz;
use serde_json::{Value, json};

pub const SELECTION_PLATFORMS: [&str; 2] = ["deviantart", "subscribestar"];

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
    Suggested,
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
    rows.iter_mut()
        .find(|row| row.get("uuid").and_then(Value::as_str) == Some(uuid))
        .ok_or_else(|| Error::NotFound(uuid.to_owned()))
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
        rows.push(json!({
            "uuid": uuid, "state":"PICKED", "title":"", "description":"",
            "submissionTimestamp":now,
            "files":[{"basename":candidate.path.file_name().and_then(|n| n.to_str()).unwrap_or_default(),"sha512sum":sha}],
            "apparitions":[]
        }));
        repack(rows, store.config(), now)?;
        before_commit();
        Ok(uuid)
    })
}

fn require_scheduled_metadata(row: &Value) -> Result<()> {
    if has_delivery_success(row) || phase(row)? != Phase::Scheduled {
        return Err(Error::InvalidState(
            "metadata operations require undelivered SCHEDULED publication".into(),
        ));
    }
    Ok(())
}

pub fn save_metadata(store: &Store, uuid: &str, patch: &MetadataPatch) -> Result<()> {
    store.mutate(|rows| {
        let row = find_mut(rows, uuid)?;
        require_scheduled_metadata(row)?;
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
}

pub fn approve_metadata(store: &Store, uuid: &str) -> Result<()> {
    store.mutate(|rows| {
        let row = find_mut(rows, uuid)?;
        require_scheduled_metadata(row)?;
        validate_metadata(
            row.get("title").and_then(Value::as_str).unwrap_or_default(),
            row.get("description")
                .and_then(Value::as_str)
                .unwrap_or_default(),
        )?;
        row["state"] = json!("DESCRIBED");
        Ok(())
    })
}

/// Writes `next` into each field still holding its `admitted` value, so an edit saved by another
/// writer during generation survives; with `blank_only`, fields nonblank at admission are kept too.
/// Returns how many fields were replaced.
fn replace_admitted(
    row: &mut Value,
    admitted: &Metadata,
    next: [&str; 2],
    blank_only: bool,
) -> usize {
    let mut replaced = 0;
    for (key, before, value) in [
        ("title", &admitted.title, next[0]),
        ("description", &admitted.description, next[1]),
    ] {
        let unchanged = row.get(key).and_then(Value::as_str).unwrap_or_default() == before;
        if unchanged && (!blank_only || before.trim().is_empty()) {
            row[key] = json!(value);
            replaced += 1;
        }
    }
    replaced
}

/// Saves a single generation's pair over the fields still equal to `admitted`; it approves only
/// when neither field changed since admission, so a newer edit is never implicitly approved.
pub fn save_generated_pair(
    store: &Store,
    uuid: &str,
    admitted: &Metadata,
    pair: &Metadata,
) -> Result<()> {
    store.mutate(|rows| {
        let row = find_mut(rows, uuid)?;
        require_scheduled_metadata(row)?;
        validate_metadata(&pair.title, &pair.description)?;
        if replace_admitted(row, admitted, [&pair.title, &pair.description], false) == 2 {
            row["state"] = json!("DESCRIBED");
        }
        Ok(())
    })
}

/// Fills a batch record's fields that were blank in its `started` snapshot and are unchanged
/// since; it approves only when it wrote a field and the merged row validates.
pub fn merge_generated_blanks(
    store: &Store,
    uuid: &str,
    started: &Metadata,
    pair: &Metadata,
) -> Result<()> {
    validate_metadata(&pair.title, &pair.description)?;
    store.mutate(|rows| {
        let row = find_mut(rows, uuid)?;
        require_scheduled_metadata(row)?;
        if replace_admitted(row, started, [&pair.title, &pair.description], true) > 0
            && validate_metadata(
                row.get("title").and_then(Value::as_str).unwrap_or_default(),
                row.get("description")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
            )
            .is_ok()
        {
            row["state"] = json!("DESCRIBED");
        }
        Ok(())
    })
}

pub fn return_to_metadata(store: &Store, uuid: &str) -> Result<()> {
    store.mutate(|rows| {
        let row = find_mut(rows, uuid)?;
        if has_delivery_success(row) || phase(row)? != Phase::Described {
            return Err(Error::InvalidState(
                "return to metadata requires undelivered DESCRIBED publication".into(),
            ));
        }
        row["state"] = json!("SCHEDULED");
        Ok(())
    })
}

fn require_editable(row: &Value) -> Result<()> {
    if has_delivery_success(row) || phase(row)? != Phase::Picked {
        return Err(Error::InvalidState(
            "date editing requires undelivered PICKED".into(),
        ));
    }
    Ok(())
}

pub fn edit_date(store: &Store, uuid: &str, edit: DateEdit, now: i64) -> Result<()> {
    store.mutate(|rows| {
        let row = find_mut(rows, uuid)?;
        require_editable(row)?;
        apply_date_edit(row, edit, store.config())?;
        repack(rows, store.config(), now)
    })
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
        DateEdit::Preset(name) => {
            if !profiles(config)?.iter().any(|profile| profile.name == name) {
                return Err(Error::Validation(format!(
                    "unknown schedule profile {name:?}"
                )));
            }
            row["scheduleProfile"] = json!(name);
            row["scheduleIsManual"] = json!(false);
            row.as_object_mut()
                .unwrap()
                .shift_remove("apparitionTimestampIfDifferentThanSubmission");
        }
        DateEdit::Suggested => {
            row["scheduleIsManual"] = json!(false);
            row.as_object_mut()
                .unwrap()
                .shift_remove("apparitionTimestampIfDifferentThanSubmission");
            row.as_object_mut().unwrap().shift_remove("scheduleProfile");
        }
    }
    Ok(())
}

pub fn approve_date(store: &Store, uuid: &str, now: i64) -> Result<()> {
    store.mutate(|rows| {
        let row = find_mut(rows, uuid)?;
        require_editable(row)?;
        if row
            .get("apparitionTimestampIfDifferentThanSubmission")
            .and_then(Value::as_i64)
            .is_none()
        {
            return Err(Error::InvalidState("date required".into()));
        }
        row["state"] = json!("SCHEDULED");
        repack(rows, store.config(), now)
    })
}

/// `uuid: None` changes one whole column, skipping protected rows and cells.
pub fn select(store: &Store, uuid: Option<&str>, platform: &str, selected: bool) -> Result<()> {
    if !SELECTION_PLATFORMS.contains(&platform) {
        return Err(Error::Validation(format!(
            "unknown selection platform: {platform}"
        )));
    }
    let data_dir = &store.paths().data_dir;
    let _lock = publisher_lock(data_dir)?;
    let blocked: std::collections::HashSet<_> = PublishJournal::new(data_dir)?
        .blocked_attempts_locked(store)?
        .into_iter()
        .map(|attempt| attempt.uuid)
        .collect();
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
            )?;
        } else {
            for row in rows {
                if !row["uuid"]
                    .as_str()
                    .is_some_and(|uuid| blocked.contains(uuid))
                {
                    select_platform(row, platform, selected, false, store.config())?;
                }
            }
        }
        Ok(())
    })
}

fn select_platform(
    row: &mut Value,
    name: &str,
    selected: bool,
    explicit: bool,
    config: &Config,
) -> Result<()> {
    let existing = selected_index(row, name);
    if selected == existing.is_some() {
        return Ok(());
    }
    if let Some(index) = existing {
        if row["apparitions"][index]["state"] == "published_or_scheduled" {
            return if explicit {
                Err(Error::InvalidState("successful selection is locked".into()))
            } else {
                Ok(())
            };
        }
        apparitions_mut(row)?.remove(index);
    } else {
        let app = new_apparition(name, row["scheduleProfile"].as_str(), config)?;
        apparitions_mut(row)?.push(app);
    }
    if name == "deviantart" {
        update_selection_phase(row)?;
    }
    Ok(())
}

fn selected_index(row: &Value, name: &str) -> Option<usize> {
    row["apparitions"]
        .as_array()?
        .iter()
        .position(|app| app["platformName"].as_str() == Some(name))
}

// Preserve the legacy phase transition for late DeviantArt edits only.
fn update_selection_phase(row: &mut Value) -> Result<()> {
    if matches!(phase(row)?, Phase::Described | Phase::Appeared)
        && row["apparitions"]
            .as_array()
            .is_some_and(|apps| !apps.is_empty())
    {
        row["state"] = if deliveries_complete(row) {
            json!("APPEARED")
        } else {
            json!("DESCRIBED")
        };
    }
    Ok(())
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
    store.mutate(|rows| {
        let pub_ = find_mut(rows, uuid)?;
        if phase(pub_)? != Phase::Described {
            return Err(Error::InvalidState("options require DESCRIBED".into()));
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
}

fn apply_options(app: &mut Value, options: PlatformOptions) {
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

pub fn return_to_scheduling(store: &Store, uuid: &str) -> Result<()> {
    store.mutate(|rows| {
        let row = find_mut(rows, uuid)?;
        if has_delivery_success(row) || !matches!(phase(row)?, Phase::Scheduled | Phase::Described)
        {
            return Err(Error::InvalidState(
                "return to scheduling requires undelivered SCHEDULED or DESCRIBED".into(),
            ));
        }
        if row
            .get("apparitionTimestampIfDifferentThanSubmission")
            .and_then(Value::as_i64)
            .is_some()
            && !profiles(store.config())?.iter().any(|profile| {
                row.get("scheduleProfile").and_then(Value::as_str) == Some(profile.name.as_str())
            })
        {
            row["scheduleIsManual"] = json!(true);
        }
        row["state"] = json!("PICKED");
        Ok(())
    })
}

/// Removes an undelivered publication, so its artwork becomes a Pick candidate again, and
/// repacks the suggestions it no longer occupies. Delivered history is never deleted.
pub fn delete_publication(store: &Store, uuid: &str, now: i64) -> Result<()> {
    store.mutate(|rows| {
        let row = find_mut(rows, uuid)?;
        if has_delivery_success(row) || phase(row)? == Phase::Appeared {
            return Err(Error::InvalidState(
                "delivered publications cannot be deleted".into(),
            ));
        }
        rows.retain(|row| row.get("uuid").and_then(Value::as_str) != Some(uuid));
        repack(rows, store.config(), now)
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
            Paths::resolve(Some(root.path()), None).unwrap(),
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
                    "state":"PICKED", "title":"Title", "description":"Description",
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
