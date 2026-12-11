use chrono::{Timelike, Weekday};
use publicator::config::Config;
use publicator::model::Publications;
use publicator::scheduling::{
    MoveTarget, Profile, holds_reserved_place, move_publication, profiles, repack,
    resolve_wall_clock, slots, unlock, unschedule,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};

fn config(text: &str) -> Config {
    Config {
        schedule: toml::from_str(text).unwrap(),
        tiers: vec!["gold".into()],
        galleries: vec!["art".into()],
        ..Config::default()
    }
}

fn epoch(s: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(s).unwrap().timestamp()
}

#[test]
fn custom_times_match_zoneinfo_fold_zero() {
    let tz = chrono_tz::Europe::Paris;
    assert_eq!(
        resolve_wall_clock("2026-10-25T02:30", tz).unwrap(),
        epoch("2026-10-25T00:30:00Z")
    );
    assert_eq!(
        resolve_wall_clock("2026-03-29T02:30", tz).unwrap(),
        epoch("2026-03-29T01:30:00Z")
    );
}

#[test]
fn flat_and_named_profiles_normalize_with_defaults() {
    let flat = profiles(&config("day = 'friday'\nhour = 18\nper_slot = 1")).unwrap();
    assert_eq!(
        flat,
        vec![Profile {
            name: "default".into(),
            weekday: Weekday::Fri,
            hour: 18,
            per_slot: 1,
            default_tiers: vec![],
            default_galleries: vec![],
            default_price: None
        }]
    );
    let named = profiles(&config(
        "[[profiles]]\nname='paid'\nday='wednesday'\ndefault_tiers=['gold']\ndefault_galleries=['art']\ndefault_price=0.0",
    ))
    .unwrap();
    assert_eq!(
        named,
        vec![Profile {
            name: "paid".into(),
            weekday: Weekday::Wed,
            hour: 20,
            per_slot: 2,
            default_tiers: vec!["gold".into()],
            default_galleries: vec!["art".into()],
            default_price: Some(0.0)
        }]
    );
}

#[test]
fn profiles_reject_empty_collision_invalid_values_and_unknown_tiers() {
    for text in [
        "profiles = []",
        "[[profiles]]\nname='a'\nday='tuesday'\nhour=20\n[[profiles]]\nname='b'\nday='tuesday'\nhour=20",
        "hour = 24",
        "per_slot = 0",
        "default_price = -1.0",
        "default_price = nan",
        "default_price = inf",
        "day = 4",
        "name = 7",
        "[[profiles]]\ndefault_tiers=['silver']",
        "[[profiles]]\ndefault_galleries=['nope']",
        "default_galleries = 'art'",
        "default_galleries = [1]",
    ] {
        assert!(profiles(&config(text)).is_err(), "accepted {text}");
    }
}

#[test]
fn slots_keep_local_wall_clock_across_dst_and_are_bounded_to_52() {
    let profile = Profile {
        name: "tuesday".into(),
        weekday: Weekday::Tue,
        hour: 20,
        per_slot: 2,
        default_tiers: vec![],
        default_galleries: vec![],
        default_price: None,
    };
    let out = slots(
        &profile,
        chrono_tz::Europe::Paris,
        epoch("2026-03-01T00:00:00Z"),
    )
    .unwrap();
    assert_eq!(out.len(), 52);
    assert!(out.windows(2).all(|w| w[0] < w[1]));
    assert!(out.iter().all(|ts| {
        chrono::DateTime::from_timestamp(*ts, 0)
            .unwrap()
            .with_timezone(&chrono_tz::Europe::Paris)
            .hour()
            == 20
    }));
}

#[test]
fn repack_counts_each_historical_publication_once_and_preserves_manual_pins() {
    let cfg =
        config("timezone='UTC'\n[[profiles]]\nname='default'\nday='tuesday'\nhour=20\nper_slot=1");
    let first = epoch("2026-01-06T20:00:00Z");
    let mut rows: Publications = vec![
        json!({"submissionTimestamp":first, "apparitions":[
            {"state":"published_or_scheduled"}, {"state":"published_or_scheduled"}, {"state":"published_or_scheduled"}
        ]}),
        json!({"scheduleIsManual":true, "apparitionTimestampIfDifferentThanSubmission":first}),
        json!({"scheduleProfile":"default", "scheduleIsManual":false}),
    ];
    repack(&mut rows, &cfg, first - 3600, &HashSet::new()).unwrap();
    assert_eq!(
        rows[2]["apparitionTimestampIfDifferentThanSubmission"],
        first + 7 * 86400
    );
    assert_eq!(
        rows[1]["apparitionTimestampIfDifferentThanSubmission"],
        first
    );
}

#[test]
fn repack_keeps_explicit_overcapacity_pins_and_custom_profile_mismatch() {
    let cfg =
        config("timezone='UTC'\n[[profiles]]\nname='default'\nday='tuesday'\nhour=20\nper_slot=1");
    let pin = epoch("2026-01-06T20:00:00Z");
    let mut rows: Publications = vec![
        json!({"scheduleIsManual":true, "scheduleProfile":"Custom", "apparitionTimestampIfDifferentThanSubmission":pin}),
        json!({"scheduleIsManual":true, "scheduleProfile":"Custom", "apparitionTimestampIfDifferentThanSubmission":pin}),
        json!({"scheduleIsManual":false, "scheduleProfile":"default"}),
    ];
    repack(&mut rows, &cfg, pin - 3600, &HashSet::new()).unwrap();
    assert_eq!(rows[0]["apparitionTimestampIfDifferentThanSubmission"], pin);
    assert_eq!(rows[1]["apparitionTimestampIfDifferentThanSubmission"], pin);
    assert_eq!(rows[0]["scheduleProfile"], "Custom");
    assert_eq!(rows[1]["scheduleProfile"], "Custom");
    assert_eq!(
        rows[2]["apparitionTimestampIfDifferentThanSubmission"],
        pin + 7 * 86400
    );
}

#[test]
fn repack_preserves_existing_timestamp_for_automatic_unknown_profile() {
    let cfg =
        config("timezone='UTC'\n[[profiles]]\nname='default'\nday='tuesday'\nhour=20\nper_slot=1");
    let existing = epoch("2026-01-13T20:00:00Z");
    let mut rows: Publications = vec![json!({
        "scheduleProfile":"removed-profile",
        "scheduleIsManual":false,
        "apparitionTimestampIfDifferentThanSubmission":existing
    })];
    repack(
        &mut rows,
        &cfg,
        epoch("2026-01-01T00:00:00Z"),
        &HashSet::new(),
    )
    .unwrap();
    assert_eq!(rows[0]["scheduleProfile"], "removed-profile");
    assert_eq!(rows[0]["scheduleIsManual"], false);
    assert_eq!(
        rows[0]["apparitionTimestampIfDifferentThanSubmission"],
        existing
    );
}

#[test]
fn repack_clears_automatic_suggestions_after_the_52_slot_horizon() {
    let cfg =
        config("timezone='UTC'\n[[profiles]]\nname='default'\nday='tuesday'\nhour=20\nper_slot=1");
    let now = epoch("2026-01-01T00:00:00Z");
    let pinned = slots(
        &Profile {
            name: "default".into(),
            weekday: Weekday::Tue,
            hour: 20,
            per_slot: 1,
            default_tiers: vec![],
            default_galleries: vec![],
            default_price: None,
        },
        chrono_tz::UTC,
        now,
    )
    .unwrap();
    let mut rows: Publications = pinned
        .iter()
        .map(|ts| json!({"scheduleIsManual":true, "apparitionTimestampIfDifferentThanSubmission":ts}))
        .collect();
    rows.push(
        json!({"scheduleIsManual":false, "scheduleProfile":"default",
        "apparitionTimestampIfDifferentThanSubmission":1}),
    );
    repack(&mut rows, &cfg, now, &HashSet::new()).unwrap();
    assert!(
        rows.last()
            .unwrap()
            .get("apparitionTimestampIfDifferentThanSubmission")
            .is_none()
    );
}

#[test]
fn repack_rejects_an_invalid_timezone_type() {
    let cfg = config("timezone = 7");
    let mut rows = vec![];
    assert!(repack(&mut rows, &cfg, 1, &HashSet::new()).is_err());
}

#[test]
fn resolve_wall_clock_ignores_embedded_offset() {
    assert_eq!(
        resolve_wall_clock("2026-10-15T20:00+09:00", chrono_tz::Europe::Paris).unwrap(),
        epoch("2026-10-15T18:00:00Z")
    );
    assert!(resolve_wall_clock("2026-10-15T20:00garbage", chrono_tz::Europe::Paris).is_err());
}

#[test]
fn repack_reserves_partially_delivered_history() {
    let cfg =
        config("timezone='UTC'\n[[profiles]]\nname='default'\nday='tuesday'\nhour=20\nper_slot=2");
    let slot = epoch("2026-01-06T20:00:00Z");
    let delivered = json!({"submissionTimestamp":slot, "apparitions":[
        {"state":"published_or_scheduled"}, {"state":"published_or_scheduled"}, {"state":"unpublished"}
    ]});
    let queued = json!({"scheduleProfile":"default"});
    let mut rows: Publications = vec![delivered.clone(), queued.clone(), queued];
    repack(&mut rows, &cfg, slot - 3600, &HashSet::new()).unwrap();
    assert_eq!(rows[0], delivered);
    assert_eq!(
        rows[1]["apparitionTimestampIfDifferentThanSubmission"],
        slot
    );
    assert_eq!(
        rows[2]["apparitionTimestampIfDifferentThanSubmission"],
        slot + 7 * 86400
    );
}

#[test]
fn repack_keeps_a_held_automatic_rows_date_and_its_capacity() {
    let cfg =
        config("timezone='UTC'\n[[profiles]]\nname='default'\nday='tuesday'\nhour=20\nper_slot=1");
    let first = epoch("2026-01-06T20:00:00Z");
    let later = first + 7 * 86400;
    let held_row = json!({"uuid":"held", "scheduleProfile":"default", "scheduleIsManual":false,
        "apparitionTimestampIfDifferentThanSubmission":later});
    let mut rows: Publications = vec![
        held_row.clone(),
        json!({"uuid":"free", "scheduleProfile":"default", "scheduleIsManual":false,
            "apparitionTimestampIfDifferentThanSubmission":later}),
    ];
    let held = HashSet::from(["held".to_owned()]);
    repack(&mut rows, &cfg, first - 3600, &held).unwrap();
    assert_eq!(rows[0], held_row, "the held row keeps its later date");
    assert_eq!(
        rows[1]["apparitionTimestampIfDifferentThanSubmission"], first,
        "the unheld row moves to the earlier free slot"
    );

    // Unheld, the same row would move to the earlier slot.
    let mut rows: Publications = vec![held_row];
    repack(&mut rows, &cfg, first - 3600, &HashSet::new()).unwrap();
    assert_eq!(
        rows[0]["apparitionTimestampIfDifferentThanSubmission"],
        first
    );

    // The held row takes its slot's capacity: a second row cannot share it.
    let mut rows: Publications = vec![
        json!({"uuid":"held", "scheduleIsManual":false, "scheduleProfile":"default",
            "apparitionTimestampIfDifferentThanSubmission":first}),
        json!({"uuid":"free", "scheduleIsManual":false, "scheduleProfile":"default"}),
    ];
    repack(&mut rows, &cfg, first - 3600, &held).unwrap();
    assert_eq!(
        rows[0]["apparitionTimestampIfDifferentThanSubmission"],
        first
    );
    assert_eq!(
        rows[1]["apparitionTimestampIfDifferentThanSubmission"],
        later
    );
}

/// Locked, delivered, held, unknown-profile and profileless rows hold a place before the queue.
#[test]
fn reserved_places_are_locked_delivered_held_or_unknown_profile_rows() {
    let all = profiles(&queues()).unwrap();
    let held = HashSet::from(["held".to_owned()]);
    let reserved = |row: Value| holds_reserved_place(&row, &all, &held);
    assert!(reserved(json!({"uuid":"a", "scheduleIsManual":true})));
    assert!(reserved(json!({"uuid":"b", "scheduleProfile":"default",
        "apparitions":[{"platformName":"deviantart","state":"published_or_scheduled"}]})));
    assert!(reserved(
        json!({"uuid":"held", "scheduleProfile":"default"})
    ));
    assert!(reserved(json!({"uuid":"c", "scheduleProfile":"gone"})));
    assert!(!reserved(
        json!({"uuid":"d", "scheduleProfile":"other", "scheduleIsManual":false})
    ));
    assert!(
        reserved(json!({"uuid":"e"})),
        "a row without a profile is in no queue"
    );
}

/// Tuesdays and Thursdays at 20:00 UTC, two places each; `now` is Friday Dec 4.
fn queues() -> Config {
    config(
        "timezone='UTC'\n[[profiles]]\nname='default'\nday='tuesday'\nhour=20\nper_slot=2\n\
         [[profiles]]\nname='other'\nday='thursday'\nhour=20\nper_slot=2",
    )
}

const NOW: &str = "2026-12-04T00:00:00Z";

/// Rows named by `names` on `profile`, in stored order; a pin locks the row on that date.
fn queue(profile: &str, names: &[(&str, Option<&str>)]) -> Vec<Value> {
    names
        .iter()
        .map(|(name, pin)| match pin {
            None => json!({"uuid": name, "scheduleProfile": profile, "scheduleIsManual": false}),
            Some(at) => json!({"uuid": name, "scheduleProfile": profile, "scheduleIsManual": true,
                "apparitionTimestampIfDifferentThanSubmission": epoch(at)}),
        })
        .collect()
}

fn packed(rows: Vec<Value>) -> Publications {
    let mut rows = rows;
    repack(&mut rows, &queues(), epoch(NOW), &HashSet::new()).unwrap();
    rows
}

/// Each dated slot's rows, locked (`*`) first, then in stored order: `Dec 08 [E A] Dec 15 [C* B]`.
fn plan(rows: &Publications) -> String {
    let mut days: BTreeMap<i64, Vec<(bool, String)>> = BTreeMap::new();
    for row in rows {
        if let Some(ts) = row["apparitionTimestampIfDifferentThanSubmission"].as_i64() {
            let locked = row["scheduleIsManual"] == true;
            let name = format!(
                "{}{}",
                row["uuid"].as_str().unwrap(),
                if locked { "*" } else { "" }
            );
            days.entry(ts).or_default().push((!locked, name));
        }
    }
    days.into_iter()
        .map(|(ts, mut names)| {
            names.sort_by_key(|(unlocked, _)| *unlocked);
            let day = chrono::DateTime::from_timestamp(ts, 0)
                .unwrap()
                .format("%b %d");
            let names: Vec<_> = names.into_iter().map(|(_, name)| name).collect();
            format!("{day} [{}]", names.join(" "))
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn moved(mut rows: Publications, uuid: &str, target: MoveTarget) -> Publications {
    move_publication(
        &mut rows,
        uuid,
        &target,
        &queues(),
        epoch(NOW),
        &HashSet::new(),
    )
    .unwrap();
    rows
}

fn place(profile: &str, at: &str, place: usize) -> MoveTarget {
    MoveTarget::Place {
        profile: profile.into(),
        slot: epoch(at),
        place,
    }
}

const DEC_15: &str = "2026-12-15T20:00:00Z";

fn letters() -> Vec<(&'static str, Option<&'static str>)> {
    ["A", "B", "C", "D", "E"].map(|name| (name, None)).to_vec()
}

#[test]
fn moving_to_a_place_shifts_the_publications_between_by_one() {
    let start = packed(queue("default", &letters()));
    assert_eq!(plan(&start), "Dec 08 [A B] Dec 15 [C D] Dec 22 [E]");
    let rows = moved(start, "E", place("default", "2026-12-08T20:00:00Z", 0));
    assert_eq!(plan(&rows), "Dec 08 [E A] Dec 15 [B C] Dec 22 [D]");
}

#[test]
fn a_locked_publication_keeps_its_place_while_others_flow_around_it() {
    let mut names = letters();
    names[2].1 = Some(DEC_15);
    let start = packed(queue("default", &names));
    assert_eq!(plan(&start), "Dec 08 [A B] Dec 15 [C* D] Dec 22 [E]");
    let rows = moved(start, "E", place("default", "2026-12-08T20:00:00Z", 0));
    assert_eq!(plan(&rows), "Dec 08 [E A] Dec 15 [C* B] Dec 22 [D]");
}

#[test]
fn moving_to_a_day_locks_a_custom_date_at_the_same_time_of_day() {
    let start = packed(queue("default", &letters()));
    let day = chrono::NaiveDate::from_ymd_opt(2026, 12, 12).unwrap();
    let rows = moved(start, "A", MoveTarget::Day(day));
    assert_eq!(plan(&rows), "Dec 08 [B C] Dec 12 [A*] Dec 15 [D E]");
    assert_eq!(
        rows[0]["apparitionTimestampIfDifferentThanSubmission"],
        epoch("2026-12-12T20:00:00Z")
    );
    assert_eq!(rows[0]["scheduleProfile"], "default");
}

#[test]
fn a_slot_beyond_the_queue_end_locks_the_publication_there() {
    let start = packed(queue("default", &letters()));
    let rows = moved(start, "A", place("default", "2027-01-05T20:00:00Z", 0));
    assert_eq!(plan(&rows), "Dec 08 [B C] Dec 15 [D E] Jan 05 [A*]");
    let a = rows.iter().find(|row| row["uuid"] == "A").unwrap();
    assert_eq!(a["scheduleProfile"], "default");
}

#[test]
fn moving_to_another_profiles_slot_changes_queue() {
    let mut rows = queue("default", &letters());
    rows.extend(queue("other", &[("P", None), ("Q", None), ("R", None)]));
    let start = packed(rows);
    assert_eq!(
        plan(&start),
        "Dec 08 [A B] Dec 10 [P Q] Dec 15 [C D] Dec 17 [R] Dec 22 [E]"
    );
    let rows = moved(start, "B", place("other", "2026-12-10T20:00:00Z", 1));
    assert_eq!(
        plan(&rows),
        "Dec 08 [A C] Dec 10 [P B] Dec 15 [D E] Dec 17 [Q R]"
    );
    let b = rows.iter().find(|row| row["uuid"] == "B").unwrap();
    assert_eq!(b["scheduleProfile"], "other");
    assert_eq!(b["scheduleIsManual"], false);
}

#[test]
fn a_place_held_by_a_publication_that_cannot_move_gives_the_next_place() {
    let mut names = letters();
    names[2].1 = Some(DEC_15);
    let start = packed(queue("default", &names));
    let rows = moved(start, "E", place("default", DEC_15, 0));
    assert_eq!(plan(&rows), "Dec 08 [A B] Dec 15 [C* E] Dec 22 [D]");

    // A slot full of locked rows sends it to the next slot, unlocked.
    let mut names = letters();
    names.insert(3, ("X", Some(DEC_15)));
    names[2].1 = Some(DEC_15);
    let start = packed(queue("default", &names));
    assert_eq!(plan(&start), "Dec 08 [A B] Dec 15 [C* X*] Dec 22 [D E]");
    let rows = moved(start, "E", place("default", DEC_15, 0));
    assert_eq!(plan(&rows), "Dec 08 [A B] Dec 15 [C* X*] Dec 22 [E D]");
}

/// A row without a profile is in no queue: repacking gives it no profile, date or lock and
/// keeps its date, on which it holds its place before the slot's queue. Unlocking it only
/// clears the lock.
#[test]
fn a_dated_row_without_a_profile_keeps_its_date_and_holds_its_slot_place() {
    let dec_8 = epoch("2026-12-08T20:00:00Z");
    let mut rows = queue("default", &letters()[..2]);
    rows.push(json!({"uuid":"N", "scheduleIsManual":true,
        "apparitionTimestampIfDifferentThanSubmission":dec_8}));
    rows.push(json!({"uuid":"U"}));
    let rows = packed(rows);
    assert_eq!(plan(&rows), "Dec 08 [N* A] Dec 15 [B]");
    assert_eq!(rows[3], json!({"uuid":"U"}), "an undated row stays undated");

    let mut rows = rows;
    unlock(&mut rows, "N", &queues(), &HashSet::new()).unwrap();
    let rows = packed(rows);
    assert_eq!(
        rows[2],
        json!({"uuid":"N", "scheduleIsManual":false,
        "apparitionTimestampIfDifferentThanSubmission":dec_8})
    );
    let names = rows
        .iter()
        .map(|row| row["uuid"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(names, ["A", "B", "N", "U"], "unlocking joins no queue");
    let all = profiles(&queues()).unwrap();
    assert!(holds_reserved_place(&rows[2], &all, &HashSet::new()));
    assert_eq!(plan(&rows), "Dec 08 [A N] Dec 15 [B]");
}

/// Unscheduling a queue member removes its date, lock and profile; repacking then moves the
/// later unlocked members of its queue up one place, while a locked member keeps its date.
#[test]
fn unscheduling_a_queue_member_moves_the_later_unlocked_members_up() {
    let mut names = letters();
    names[2].1 = Some(DEC_15);
    let start = packed(queue("default", &names));
    assert_eq!(plan(&start), "Dec 08 [A B] Dec 15 [C* D] Dec 22 [E]");
    let mut rows = start;
    unschedule(&mut rows, "A").unwrap();
    let rows = packed(rows);
    assert_eq!(rows[0], json!({"uuid":"A"}));
    assert_eq!(plan(&rows), "Dec 08 [B D] Dec 15 [C* E]");

    let mut rows = rows;
    unschedule(&mut rows, "C").unwrap();
    assert_eq!(plan(&packed(rows)), "Dec 08 [B D] Dec 15 [E]");
}

#[test]
fn a_locked_publication_moved_onto_a_full_slot_stays_locked_over_capacity() {
    let dec_8 = "2026-12-08T20:00:00Z";
    let start = packed(queue(
        "default",
        &[
            ("A", Some(dec_8)),
            ("B", Some(dec_8)),
            ("C", None),
            ("D", None),
            ("X", Some("2026-12-29T20:00:00Z")),
        ],
    ));
    assert_eq!(plan(&start), "Dec 08 [A* B*] Dec 15 [C D] Dec 29 [X*]");
    let rows = moved(start, "X", place("default", dec_8, 1));
    assert_eq!(plan(&rows), "Dec 08 [A* B* X*] Dec 15 [C D]");
}
