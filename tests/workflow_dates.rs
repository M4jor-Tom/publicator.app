mod common;
use common::{Fixture, epoch, row};
use publicator::{
    config::Config,
    error::Error,
    images::{Candidate, file_sha512},
    scheduling::{MoveTarget, repack},
    workflow::{DateEdit, delete_publication, edit_date, pick},
};
use serde_json::{Value, json};
use std::collections::HashSet;

fn candidate(f: &Fixture, name: &str) -> Candidate {
    let path = f.image(name, 10, 10);
    Candidate {
        sha512: file_sha512(&path).unwrap(),
        path,
    }
}

#[test]
fn pick_is_idempotent_by_content_and_creates_no_platform_or_metadata() {
    let f = Fixture::new();
    let c = candidate(&f, "new.png");
    let uuid = pick(&f.store, &c, 1_800_000_000).unwrap();
    assert_eq!(pick(&f.store, &c, 1_800_000_000).unwrap(), uuid);
    let rows = f.store.read().unwrap();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].get("state").is_none());
    assert_eq!(rows[0]["apparitions"], json!([]));
    assert_eq!(rows[0]["title"], "");
    assert_eq!(rows[0]["description"], "");
    assert_eq!(rows[0]["files"][0]["sha512sum"], c.sha512);
    assert_eq!(rows[0]["submissionTimestamp"], 1_800_000_000);
    assert!(rows[0]["apparitionTimestampIfDifferentThanSubmission"].is_i64());
}

#[test]
fn pick_deduplicates_legacy_hash_case_insensitively_and_keeps_existing_order() {
    for list in ["files", "previewFilesIfNotFree"] {
        let f = Fixture::new();
        let c = candidate(&f, "already.png");
        let mut existing = row(1);
        let legacy = Value::String(c.sha512.to_ascii_uppercase());
        existing[list] = json!([{"basename": "1.png", "fileSha512sum": legacy}]);
        f.write(json!([existing]));
        assert_eq!(pick(&f.store, &c, 1_800_000_000).unwrap(), common::id(1));
        assert_eq!(f.store.read().unwrap().len(), 1, "{list}");
    }
}

#[test]
fn pick_refuses_a_candidate_whose_bytes_changed_since_discovery() {
    let f = Fixture::new();
    let path = f.colored("art.png", "red");
    let c = Candidate {
        sha512: file_sha512(&path).unwrap(),
        path,
    };
    let before = std::fs::metadata(&c.path).unwrap().len();
    common::solid_image(&c.path, "blue", 2, 2);
    assert_eq!(
        std::fs::metadata(&c.path).unwrap().len(),
        before,
        "same-size"
    );
    assert!(pick(&f.store, &c, 1_800_000_000).is_err());
    assert!(f.store.read().unwrap().is_empty());
}

#[test]
fn custom_date_pins_without_inventing_a_profile() {
    let f = Fixture::new();
    let mut publication = row(1);
    publication["apparitionTimestampIfDifferentThanSubmission"] = json!(1_800_000_000);
    publication["scheduleProfile"] = json!("removed-profile");
    f.write(json!([publication]));
    let custom = epoch("2027-01-01T18:30:00Z");
    let before = std::fs::read(&f.store.paths().json).unwrap();
    let removed = DateEdit::Preset("removed-profile".into());
    assert!(edit_date(&f.store, &common::id(1), removed, custom).is_err());
    assert_eq!(std::fs::read(&f.store.paths().json).unwrap(), before);
    edit_date(
        &f.store,
        &common::id(1),
        DateEdit::Custom("2027-01-01T19:30".into()),
        custom,
    )
    .unwrap();
    let saved = &f.store.read().unwrap()[0];
    assert_eq!(
        saved["apparitionTimestampIfDifferentThanSubmission"],
        custom
    );
    assert_eq!(saved["scheduleIsManual"], true);
    assert_eq!(saved["scheduleProfile"], "removed-profile");
}

#[test]
fn every_date_edit_applies_to_a_dated_row_with_complete_metadata() {
    let f = Fixture::new();
    f.write(json!([common::dated(row(1))]));
    for edit in [
        DateEdit::Epoch(1_800_000_000),
        DateEdit::Custom("2027-01-01T19:30".into()),
        DateEdit::Preset("default".into()),
        DateEdit::Unlock,
    ] {
        edit_date(&f.store, &common::id(1), edit.clone(), 1_700_000_000).unwrap();
        let saved = &f.store.read().unwrap()[0];
        assert_eq!(
            saved["scheduleIsManual"],
            matches!(edit, DateEdit::Epoch(_) | DateEdit::Custom(_)),
            "{edit:?}"
        );
        assert_eq!(saved["title"], "Title");
    }
}

#[test]
fn preset_and_unlock_edits_clear_manual_pin_and_reallocate() {
    let f = Fixture::new();
    let mut publication = row(1);
    publication["apparitionTimestampIfDifferentThanSubmission"] = json!(1_800_000_000);
    publication["scheduleIsManual"] = json!(true);
    publication["scheduleProfile"] = json!("removed-profile");
    let historical = json!({
        "platformName":"pixiv",
        "state":"unpublished",
        "url":"https://pixiv.example/art/old",
        "extra":"preserved"
    });
    publication["apparitions"] = json!([historical.clone()]);
    f.write(json!([publication]));
    edit_date(
        &f.store,
        &common::id(1),
        DateEdit::Preset("default".into()),
        1_700_000_000,
    )
    .unwrap();
    let preset = &f.store.read().unwrap()[0];
    assert_eq!(preset["scheduleProfile"], "default");
    assert_eq!(preset["scheduleIsManual"], false);
    assert_ne!(
        preset["apparitionTimestampIfDifferentThanSubmission"],
        1_800_000_000
    );
    assert_eq!(preset["apparitions"], json!([historical.clone()]));
    edit_date(&f.store, &common::id(1), DateEdit::Unlock, 1_700_000_000).unwrap();
    let unlocked = &f.store.read().unwrap()[0];
    assert_eq!(unlocked["scheduleProfile"], "default");
    assert_eq!(unlocked["scheduleIsManual"], false);
    assert_eq!(unlocked["apparitions"], json!([historical]));
}

#[test]
fn date_edits_are_locked_after_delivery_success() {
    let f = Fixture::new();
    let mut publication = row(1);
    publication["apparitionTimestampIfDifferentThanSubmission"] = json!(1_800_000_000);
    publication["apparitions"] =
        json!([{"platformName":"old-platform","state":"published_or_scheduled"}]);
    f.write(json!([publication]));
    let before = std::fs::read(&f.store.paths().json).unwrap();
    for edit in [
        DateEdit::Epoch(1_810_000_000),
        DateEdit::Preset("default".into()),
        DateEdit::Unlock,
    ] {
        let result = edit_date(&f.store, &common::id(1), edit, 1_800_000_000);
        assert!(
            matches!(&result, Err(Error::InvalidState(message)) if message.contains("locked after delivery")),
            "{result:?}"
        );
    }
    assert_eq!(std::fs::read(&f.store.paths().json).unwrap(), before);
}

#[test]
fn deleting_an_undelivered_publication_returns_its_artwork_to_pick() {
    let f = common::configured(&["art"]);
    let path = f.colored("art/new.png", "red");
    let c = Candidate {
        sha512: file_sha512(&path).unwrap(),
        path,
    };
    assert_eq!(common::found(&f, &["art"]).unwrap(), vec![c.path.clone()]);
    let uuid = pick(&f.store, &c, 1_800_000_000).unwrap();
    let mut kept = row(2);
    kept["files"][0]["basename"] = json!("kept.png");
    let mut rows = f.read();
    rows.as_array_mut().unwrap().push(kept);
    f.write(rows);
    assert!(common::found(&f, &["art"]).unwrap().is_empty());
    delete_publication(&f.store, &uuid, 1_800_000_000).unwrap();
    let rows = f.store.read().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["uuid"], common::id(2));
    assert_eq!(common::found(&f, &["art"]).unwrap(), vec![c.path.clone()]);
    assert!(matches!(
        delete_publication(&f.store, &uuid, 1_800_000_000),
        Err(Error::NotFound(_))
    ));
}

#[test]
fn delivered_publication_history_cannot_be_deleted() {
    let f = Fixture::new();
    let mut partial = common::dated(row(1));
    partial["apparitions"] =
        json!([{"platformName": "deviantart", "state": "published_or_scheduled"}]);
    let mut historical = common::dated(row(2));
    historical["apparitions"] =
        json!([{"platformName": "pixiv", "state": "published_or_scheduled"}]);
    f.write(json!([partial, historical]));
    let before = std::fs::read(&f.store.paths().json).unwrap();
    for n in [1, 2] {
        assert!(matches!(
            delete_publication(&f.store, &common::id(n), 1_800_000_000),
            Err(Error::InvalidState(_))
        ));
    }
    assert_eq!(std::fs::read(&f.store.paths().json).unwrap(), before);
}

fn now() -> i64 {
    epoch("2026-12-04T00:00:00Z")
}

/// Rows 1 to 5 queued on `default` (Tuesdays 20:00 UTC, two places): Dec 8 [1 2], Dec 15 [3 4],
/// Dec 22 [5]. `other` has Thursdays.
fn queues() -> Fixture {
    let f = Fixture::with_config(Config {
        schedule: toml::from_str(
            "timezone='UTC'\n[[profiles]]\nname='default'\nday='tuesday'\nhour=20\nper_slot=2\n\
             [[profiles]]\nname='other'\nday='thursday'\nhour=20\nper_slot=2",
        )
        .unwrap(),
        ..Config::default()
    });
    let rows: Vec<_> = (1..=5)
        .map(|n| {
            let mut publication = row(n);
            publication["scheduleProfile"] = json!("default");
            publication
        })
        .collect();
    f.write(json!(rows));
    f.store
        .mutate(|rows| repack(rows, f.store.config(), now(), &HashSet::new()))
        .unwrap();
    f
}

fn edit(f: &Fixture, n: u64, edit: DateEdit) -> publicator::error::Result<bool> {
    edit_date(&f.store, &common::id(n), edit, now())
}

fn order(f: &Fixture) -> Vec<String> {
    f.store
        .read()
        .unwrap()
        .iter()
        .map(|row| row["uuid"].as_str().unwrap().to_owned())
        .collect()
}

fn ids(numbers: &[u64]) -> Vec<String> {
    numbers.iter().map(|n| common::id(*n)).collect()
}

fn saved(f: &Fixture, n: u64) -> Value {
    f.store
        .read()
        .unwrap()
        .into_iter()
        .find(|row| row["uuid"] == common::id(n))
        .unwrap()
}

fn day(d: u32) -> MoveTarget {
    MoveTarget::Day(chrono::NaiveDate::from_ymd_opt(2026, 12, d).unwrap())
}

#[test]
fn lock_keeps_the_date_and_unlock_returns_the_row_to_queue_order() {
    let f = queues();
    assert!(!edit(&f, 3, DateEdit::Lock).unwrap());
    assert_eq!(saved(&f, 3)["scheduleIsManual"], true);
    assert_eq!(
        saved(&f, 3)["apparitionTimestampIfDifferentThanSubmission"],
        epoch("2026-12-15T20:00:00Z")
    );
    let locked = std::fs::read(&f.store.paths().json).unwrap();
    edit(&f, 3, DateEdit::Lock).unwrap();
    assert_eq!(std::fs::read(&f.store.paths().json).unwrap(), locked);

    assert!(!edit(&f, 3, DateEdit::Unlock).unwrap());
    assert_eq!(saved(&f, 3)["scheduleIsManual"], false);
    let unlocked = std::fs::read(&f.store.paths().json).unwrap();
    edit(&f, 3, DateEdit::Unlock).unwrap();
    assert_eq!(std::fs::read(&f.store.paths().json).unwrap(), unlocked);

    // Pinned on Wednesday Dec 9, row 5 unlocks into the queue before row 3, dated Dec 15.
    edit(&f, 5, DateEdit::Epoch(epoch("2026-12-09T20:00:00Z"))).unwrap();
    edit(&f, 5, DateEdit::Unlock).unwrap();
    assert_eq!(order(&f), ids(&[1, 2, 5, 3, 4]));
    assert_eq!(saved(&f, 5)["scheduleIsManual"], false);
    assert_eq!(
        saved(&f, 5)["apparitionTimestampIfDifferentThanSubmission"],
        epoch("2026-12-15T20:00:00Z")
    );
}

#[test]
fn lock_refuses_a_row_without_a_planned_date() {
    let f = Fixture::new();
    let mut publication = row(1);
    publication["scheduleProfile"] = json!("removed-profile");
    f.write(json!([publication]));
    let before = std::fs::read(&f.store.paths().json).unwrap();
    let result = edit(&f, 1, DateEdit::Lock);
    assert!(matches!(result, Err(Error::Validation(_))), "{result:?}");
    assert_eq!(std::fs::read(&f.store.paths().json).unwrap(), before);
}

#[test]
fn preset_puts_the_row_unlocked_at_the_end_of_that_profiles_queue() {
    let f = queues();
    assert!(!edit(&f, 2, DateEdit::Preset("default".into())).unwrap());
    assert_eq!(order(&f), ids(&[1, 3, 4, 5, 2]));
    assert_eq!(
        saved(&f, 2)["apparitionTimestampIfDifferentThanSubmission"],
        epoch("2026-12-22T20:00:00Z")
    );

    edit(&f, 1, DateEdit::Lock).unwrap();
    // A profile change without a DeviantArt target resets nothing.
    assert!(!edit(&f, 1, DateEdit::Preset("other".into())).unwrap());
    // No other row is in the `other` queue, so the row keeps its place in the array.
    assert_eq!(order(&f), ids(&[1, 3, 4, 5, 2]));
    let moved = saved(&f, 1);
    assert_eq!(moved["scheduleProfile"], "other");
    assert_eq!(moved["scheduleIsManual"], false);
    assert_eq!(
        moved["apparitionTimestampIfDifferentThanSubmission"],
        epoch("2026-12-10T20:00:00Z")
    );
}

#[test]
fn a_day_move_locks_the_row_at_its_time_of_day_and_closes_the_queue() {
    let f = queues();
    assert!(!edit(&f, 1, DateEdit::Move(day(12))).unwrap());
    let moved = saved(&f, 1);
    assert_eq!(
        moved["apparitionTimestampIfDifferentThanSubmission"],
        epoch("2026-12-12T20:00:00Z")
    );
    assert_eq!(moved["scheduleIsManual"], true);
    assert_eq!(moved["scheduleProfile"], "default");
    let dates: Vec<_> = [2, 3, 4, 5]
        .map(|n| saved(&f, n)["apparitionTimestampIfDifferentThanSubmission"].clone())
        .into();
    let tuesday = |d| json!(epoch(&format!("2026-12-{d:02}T20:00:00Z")));
    assert_eq!(dates, [8, 8, 15, 15].map(tuesday));

    edit(&f, 2, DateEdit::Epoch(epoch("2026-12-09T18:30:00Z"))).unwrap();
    edit(&f, 2, DateEdit::Move(day(13))).unwrap();
    assert_eq!(
        saved(&f, 2)["apparitionTimestampIfDifferentThanSubmission"],
        epoch("2026-12-13T18:30:00Z")
    );
}

#[test]
fn moves_locks_and_unlocks_are_refused_without_writing() {
    let f = queues();
    let place = |slot: &str, place| {
        DateEdit::Move(MoveTarget::Place {
            profile: "default".into(),
            slot: epoch(slot),
            place,
        })
    };
    let before = std::fs::read(&f.store.paths().json).unwrap();
    for target in [
        place("2026-12-09T20:00:00Z", 0),
        place("2026-12-01T20:00:00Z", 0),
        place("2026-12-08T20:00:00Z", 2),
        DateEdit::Move(MoveTarget::Place {
            profile: "removed-profile".into(),
            slot: epoch("2026-12-08T20:00:00Z"),
            place: 0,
        }),
        DateEdit::Move(day(3)),
    ] {
        let result = edit(&f, 1, target.clone());
        assert!(matches!(result, Err(Error::Validation(_))), "{target:?}");
    }
    let missing = edit_date(&f.store, "missing", DateEdit::Lock, now());
    assert!(matches!(missing, Err(Error::NotFound(_))), "{missing:?}");
    let lock = publicator::publish_journal::publisher_lock(f.root.path()).unwrap();
    let busy = edit(&f, 1, place("2026-12-15T20:00:00Z", 0));
    assert!(matches!(busy, Err(Error::Busy(_))), "{busy:?}");
    drop(lock);
    assert_eq!(std::fs::read(&f.store.paths().json).unwrap(), before);

    let mut delivered = saved(&f, 1);
    delivered["apparitions"] =
        json!([{"platformName":"deviantart","state":"published_or_scheduled"}]);
    f.write(json!([delivered]));
    let before = std::fs::read(&f.store.paths().json).unwrap();
    for target in [
        place("2026-12-15T20:00:00Z", 0),
        DateEdit::Move(day(12)),
        DateEdit::Lock,
        DateEdit::Unlock,
    ] {
        let result = edit(&f, 1, target);
        assert!(
            matches!(&result, Err(Error::InvalidState(message)) if message.contains("locked after delivery")),
            "{result:?}"
        );
    }
    assert_eq!(std::fs::read(&f.store.paths().json).unwrap(), before);

    // Typing a custom past date stays allowed.
    let f = queues();
    edit(&f, 1, DateEdit::Custom("2026-12-01T19:30".into())).unwrap();
    assert_eq!(
        saved(&f, 1)["apparitionTimestampIfDifferentThanSubmission"],
        epoch("2026-12-01T19:30:00Z")
    );
}

/// The keys an unscheduled row has none of.
const SCHEDULE_KEYS: [&str; 3] = [
    "apparitionTimestampIfDifferentThanSubmission",
    "scheduleIsManual",
    "scheduleProfile",
];

fn unscheduled(f: &Fixture, n: u64) -> bool {
    let row = saved(f, n);
    SCHEDULE_KEYS.iter().all(|key| row.get(key).is_none())
}

fn dates(f: &Fixture, numbers: &[u64]) -> Vec<Value> {
    (numbers.iter())
        .map(|n| saved(f, *n)["apparitionTimestampIfDifferentThanSubmission"].clone())
        .collect()
}

fn tuesday(d: u32) -> Value {
    json!(epoch(&format!("2026-12-{d:02}T20:00:00Z")))
}

/// Unscheduling row 1 removes its date, lock and profile and nothing else; the later unlocked
/// rows of its queue move up, the locked row 3 stays. A pick, a delete and a move of other
/// rows leave it unscheduled, and Pick writes the first profile on the row it creates.
#[test]
fn unscheduling_moves_the_queue_up_and_lasts_through_other_saves() {
    let f = queues();
    let deviantart = json!([{"platformName":"deviantart","state":"unpublished",
        "tiers":[],"galleries":[],"priceIfNotFree":3.0}]);
    f.store
        .mutate(|rows| {
            rows[0]["apparitions"] = deviantart.clone();
            Ok(())
        })
        .unwrap();
    edit(&f, 3, DateEdit::Lock).unwrap();
    let before = saved(&f, 1);
    assert!(!edit(&f, 1, DateEdit::Unschedule).unwrap());
    let after = saved(&f, 1);
    assert!(unscheduled(&f, 1), "{after}");
    for key in ["title", "description", "apparitions"] {
        assert_eq!(after[key], before[key], "{key}");
    }
    assert_eq!(dates(&f, &[2, 4, 3, 5]), [8, 8, 15, 15].map(tuesday));
    assert_eq!(saved(&f, 3)["scheduleIsManual"], true);

    let picked = pick(&f.store, &candidate(&f, "new.png"), now()).unwrap();
    let rows = f.store.read().unwrap();
    let new = rows.iter().find(|row| row["uuid"] == picked).unwrap();
    assert_eq!(
        new["scheduleProfile"], "default",
        "Pick writes the first profile"
    );
    assert_eq!(
        new["apparitionTimestampIfDifferentThanSubmission"],
        tuesday(22)
    );
    delete_publication(&f.store, &common::id(5), now()).unwrap();
    edit(&f, 2, DateEdit::Move(day(12))).unwrap();
    assert!(unscheduled(&f, 1), "{}", saved(&f, 1));
}

/// Unscheduling a sent row, any row while another publisher holds the lock, and a row already
/// unscheduled write nothing.
#[test]
fn unscheduling_is_refused_like_a_move_and_writes_nothing_when_unscheduled() {
    let f = queues();
    edit(&f, 1, DateEdit::Unschedule).unwrap();
    let json = f.store.paths().json.clone();
    let before = std::fs::read(&json).unwrap();
    assert!(!edit(&f, 1, DateEdit::Unschedule).unwrap());
    assert_eq!(std::fs::read(&json).unwrap(), before, "already unscheduled");

    let lock = publicator::publish_journal::publisher_lock(f.root.path()).unwrap();
    let busy = edit(&f, 2, DateEdit::Unschedule);
    assert!(matches!(busy, Err(Error::Busy(_))), "{busy:?}");
    drop(lock);
    assert_eq!(std::fs::read(&json).unwrap(), before, "busy");

    let mut sent = saved(&f, 2);
    sent["apparitions"] = json!([{"platformName":"deviantart","state":"published_or_scheduled"}]);
    f.write(json!([sent]));
    let before = std::fs::read(&json).unwrap();
    let result = edit(&f, 2, DateEdit::Unschedule);
    assert!(
        matches!(&result, Err(Error::InvalidState(message)) if message.contains("locked after delivery")),
        "{result:?}"
    );
    assert_eq!(std::fs::read(&json).unwrap(), before, "sent");
}

/// An unscheduled row given a custom date is locked there without a profile; unlocking it only
/// clears the lock, and a profile puts it in that queue.
#[test]
fn a_custom_date_without_a_profile_is_locked_with_no_profile() {
    let f = queues();
    edit(&f, 1, DateEdit::Unschedule).unwrap();
    edit(&f, 1, DateEdit::Custom("2026-12-09T10:00".into())).unwrap();
    let custom = json!(epoch("2026-12-09T10:00:00Z"));
    let row = saved(&f, 1);
    assert_eq!(row["apparitionTimestampIfDifferentThanSubmission"], custom);
    assert_eq!(row["scheduleIsManual"], true);
    assert!(row.get("scheduleProfile").is_none());
    edit(&f, 1, DateEdit::Unlock).unwrap();
    let row = saved(&f, 1);
    assert_eq!(row["apparitionTimestampIfDifferentThanSubmission"], custom);
    assert_eq!(row["scheduleIsManual"], false);
    assert!(row.get("scheduleProfile").is_none());
    edit(&f, 1, DateEdit::Preset("other".into())).unwrap();
    assert_eq!(saved(&f, 1)["scheduleProfile"], "other");
    assert_eq!(dates(&f, &[1]), [json!(epoch("2026-12-10T20:00:00Z"))]);
}
