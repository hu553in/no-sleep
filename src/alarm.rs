use std::collections::HashSet;

use jiff::civil::{Date, DateTime, Time};
use jiff::tz::AmbiguousOffset;
use jiff::{SignedDuration, Timestamp, ZonedDateTime};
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

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(isize)]
pub enum PreRingLock {
    Off = 0,
    ThirtyMinutes = 1800,
    OneHour = 3600,
    ThreeHours = 10800,
    SixHours = 21600,
    TwelveHours = 43200,
}

impl PreRingLock {
    pub const OPTIONS: [(Self, &'static str); 6] = [
        (Self::Off, "Off"),
        (Self::ThirtyMinutes, "30 min"),
        (Self::OneHour, "1 hr"),
        (Self::ThreeHours, "3 hr"),
        (Self::SixHours, "6 hr"),
        (Self::TwelveHours, "12 hr"),
    ];

    pub fn from_seconds(seconds: isize) -> Option<Self> {
        Self::OPTIONS
            .into_iter()
            .find_map(|(option, _)| (option as isize == seconds).then_some(option))
    }

    pub fn is_locked(self, alarm: &Alarm, now: &ZonedDateTime) -> bool {
        self != Self::Off
            && next_occurrence(alarm, now).is_some_and(|next| {
                next.duration_since(now.timestamp()) <= SignedDuration::from_secs(self as i64)
            })
    }

    pub fn check_change(
        self,
        original: &Alarm,
        candidate: Option<&Alarm>,
        now: &ZonedDateTime,
    ) -> Result<(), String> {
        if self.is_locked(original, now)
            && !candidate.is_some_and(|a| {
                a.enabled && (a.hour, a.minute) == (original.hour, original.minute)
            })
        {
            return Err(format!(
                "The {} alarm is locked until it rings. Only its repeat setting can change.",
                original.time()
            ));
        }
        Ok(())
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

fn next_occurrence(alarm: &Alarm, now: &ZonedDateTime) -> Option<Timestamp> {
    if !alarm.enabled {
        return None;
    }
    let time = Time::new(
        alarm.hour.try_into().ok()?,
        alarm.minute.try_into().ok()?,
        0,
        0,
    )
    .ok()?;
    // Include the current local minute until take_due has delivered it.
    let minute = now
        .timestamp()
        .saturating_sub(SignedDuration::new(
            i64::from(now.second()),
            now.subsec_nanosecond(),
        ))
        .ok()?;
    let zone = now.time_zone();
    let upcoming = |t: &Timestamp| *t >= minute;
    // A clock change just after midnight can repeat part of yesterday.
    let mut day = now.date().yesterday().unwrap_or(now.date());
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
            if next.is_some() {
                return next;
            }
        }
        day = day.tomorrow().ok()?;
    }
}

pub fn next_alarm<'a>(alarms: &'a [Alarm], now: &ZonedDateTime) -> Option<&'a Alarm> {
    alarms
        .iter()
        .filter_map(|alarm| next_occurrence(alarm, now).map(|next| (next, alarm)))
        .min_by_key(|(t, _)| *t)
        .map(|(_, alarm)| alarm)
}

#[cfg(test)]
#[path = "../tests/unit/alarm.rs"]
mod tests;
