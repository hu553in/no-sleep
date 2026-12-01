use std::collections::HashSet;

use jiff::civil::{Date, DateTime, Time};
use jiff::tz::AmbiguousOffset;
use jiff::{Timestamp, ZonedDateTime};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub struct Alarm {
    #[serde(default)]
    pub id: Uuid,
    pub hour: u32,
    pub minute: u32,
    pub repeats: bool,
    pub enabled: bool,
    /// Local date this alarm last rang at its scheduled time.
    #[schemars(with = "Option<String>", extend("format" = "date"))]
    pub last_fired: Option<Date>,
}

impl Alarm {
    pub fn new(hour: u32, minute: u32, repeats: bool, enabled: bool) -> Self {
        Self {
            id: Uuid::new_v4(),
            hour,
            minute,
            repeats,
            enabled,
            last_fired: None,
        }
    }

    pub fn time(&self) -> String {
        format!("{:02}:{:02}", self.hour, self.minute)
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateAlarm {
    pub id: Uuid,
    #[schemars(range(min = 0, max = 23))]
    pub hour: Option<u32>,
    #[schemars(range(min = 0, max = 59))]
    pub minute: Option<u32>,
    pub repeats: Option<bool>,
    pub enabled: Option<bool>,
}

impl UpdateAlarm {
    pub fn from_editor(
        original: &Alarm,
        hour: u32,
        minute: u32,
        repeats: bool,
        enabled: bool,
    ) -> Self {
        let time_changed = (hour, minute) != (original.hour, original.minute);
        Self {
            id: original.id,
            hour: time_changed.then_some(hour),
            minute: time_changed.then_some(minute),
            repeats: (repeats != original.repeats).then_some(repeats),
            enabled: (enabled != original.enabled).then_some(enabled),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.hour.is_none()
            && self.minute.is_none()
            && self.repeats.is_none()
            && self.enabled.is_none()
    }

    pub fn apply(self, alarm: &mut Alarm) -> Result<(), String> {
        if self.is_empty() {
            return Err("Supply at least one field to update".into());
        }
        let hour = self.hour.unwrap_or(alarm.hour);
        let minute = self.minute.unwrap_or(alarm.minute);
        validate_time(hour, minute)?;
        if (hour, minute) != (alarm.hour, alarm.minute) {
            alarm.hour = hour;
            alarm.minute = minute;
            alarm.last_fired = None;
        }
        alarm.repeats = self.repeats.unwrap_or(alarm.repeats);
        alarm.enabled = self.enabled.unwrap_or(alarm.enabled);
        Ok(())
    }
}

pub fn validate_time(hour: u32, minute: u32) -> Result<(), String> {
    if hour > 23 || minute > 59 {
        return Err("Use a local hour from 0 to 23 and a minute from 0 to 59".into());
    }
    Ok(())
}

pub fn decode_schedule(bytes: &[u8]) -> Result<(Vec<Alarm>, bool), String> {
    let mut alarms: Vec<Alarm> =
        serde_json::from_slice(bytes).map_err(|e| format!("Could not read saved alarms: {e}"))?;
    let mut ids = HashSet::new();
    let mut assigned_ids = false;
    for alarm in &mut alarms {
        validate_time(alarm.hour, alarm.minute)?;
        while alarm.id.is_nil() || !ids.insert(alarm.id) {
            alarm.id = Uuid::new_v4();
            assigned_ids = true;
        }
    }
    Ok((alarms, assigned_ids))
}

// Only the current local minute is eligible. A repeated hour on a clock change
// and two timer ticks in the same minute must not deliver the same alarm twice.
pub fn take_due(alarms: &mut [Alarm], now: DateTime) -> bool {
    let time = (now.hour() as u32, now.minute() as u32);
    let today = Some(now.date());
    let mut due = false;
    for alarm in alarms {
        if alarm.enabled && (alarm.hour, alarm.minute) == time && alarm.last_fired != today {
            alarm.last_fired = today;
            alarm.enabled = alarm.repeats;
            due = true;
        }
    }
    due
}

pub fn next_alarm<'a>(alarms: &'a [Alarm], now: &ZonedDateTime) -> Option<&'a Alarm> {
    let utc_minute = |t: Timestamp| t.as_nanosecond().div_euclid(60_000_000_000);
    let minute = utc_minute(now.timestamp());
    let zone = now.time_zone();
    let upcoming = |t: &Timestamp| utc_minute(*t) >= minute;
    alarms
        .iter()
        .filter(|a| a.enabled)
        .filter_map(|alarm| {
            let time = Time::new(
                alarm.hour.try_into().ok()?,
                alarm.minute.try_into().ok()?,
                0,
                0,
            )
            .ok()?;
            let mut day = now.date();
            loop {
                if alarm.last_fired != Some(day) {
                    let occurrence = zone.to_ambiguous_timestamp(day.to_datetime(time));
                    let next = match occurrence.offset() {
                        AmbiguousOffset::Gap { .. } => None,
                        AmbiguousOffset::Unambiguous { .. } => {
                            occurrence.unambiguous().ok().filter(upcoming)
                        }
                        AmbiguousOffset::Fold { .. } => occurrence
                            .earlier()
                            .ok()
                            .filter(upcoming)
                            .or_else(|| occurrence.later().ok().filter(upcoming)),
                    };
                    if let Some(next) = next {
                        return Some((next, alarm));
                    }
                }
                day = day.tomorrow().ok()?;
            }
        })
        .min_by_key(|(t, _)| *t)
        .map(|(_, alarm)| alarm)
}

#[cfg(test)]
#[path = "../tests/unit/alarm.rs"]
mod tests;
