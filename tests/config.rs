mod common;
use publicator::config::{
    Config, Paths, PromptConfig, PromptGrammar, SubscribeStarConfig, validate_publications,
};
use publicator::model::{Publications, validate_metadata};
use serde_json::json;
use std::fs;

#[test]
fn missing_config_uses_defaults_and_bad_toml_names_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::load(dir.path()).unwrap();
    assert!(config.tiers.is_empty());
    assert!(config.galleries.is_empty());
    assert!(config.publicable.is_empty());
    assert!(config.tags.is_none());
    assert_eq!(config.schedule.len(), 0);
    assert!(config.prompts.is_none());
    assert!(config.subscribestar.is_none());
    fs::write(dir.path().join("publicator.toml"), "[broken\n").unwrap();
    assert!(
        Config::load(dir.path())
            .unwrap_err()
            .to_string()
            .contains("publicator.toml")
    );
}

#[test]
fn browser_headless_defaults_to_false_and_rejects_a_non_boolean() {
    let dir = tempfile::tempdir().unwrap();
    assert!(!Config::load(dir.path()).unwrap().headless);
    let toml = dir.path().join("publicator.toml");
    for text in ["tags = \"tags.txt\"\n", "[browser]\n"] {
        fs::write(&toml, text).unwrap();
        assert!(!Config::load(dir.path()).unwrap().headless, "{text}");
    }
    fs::write(&toml, "[browser]\nheadless = true\n").unwrap();
    assert!(Config::load(dir.path()).unwrap().headless);
    fs::write(&toml, "[browser]\nheadless = \"yes\"\n").unwrap();
    let error = Config::load(dir.path()).unwrap_err();
    assert!(matches!(error, publicator::error::Error::Config(_)));
    assert!(error.to_string().contains("publicator.toml"), "{error}");
}

#[test]
fn config_loads_paths_flat_schedule_and_prompt_grammar_from_the_data_directory() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("publicator.toml"),
        r#"
publicable = ["picked"]
tags = "sub/tags.txt"
[deviantart]
tiers = ["T"]
galleries = ["G"]
[schedule]
frequency = "weekly"
day = "tuesday"
hour = 20
per_slot = 2
[prompts]
repo = "huggingface_prompts"
filename = '(?P<lineage>.+)_(?P<version>[0-9a-f]{40})\.png'
version_hash = "sha1"
"#,
    )
    .unwrap();
    let config = Config::load(dir.path()).unwrap();
    assert_eq!(config.tiers, ["T"]);
    assert_eq!(config.galleries, ["G"]);
    assert_eq!(config.publicable, ["picked"]);
    assert_eq!(config.tags.as_deref(), Some("sub/tags.txt"));
    assert_eq!(config.schedule["frequency"].as_str(), Some("weekly"));
    assert_eq!(config.schedule["day"].as_str(), Some("tuesday"));
    assert_eq!(config.schedule["hour"].as_integer(), Some(20));
    assert_eq!(config.schedule["per_slot"].as_integer(), Some(2));
    let prompt = config.prompts.unwrap();
    assert_eq!(prompt.repo, "huggingface_prompts");
    assert_eq!(prompt.version_hash, "sha1");
    let identity = PromptGrammar::compile(&prompt)
        .unwrap()
        .identity("hot_warrior.json_0e2d420dcabd86c88cacdf55224f6e3d0e52b615.png")
        .unwrap()
        .unwrap();
    assert_eq!(identity.lineage.as_deref(), Some("hot_warrior.json"));
    assert_eq!(identity.version, "0e2d420dcabd86c88cacdf55224f6e3d0e52b615");
}

#[test]
fn config_prompt_grammar_does_not_require_a_lineage_capture() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("publicator.toml"),
        r#"[prompts]
repo = 'archive'
filename = '(?P<version>[0-9a-f]+)\.png'
version_hash = 'sha1'
"#,
    )
    .unwrap();
    let prompt = Config::load(dir.path()).unwrap().prompts.unwrap();
    let identity = PromptGrammar::compile(&prompt)
        .unwrap()
        .identity("abc123.png")
        .unwrap()
        .unwrap();
    assert_eq!(identity.version, "abc123");
    assert!(identity.lineage.is_none());
}

#[test]
fn config_load_preserves_schedule_profiles() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("publicator.toml"),
        "[[schedule.profiles]]\nname = 'free'\nday = 'tuesday'\nhour = 20\nper_slot = 2\n[[schedule.profiles]]\nname = 'paid'\nday = 'friday'\nhour = 20\nper_slot = 1\n",
    )
    .unwrap();
    let config = Config::load(dir.path()).unwrap();
    let profiles = config.schedule["profiles"].as_array().unwrap();
    assert_eq!(profiles.len(), 2);
    assert_eq!(profiles[0]["name"].as_str(), Some("free"));
    assert_eq!(profiles[0]["day"].as_str(), Some("tuesday"));
    assert_eq!(profiles[0]["hour"].as_integer(), Some(20));
    assert_eq!(profiles[0]["per_slot"].as_integer(), Some(2));
    assert_eq!(profiles[1]["name"].as_str(), Some("paid"));
    assert_eq!(profiles[1]["day"].as_str(), Some("friday"));
    assert_eq!(profiles[1]["per_slot"].as_integer(), Some(1));
}

#[test]
fn prompt_grammar_uses_configured_captures_and_digest() {
    let grammar = PromptGrammar::compile(&PromptConfig {
        repo: "archive".into(),
        filename: r"img-(?P<version>[a-f0-9]+)\.png".into(),
        version_hash: "sha256".into(),
    })
    .unwrap();
    assert_eq!(
        grammar.digest(b"abc").unwrap(),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(grammar.identity("img-a.png").unwrap().unwrap().version, "a");
    assert!(grammar.identity("prefix-img-a.png").unwrap().is_none());
    let sha1 = PromptGrammar::compile(&PromptConfig {
        repo: "r".into(),
        filename: r"(?P<version>.+)".into(),
        version_hash: "sha1".into(),
    })
    .unwrap();
    assert_eq!(
        sha1.digest(b"abc").unwrap(),
        "a9993e364706816aba3e25717850c26c9cd0d89d"
    );
    for (name, want) in [
        (
            "sha512",
            "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f",
        ),
        (
            "sha3_256",
            "3a985da74fe225b2045c172d6bd390bd855f086e3e9d525b46bfe24511431532",
        ),
        (
            "blake2b",
            "ba80a53f981c4d0d6a2797b69f12f6e94c212f14685ac4b74b12bb6fdbffa2d17d87c5392aab792dc252d5de4533cc9518d38aa8dbf1925ab92386edd4009923",
        ),
    ] {
        let g = PromptGrammar::compile(&PromptConfig {
            repo: "r".into(),
            filename: r"(?P<version>.+)".into(),
            version_hash: name.into(),
        })
        .unwrap();
        assert_eq!(&g.digest(b"abc").unwrap(), want, "{name}");
    }
    let unknown = PromptGrammar::compile(&PromptConfig {
        repo: "r".into(),
        filename: r"(?P<version>.+)".into(),
        version_hash: "not-a-real-digest".into(),
    })
    .err()
    .unwrap();
    assert!(unknown.to_string().contains("version_hash"));
}

#[test]
fn prompt_grammar_uses_pcre_unicode_lookbehind_and_named_backreference() {
    let g = PromptGrammar::compile(&PromptConfig {
        repo: "r".into(),
        filename: r"(?<=^)(?P<lineage>\p{Greek}*)-(?P<version>\p{Greek}+)-(?P=lineage)".into(),
        version_hash: "sha256".into(),
    })
    .unwrap();
    assert_eq!(g.identity("αβ-γ-αβ").unwrap().unwrap().version, "γ");
    assert_eq!(g.identity("-γ-").unwrap().unwrap().lineage, None);
    assert!(g.identity("xαβ-γ-αβ").unwrap().is_none());
}

#[test]
fn empty_prompts_disable_prompt_grammar_and_incomplete_prompts_name_field() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("publicator.toml"), "[prompts]\n").unwrap();
    assert!(Config::load(dir.path()).unwrap().prompts.is_none());
    fs::write(
        dir.path().join("publicator.toml"),
        "[prompts]\nrepo = 'archive'\n",
    )
    .unwrap();
    let err = Config::load(dir.path()).unwrap_err().to_string();
    assert!(err.contains("prompts") && err.contains("filename"));
}

#[test]
fn config_rejects_missing_prompt_repo_or_version_capture_and_invalid_pattern() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("publicator.toml"),
        r#"[prompts]
filename = '(?P<other>.+)'
version_hash = 'sha1'
"#,
    )
    .unwrap();
    assert!(
        Config::load(dir.path())
            .unwrap_err()
            .to_string()
            .contains("repo")
    );

    fs::write(
        dir.path().join("publicator.toml"),
        r#"[prompts]
repo = 'archive'
filename = '(?P<other>.+)'
version_hash = 'sha1'
"#,
    )
    .unwrap();
    assert!(
        Config::load(dir.path())
            .unwrap_err()
            .to_string()
            .contains("version")
    );

    fs::write(
        dir.path().join("publicator.toml"),
        r#"[prompts]
repo = 'archive'
filename = '('
version_hash = 'sha1'
"#,
    )
    .unwrap();
    assert!(
        Config::load(dir.path())
            .unwrap_err()
            .to_string()
            .contains("filename")
    );

    fs::write(
        dir.path().join("publicator.toml"),
        r#"[prompts]
repo = 'archive'
filename = '(?P<version>.+)'
version_hash = 'unsupported'
"#,
    )
    .unwrap();
    assert!(
        Config::load(dir.path())
            .unwrap_err()
            .to_string()
            .contains("version_hash")
    );
}

#[test]
fn missing_publications_file_validates_as_empty_but_malformed_json_fails() {
    let dir = tempfile::tempdir().unwrap();
    let binary = env!("CARGO_BIN_EXE_publicator");
    let missing = std::process::Command::new(binary)
        .args(["validate", "--data-dir", dir.path().to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        missing.status.success(),
        "{}",
        String::from_utf8_lossy(&missing.stderr)
    );
    assert_eq!(String::from_utf8(missing.stdout).unwrap().trim(), "Valid");
    fs::write(dir.path().join("publications.json"), "{bad").unwrap();
    let malformed = std::process::Command::new(binary)
        .args(["validate", "--data-dir", dir.path().to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!malformed.status.success());
    assert!(String::from_utf8_lossy(&malformed.stderr).contains("JSON error"));
}

#[test]
fn publication_validation_retains_extensions_zero_price_and_rejects_bad_url_or_tier() {
    let make = |url: &str, tier: &str, gallery: &str| json!([{"uuid":"00000000-0000-4000-8000-000000000001", "title":"t", "description":"d", "submissionTimestamp":1, "files":[], "unknown":{"kept":true}, "apparitions":[{"platformName":"deviantart","state":"unpublished","url":url,"priceIfNotFree":0,"tiers":[tier],"galleries":[gallery]}]}]);
    let good = make("https://example.com", "allowed", "gallery");
    let rows: Publications = serde_json::from_value(good.clone()).unwrap();
    let cfg = Config {
        tiers: vec!["allowed".into()],
        galleries: vec!["gallery".into(), "Art".into()],
        ..Config::default()
    };
    validate_publications(&rows, &cfg).unwrap();
    assert_eq!(rows[0]["unknown"]["kept"], true);
    assert_eq!(rows[0]["apparitions"][0]["priceIfNotFree"], 0);
    for url in [
        "HTTPS://example.com/art/1",
        "http://example.com/art/1",
        "https://example.com/art/1",
    ] {
        let accepted: Publications =
            serde_json::from_value(make(url, "allowed", "gallery")).unwrap();
        validate_publications(&accepted, &cfg).unwrap();
    }
    for url in [
        "A title",
        "",
        "ftp://example.com/art",
        "http://:80/art",
        "http://",
        "https:///art",
        "javascript:alert(1)",
        "file:///tmp/x",
    ] {
        let bad_url: Publications =
            serde_json::from_value(make(url, "allowed", "gallery")).unwrap();
        let validation = validate_publications(&bad_url, &cfg);
        assert!(validation.is_err(), "accepted invalid URL {url}");
        let url_error = validation.unwrap_err().to_string();
        assert!(
            url_error.to_ascii_lowercase().contains("url")
                || url_error.to_ascii_lowercase().contains("http"),
            "{url_error}"
        );
    }
    let obsolete: Publications = serde_json::from_value(json!([{"uuid":"00000000-0000-4000-8000-000000000001","title":"t","description":"d","submissionTimestamp":1,"files":[],"apparitions":[{"platformName":"deviantart","state":"unpublished","tier":"allowed"}]}])).unwrap();
    assert!(
        validate_publications(&obsolete, &cfg)
            .unwrap_err()
            .to_string()
            .contains("obsolete tier")
    );
    for key in [
        "urlElsePublicationName",
        "apparitionTimestampIfDifferentThanSubmission",
    ] {
        let obsolete: Publications = serde_json::from_value(json!([{"uuid":"00000000-0000-4000-8000-000000000001","title":"t","description":"d","submissionTimestamp":1,"files":[],"apparitions":[{"platformName":"deviantart","state":"unpublished",(key):"legacy"}]}])).unwrap();
        assert!(
            validate_publications(&obsolete, &cfg)
                .unwrap_err()
                .to_string()
                .contains(key),
            "accepted {key}"
        );
    }
    let bad_tier: Publications =
        serde_json::from_value(make("https://example.com", "other", "gallery")).unwrap();
    assert!(validate_publications(&bad_tier, &cfg).is_err());
    // "Art" is allowed; "Artwork" only shares its prefix.
    for gallery in ["other", "Artwork"] {
        let bad_gallery: Publications =
            serde_json::from_value(make("https://example.com", "allowed", gallery)).unwrap();
        let error = validate_publications(&bad_gallery, &cfg).unwrap_err();
        assert!(error.to_string().contains("gallery"), "{gallery}: {error}");
    }
}

#[test]
fn paths_use_the_fixed_database_under_data_dir_and_default_to_cwd() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::resolve(Some(dir.path())).unwrap();
    assert_eq!(
        paths.json,
        dir.path().canonicalize().unwrap().join("publications.json")
    );
    assert_eq!(
        Paths::resolve(None).unwrap().json,
        std::env::current_dir().unwrap().join("publications.json")
    );
}

#[test]
fn metadata_requires_complete_title_with_unicode_limit() {
    assert!(validate_metadata("valid", "description").is_ok());
    assert!(validate_metadata("  ", "description").is_err());
    assert!(validate_metadata("Title [[old generation marker]]", "description").is_ok());
    assert!(validate_metadata(&"🦀".repeat(51), "description").is_err());
}

#[test]
fn duplicate_uuids_fail_validation_reads_and_mutations_without_writing() {
    let f = common::Fixture::new();
    let mut twin = common::row(2);
    twin["uuid"] = json!(common::id(1));
    twin["title"] = json!("Other title");
    let rows: Publications = vec![common::row(1), twin];
    let duplicate = format!("duplicate publication uuid {}", common::id(1));
    let error = validate_publications(&rows, &Config::default()).unwrap_err();
    assert!(error.to_string().contains(&duplicate), "{error}");
    f.write(json!(rows));
    let before = fs::read(&f.store.paths().json).unwrap();
    let error = f.store.read().unwrap_err();
    assert!(error.to_string().contains(&duplicate), "{error}");
    let mut called = false;
    assert!(
        f.store
            .mutate(|_| {
                called = true;
                Ok(())
            })
            .is_err()
    );
    assert!(!called);
    assert_eq!(fs::read(&f.store.paths().json).unwrap(), before);
}

#[test]
fn openrouter_key_comes_from_the_local_toml_without_echoing_it_on_error() {
    use publicator::config::openrouter_key;
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(openrouter_key(dir.path()).unwrap(), None);
    let local = dir.path().join("publicator.local.toml");
    fs::write(&local, "[openrouter]\nkey = \"\"\n").unwrap();
    assert_eq!(openrouter_key(dir.path()).unwrap(), None);
    fs::write(&local, "[openrouter]\nkey = \"sk-or-secret\"\n").unwrap();
    assert_eq!(
        openrouter_key(dir.path()).unwrap().as_deref(),
        Some("sk-or-secret")
    );
    fs::write(&local, "[openrouter]\nkey = sk-or-secret\n").unwrap();
    let error = openrouter_key(dir.path()).unwrap_err().to_string();
    assert!(error.contains("publicator.local.toml"), "{error}");
    assert!(!error.contains("sk-or-secret"), "{error}");
}

const SUBSCRIBESTAR_PROFILES: &str = r#"
[[schedule.profiles]]
name = "free_tuesday"
day = "tuesday"
[[schedule.profiles]]
name = "exclusive_thursday"
day = "thursday"
"#;

fn load_subscribestar(section: &str) -> publicator::error::Result<Config> {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("publicator.toml"),
        format!("{section}{SUBSCRIBESTAR_PROFILES}"),
    )
    .unwrap();
    Config::load(dir.path())
}

#[test]
fn subscribestar_is_absent_without_its_table() {
    let config = load_subscribestar("[deviantart]\ntiers = [\"T\"]\n").unwrap();
    assert!(config.subscribestar.is_none());
    assert_eq!(config.tiers, ["T"]);
}

#[test]
fn subscribestar_loads_base_url_tiers_tags_and_profile_tiers() {
    let config = load_subscribestar(
        r#"[subscribestar]
base_url = "https://www.subscribestar.com"
tiers = ["Exclusive Content", "Patreon Time Traveler"]
tags = ["Fantasy", "Fantasyart"]
[subscribestar.profile_tiers]
free_tuesday = []
exclusive_thursday = ["Exclusive Content"]
"#,
    )
    .unwrap();
    assert_eq!(
        config.subscribestar,
        Some(SubscribeStarConfig {
            base_url: "https://www.subscribestar.com".into(),
            tiers: vec!["Exclusive Content".into(), "Patreon Time Traveler".into()],
            tags: vec!["Fantasy".into(), "Fantasyart".into()],
            profile_tiers: [
                ("free_tuesday".to_owned(), vec![]),
                (
                    "exclusive_thursday".to_owned(),
                    vec!["Exclusive Content".to_owned()]
                ),
            ]
            .into(),
            inclusion_start: None,
        })
    );
}

#[test]
fn subscribestar_rejects_bad_settings_naming_the_key() {
    let url = "base_url = \"https://www.subscribestar.com\"\n";
    for (section, needles) in [
        (
            "[subscribestar]\n".to_owned(),
            vec!["[subscribestar].base_url"],
        ),
        (
            "[subscribestar]\nbase_url = \"ftp://host\"\n".to_owned(),
            vec!["[subscribestar].base_url"],
        ),
        (
            "[subscribestar]\nbase_url = 7\n".to_owned(),
            vec!["publicator.toml [subscribestar].base_url"],
        ),
        (
            format!("[subscribestar]\n{url}tiers = [\"\"]\n"),
            vec!["[subscribestar].tiers"],
        ),
        (
            format!("[subscribestar]\n{url}tags = [\"a\", \"a\"]\n"),
            vec!["[subscribestar].tags", "\"a\""],
        ),
        (
            format!("[subscribestar]\n{url}tiers = \"x\"\n"),
            vec!["publicator.toml", "tiers"],
        ),
        (
            format!("[subscribestar]\n{url}[subscribestar.profile_tiers]\nnope = []\n"),
            vec!["[subscribestar.profile_tiers]", "nope"],
        ),
        (
            format!(
                "[subscribestar]\n{url}tiers = [\"A\"]\n[subscribestar.profile_tiers]\nfree_tuesday = [\"B\"]\n"
            ),
            vec!["free_tuesday", "\"B\""],
        ),
        (
            format!(
                "[subscribestar]\n{url}tiers = [\"A\"]\n[subscribestar.profile_tiers]\nfree_tuesday = [\"A\", \"A\"]\n"
            ),
            vec!["free_tuesday", "duplicate \"A\""],
        ),
    ] {
        let error = load_subscribestar(&section).unwrap_err();
        assert!(
            matches!(error, publicator::error::Error::Config(_)),
            "{section}"
        );
        for needle in needles {
            assert!(error.to_string().contains(needle), "{needle} in {error}");
        }
    }
}

fn load_starts(text: &str) -> publicator::error::Result<Config> {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("publicator.toml"),
        format!("[schedule]\ntimezone = \"Europe/Paris\"\n{text}"),
    )
    .unwrap();
    Config::load(dir.path())
}

/// Both platforms' `inclusion_start_date`, in that order.
fn starts(config: &Config) -> (Option<i64>, Option<i64>) {
    (
        config.deviantart_inclusion_start,
        config
            .subscribestar
            .as_ref()
            .and_then(|ss| ss.inclusion_start),
    )
}

#[test]
fn inclusion_start_date_accepts_local_date_time_or_date_in_the_schedule_timezone() {
    let config = load_starts(
        "[deviantart]\ninclusion_start_date = 2026-12-01T00:00:00\n\
         [subscribestar]\nbase_url = \"https://example.test\"\ninclusion_start_date = 2026-12-01\n",
    )
    .unwrap();
    assert_eq!(starts(&config), (Some(1_796_079_600), Some(1_796_079_600)));
    let config =
        load_starts("[deviantart]\n[subscribestar]\nbase_url = \"https://example.test\"\n")
            .unwrap();
    assert_eq!(starts(&config), (None, None));
    assert_eq!(
        starts(&Config::load(tempfile::tempdir().unwrap().path()).unwrap()),
        (None, None)
    );
}

#[test]
fn inclusion_start_date_resolves_daylight_saving_like_schedule_slots() {
    let start = |wall: &str| {
        load_starts(&format!("[deviantart]\ninclusion_start_date = {wall}\n"))
            .unwrap()
            .deviantart_inclusion_start
    };
    // Spring-forward gap: the offset in force just before the change.
    assert_eq!(start("2026-03-29T02:30:00"), Some(1_774_747_800));
    // Repeated hour: the earlier instant.
    assert_eq!(start("2026-10-25T02:30:00"), Some(1_792_888_200));
}

#[test]
fn inclusion_start_date_rejects_any_other_value_naming_the_key() {
    for value in [
        "\"2026-12-01\"",
        "20261201",
        "true",
        "[2026-12-01]",
        "2026-12-01T00:00:00+01:00",
        "00:00:00",
    ] {
        for (table, extra) in [
            ("deviantart", ""),
            ("subscribestar", "base_url = \"https://example.test\"\n"),
        ] {
            let error = load_starts(&format!(
                "[{table}]\n{extra}inclusion_start_date = {value}\n"
            ))
            .unwrap_err();
            assert!(
                matches!(error, publicator::error::Error::Config(_)),
                "{table} {value}: {error}"
            );
            let key = format!("[{table}].inclusion_start_date");
            assert!(error.to_string().contains(&key), "{key} in {error}");
        }
    }
}
