use crate::error::{Error, Result};
use crate::model::Publications;
use openssl::hash::{Hasher, MessageDigest};
use pcre2::bytes::{Regex, RegexBuilder};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct Paths {
    pub data_dir: PathBuf,
    pub json: PathBuf,
}
impl Paths {
    pub fn resolve(data_dir: Option<&Path>, json: Option<&Path>) -> Result<Self> {
        let data_dir = match data_dir {
            Some(p) => p.to_path_buf(),
            None => std::env::current_dir()?,
        };
        let data_dir = if data_dir.is_absolute() {
            data_dir
        } else {
            std::env::current_dir()?.join(data_dir)
        };
        let json = json.unwrap_or(Path::new("publications.json"));
        let json = if json.is_absolute() {
            json.to_path_buf()
        } else {
            data_dir.join(json)
        };
        let json = resolve_database_path(json)?;
        Ok(Self { data_dir, json })
    }
}

fn resolve_database_path(json: PathBuf) -> Result<PathBuf> {
    Ok(match std::fs::canonicalize(&json) {
        Ok(target) => target,
        Err(error) => {
            if std::fs::symlink_metadata(&json).is_ok() {
                return Err(error.into());
            }
            let parent = json.parent().unwrap_or_else(|| Path::new("."));
            match std::fs::canonicalize(parent) {
                Ok(parent) => parent.join(json.file_name().ok_or_else(|| {
                    Error::Config("publication database path has no filename".into())
                })?),
                Err(parent_error) if parent_error.kind() == std::io::ErrorKind::NotFound => json,
                Err(parent_error) => return Err(parent_error.into()),
            }
        }
    })
}
#[derive(Clone, Debug, Default)]
pub struct Config {
    pub tiers: Vec<String>,
    pub galleries: Vec<String>,
    pub publicable: Vec<String>,
    pub tags: Option<String>,
    pub schedule: toml::Table,
    pub prompts: Option<PromptConfig>,
    pub headless: bool,
    pub subscribestar: Option<SubscribeStarConfig>,
    /// `[deviantart].inclusion_start_date` as an instant; earlier publications are not owed.
    pub deviantart_inclusion_start: Option<i64>,
}
#[derive(Clone, Debug, PartialEq)]
pub struct SubscribeStarConfig {
    pub base_url: String,
    pub tiers: Vec<String>,
    pub tags: Vec<String>,
    /// Tiers per `[schedule]` profile; an empty list means Public Post.
    pub profile_tiers: BTreeMap<String, Vec<String>>,
    /// `[subscribestar].inclusion_start_date` as an instant; earlier publications are not owed.
    pub inclusion_start: Option<i64>,
}
#[derive(Deserialize)]
struct RawSubscribeStar {
    base_url: Option<toml::Value>,
    #[serde(default)]
    tiers: Vec<String>,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    profile_tiers: BTreeMap<String, Vec<String>>,
    inclusion_start_date: Option<toml::Value>,
}
#[derive(Clone, Debug)]
pub struct PromptConfig {
    pub repo: String,
    pub filename: String,
    pub version_hash: String,
}
pub struct PromptGrammar {
    pattern: Regex,
    digest: MessageDigest,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageIdentity {
    pub version: String,
    pub lineage: Option<String>,
}

impl Config {
    pub fn load(data_dir: &Path) -> Result<Self> {
        let path = data_dir.join("publicator.toml");
        let text = match std::fs::read_to_string(&path) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e.into()),
        };
        #[derive(Deserialize, Default)]
        struct Raw {
            #[serde(default)]
            publicable: Vec<String>,
            tags: Option<String>,
            #[serde(default)]
            schedule: toml::Table,
            #[serde(default)]
            deviantart: Da,
            prompts: Option<toml::Table>,
            #[serde(default)]
            browser: Browser,
            subscribestar: Option<RawSubscribeStar>,
        }
        #[derive(Deserialize, Default)]
        struct Browser {
            #[serde(default)]
            headless: bool,
        }
        #[derive(Deserialize, Default)]
        struct Da {
            #[serde(default)]
            tiers: Vec<String>,
            #[serde(default)]
            galleries: Vec<String>,
            inclusion_start_date: Option<toml::Value>,
        }
        let raw: Raw =
            toml::from_str(&text).map_err(|e| Error::Config(format!("{}: {e}", path.display())))?;
        let prompts = raw
            .prompts
            .filter(|table| !table.is_empty())
            .map(|table| {
                let required = |key: &str| {
                    table
                        .get(key)
                        .and_then(toml::Value::as_str)
                        .filter(|value| !value.is_empty())
                        .map(str::to_owned)
                        .ok_or_else(|| {
                            Error::Config(format!(
                                "publicator.toml [prompts].{key}: missing or invalid string"
                            ))
                        })
                };
                Ok::<PromptConfig, Error>(PromptConfig {
                    repo: required("repo")?,
                    filename: required("filename")?,
                    version_hash: required("version_hash")?,
                })
            })
            .transpose()?;
        if let Some(ref p) = prompts {
            PromptGrammar::compile(p)?;
        }
        Self {
            tiers: raw.deviantart.tiers,
            galleries: raw.deviantart.galleries,
            publicable: raw.publicable,
            tags: raw.tags,
            schedule: raw.schedule,
            prompts,
            headless: raw.browser.headless,
            subscribestar: None,
            deviantart_inclusion_start: None,
        }
        .with_platforms(raw.deviantart.inclusion_start_date, raw.subscribestar)
    }
    fn with_platforms(
        mut self,
        deviantart_start: Option<toml::Value>,
        subscribestar: Option<RawSubscribeStar>,
    ) -> Result<Self> {
        // The allocator's own validators, so every command rejects a bad [schedule] up front.
        let profiles = crate::scheduling::profiles(&self)?;
        let zone = crate::scheduling::timezone(&self)?;
        self.deviantart_inclusion_start = inclusion_start("deviantart", deviantart_start, zone)?;
        self.subscribestar = subscribestar
            .map(|ss| ss.validate(&profiles, zone))
            .transpose()?;
        Ok(self)
    }
}
/// `[table].inclusion_start_date`: a TOML local date-time, or a local date meaning midnight,
/// resolved in `[schedule].timezone` exactly like schedule slots.
fn inclusion_start(
    table: &str,
    value: Option<toml::Value>,
    zone: chrono_tz::Tz,
) -> Result<Option<i64>> {
    let Some(value) = value else {
        return Ok(None);
    };
    let invalid = || {
        Error::Config(format!(
            "publicator.toml [{table}].inclusion_start_date: not a local date-time or local date"
        ))
    };
    let toml::Value::Datetime(datetime) = value else {
        return Err(invalid());
    };
    let (Some(date), None) = (datetime.date, datetime.offset) else {
        return Err(invalid());
    };
    let (hour, minute, second) = datetime
        .time
        .map_or((0, 0, 0), |time| (time.hour, time.minute, time.second));
    let naive =
        chrono::NaiveDate::from_ymd_opt(date.year.into(), date.month.into(), date.day.into())
            .and_then(|day| day.and_hms_opt(hour.into(), minute.into(), second.into()))
            .ok_or_else(invalid)?;
    crate::scheduling::resolve_naive(naive, zone).map(Some)
}
impl RawSubscribeStar {
    fn validate(
        self,
        profiles: &[crate::scheduling::Profile],
        zone: chrono_tz::Tz,
    ) -> Result<SubscribeStarConfig> {
        let base_url = self
            .base_url
            .as_ref()
            .and_then(toml::Value::as_str)
            .filter(|url| valid_apparition_url(url))
            .ok_or_else(|| {
                Error::Config(
                    "publicator.toml [subscribestar].base_url: missing or not an HTTP(S) URL with a host"
                        .into(),
                )
            })?
            .to_owned();
        distinct_names("[subscribestar].tiers", &self.tiers)?;
        distinct_names("[subscribestar].tags", &self.tags)?;
        for (profile, tiers) in &self.profile_tiers {
            let key = format!("[subscribestar.profile_tiers] {profile:?}");
            if !profiles.iter().any(|p| &p.name == profile) {
                return Err(Error::Config(format!(
                    "publicator.toml {key}: not a [schedule] profile"
                )));
            }
            if let Some(tier) = tiers.iter().find(|tier| !self.tiers.contains(tier)) {
                return Err(Error::Config(format!(
                    "publicator.toml {key}: unconfigured tier {tier:?}"
                )));
            }
            distinct_names(&key, tiers)?;
        }
        Ok(SubscribeStarConfig {
            base_url,
            tiers: self.tiers,
            tags: self.tags,
            profile_tiers: self.profile_tiers,
            inclusion_start: inclusion_start("subscribestar", self.inclusion_start_date, zone)?,
        })
    }
}
fn distinct_names(key: &str, names: &[String]) -> Result<()> {
    for (index, name) in names.iter().enumerate() {
        if name.trim().is_empty() {
            return Err(Error::Config(format!(
                "publicator.toml {key}: empty name {name:?}"
            )));
        }
        if names[..index].contains(name) {
            return Err(Error::Config(format!(
                "publicator.toml {key}: duplicate {name:?}"
            )));
        }
    }
    Ok(())
}
/// `[openrouter].key` from the untracked `publicator.local.toml`; kept out of `Config` so it never reaches `Debug` output.
pub fn openrouter_key(data_dir: &Path) -> Result<Option<String>> {
    let path = data_dir.join("publicator.local.toml");
    let text = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    #[derive(Deserialize, Default)]
    struct Raw {
        #[serde(default)]
        openrouter: OpenRouter,
    }
    #[derive(Deserialize, Default)]
    struct OpenRouter {
        key: Option<String>,
    }
    let raw: Raw = toml::from_str(&text)
        .map_err(|e| Error::Config(format!("{}: {}", path.display(), e.message())))?;
    Ok(raw.openrouter.key.filter(|key| !key.is_empty()))
}
impl PromptGrammar {
    pub fn compile(config: &PromptConfig) -> Result<Self> {
        let pattern = RegexBuilder::new()
            .utf(true)
            .ucp(true)
            .build(&format!(r"\A(?:{})", config.filename))
            .map_err(|e| Error::Config(format!("publicator.toml [prompts].filename: {e}")))?;
        if !pattern
            .capture_names()
            .iter()
            .any(|n| n.as_deref() == Some("version"))
        {
            return Err(Error::Config("publicator.toml [prompts].filename: missing required (?P<version>...) capture group".into()));
        }
        let digest_name = match config.version_hash.as_str() {
            "blake2b" => "BLAKE2B-512".to_owned(),
            "blake2s" => "BLAKE2S-256".to_owned(),
            name if name.starts_with("sha3_") => name.replace('_', "-"),
            name => name.to_owned(),
        };
        let digest = MessageDigest::from_name(&digest_name).ok_or_else(|| {
            Error::Config(format!(
                "publicator.toml [prompts].version_hash: unsupported digest {:?}",
                config.version_hash
            ))
        })?;
        Ok(Self { pattern, digest })
    }
    pub fn identity(&self, basename: &str) -> Result<Option<ImageIdentity>> {
        let Some(c) = self
            .pattern
            .captures(basename.as_bytes())
            .map_err(|e| Error::Config(e.to_string()))?
        else {
            return Ok(None);
        };
        let Some(v) = c.name("version") else {
            return Ok(None);
        };
        Ok(Some(ImageIdentity {
            version: String::from_utf8_lossy(v.as_bytes()).into_owned(),
            lineage: c
                .name("lineage")
                .map(|m| String::from_utf8_lossy(m.as_bytes()).into_owned())
                .filter(|lineage| !lineage.is_empty()),
        }))
    }
    pub fn digest(&self, bytes: &[u8]) -> Result<String> {
        let mut h = Hasher::new(self.digest).map_err(|e| Error::Config(e.to_string()))?;
        h.update(bytes).map_err(|e| Error::Config(e.to_string()))?;
        Ok(h.finish()
            .map_err(|e| Error::Config(e.to_string()))?
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect())
    }
}
pub fn validate_publications(rows: &Publications, config: &Config) -> Result<()> {
    let schema: serde_json::Value =
        serde_json::from_str(include_str!("../assets/publicationsSchema.json"))?;
    let validator = jsonschema::validator_for(&schema).map_err(|e| Error::Config(e.to_string()))?;
    validate_publications_with(rows, config, &validator)
}

pub(crate) fn validate_publications_with(
    rows: &Publications,
    config: &Config,
    validator: &jsonschema::Validator,
) -> Result<()> {
    let mut seen = std::collections::HashSet::new();
    for row in rows {
        let id = row.get("uuid").and_then(serde_json::Value::as_str);
        if let Some(id) = id
            && !seen.insert(id)
        {
            return Err(Error::Validation(format!(
                "duplicate publication uuid {id}"
            )));
        }
        let uuid = id.unwrap_or("publication");
        for a in row
            .get("apparitions")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
        {
            validate_apparition(a, uuid, config)?;
        }
    }
    if let Some(e) = validator
        .iter_errors(&serde_json::Value::Array(rows.clone()))
        .next()
    {
        return Err(Error::Validation(e.to_string()));
    }
    Ok(())
}

fn validate_apparition(a: &serde_json::Value, uuid: &str, config: &Config) -> Result<()> {
    for key in [
        "urlElsePublicationName",
        "apparitionTimestampIfDifferentThanSubmission",
        "tier",
    ] {
        if a.get(key).is_some() {
            return Err(Error::Validation(format!("{uuid}: obsolete {key}")));
        }
    }
    if let Some(url) = a.get("url").and_then(serde_json::Value::as_str)
        && !valid_apparition_url(url)
    {
        return Err(Error::Validation(format!(
            "{uuid}: apparition url must be an HTTP(S) URL with a host"
        )));
    }
    if a.get("platformName").and_then(serde_json::Value::as_str) == Some("deviantart") {
        for (key, allowed) in [("tiers", &config.tiers), ("galleries", &config.galleries)] {
            validate_allowed_options(a, uuid, key, allowed)?;
        }
    }
    Ok(())
}

fn valid_apparition_url(url: &str) -> bool {
    let valid_authority = url
        .split_once("://")
        .is_some_and(|(_, authority)| !authority.starts_with('/') && !authority.starts_with('\\'));
    valid_authority
        && url::Url::parse(url)
            .is_ok_and(|u| matches!(u.scheme(), "http" | "https") && u.host_str().is_some())
}

fn validate_allowed_options(
    a: &serde_json::Value,
    uuid: &str,
    key: &str,
    allowed: &[String],
) -> Result<()> {
    for v in a
        .get(key)
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_str)
    {
        if !allowed.iter().any(|x| x == v) {
            let label = if key == "galleries" {
                "gallery"
            } else {
                "tier"
            };
            return Err(Error::Validation(format!(
                "{uuid}: {label} {v:?} not in publicator.toml"
            )));
        }
    }
    Ok(())
}
