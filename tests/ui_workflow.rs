#![cfg(feature = "desktop")]

mod common;

use iced::Element;
use publicator::{
    application::Application,
    config::{Config, Paths},
    ui::{App, Message, UiOptions, pick, schedule},
    workflow::{self, DateEdit},
};
use serde_json::json;
use std::{sync::Arc, time::Duration};

fn app_with_rows(
    rows: serde_json::Value,
) -> (
    App,
    Arc<Application>,
    Arc<publicator::store::Store>,
    tempfile::TempDir,
) {
    let root = tempfile::tempdir().unwrap();
    let paths = Paths::resolve(Some(root.path()), None).unwrap();
    let config = Config {
        publicable: vec!["images".into()],
        ..Config::default()
    };
    let store = Arc::new(publicator::store::Store::new(paths, config).unwrap());
    std::fs::write(&store.paths().json, serde_json::to_vec(&rows).unwrap()).unwrap();
    let application = Arc::new(common::offline_app(store.clone()));
    let (mut app, _) = App::from_application(
        application.clone(),
        UiOptions {
            openrouter_model: None,
            ai_timeout: Duration::from_secs(300),
        },
    );
    let _ = app.update(Message::LoadFinished(
        0,
        Ok(serde_json::from_value::<Vec<serde_json::Value>>(rows)
            .unwrap()
            .into()),
    ));
    (app, application, store, root)
}

#[test]
fn both_native_views_are_constructible_from_loaded_application_state() {
    let (app, _, _, _) = app_with_rows(json!([]));
    let _: Element<'_, Message> = pick::view(&app);
    let _: Element<'_, Message> = schedule::view(&app);
}

#[test]
fn search_uses_default_limit_and_all_configured_paths() {
    let (app, _, _, _) = app_with_rows(json!([]));
    assert_eq!(app.search_limit(), 25);
    assert_eq!(app.search_paths(), vec!["images".to_owned()]);
}

#[test]
fn default_search_selects_every_configured_publicable_directory() {
    let root = tempfile::tempdir().unwrap();
    let paths = Paths::resolve(Some(root.path()), None).unwrap();
    let config = Config {
        publicable: vec!["picked".into(), "other".into()],
        ..Config::default()
    };
    let store = Arc::new(publicator::store::Store::new(paths, config).unwrap());
    let application = Arc::new(common::offline_app(store));
    let (app, _) = App::from_application(
        application,
        UiOptions {
            openrouter_model: None,
            ai_timeout: Duration::from_secs(300),
        },
    );
    assert_eq!(app.search_limit(), 25);
    assert_eq!(app.search_paths(), ["picked", "other"]);
}

#[test]
fn schedule_view_does_not_rewrite_custom_manual_date_without_profile() {
    let mut publication = common::row(1);
    publication["apparitionTimestampIfDifferentThanSubmission"] =
        json!(common::epoch("2027-01-15T09:00:00Z"));
    publication["scheduleIsManual"] = json!(true);
    let (app, _, store, _root) = app_with_rows(json!([publication]));
    let before = std::fs::read(&store.paths().json).unwrap();

    let _: Element<'_, Message> = schedule::view(&app);

    assert_eq!(std::fs::read(&store.paths().json).unwrap(), before);
    let saved: serde_json::Value = serde_json::from_slice(&before).unwrap();
    assert_eq!(saved[0]["scheduleIsManual"], true);
    assert!(saved[0].get("scheduleProfile").is_none());
}

#[tokio::test]
async fn custom_date_ui_operation_persists_exact_wall_input_without_profile() {
    let (mut app, _application, store, _root) = app_with_rows(json!([common::row(1)]));
    let uuid = common::id(1);
    let _ = app.update(Message::CustomDate {
        uuid: uuid.clone(),
        value: "2027-01-01".into(),
    });
    let _ = app.update(Message::CustomTime {
        uuid: uuid.clone(),
        value: "19:30".into(),
    });
    let task = app.update(Message::SaveCustomDate(uuid.clone()));
    common::ui::finish_workflow(&mut app, task).await;
    let saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&store.paths().json).unwrap()).unwrap();
    assert_eq!(saved[0]["scheduleIsManual"], true);
    assert!(saved[0].get("scheduleProfile").is_none());
    assert_eq!(
        saved[0]["apparitionTimestampIfDifferentThanSubmission"],
        common::epoch("2027-01-01T18:30:00Z")
    );
}

#[tokio::test]
async fn suggested_date_ui_action_persists_the_automatic_schedule() {
    let root = tempfile::tempdir().unwrap();
    let paths = Paths::resolve(Some(root.path()), None).unwrap();
    let config = Config {
        publicable: vec!["images".into()],
        schedule: toml::from_str(
            r#"[[profiles]]
name = 'default'
day = 'tuesday'
hour = 20
per_slot = 1"#,
        )
        .unwrap(),
        ..Config::default()
    };
    let store = Arc::new(publicator::store::Store::new(paths, config).unwrap());
    let row = common::row(1);
    std::fs::write(
        &store.paths().json,
        serde_json::to_vec(&json!([row])).unwrap(),
    )
    .unwrap();
    let application = Arc::new(common::offline_app(store.clone()));
    let (mut app, _) = App::from_application(
        application,
        UiOptions {
            openrouter_model: None,
            ai_timeout: Duration::from_secs(300),
        },
    );
    let _ = app.update(Message::LoadFinished(0, Ok(store.read().unwrap().into())));
    let task = app.update(Message::SuggestedDate(common::id(1)));
    common::ui::finish_workflow(&mut app, task).await;
    let saved = store.read().unwrap();
    assert_eq!(saved[0]["scheduleProfile"], "default");
    assert_eq!(saved[0]["scheduleIsManual"], false);
    assert!(
        saved[0]["apparitionTimestampIfDifferentThanSubmission"]
            .as_i64()
            .is_some()
    );
}

#[tokio::test]
async fn a_preset_that_resets_deviantart_options_says_so() {
    let root = tempfile::tempdir().unwrap();
    let paths = Paths::resolve(Some(root.path()), None).unwrap();
    let config = Config {
        publicable: vec!["images".into()],
        tiers: vec!["Gold".into()],
        schedule: toml::from_str(
            r#"profiles = [{name="Paid", day="tuesday", default_tiers=["Gold"], default_price=3.5},
            {name="Free", day="thursday"}]"#,
        )
        .unwrap(),
        ..Config::default()
    };
    let store = Arc::new(publicator::store::Store::new(paths, config).unwrap());
    let mut row = common::row(1);
    row["scheduleProfile"] = json!("Paid");
    row["apparitions"] = json!([{"platformName":"deviantart","state":"unpublished",
        "tiers":["Gold"],"priceIfNotFree":3.5}]);
    std::fs::write(
        &store.paths().json,
        serde_json::to_vec(&json!([row])).unwrap(),
    )
    .unwrap();
    let (mut app, _) = App::from_application(
        Arc::new(common::offline_app(store.clone())),
        UiOptions {
            openrouter_model: None,
            ai_timeout: Duration::from_secs(300),
        },
    );
    let _ = app.update(Message::LoadFinished(0, Ok(store.read().unwrap().into())));
    for (profile, status) in [
        ("Free", "Tiers and price now follow Free"),
        ("Free", "Saved schedule date"),
    ] {
        let task = app.update(Message::PresetDate {
            uuid: common::id(1),
            profile: profile.into(),
        });
        common::ui::finish_workflow(&mut app, task).await;
        assert_eq!(app.status_message(), Some(status));
    }
    assert_eq!(
        store.read().unwrap()[0]["apparitions"],
        json!([{"platformName":"deviantart","state":"unpublished"}])
    );
}

#[tokio::test]
async fn pick_dispatch_persists_candidate_before_refreshing_phase() {
    let (mut app, _application, store, root) = app_with_rows(json!([]));
    let image_dir = root.path().join("images");
    std::fs::create_dir_all(&image_dir).unwrap();
    let image_fixture = common::Fixture::new();
    let path = image_fixture.image("source.png", 2, 2);
    let candidate_path = image_dir.join("candidate.png");
    std::fs::copy(path, &candidate_path).unwrap();
    let candidates = pick::search_candidates(&store, 25, &["images".into()]).unwrap();
    assert_eq!(candidates.len(), 1);
    let _ = app.update(Message::SearchFinished {
        request_id: 0,
        result: Ok(candidates.clone()),
    });
    let task = app.update(Message::Pick(candidates[0].clone()));
    let completion = common::ui::first_output(task).await;
    assert!(matches!(&completion, Message::PickFinished(Ok(()))));
    let _ = app.update(completion);
    let rows = store.read().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(app.current_tab(), publicator::ui::Tab::Pick);
}

#[test]
fn empty_search_replaces_pick_authorization_for_previous_candidates() {
    let (mut app, _application, store, root) = app_with_rows(json!([]));
    let dir = root.path().join("images");
    std::fs::create_dir_all(&dir).unwrap();
    let source_fixture = common::Fixture::new();
    let source = source_fixture.image("source.png", 2, 2);
    let path = dir.join("candidate.png");
    std::fs::copy(source, &path).unwrap();
    let old = pick::search_candidates(&store, 25, &["images".into()])
        .unwrap()
        .remove(0);
    let _ = app.update(Message::SearchFinished {
        request_id: 0,
        result: Ok(vec![old.clone()]),
    });
    let _ = app.update(Message::SearchFinished {
        request_id: 0,
        result: Ok(Vec::new()),
    });
    let _ = app.update(Message::Pick(old));
    assert!(store.read().unwrap().is_empty());
    assert!(path.exists());
}

#[test]
fn stale_candidate_authorization_cannot_delete_file() {
    let (_app, application, store, root) = app_with_rows(json!([]));
    let dir = root.path().join("images");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("candidate.png");
    let image_fixture = common::Fixture::new();
    let image = image_fixture.image("source.png", 2, 2);
    std::fs::copy(image, &path).unwrap();
    let candidate = pick::search_candidates(&store, 25, &["images".into()])
        .unwrap()
        .remove(0);
    assert!(pick::delete_candidate(&application, &[], &candidate).is_err());
    assert!(path.exists());
    std::fs::write(&path, b"edited after picking").unwrap();
    let edited = std::fs::read(&path).unwrap();
    assert!(
        pick::delete_candidate(&application, std::slice::from_ref(&candidate), &candidate).is_err()
    );
    assert_eq!(std::fs::read(&path).unwrap(), edited);
}

#[test]
fn confirmed_deletion_uses_current_candidate_authorization() {
    let (_app, application, store, root) = app_with_rows(json!([]));
    let dir = root.path().join("images");
    std::fs::create_dir_all(&dir).unwrap();
    let fixture = common::Fixture::new();
    let image = fixture.image("source.png", 2, 2);
    let path = dir.join("candidate.png");
    std::fs::copy(image, &path).unwrap();
    let authorized = pick::search_candidates(&store, 25, &["images".into()]).unwrap();
    assert_eq!(authorized.len(), 1);
    pick::delete_candidate(&application, &authorized, &authorized[0]).unwrap();
    assert!(!path.exists());
}

#[test]
fn delivered_schedule_cannot_be_edited() {
    let mut delivered = common::row(1);
    delivered["apparitions"] =
        json!([{"platformName": "deviantart", "state": "published_or_scheduled"}]);
    let (_app, _application, store, _root) = app_with_rows(json!([delivered]));
    let before = std::fs::read(&store.paths().json).unwrap();
    assert!(
        workflow::edit_date(
            &store,
            &common::id(1),
            DateEdit::Custom("2027-01-01T19:30".into()),
            common::epoch("2026-12-01T00:00:00Z")
        )
        .is_err()
    );
    assert_eq!(std::fs::read(&store.paths().json).unwrap(), before);
}

#[test]
fn zero_search_limit_returns_no_candidates() {
    let (_app, _, store, root) = app_with_rows(json!([]));
    let configured = store.config().publicable.clone();
    for path in &configured {
        std::fs::create_dir_all(root.path().join(path)).unwrap();
    }
    assert!(
        pick::search_candidates(&store, 0, &configured)
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn confirmed_tile_deletion_removes_the_publication_and_its_draft() {
    let (mut app, _application, store, _root) =
        app_with_rows(json!([common::row(1), common::row(2)]));
    let uuid = common::id(1);
    let _ = app.update(Message::Edited {
        uuid: uuid.clone(),
        field: publicator::ui::drafts::Field::Title,
        text: "Unsaved".into(),
    });
    let _ = app.update(Message::AskDeletePublication(uuid.clone()));
    let _ = app.update(Message::CancelDeletePublication);
    let cancelled = common::ui::run(app.update(Message::ConfirmDeletePublication)).await;
    assert!(cancelled.messages.is_empty(), "{cancelled:?}");
    assert_eq!(store.read().unwrap().len(), 2);

    let _ = app.update(Message::AskDeletePublication(uuid.clone()));
    let _: Element<'_, Message> = schedule::view(&app);
    let task = app.update(Message::ConfirmDeletePublication);
    let completion = common::ui::first_output(task).await;
    assert!(
        matches!(
            &completion,
            Message::PublicationDeleted { result: Ok(()), .. }
        ),
        "{completion:?}"
    );
    let _ = app.update(completion);
    let rows = store.read().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["uuid"], common::id(2));
    // The deleted row's unsaved draft went with it: closing has nothing left to save.
    let close = common::ui::send(&mut app, Message::CloseRequested).await;
    assert_eq!(close.exits, 1, "{close:?}");
}
