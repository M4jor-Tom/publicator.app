mod common;
use common::{Fixture, id, row};
use publicator::{
    error::Error,
    model::metadata_complete,
    store::Store,
    workflow::{
        DateEdit, Metadata, MetadataPatch, edit_date, merge_generated_blanks, save_generated_pair,
        save_metadata,
    },
};
use serde_json::json;
use std::sync::{Arc, Barrier};

/// A batch merge of `pair` from the row as stored now, as a batch record starts.
fn merge(store: &Store, pair: &Metadata) -> publicator::error::Result<()> {
    let started = Metadata::of(&store.read().unwrap()[0]);
    merge_generated_blanks(store, &id(1), &started, pair)
}

#[test]
fn metadata_saves_without_any_approval_step() {
    let f = Fixture::new();
    f.write(json!([row(1)]));
    save_metadata(
        &f.store,
        &id(1),
        &MetadataPatch {
            title: Some("Draft".into()),
            description: Some("Details".into()),
        },
    )
    .unwrap();
    let saved = f.store.read().unwrap();
    assert_eq!(saved[0]["title"], "Draft");
    assert_eq!(saved[0]["description"], "Details");
    assert!(saved[0].get("state").is_none());
}

#[test]
fn date_title_and_description_save_in_any_order_without_approval() {
    let f = Fixture::new();
    f.write(json!([row(1)]));
    let date = |ts| edit_date(&f.store, &id(1), DateEdit::Epoch(ts), 1_700_000_000);
    let save = |title: Option<&str>, description: Option<&str>| {
        save_metadata(
            &f.store,
            &id(1),
            &MetadataPatch {
                title: title.map(str::to_owned),
                description: description.map(str::to_owned),
            },
        )
    };
    date(1_800_000_000).unwrap();
    assert_eq!(
        f.read()[0]["apparitionTimestampIfDifferentThanSubmission"],
        1_800_000_000
    );
    save(Some("First title"), None).unwrap();
    assert_eq!(f.read()[0]["title"], "First title");
    save(None, Some("First description")).unwrap();
    assert_eq!(f.read()[0]["description"], "First description");
    date(1_900_000_000).unwrap();
    let saved = &f.read()[0];
    assert_eq!(
        saved["apparitionTimestampIfDifferentThanSubmission"],
        1_900_000_000
    );
    assert_eq!(saved["title"], "First title");
    assert_eq!(saved["description"], "First description");
    assert!(saved.get("state").is_none());
}

#[test]
fn title_description_and_date_are_locked_after_delivery() {
    let f = Fixture::new();
    let mut publication = common::dated(row(1));
    publication["apparitions"] = json!([
        {"platformName":"deviantart","state":"published_or_scheduled"},
        {"platformName":"subscribestar","state":"unpublished"}
    ]);
    f.write(json!([publication]));
    let before = std::fs::read(&f.store.paths().json).unwrap();
    let pair = Metadata {
        title: "Changed".into(),
        description: "Changed".into(),
    };
    for result in [
        save_metadata(
            &f.store,
            &id(1),
            &MetadataPatch {
                title: Some("Changed".into()),
                description: None,
            },
        ),
        edit_date(
            &f.store,
            &id(1),
            DateEdit::Epoch(1_900_000_000),
            1_700_000_000,
        )
        .map(|_reset| ()),
        save_generated_pair(&f.store, &id(1), &row_pair(), &pair),
        merge_generated_blanks(&f.store, &id(1), &row_pair(), &pair),
    ] {
        assert!(
            matches!(&result, Err(Error::InvalidState(message)) if message.contains("locked after delivery")),
            "{result:?}"
        );
        assert_eq!(std::fs::read(&f.store.paths().json).unwrap(), before);
    }
}

#[test]
fn generated_pair_saves_complete_valid_metadata() {
    let f = Fixture::new();
    f.write(json!([row(1)]));
    let pair = Metadata {
        title: "A title".into(),
        description: "A description".into(),
    };
    save_generated_pair(&f.store, &id(1), &row_pair(), &pair).unwrap();
    let saved = f.store.read().unwrap();
    assert_eq!(saved[0]["title"], "A title");
    assert_eq!(saved[0]["description"], "A description");
}

#[test]
fn title_limit_counts_unicode_characters_not_utf8_bytes() {
    let f = Fixture::new();
    let mut publication = row(1);
    publication["title"] = json!("é".repeat(50));
    publication["description"] = json!("Description");
    f.write(json!([publication]));
    assert!(metadata_complete(&f.store.read().unwrap()[0]));
    save_metadata(
        &f.store,
        &id(1),
        &MetadataPatch {
            title: Some("é".repeat(50)),
            description: None,
        },
    )
    .unwrap();

    let f = Fixture::new();
    let mut publication = row(1);
    publication["title"] = json!("é".repeat(51));
    f.write(json!([publication]));
    assert!(!metadata_complete(&f.store.read().unwrap()[0]));
    let before = std::fs::read(&f.store.paths().json).unwrap();
    assert!(
        save_metadata(
            &f.store,
            &id(1),
            &MetadataPatch {
                title: Some("é".repeat(51)),
                description: None,
            },
        )
        .is_err()
    );
    assert_eq!(std::fs::read(&f.store.paths().json).unwrap(), before);
}

#[test]
fn text_embedding_the_old_marker_is_ordinary_complete_metadata() {
    let f = Fixture::new();
    f.write(json!([row(1)]));
    save_metadata(
        &f.store,
        &id(1),
        &MetadataPatch {
            title: Some("[[PUBLICATOR:TODO_GENERATE]] embedded".into()),
            description: None,
        },
    )
    .unwrap();
    let saved = &f.store.read().unwrap()[0];
    assert_eq!(saved["title"], "[[PUBLICATOR:TODO_GENERATE]] embedded");
    assert!(metadata_complete(saved));
}

#[test]
fn batch_fills_only_the_blank_field_of_a_partial_draft() {
    let f = Fixture::new();
    let mut p = row(1);
    p["title"] = "Manual".into();
    p["description"] = "".into();
    f.write(json!([p]));
    merge(
        &f.store,
        &Metadata {
            title: "AI".into(),
            description: "Story".into(),
        },
    )
    .unwrap();
    assert_eq!(f.read()[0]["title"], "Manual");
    assert_eq!(f.read()[0]["description"], "Story");
}

#[test]
fn generated_title_preserves_a_manual_description() {
    let f = Fixture::new();
    let mut publication = row(1);
    publication["title"] = json!("");
    publication["description"] = json!("Manual description");
    f.write(json!([publication]));
    merge(
        &f.store,
        &Metadata {
            title: "Generated".into(),
            description: "Ignored stale description".into(),
        },
    )
    .unwrap();
    let saved = f.read();
    assert_eq!(saved[0]["title"], "Generated");
    assert_eq!(saved[0]["description"], "Manual description");
}

#[test]
fn batch_merge_skips_a_complete_manual_draft() {
    let f = Fixture::new();
    let mut publication = row(1);
    publication["title"] = json!("Manual title");
    publication["description"] = json!("Manual description");
    f.write(json!([publication]));
    merge(
        &f.store,
        &Metadata {
            title: "Stale AI title".into(),
            description: "Stale AI description".into(),
        },
    )
    .unwrap();
    let saved = f.store.read().unwrap();
    assert_eq!(saved[0]["title"], "Manual title");
    assert_eq!(saved[0]["description"], "Manual description");
}

#[test]
fn merging_both_blank_fields_with_valid_pair_fills_both() {
    // A whitespace-only field counts as blank.
    for title in ["", " \n "] {
        let f = Fixture::new();
        let mut publication = common::with_blank_metadata(row(1));
        publication["title"] = json!(title);
        f.write(json!([publication]));
        merge(
            &f.store,
            &Metadata {
                title: "AI title".into(),
                description: "AI description".into(),
            },
        )
        .unwrap();
        let saved = f.store.read().unwrap();
        assert_eq!(saved[0]["title"], "AI title");
        assert_eq!(saved[0]["description"], "AI description");
    }
}

fn merge_after_manual_edit(pair: Metadata, patch: MetadataPatch) -> Fixture {
    let f = Fixture::new();
    f.write(json!([common::with_blank_metadata(row(1))]));
    let snapshot = Metadata::of(&f.read()[0]);
    let started = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    let worker = {
        let (store, started, release) =
            (f.store.clone(), Arc::clone(&started), Arc::clone(&release));
        std::thread::spawn(move || {
            started.wait();
            release.wait();
            merge_generated_blanks(&store, &id(1), &snapshot, &pair).unwrap();
        })
    };
    started.wait(); // Provider is blocked before returning its generated pair.
    save_metadata(&f.store, &id(1), &patch).unwrap();
    release.wait();
    worker.join().unwrap();
    f
}

#[test]
fn provider_result_merges_only_fields_still_blank_after_concurrent_edit() {
    let f = merge_after_manual_edit(
        Metadata {
            title: "AI title".into(),
            description: "AI description".into(),
        },
        MetadataPatch {
            title: Some("New manual title".into()),
            description: None,
        },
    );
    let saved = f.store.read().unwrap();
    assert_eq!(saved[0]["title"], "New manual title");
    assert_eq!(saved[0]["description"], "AI description");
}

#[test]
fn provider_result_preserves_a_newer_manual_description_and_generates_title() {
    let f = merge_after_manual_edit(
        Metadata {
            title: "AI title".into(),
            description: "Stale AI description".into(),
        },
        MetadataPatch {
            title: None,
            description: Some("Concurrent draft".into()),
        },
    );
    let saved = f.store.read().unwrap();
    assert_eq!(saved[0]["title"], "AI title");
    assert_eq!(saved[0]["description"], "Concurrent draft");
}

#[test]
fn stale_provider_result_keeps_manual_edits() {
    let f = merge_after_manual_edit(
        Metadata {
            title: "Stale AI title".into(),
            description: "Stale AI description".into(),
        },
        MetadataPatch {
            title: Some("New manual title".into()),
            description: Some("New manual description".into()),
        },
    );
    let saved = f.store.read().unwrap();
    assert_eq!(saved[0]["title"], "New manual title");
    assert_eq!(saved[0]["description"], "New manual description");
}

#[test]
fn invalid_generated_pair_does_not_partially_overwrite() {
    let f = Fixture::new();
    let mut publication = row(1);
    publication["title"] = json!("Manual title");
    publication["description"] = json!("");
    f.write(json!([publication]));
    assert!(
        merge(
            &f.store,
            &Metadata {
                title: "AI".into(),
                description: "".into()
            }
        )
        .is_err()
    );
    let saved = f.store.read().unwrap();
    assert_eq!(saved[0]["title"], "Manual title");
    assert_eq!(saved[0]["description"], "");
}

#[test]
fn metadata_patch_preserves_omitted_field() {
    let f = Fixture::new();
    f.write(json!([row(1)]));
    save_metadata(
        &f.store,
        &id(1),
        &MetadataPatch {
            title: Some("New title".into()),
            description: None,
        },
    )
    .unwrap();
    let saved = f.store.read().unwrap();
    assert_eq!(saved[0]["title"], "New title");
    assert_eq!(saved[0]["description"], "Description");
}

/// The draft `row()` admits a single generation with.
fn row_pair() -> Metadata {
    Metadata {
        title: "Title".into(),
        description: "Description".into(),
    }
}

#[test]
fn single_completion_overwrites_only_fields_unchanged_since_admission() {
    let generated = Metadata {
        title: "AI title".into(),
        description: "AI description".into(),
    };
    let f = Fixture::new();
    f.write(json!([row(1)]));
    let newer = MetadataPatch {
        title: Some("Newer title".into()),
        description: None,
    };
    save_metadata(&f.store, &id(1), &newer).unwrap();
    save_generated_pair(&f.store, &id(1), &row_pair(), &generated).unwrap();
    let saved = f.store.read().unwrap();
    assert_eq!(saved[0]["title"], "Newer title");
    assert_eq!(saved[0]["description"], "AI description");
}
