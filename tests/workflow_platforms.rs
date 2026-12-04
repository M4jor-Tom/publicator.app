mod common;
use common::{Fixture, id, row, with_blank_metadata};
use publicator::{
    config::Config,
    error::Error,
    workflow::{PlatformOptions, save_options, select},
};
use serde_json::json;

#[test]
fn both_platforms_can_be_selected_before_metadata_or_date_approval() {
    let f = Fixture::new();
    let rows = json!([
        with_blank_metadata(row(1, "PICKED")),
        with_blank_metadata(row(2, "SCHEDULED"))
    ]);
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
    let mut p = row(1, "DESCRIBED");
    p["apparitions"] = json!([
        {"platformName":"pixiv","state":"unpublished"},
        {"platformName":"historical-platform","state":"published_or_scheduled","url":"https://example.test/archive"},
        {"platformName":"subscribestar","state":"unpublished"}
    ]);
    let mut second = row(2, "SCHEDULED");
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
    let mut delivered = row(1, "DESCRIBED");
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
fn selection_keeps_a_delivered_row_described_and_its_successful_cell_immutable() {
    let f = Fixture::new();
    let mut p = row(1, "DESCRIBED");
    p["apparitions"] = json!([
        {"platformName":"deviantart","state":"published_or_scheduled"}
    ]);
    f.write(json!([p]));
    assert!(select(&f.store, Some(&id(1)), "deviantart", false).is_err());
    select(&f.store, Some(&id(1)), "deviantart", true).unwrap();
    assert_eq!(f.read()[0]["state"], "DESCRIBED");
    assert_eq!(f.read()[0]["apparitions"].as_array().unwrap().len(), 1);
}

#[test]
fn new_pending_target_on_a_delivered_row_keeps_it_described() {
    let f = Fixture::new();
    let mut p = row(1, "DESCRIBED");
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
    assert_eq!(saved[0]["state"], "DESCRIBED");
    assert_eq!(
        saved[0]["apparitions"],
        json!([
            historical,
            {"platformName":"deviantart","state":"unpublished"}
        ])
    );
}

#[test]
fn deselect_all_removes_only_the_pending_target_and_keeps_described() {
    let f = Fixture::new();
    let mut p = row(1, "DESCRIBED");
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
    assert_eq!(saved[0]["state"], "DESCRIBED");
    assert_eq!(saved[0]["apparitions"], json!([historical]));
}

#[test]
fn a_platform_outside_the_selection_columns_cannot_be_selected() {
    let f = Fixture::new();
    f.write(json!([row(1, "DESCRIBED")]));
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
    let mut with_profile = row(1, "DESCRIBED");
    with_profile["scheduleProfile"] = json!("Standard");
    let mut custom = row(2, "DESCRIBED");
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
    let mut p = row(1, "DESCRIBED");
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
    let mut p = row(1, "DESCRIBED");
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
        let mut publication = row(1, "DESCRIBED");
        publication
            .as_object_mut()
            .unwrap()
            .shift_remove("apparitions");
        json!([publication, row(2, "DESCRIBED")])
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
    assert_eq!(deselected[0]["state"], "DESCRIBED");
    f.write(absent());
    select(&f.store, Some(&id(1)), "deviantart", true).unwrap();
    assert_eq!(f.read()[0]["apparitions"], pending);
    f.write(absent());
    select(&f.store, None, "deviantart", true).unwrap();
    let saved = f.read();
    assert_eq!(saved[0]["apparitions"], pending);
    assert_eq!(saved[1]["apparitions"], pending);
    let mut malformed = row(1, "DESCRIBED");
    malformed["apparitions"] = json!({});
    f.write(json!([malformed]));
    assert!(select(&f.store, None, "deviantart", true).is_err());
}
