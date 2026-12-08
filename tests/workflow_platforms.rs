mod common;
use common::{Fixture, id, row, with_blank_metadata};
use publicator::{
    config::Config,
    error::Error,
    scheduling::MoveTarget,
    workflow::{
        DateEdit, PlatformOptions, edit_date, listed_in_publish, owed, save_options, select,
    },
};
use serde_json::json;

#[test]
fn both_platforms_can_be_selected_before_metadata_or_date_approval() {
    let f = Fixture::new();
    let rows = json!([with_blank_metadata(row(1)), with_blank_metadata(row(2))]);
    f.write(rows.clone());
    for number in [1, 2] {
        for platform in ["deviantart", "subscribestar"] {
            select(&f.store, Some(&id(number)), platform, true).unwrap();
        }
    }
    let mut expected = rows;
    for row in expected.as_array_mut().unwrap() {
        row["apparitions"] = json!([
            {"platformName":"deviantart","state":"unpublished"},
            {"platformName":"subscribestar","state":"unpublished"}
        ]);
    }
    assert_eq!(f.read(), expected);
    select(&f.store, Some(&id(1)), "deviantart", false).unwrap();
    expected[0]["apparitions"].as_array_mut().unwrap().remove(0);
    assert_eq!(f.read(), expected);
}

#[test]
fn column_selection_preserves_other_platforms_including_history() {
    let f = Fixture::new();
    let mut p = common::dated(row(1));
    p["apparitions"] = json!([
        {"platformName":"pixiv","state":"unpublished"},
        {"platformName":"historical-platform","state":"published_or_scheduled","url":"https://example.test/archive"},
        {"platformName":"subscribestar","state":"unpublished"}
    ]);
    let mut second = row(2);
    second["apparitions"] = json!([{"platformName":"deviantart","state":"unpublished"}]);
    let before = json!([p, second]);
    f.write(before.clone());
    select(&f.store, None, "subscribestar", true).unwrap();
    let mut expected = before;
    let subscription = expected[0]["apparitions"][2].clone();
    expected[1]["apparitions"]
        .as_array_mut()
        .unwrap()
        .push(subscription);
    assert_eq!(f.read(), expected);
    select(&f.store, None, "subscribestar", false).unwrap();
    expected[0]["apparitions"].as_array_mut().unwrap().pop();
    expected[1]["apparitions"].as_array_mut().unwrap().pop();
    assert_eq!(f.read(), expected);
}

#[test]
fn subscribestar_selection_after_delivery_changes_only_its_apparition() {
    let f = Fixture::new();
    let mut delivered = common::dated(row(1));
    delivered["apparitions"] = json!([{
        "platformName":"deviantart","state":"published_or_scheduled","url":"https://example.test/delivered"
    }]);
    f.write(json!([delivered.clone()]));
    select(&f.store, Some(&id(1)), "subscribestar", true).unwrap();
    delivered["apparitions"]
        .as_array_mut()
        .unwrap()
        .push(json!({"platformName":"subscribestar","state":"unpublished"}));
    assert_eq!(f.read(), json!([delivered]));
    select(&f.store, None, "deviantart", false).unwrap();
    assert_eq!(f.read(), json!([delivered]));
}

#[test]
fn selection_keeps_a_delivered_rows_successful_cell_immutable() {
    let f = Fixture::new();
    let mut p = common::dated(row(1));
    p["apparitions"] = json!([
        {"platformName":"deviantart","state":"published_or_scheduled"}
    ]);
    f.write(json!([p]));
    assert!(select(&f.store, Some(&id(1)), "deviantart", false).is_err());
    select(&f.store, Some(&id(1)), "deviantart", true).unwrap();
    assert_eq!(f.read()[0]["apparitions"].as_array().unwrap().len(), 1);
}

#[test]
fn new_pending_target_on_a_delivered_row_keeps_its_history() {
    let f = Fixture::new();
    let mut p = common::dated(row(1));
    let historical = json!({
        "platformName":"pixiv",
        "state":"published_or_scheduled",
        "url":"https://pixiv.example/art/old",
        "priceIfNotFree":4.0
    });
    p["apparitions"] = json!([historical.clone()]);
    f.write(json!([p]));
    select(&f.store, Some(&id(1)), "deviantart", true).unwrap();
    let saved = f.read();
    assert_eq!(
        saved[0]["apparitions"],
        json!([
            historical,
            {"platformName":"deviantart","state":"unpublished"}
        ])
    );
}

#[test]
fn deselect_all_removes_only_the_pending_target() {
    let f = Fixture::new();
    let mut p = common::dated(row(1));
    let historical = json!({
        "platformName":"pixiv",
        "state":"published_or_scheduled",
        "url":"https://pixiv.example/art/old",
        "options":"preserved"
    });
    p["apparitions"] = json!([
        historical.clone(),
        {"platformName":"deviantart","state":"unpublished"}
    ]);
    f.write(json!([p]));
    select(&f.store, None, "deviantart", false).unwrap();
    let saved = f.read();
    assert_eq!(saved[0]["apparitions"], json!([historical]));
}

#[test]
fn a_platform_outside_the_selection_columns_cannot_be_selected() {
    let f = Fixture::new();
    f.write(json!([common::dated(row(1))]));
    assert!(select(&f.store, Some(&id(1)), "pixiv", true).is_err());
    assert_eq!(f.read()[0]["apparitions"], json!([]));
}

#[test]
fn profile_defaults_apply_once_to_new_deviantart_target_not_custom() {
    let config = Config {
        tiers: vec!["Gold".into()],
        galleries: vec!["Art".into()],
        schedule: toml::from_str::<toml::Table>(
            r#"profiles = [{name="Standard", day="tuesday", default_tiers=["Gold"], default_galleries=["Art"], default_price=3.5}]"#,
        )
        .unwrap(),
        ..Config::default()
    };
    let f = Fixture::with_config(config);
    let mut with_profile = common::dated(row(1));
    with_profile["scheduleProfile"] = json!("Standard");
    let mut custom = common::dated(row(2));
    custom["scheduleProfile"] = json!("Custom");
    f.write(json!([with_profile, custom]));
    select(&f.store, Some(&id(1)), "deviantart", true).unwrap();
    select(&f.store, Some(&id(2)), "deviantart", true).unwrap();
    let saved = f.read();
    assert_eq!(saved[0]["apparitions"][0]["tiers"], json!(["Gold"]));
    assert_eq!(saved[0]["apparitions"][0]["priceIfNotFree"], json!(3.5));
    assert_eq!(saved[0]["apparitions"][0]["galleries"], json!(["Art"]));
    assert!(saved[1]["apparitions"][0].get("tiers").is_none());
    assert!(saved[1]["apparitions"][0].get("galleries").is_none());
    assert!(saved[1]["apparitions"][0].get("priceIfNotFree").is_none());
}

#[test]
fn options_edit_deviantart_not_first_historical_apparition_and_keep_unedited_price() {
    let config = Config {
        tiers: vec!["Gold".into()],
        galleries: vec!["Art".into()],
        ..Config::default()
    };
    let f = Fixture::with_config(config);
    let mut p = common::dated(row(1));
    p["apparitions"] = json!([
        {"platformName":"pixiv","state":"unpublished","priceIfNotFree":99},
        {"platformName":"deviantart","state":"unpublished","priceIfNotFree":0}
    ]);
    f.write(json!([p]));
    save_options(
        &f.store,
        &id(1),
        PlatformOptions {
            price: None,
            tiers: Some(vec!["Gold".into()]),
            galleries: Some(vec!["Art".into()]),
        },
    )
    .unwrap();
    let saved = f.read();
    assert_eq!(saved[0]["apparitions"][0]["priceIfNotFree"], json!(99));
    assert_eq!(saved[0]["apparitions"][1]["priceIfNotFree"], json!(0));
    save_options(
        &f.store,
        &id(1),
        PlatformOptions {
            price: Some(None),
            tiers: None,
            galleries: None,
        },
    )
    .unwrap();
    assert!(
        f.read()[0]["apparitions"][1]
            .get("priceIfNotFree")
            .is_none()
    );
    save_options(
        &f.store,
        &id(1),
        PlatformOptions {
            price: Some(Some(0.0)),
            tiers: None,
            galleries: None,
        },
    )
    .unwrap();
    assert_eq!(
        f.read()[0]["apparitions"][1]["priceIfNotFree"]
            .as_f64()
            .unwrap(),
        0.0
    );
}

#[test]
fn options_reject_invalid_price_and_unconfigured_values_without_writing() {
    let f = Fixture::new();
    let mut p = common::dated(row(1));
    p["apparitions"] = json!([{"platformName":"deviantart","state":"unpublished"}]);
    f.write(json!([p]));
    for options in [
        PlatformOptions {
            price: Some(Some(-1.0)),
            tiers: None,
            galleries: None,
        },
        PlatformOptions {
            price: Some(Some(f64::INFINITY)),
            tiers: None,
            galleries: None,
        },
        PlatformOptions {
            price: Some(Some(f64::NAN)),
            tiers: None,
            galleries: None,
        },
        PlatformOptions {
            price: None,
            tiers: Some(vec!["Nope".into()]),
            galleries: None,
        },
        PlatformOptions {
            price: None,
            tiers: None,
            galleries: Some(vec!["Nope".into()]),
        },
    ] {
        assert!(save_options(&f.store, &id(1), options).is_err());
        assert!(f.read()[0]["apparitions"][0].get("tiers").is_none());
    }
}

#[test]
fn absent_apparitions_behave_like_an_empty_collection() {
    let absent = || {
        let mut publication = common::dated(row(1));
        publication
            .as_object_mut()
            .unwrap()
            .shift_remove("apparitions");
        json!([publication, common::dated(row(2))])
    };
    let pending = json!([{"platformName":"deviantart","state":"unpublished"}]);
    let f = Fixture::new();
    f.write(absent());
    f.store.read().unwrap();
    let options = save_options(&f.store, &id(1), PlatformOptions::default());
    assert!(
        matches!(options, Err(Error::InvalidState(_))),
        "{options:?}"
    );
    select(&f.store, Some(&id(1)), "deviantart", false).unwrap();
    let deselected = f.read();
    assert!(
        deselected[0]
            .get("apparitions")
            .is_none_or(|apps| apps == &json!([]))
    );
    f.write(absent());
    select(&f.store, Some(&id(1)), "deviantart", true).unwrap();
    assert_eq!(f.read()[0]["apparitions"], pending);
    f.write(absent());
    select(&f.store, None, "deviantart", true).unwrap();
    let saved = f.read();
    assert_eq!(saved[0]["apparitions"], pending);
    assert_eq!(saved[1]["apparitions"], pending);
    let mut malformed = common::dated(row(1));
    malformed["apparitions"] = json!({});
    f.write(json!([malformed]));
    assert!(select(&f.store, None, "deviantart", true).is_err());
}

#[test]
fn a_profile_change_resets_unsent_deviantart_options_to_the_new_defaults() {
    let config = Config {
        tiers: vec!["Gold".into(), "Silver".into()],
        galleries: vec!["Art".into(), "Sketch".into()],
        schedule: toml::from_str::<toml::Table>(
            r#"timezone="UTC"
profiles = [
    {name="a", day="tuesday", default_tiers=["Gold"], default_galleries=["Art"], default_price=3.5},
    {name="b", day="thursday", default_tiers=["Silver"]},
]"#,
        )
        .unwrap(),
        ..Config::default()
    };
    let f = Fixture::with_config(config);
    let other = json!({"platformName":"subscribestar","state":"unpublished","priceIfNotFree":9.0});
    let mut p = row(1);
    p["scheduleProfile"] = json!("a");
    p["apparitions"] = json!([
        other.clone(),
        {"platformName":"deviantart","state":"unpublished","tiers":["Silver"],"galleries":["Art","Sketch"],"priceIfNotFree":2.0}
    ]);
    f.write(json!([p]));
    let now = common::epoch("2026-12-04T00:00:00Z");
    let edit = |edit| edit_date(&f.store, &id(1), edit, now).unwrap();
    let place = |profile: &str, slot| {
        DateEdit::Move(MoveTarget::Place {
            profile: profile.into(),
            slot: common::epoch(slot),
            place: 0,
        })
    };
    let options = || f.read()[0]["apparitions"][1].clone();

    let before = options();
    assert!(!edit(place("a", "2026-12-15T20:00:00Z")));
    assert_eq!(
        options(),
        before,
        "a move within the profile keeps the options"
    );

    assert!(edit(place("b", "2026-12-10T20:00:00Z")));
    assert_eq!(
        options(),
        json!({"platformName":"deviantart","state":"unpublished","tiers":["Silver"]})
    );
    assert_eq!(f.read()[0]["apparitions"][0], other);

    assert!(edit(DateEdit::Preset("a".into())));
    assert_eq!(
        options(),
        json!({"platformName":"deviantart","state":"unpublished","tiers":["Gold"],"galleries":["Art"],"priceIfNotFree":3.5})
    );
    assert_eq!(f.read()[0]["apparitions"][0], other);
    assert!(!edit(DateEdit::Preset("a".into())));
}

/// 2026-12-01T00:00:00 Europe/Paris.
const START: i64 = 1_796_079_600;

fn deviantart_from(start: i64) -> Config {
    Config {
        deviantart_inclusion_start: Some(start),
        ..Config::default()
    }
}

/// `row(n)` planned for `at`.
fn planned(n: u64, at: i64) -> serde_json::Value {
    let mut publication = row(n);
    publication["apparitionTimestampIfDifferentThanSubmission"] = json!(at);
    publication
}

#[test]
fn a_platform_is_owed_rows_dated_from_its_start_instant_or_undated() {
    let config = deviantart_from(START);
    let mut picked_before = row(3);
    picked_before["submissionTimestamp"] = json!(START - 1);
    let undated = json!({"uuid": id(4)});
    for (publication, deviantart) in [
        (planned(1, START), true),
        (planned(2, START - 1), false),
        (picked_before, false),
        (undated, true),
    ] {
        assert_eq!(
            owed(&config, &publication, "deviantart"),
            deviantart,
            "{publication}"
        );
        assert!(
            owed(&config, &publication, "subscribestar"),
            "{publication}"
        );
        assert!(owed(&config, &publication, "pixiv"), "{publication}");
        assert!(listed_in_publish(&config, &publication));
    }
    let both = Config {
        subscribestar: Some(publicator::config::SubscribeStarConfig {
            base_url: "https://example.test".into(),
            tiers: vec![],
            tags: vec![],
            profile_tiers: Default::default(),
            inclusion_start: Some(START),
        }),
        ..deviantart_from(START)
    };
    assert!(!owed(&both, &planned(1, START - 1), "subscribestar"));
    assert!(!listed_in_publish(&both, &planned(1, START - 1)));
    assert!(listed_in_publish(&both, &planned(1, START)));
}

#[test]
fn a_platform_not_owed_a_row_refuses_its_cell_and_the_column_skips_it() {
    let f = Fixture::with_config(deviantart_from(START));
    f.write(json!([planned(1, START - 1), planned(2, START)]));
    let before = std::fs::read(&f.store.paths().json).unwrap();
    let refused = select(&f.store, Some(&id(1)), "deviantart", true);
    assert!(
        matches!(refused, Err(Error::InvalidState(_))),
        "{refused:?}"
    );
    assert_eq!(std::fs::read(&f.store.paths().json).unwrap(), before);

    let pending = json!([{"platformName":"deviantart","state":"unpublished","priceIfNotFree":2.5}]);
    let (mut early, mut late) = (planned(1, START - 1), planned(2, START));
    early["apparitions"] = pending.clone();
    late["apparitions"] = pending.clone();
    f.write(json!([early, late]));
    let refused = select(&f.store, Some(&id(1)), "deviantart", false);
    assert!(
        matches!(refused, Err(Error::InvalidState(_))),
        "{refused:?}"
    );
    assert_eq!(f.read()[0]["apparitions"], pending);
    select(&f.store, None, "deviantart", false).unwrap();
    let saved = f.read();
    assert_eq!(saved[0]["apparitions"], pending);
    assert_eq!(saved[1]["apparitions"], json!([]));
    select(&f.store, None, "deviantart", true).unwrap();
    assert_eq!(f.read()[0]["apparitions"], pending);
    assert_eq!(
        f.read()[1]["apparitions"],
        json!([{"platformName":"deviantart","state":"unpublished"}])
    );
}
