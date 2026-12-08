use crate::config::Config;
use crate::error::{Error, Result};
use crate::model::{Publications, effective_schedule, has_delivery_success};
use chrono::{
    DateTime, Datelike, Days, LocalResult, NaiveDateTime, Offset, TimeZone, Utc, Weekday,
};
use chrono_tz::Tz;
use serde_json::Value as JsonValue;
use std::collections::{HashMap, HashSet};
use toml::Value;

const SLOT_HORIZON_WEEKS: usize = 52;

#[derive(Clone, Debug, PartialEq)]
pub struct Profile {
    pub name: String,
    pub weekday: Weekday,
    pub hour: u32,
    pub per_slot: usize,
    pub default_tiers: Vec<String>,
    pub default_galleries: Vec<String>,
    pub default_price: Option<f64>,
}

fn config_error(message: impl Into<String>) -> Error {
    Error::Config(format!("schedule: {}", message.into()))
}

fn int(value: Option<&Value>, default: i64, name: &str) -> Result<i64> {
    match value {
        None => Ok(default),
        Some(v) => v
            .as_integer()
            .ok_or_else(|| config_error(format!("{name} must be an integer"))),
    }
}

fn week_day(value: Option<&Value>) -> Result<Weekday> {
    let name = match value {
        None => "tuesday",
        Some(Value::String(name)) => name,
        Some(_) => return Err(config_error("day must be a weekday name")),
    }
    .to_ascii_lowercase();
    [
        ("monday", Weekday::Mon),
        ("tuesday", Weekday::Tue),
        ("wednesday", Weekday::Wed),
        ("thursday", Weekday::Thu),
        ("friday", Weekday::Fri),
        ("saturday", Weekday::Sat),
        ("sunday", Weekday::Sun),
    ]
    .into_iter()
    .find_map(|(label, day)| (name == label).then_some(day))
    .ok_or_else(|| config_error(format!("day {name:?} is invalid")))
}

pub fn profiles(config: &Config) -> Result<Vec<Profile>> {
    let schedule = &config.schedule;
    let profile_values = match schedule.get("profiles") {
        None => vec![toml::Value::Table(schedule.clone())],
        Some(toml::Value::Array(values)) => values.clone(),
        Some(_) => return Err(config_error("profiles must be an array of tables")),
    };
    if profile_values.is_empty() {
        return Err(config_error("profiles is empty"));
    }
    let mut slots_seen = Vec::new();
    let mut names_seen = Vec::new();
    profile_values
        .iter()
        .enumerate()
        .map(|(index, value)| {
            let table = value
                .as_table()
                .ok_or_else(|| config_error(format!("profile {} must be a table", index + 1)))?;
            let name = profile_name(table)?;
            if names_seen.iter().any(|old| old == &name) {
                return Err(config_error(format!("duplicate profile name {name:?}")));
            }
            names_seen.push(name.clone());
            let (weekday, hour, capacity) = profile_slot(table)?;
            if slots_seen.contains(&(weekday, hour)) {
                return Err(config_error(format!(
                    "profiles collide on day/hour ({weekday}, {hour})"
                )));
            }
            slots_seen.push((weekday, hour));
            let default_tiers = profile_tiers(table, config, &name)?;
            let default_galleries = profile_galleries(table, config, &name)?;
            let default_price = profile_price(table)?;
            Ok(Profile {
                name,
                weekday,
                hour,
                per_slot: capacity,
                default_tiers,
                default_galleries,
                default_price,
            })
        })
        .collect()
}

fn profile_name(table: &toml::Table) -> Result<String> {
    if let Some(freq) = table.get("frequency")
        && freq.as_str() != Some("weekly")
    {
        return Err(config_error("frequency must be 'weekly'"));
    }
    let name = match table.get("name") {
        None => "default".to_owned(),
        Some(Value::String(name)) => name.clone(),
        Some(_) => return Err(config_error("profile name must be a string")),
    };
    if name.trim().is_empty() {
        return Err(config_error("profile name must not be empty"));
    }
    Ok(name)
}

fn profile_slot(table: &toml::Table) -> Result<(Weekday, u32, usize)> {
    let weekday = week_day(table.get("day"))?;
    let hour = int(table.get("hour"), 20, "hour")?;
    if !(0..=23).contains(&hour) {
        return Err(config_error(format!("hour must be 0..=23, got {hour}")));
    }
    let capacity = int(table.get("per_slot"), 2, "per_slot")?;
    if capacity < 1 {
        return Err(config_error(format!(
            "per_slot must be >= 1, got {capacity}"
        )));
    }
    Ok((weekday, hour as u32, capacity as usize))
}

fn profile_tiers(table: &toml::Table, config: &Config, name: &str) -> Result<Vec<String>> {
    let default_tiers = match table.get("default_tiers") {
        None => vec![],
        Some(Value::Array(values)) => values
            .iter()
            .map(|v| {
                v.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| config_error("default_tiers must contain only strings"))
            })
            .collect::<Result<Vec<_>>>()?,
        Some(_) => return Err(config_error("default_tiers must be an array of tier names")),
    };
    if let Some(tier) = default_tiers
        .iter()
        .find(|tier| !config.tiers.contains(tier))
    {
        return Err(config_error(format!(
            "profile {name:?} has unconfigured default tier {tier:?}"
        )));
    }
    Ok(default_tiers)
}

fn profile_galleries(table: &toml::Table, config: &Config, name: &str) -> Result<Vec<String>> {
    let default_galleries = match table.get("default_galleries") {
        None => vec![],
        Some(Value::Array(values)) => values
            .iter()
            .map(|v| {
                v.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| config_error("default_galleries must contain only strings"))
            })
            .collect::<Result<Vec<_>>>()?,
        Some(_) => {
            return Err(config_error(
                "default_galleries must be an array of gallery names",
            ));
        }
    };
    if let Some(gallery) = default_galleries
        .iter()
        .find(|gallery| !config.galleries.contains(gallery))
    {
        return Err(config_error(format!(
            "profile {name:?} has unconfigured default gallery {gallery:?}"
        )));
    }
    Ok(default_galleries)
}

fn profile_price(table: &toml::Table) -> Result<Option<f64>> {
    Ok(match table.get("default_price") {
        None => None,
        Some(v) => {
            let price = v
                .as_float()
                .or_else(|| v.as_integer().map(|n| n as f64))
                .ok_or_else(|| config_error("default_price must be a finite nonnegative number"))?;
            if !price.is_finite() || price < 0.0 {
                return Err(config_error(
                    "default_price must be a finite nonnegative number",
                ));
            }
            Some(price)
        }
    })
}

pub(crate) fn resolve_naive(naive: NaiveDateTime, zone: Tz) -> Result<i64> {
    match zone.from_local_datetime(&naive) {
        LocalResult::Single(value) => Ok(value.timestamp()),
        LocalResult::Ambiguous(a, b) => Ok(a.timestamp().min(b.timestamp())),
        LocalResult::None => {
            // The wall time is in a spring-forward gap. Resolve it with the offset
            // immediately before the transition, matching zoneinfo fold=0.
            for minutes in 1..=48 * 60 {
                let prior = naive
                    .checked_sub_signed(chrono::Duration::minutes(minutes))
                    .ok_or_else(|| config_error("wall-clock gap search overflow"))?;
                if let LocalResult::Single(value) = zone.from_local_datetime(&prior) {
                    let offset = value.offset().fix().local_minus_utc();
                    return Ok(naive.and_utc().timestamp() - i64::from(offset));
                }
            }
            Err(config_error(
                "could not find pre-transition offset within 48 hours",
            ))
        }
    }
}

pub fn resolve_wall_clock(input: &str, zone: Tz) -> Result<i64> {
    let naive = NaiveDateTime::parse_from_str(input, "%Y-%m-%dT%H:%M")
        .or_else(|_| NaiveDateTime::parse_from_str(input, "%Y-%m-%dT%H:%M:%S"))
        .ok()
        .or_else(|| {
            DateTime::parse_from_rfc3339(input)
                .ok()
                .map(|v| v.naive_local())
        })
        .or_else(|| {
            DateTime::parse_from_str(input, "%Y-%m-%dT%H:%M%:z")
                .ok()
                .map(|v| v.naive_local())
        })
        .or_else(|| {
            DateTime::parse_from_str(input, "%Y-%m-%dT%H:%M:%S%:z")
                .ok()
                .map(|v| v.naive_local())
        })
        .ok_or_else(|| config_error(format!("invalid wall-clock {input:?}")))?;
    resolve_naive(naive, zone)
}

pub fn slots(profile: &Profile, zone: Tz, now: i64) -> Result<Vec<i64>> {
    if profile.hour > 23 || profile.per_slot == 0 {
        return Err(config_error("invalid profile hour or capacity"));
    }
    let current = DateTime::<Utc>::from_timestamp(now, 0)
        .ok_or_else(|| config_error("now is outside supported timestamp range"))?;
    let today = current.with_timezone(&zone).date_naive();
    let days_ahead = (i64::from(profile.weekday.num_days_from_monday())
        - i64::from(today.weekday().num_days_from_monday()))
    .rem_euclid(7) as u64;
    let mut day = today
        .checked_add_days(Days::new(days_ahead))
        .ok_or_else(|| config_error("slot date overflow"))?;
    let local = day.and_hms_opt(profile.hour, 0, 0).unwrap();
    if resolve_naive(local, zone)? <= now {
        day = day
            .checked_add_days(Days::new(7))
            .ok_or_else(|| config_error("slot date overflow"))?;
    }
    weekly_slots(profile, zone, day)
}

fn weekly_slots(profile: &Profile, zone: Tz, mut day: chrono::NaiveDate) -> Result<Vec<i64>> {
    let mut output = Vec::with_capacity(SLOT_HORIZON_WEEKS);
    for _ in 0..SLOT_HORIZON_WEEKS {
        output.push(resolve_naive(
            day.and_hms_opt(profile.hour, 0, 0).unwrap(),
            zone,
        )?);
        day = day
            .checked_add_days(Days::new(7))
            .ok_or_else(|| config_error("slot date overflow"))?;
    }
    Ok(output)
}

pub fn timezone(config: &Config) -> Result<Tz> {
    let name = match config.schedule.get("timezone") {
        None => "Europe/Paris",
        Some(Value::String(name)) => name,
        Some(_) => return Err(config_error("timezone must be an IANA timezone name")),
    };
    name.parse()
        .map_err(|_| config_error(format!("unknown timezone {name:?}")))
}

/// Manually pinned, partially delivered or `held` rows keep their date and hold capacity.
fn is_reserved(row: &JsonValue, held: &HashSet<String>) -> bool {
    row.get("scheduleIsManual").and_then(JsonValue::as_bool) == Some(true)
        || has_delivery_success(row)
        || row
            .get("uuid")
            .and_then(JsonValue::as_str)
            .is_some_and(|uuid| held.contains(uuid))
}

/// Whether `row` holds its place before its slot's queue members: it is reserved or names an
/// unknown profile. `repack` fills these places first, in stored order.
pub fn holds_reserved_place(
    row: &JsonValue,
    all_profiles: &[Profile],
    held: &HashSet<String>,
) -> bool {
    is_reserved(row, held)
        || row
            .get("scheduleProfile")
            .and_then(JsonValue::as_str)
            .is_some_and(|name| !all_profiles.iter().any(|profile| profile.name == name))
}

/// How many reserved or unknown-profile rows each timestamp holds: the places `repack` fills first.
fn reserved_occupancy(
    rows: &[JsonValue],
    all_profiles: &[Profile],
    held: &HashSet<String>,
) -> HashMap<i64, usize> {
    let mut occupancy = HashMap::new();
    for row in rows
        .iter()
        .filter(|row| holds_reserved_place(row, all_profiles, held))
    {
        if let Some(ts) = effective_schedule(row) {
            *occupancy.entry(ts).or_insert(0) += 1;
        }
    }
    occupancy
}

/// Moves every unreserved row to the first free slot of its profile; `held` names rows whose
/// send is in flight or unresolved.
pub fn repack(
    rows: &mut Publications,
    config: &Config,
    now: i64,
    held: &HashSet<String>,
) -> Result<()> {
    let all_profiles = profiles(config)?;
    let zone = timezone(config)?;
    let profile_slots: Vec<_> = all_profiles
        .iter()
        .map(|profile| Ok((profile, slots(profile, zone, now)?)))
        .collect::<Result<_>>()?;
    let fallback = all_profiles
        .first()
        .ok_or_else(|| config_error("profiles is empty"))?;
    let mut occupancy = reserved_occupancy(rows, &all_profiles, held);
    for row in rows.iter_mut().filter(|row| !is_reserved(row, held)) {
        let requested = row.get("scheduleProfile").and_then(JsonValue::as_str);
        let profile = requested.and_then(|name| {
            profile_slots
                .iter()
                .find(|(profile, _)| profile.name == name)
        });
        let Some((profile, available)) = profile.or_else(|| {
            if requested.is_none() {
                profile_slots.iter().find(|(p, _)| p.name == fallback.name)
            } else {
                None
            }
        }) else {
            continue;
        };
        if requested.is_none() {
            row["scheduleProfile"] = JsonValue::String(profile.name.clone());
        }
        row["scheduleIsManual"] = JsonValue::Bool(false);
        // Overwritten in place, not removed and re-added, so the key keeps its position.
        if let Some(ts) = available
            .iter()
            .find(|ts| occupancy.get(ts).copied().unwrap_or(0) < profile.per_slot)
        {
            row["apparitionTimestampIfDifferentThanSubmission"] = JsonValue::from(*ts);
            *occupancy.entry(*ts).or_insert(0) += 1;
        } else {
            row.as_object_mut()
                .unwrap()
                .shift_remove("apparitionTimestampIfDifferentThanSubmission");
        }
    }
    Ok(())
}

/// Where a move puts a publication: a place (0-based) in one of `slots(profile, ..)`, or a
/// calendar day in the schedule timezone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MoveTarget {
    Place {
        profile: String,
        slot: i64,
        place: usize,
    },
    Day(chrono::NaiveDate),
}

pub(crate) fn position_of(rows: &[JsonValue], uuid: &str) -> Result<usize> {
    rows.iter()
        .position(|row| row.get("uuid").and_then(JsonValue::as_str) == Some(uuid))
        .ok_or_else(|| Error::NotFound(uuid.to_owned()))
}

fn is_locked(row: &JsonValue) -> bool {
    row.get("scheduleIsManual").and_then(JsonValue::as_bool) == Some(true)
}

fn planned(row: &JsonValue) -> Option<i64> {
    row.get("apparitionTimestampIfDifferentThanSubmission")
        .and_then(JsonValue::as_i64)
}

/// A member of `profile`'s queue; a row without a profile belongs to `fallback`'s.
fn in_queue(row: &JsonValue, profile: &str, fallback: &str, held: &HashSet<String>) -> bool {
    !is_reserved(row, held)
        && row
            .get("scheduleProfile")
            .and_then(JsonValue::as_str)
            .unwrap_or(fallback)
            == profile
}

/// Moves the publication `uuid` to `target`, then repacks; `held` is as for `repack`. A locked
/// publication stays locked at its new date, even over capacity.
pub fn move_publication(
    rows: &mut Publications,
    uuid: &str,
    target: &MoveTarget,
    config: &Config,
    now: i64,
    held: &HashSet<String>,
) -> Result<()> {
    let index = position_of(rows, uuid)?;
    match target {
        MoveTarget::Day(day) => move_to_day(&mut rows[index], *day, timezone(config)?, now)?,
        MoveTarget::Place {
            profile,
            slot,
            place,
        } => {
            check_place(config, profile, *slot, *place, now)?;
            if !is_locked(&rows[index]) {
                return move_to_place(rows, index, profile, (*slot, *place), config, now, held);
            }
            rows[index]["scheduleProfile"] = JsonValue::from(profile.as_str());
            rows[index]["apparitionTimestampIfDifferentThanSubmission"] = JsonValue::from(*slot);
        }
    }
    repack(rows, config, now, held)
}

fn check_place(config: &Config, name: &str, slot: i64, place: usize, now: i64) -> Result<()> {
    let profile = profiles(config)?
        .into_iter()
        .find(|profile| profile.name == name)
        .ok_or_else(|| Error::Validation(format!("unknown schedule profile {name:?}")))?;
    if !slots(&profile, timezone(config)?, now)?.contains(&slot) {
        return Err(Error::Validation(format!(
            "{slot} is not an upcoming slot of {name:?}"
        )));
    }
    if place >= profile.per_slot {
        return Err(Error::Validation(format!(
            "{name:?} has {} places per slot",
            profile.per_slot
        )));
    }
    Ok(())
}

/// A custom locked date on `day` at the row's current planned time of day.
fn move_to_day(row: &mut JsonValue, day: chrono::NaiveDate, zone: Tz, now: i64) -> Result<()> {
    let current = effective_schedule(row)
        .and_then(|ts| DateTime::<Utc>::from_timestamp(ts, 0))
        .ok_or_else(|| Error::Validation("publication has no planned time".into()))?;
    let ts = resolve_naive(day.and_time(current.with_timezone(&zone).time()), zone)?;
    if ts <= now {
        return Err(Error::Validation(
            "a publication cannot be moved into the past".into(),
        ));
    }
    row["apparitionTimestampIfDifferentThanSubmission"] = JsonValue::from(ts);
    row["scheduleIsManual"] = JsonValue::Bool(true);
    Ok(())
}

/// Puts the unlocked `rows[index]` before the first `profile` queue member at or after `at`
/// (slot, place) in the layout without it, and locks it on the slot if packing pulls it earlier.
fn move_to_place(
    rows: &mut Publications,
    index: usize,
    profile: &str,
    at: (i64, usize),
    config: &Config,
    now: i64,
    held: &HashSet<String>,
) -> Result<()> {
    let uuid = rows[index]["uuid"].clone();
    let mut layout = rows.clone();
    layout.remove(index);
    repack(&mut layout, config, now, held)?;
    let occupancy = reserved_occupancy(&layout, &profiles(config)?, held);
    let mut members: HashMap<i64, usize> = HashMap::new();
    // Repacking wrote every member's profile, so no fallback applies.
    let before = layout.iter().position(|row| {
        // A member with no date sorts after every position.
        in_queue(row, profile, profile, held)
            && planned(row).is_none_or(|date| {
                let count = members.entry(date).or_insert(0);
                let place = occupancy.get(&date).copied().unwrap_or(0) + *count;
                *count += 1;
                (date, place) >= at
            })
    });
    let mut row = rows.remove(index);
    row["scheduleProfile"] = JsonValue::from(profile);
    rows.insert(before.unwrap_or(rows.len()), row);
    repack(rows, config, now, held)?;
    let row = rows
        .iter_mut()
        .find(|row| row["uuid"] == uuid)
        .expect("the moved row stays in rows");
    if planned(row).is_some_and(|date| date < at.0) {
        row["apparitionTimestampIfDifferentThanSubmission"] = JsonValue::from(at.0);
        row["scheduleIsManual"] = JsonValue::Bool(true);
        repack(rows, config, now, held)?;
    }
    Ok(())
}

/// Moves the row just after the last other member of `profile`'s queue, if one follows it.
pub fn to_queue_end(
    rows: &mut Publications,
    uuid: &str,
    profile: &str,
    config: &Config,
    held: &HashSet<String>,
) -> Result<()> {
    let index = position_of(rows, uuid)?;
    let all_profiles = profiles(config)?;
    let fallback = all_profiles
        .first()
        .ok_or_else(|| config_error("profiles is empty"))?;
    let last = rows
        .iter()
        .rposition(|row| in_queue(row, profile, &fallback.name, held));
    if let Some(last) = last.filter(|last| *last > index) {
        let row = rows.remove(index);
        rows.insert(last, row);
    }
    Ok(())
}

/// Clears the lock and puts the row back in its profile's queue before the first member dated
/// at or after it. A row of an unknown profile only loses its lock; the caller repacks.
pub fn unlock(
    rows: &mut Publications,
    uuid: &str,
    config: &Config,
    held: &HashSet<String>,
) -> Result<()> {
    let index = position_of(rows, uuid)?;
    if !is_locked(&rows[index]) {
        return Ok(());
    }
    rows[index]["scheduleIsManual"] = JsonValue::Bool(false);
    let all_profiles = profiles(config)?;
    let fallback = all_profiles
        .first()
        .ok_or_else(|| config_error("profiles is empty"))?;
    let profile = rows[index]
        .get("scheduleProfile")
        .and_then(JsonValue::as_str)
        .unwrap_or(&fallback.name)
        .to_owned();
    if !all_profiles.iter().any(|known| known.name == profile) {
        return Ok(());
    }
    let row = rows.remove(index);
    let date = planned(&row);
    let before = rows.iter().position(|other| {
        in_queue(other, &profile, &fallback.name, held)
            && date.is_some_and(|date| planned(other).is_none_or(|other| other >= date))
    });
    rows.insert(before.unwrap_or(rows.len()), row);
    Ok(())
}
