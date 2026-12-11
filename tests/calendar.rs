mod common;
use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use chrono_tz::{America::Los_Angeles, Europe::Paris, Tz, UTC};
use common::epoch;
use publicator::{
    calendar::{Apparition, Event, months, timeline},
    error::Error,
    model::{Delivery, Publications},
};
use serde_json::json;

/// A row planned at `timestamp`: its date override equals its submission time.
fn row(n: usize, title: &str, timestamp: i64) -> serde_json::Value {
    json!({"uuid":format!("row-{n}"),"title":title,"description":"d",
        "submissionTimestamp":timestamp,"apparitionTimestampIfDifferentThanSubmission":timestamp,"files":[{"basename":"art.png","sha512sum":"a".repeat(128)}],
        "apparitions":[]})
}

#[test]
fn calendar_replaces_the_plan_with_one_event_per_saved_apparition() {
    let mut p = row(1, "Shared title", 1700000000);
    let planned = timeline(std::slice::from_ref(&p)).unwrap();
    assert_eq!(planned.len(), 1);
    assert!(planned[0].apparition.is_none());

    p["apparitions"] = json!([
        {"platformName":"deviantart","state":"unpublished","url":"https://da.example/artwork/123"}
    ]);
    let pending = timeline(std::slice::from_ref(&p)).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(
        pending[0].apparition,
        Some(Apparition {
            index: 0,
            platform: "deviantart".into(),
            url: Some("https://da.example/artwork/123".into()),
            delivery: Delivery::Unpublished,
        })
    );
    p["apparitions"].as_array_mut().unwrap().push(json!({
        "platformName":"pixiv","state":"published_or_scheduled","url":"https://pixiv.example/artwork/123"
    }));
    let mixed = timeline(&[p]).unwrap();
    assert_eq!(mixed.len(), 2);
    assert_eq!(mixed[0], pending[0]);
    assert_eq!(
        mixed[1].apparition,
        Some(Apparition {
            index: 1,
            platform: "pixiv".into(),
            url: Some("https://pixiv.example/artwork/123".into()),
            delivery: Delivery::PublishedOrScheduled,
        })
    );
    for event in mixed {
        assert_eq!(event.title, planned[0].title);
        assert_eq!(event.timestamp, planned[0].timestamp);
        assert_eq!(event.basename, planned[0].basename);
    }
}

#[test]
fn calendar_labels_pending_metadata_and_preserves_file_name() {
    let mut complete = row(2, "Stored title", 1700000000);
    complete["apparitions"] = json!([{"platformName":"other","state":"unpublished"}]);
    assert_eq!(timeline(&[complete]).unwrap()[0].title, "Stored title");
    let mut p = row(1, "real", 1700000000);
    p["description"] = json!(" ");
    p["files"][0] = json!({"basename":"old.png"});
    let event = &timeline(&[p]).unwrap()[0];
    assert!(event.apparition.is_none());
    assert_eq!(event.title, "AI metadata pending");
    assert_eq!(event.url(), None);
    assert_eq!(event.basename.as_deref(), Some("old.png"));
    assert_eq!(event.timestamp, 1700000000);
}

#[test]
fn calendar_orders_events_and_months_include_now() {
    let mut later = row(
        2,
        "Later",
        Paris
            .with_ymd_and_hms(2026, 3, 3, 20, 0, 0)
            .unwrap()
            .timestamp(),
    );
    later["apparitions"] = json!([{"platformName":"pixiv","state":"unpublished"}]);
    let mut earlier = row(
        1,
        "Earlier",
        Paris
            .with_ymd_and_hms(2025, 11, 3, 20, 0, 0)
            .unwrap()
            .timestamp(),
    );
    earlier["apparitions"] =
        json!([{"platformName":"historical","state":"published_or_scheduled"}]);
    let rows: Publications = vec![later, earlier];
    let events = timeline(&rows).unwrap();
    assert_eq!(
        events.iter().map(|e| e.title.as_str()).collect::<Vec<_>>(),
        vec!["Earlier", "Later"]
    );
    let now = Paris
        .with_ymd_and_hms(2026, 1, 6, 12, 0, 0)
        .unwrap()
        .timestamp();
    assert_eq!(
        months(&events, Paris, now).unwrap(),
        vec![
            NaiveDate::from_ymd_opt(2025, 11, 1).unwrap(),
            NaiveDate::from_ymd_opt(2025, 12, 1).unwrap(),
            NaiveDate::from_ymd_opt(2026, 1, 1).unwrap(),
            NaiveDate::from_ymd_opt(2026, 2, 1).unwrap(),
            NaiveDate::from_ymd_opt(2026, 3, 1).unwrap(),
            NaiveDate::from_ymd_opt(2026, 4, 1).unwrap(),
        ]
    );
    assert_eq!(
        months(&[], Paris, now).unwrap(),
        vec![
            NaiveDate::from_ymd_opt(2026, 1, 1).unwrap(),
            NaiveDate::from_ymd_opt(2026, 2, 1).unwrap(),
        ]
    );
}

/// A publication with something sent and no planned date stays on its submission day.
#[test]
fn calendar_falls_back_to_submission_time_and_handles_publications_without_files() {
    let mut p = row(1, "Fallback", 1700000000);
    p.as_object_mut()
        .unwrap()
        .shift_remove("apparitionTimestampIfDifferentThanSubmission");
    p["files"] = json!([]);
    p["apparitions"] = json!([{"platformName":"deviantart","state":"published_or_scheduled"}]);
    let event = &timeline(&[p]).unwrap()[0];
    assert_eq!(event.timestamp, 1700000000);
    assert_eq!(event.basename, None);
    assert_eq!(event.url(), None);
}

#[test]
fn calendar_keeps_equal_timestamp_apparitions_in_source_order() {
    let mut first = row(1, "First", 1700000000);
    first["apparitions"] = json!([
        {"platformName":"first-platform","state":"unpublished"},
        {"platformName":"second-platform","state":"unpublished"}
    ]);
    let mut second = row(2, "Second", 1700000000);
    second["apparitions"] = json!([{"platformName":"third-platform","state":"unpublished"}]);
    let events = timeline(&[first, second]).unwrap();
    assert_eq!(
        events
            .iter()
            .map(|event| event.apparition.as_ref().unwrap().platform.as_str())
            .collect::<Vec<_>>(),
        ["first-platform", "second-platform", "third-platform"]
    );
}

#[test]
fn calendar_projects_one_plan_for_missing_or_empty_apparitions() {
    let mut p = row(1, "No delivery", 1700000000);
    let empty = timeline(std::slice::from_ref(&p)).unwrap();
    assert_eq!(empty.len(), 1);
    assert!(empty[0].apparition.is_none());
    assert_eq!(empty[0].url(), None);
    assert_eq!(empty[0].timestamp, 1700000000);
    p.as_object_mut().unwrap().shift_remove("apparitions");
    assert_eq!(timeline(&[p]).unwrap(), empty);
}

/// An unsent publication without a planned date is unscheduled, whatever its platforms.
#[test]
fn calendar_omits_unslotted_picks_and_rows_without_timestamps() {
    let mut p = row(1, "Not planned", 1700000000);
    p.as_object_mut()
        .unwrap()
        .shift_remove("apparitionTimestampIfDifferentThanSubmission");
    assert!(timeline(std::slice::from_ref(&p)).unwrap().is_empty());
    let mut unsent = p.clone();
    unsent["apparitions"] = json!([{"platformName":"deviantart","state":"unpublished"}]);
    assert!(timeline(&[unsent]).unwrap().is_empty());
    p.as_object_mut()
        .unwrap()
        .shift_remove("submissionTimestamp");
    assert!(timeline(std::slice::from_ref(&p)).unwrap().is_empty());
    p["apparitions"] = json!([{"platformName":"deviantart","state":"unpublished"}]);
    assert!(timeline(&[p]).unwrap().is_empty());
}

#[test]
fn calendar_uses_publication_schedule_for_every_platform() {
    let mut p = row(1, "Shared", 1700000000);
    p["apparitionTimestampIfDifferentThanSubmission"] = json!(
        Paris
            .with_ymd_and_hms(2026, 2, 1, 0, 30, 0)
            .unwrap()
            .timestamp()
    );
    p["apparitions"] = json!([{"platformName":"one","state":"unpublished"},{"platformName":"two","state":"unpublished"}]);
    let events = timeline(&[p]).unwrap();
    assert_eq!(events[0].timestamp, events[1].timestamp);
    assert_eq!(
        events[0].timestamp,
        Paris
            .with_ymd_and_hms(2026, 2, 1, 0, 30, 0)
            .unwrap()
            .timestamp()
    );
}

fn at(timestamp: i64) -> Event {
    Event {
        uuid: "event".into(),
        apparition: None,
        title: "Title".into(),
        timestamp,
        basename: None,
    }
}

fn month(year: i32, month: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(year, month, 1).unwrap()
}

fn months_of(pairs: &[(i32, u32)]) -> Vec<NaiveDate> {
    pairs.iter().map(|&(year, m)| month(year, m)).collect()
}

/// The month bucket of a single event, with now at the same instant: the first month shown.
fn bucket(timestamp: i64, zone: Tz) -> publicator::error::Result<NaiveDate> {
    months(&[at(timestamp)], zone, timestamp).map(|shown| shown[0])
}

#[test]
fn months_end_the_month_after_the_last_event_or_now() {
    let now = epoch("2026-01-15T12:00:00Z");
    assert_eq!(
        months(&[], UTC, now).unwrap(),
        months_of(&[(2026, 1), (2026, 2)])
    );
    let later = at(epoch("2026-03-10T12:00:00Z"));
    assert_eq!(
        months(&[later], UTC, now).unwrap(),
        months_of(&[(2026, 1), (2026, 2), (2026, 3), (2026, 4)])
    );
    let december = at(epoch("2026-12-10T12:00:00Z"));
    assert_eq!(
        months(&[december], UTC, epoch("2026-12-01T00:00:00Z")).unwrap(),
        months_of(&[(2026, 12), (2027, 1)])
    );
}

#[test]
fn leap_february_ends_at_local_midnight_after_the_29th() {
    let late_29th = epoch("2028-02-29T22:30:00Z"); // 23:30 in Paris
    let after = epoch("2028-02-29T23:30:00Z"); // 00:30 on 1 March in Paris
    assert_eq!(bucket(late_29th, Paris).unwrap(), month(2028, 2));
    assert_eq!(bucket(after, Paris).unwrap(), month(2028, 3));
    assert_eq!(bucket(after, UTC).unwrap(), month(2028, 2));
}

#[test]
fn year_rollover_follows_the_configured_zone() {
    let instant = epoch("2026-12-31T23:30:00Z");
    assert_eq!(bucket(instant, Paris).unwrap(), month(2027, 1));
    assert_eq!(bucket(instant, UTC).unwrap(), month(2026, 12));
    assert_eq!(bucket(instant, Los_Angeles).unwrap(), month(2026, 12));
    let new_year_utc = epoch("2027-01-01T05:00:00Z"); // 21:00 on 31 December in Los Angeles
    assert_eq!(bucket(new_year_utc, UTC).unwrap(), month(2027, 1));
    assert_eq!(bucket(new_year_utc, Los_Angeles).unwrap(), month(2026, 12));
}

#[test]
fn month_span_crosses_the_year_boundary_in_order() {
    let events = [
        at(epoch("2027-02-28T23:30:00Z")), // 1 March 2027 in Paris
        at(epoch("2026-11-15T12:00:00Z")),
    ];
    let now = epoch("2026-12-31T23:30:00Z"); // January 2027 in Paris
    assert_eq!(
        months(&events, Paris, now).unwrap(),
        months_of(&[
            (2026, 11),
            (2026, 12),
            (2027, 1),
            (2027, 2),
            (2027, 3),
            (2027, 4)
        ])
    );
    assert_eq!(
        months(&events, UTC, now).unwrap(),
        months_of(&[(2026, 11), (2026, 12), (2027, 1), (2027, 2), (2027, 3)])
    );
}

#[test]
fn out_of_range_timestamps_are_rejected_instead_of_panicking() {
    let max = DateTime::<Utc>::MAX_UTC.timestamp();
    let min = DateTime::<Utc>::MIN_UTC.timestamp();
    let now = epoch("2026-01-01T00:00:00Z");
    for timestamp in [i64::MAX, i64::MIN, max + 1, min - 1] {
        let event = months(&[at(timestamp)], UTC, now);
        assert!(
            matches!(event, Err(Error::Validation(_))),
            "{timestamp}: {event:?}"
        );
        let current = months(&[], UTC, timestamp);
        assert!(
            matches!(current, Err(Error::Validation(_))),
            "{timestamp}: {current:?}"
        );
    }
    // Representable instants whose local date in the zone is outside chrono's range.
    for (timestamp, zone) in [(max, Paris), (min, Los_Angeles)] {
        let current = bucket(timestamp, zone);
        assert!(
            matches!(current, Err(Error::Validation(_))),
            "{zone}: {current:?}"
        );
        let event = months(&[at(timestamp)], zone, now);
        assert!(
            matches!(event, Err(Error::Validation(_))),
            "{zone}: {event:?}"
        );
    }
    // The last representable month has no month after it to show.
    let current = bucket(max, UTC);
    assert!(
        matches!(&current, Err(Error::Validation(message)) if message == "calendar month range overflow"),
        "{current:?}"
    );
}
