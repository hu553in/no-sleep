use std::time::Duration;

use objc2_foundation::{NSData, NSDate, NSUserDefaults, ns_string};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub fn continuous_now() -> Duration {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // Darwin's monotonic raw clock includes elapsed time while the Mac is asleep.
    let result = unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC_RAW, &mut time) };
    assert_eq!(result, 0, "macOS continuous clock unavailable");
    Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
}

fn boot_session() -> Option<Uuid> {
    let mut buffer = [0u8; 37];
    let mut size = buffer.len();
    let result = unsafe {
        libc::sysctlbyname(
            c"kern.bootsessionuuid".as_ptr(),
            buffer.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if result != 0 {
        return None;
    }
    Uuid::try_parse_ascii(
        std::ffi::CStr::from_bytes_until_nul(&buffer)
            .ok()?
            .to_bytes(),
    )
    .ok()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct WakeTiming {
    pub delay_secs: u32,
    pub timeout_secs: u32,
}

impl Default for WakeTiming {
    fn default() -> Self {
        Self {
            delay_secs: 180,
            timeout_secs: 90,
        }
    }
}

impl WakeTiming {
    pub const DELAYS: &[u32] = &[0, 60, 180, 300, 900, 1800, 3600];
    pub const TIMEOUTS: &[u32] = &[15, 30, 45, 60, 90, 120];

    pub fn load(prefs: &NSUserDefaults) -> Self {
        prefs
            .dataForKey(ns_string!("wakeTiming"))
            .and_then(|data| serde_json::from_slice::<Self>(&data.to_vec()).ok())
            .filter(|t| {
                Self::DELAYS.contains(&t.delay_secs) && Self::TIMEOUTS.contains(&t.timeout_secs)
            })
            .unwrap_or_default()
    }

    pub fn save(self, prefs: &NSUserDefaults) {
        let data = NSData::with_bytes(&serde_json::to_vec(&self).unwrap());
        unsafe {
            prefs.setObject_forKey(Some(&data), ns_string!("wakeTiming"));
        }
    }

    fn timeout(self) -> Duration {
        Duration::from_secs(self.timeout_secs.into())
    }

    fn cycle(self) -> Duration {
        Duration::from_secs(self.delay_secs.into()) + self.timeout()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct WakeCheck {
    answer_by: Duration,
    #[serde(default)]
    timing: WakeTiming,
}

#[derive(Serialize, Deserialize)]
struct SavedWakeCheck {
    boot: Option<Uuid>,
    check: WakeCheck,
    unix_prompt_at: f64,
}

impl WakeCheck {
    fn phase(self, now: Duration) -> Phase {
        match self.answer_by.saturating_sub(now) {
            Duration::ZERO => Phase::Ringing(Some(self)),
            remaining if remaining <= self.timing.timeout() => Phase::Checking(self),
            _ => Phase::Waiting(self),
        }
    }

    fn store(self, prefs: &NSUserDefaults, boot: Option<Uuid>, now: Duration, unix_now: f64) {
        let remaining = self.answer_by.saturating_sub(now);
        let saved = SavedWakeCheck {
            boot,
            check: self,
            unix_prompt_at: unix_now + remaining.as_secs_f64()
                - self.timing.timeout().as_secs_f64(),
        };
        let data = NSData::with_bytes(&serde_json::to_vec(&saved).unwrap());
        unsafe {
            prefs.setObject_forKey(Some(&data), ns_string!("wakeCheckAt"));
        }
    }

    pub fn remaining_seconds(self, now: Duration) -> u64 {
        self.answer_by.saturating_sub(now).as_secs_f64().ceil() as u64
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Phase {
    Idle,
    UnprotectedRinging,
    Ringing(Option<WakeCheck>),
    Waiting(WakeCheck),
    Checking(WakeCheck),
}

pub fn protection_enabled(prefs: &NSUserDefaults) -> bool {
    !prefs.boolForKey(ns_string!("alarmProtectionDisabled"))
}

impl Phase {
    pub fn load(prefs: &NSUserDefaults, now: Duration) -> Option<Self> {
        if !protection_enabled(prefs) {
            prefs.removeObjectForKey(ns_string!("wakeCheckAt"));
            return None;
        }
        Self::load_at(
            prefs,
            boot_session(),
            now,
            NSDate::now().timeIntervalSince1970(),
        )
    }

    fn load_at(
        prefs: &NSUserDefaults,
        boot: Option<Uuid>,
        now: Duration,
        unix_now: f64,
    ) -> Option<Self> {
        let saved = prefs.objectForKey(ns_string!("wakeCheckAt"))?;
        let (prompt_at, timing) = if let Some(date) = saved.downcast_ref::<NSDate>() {
            (date.timeIntervalSince1970(), WakeTiming::default())
        } else {
            let data = saved.downcast_ref::<NSData>()?;
            let saved: SavedWakeCheck = serde_json::from_slice(&data.to_vec()).ok()?;
            if boot.is_some() && saved.boot == boot {
                return Some(saved.check.phase(now));
            }
            (saved.unix_prompt_at, saved.check.timing)
        };
        let phase = Self::restore(prompt_at - unix_now, now, timing);
        if let Some(check) = phase.check()
            && boot.is_some()
        {
            check.store(prefs, boot, now, unix_now);
        }
        Some(phase)
    }

    pub fn persist_after(self, previous: Self, prefs: &NSUserDefaults, now: Duration) {
        self.persist_after_with_clock(previous, prefs, now, || {
            (boot_session(), NSDate::now().timeIntervalSince1970())
        });
    }

    fn persist_after_with_clock(
        self,
        previous: Self,
        prefs: &NSUserDefaults,
        now: Duration,
        clock: impl FnOnce() -> (Option<Uuid>, f64),
    ) {
        match self.check() {
            None => prefs.removeObjectForKey(ns_string!("wakeCheckAt")),
            Some(check)
                if matches!(previous, Self::Ringing(_)) && previous.check() != Some(check) =>
            {
                let (boot, unix_now) = clock();
                check.store(prefs, boot, now, unix_now);
            }
            Some(_) => {}
        }
    }

    fn restore(seconds_until_prompt: f64, now: Duration, timing: WakeTiming) -> Self {
        let remaining = (seconds_until_prompt + timing.timeout().as_secs_f64())
            .clamp(0., timing.cycle().as_secs_f64());
        let remaining = Duration::try_from_secs_f64(remaining).unwrap_or_default();
        WakeCheck {
            answer_by: now + remaining,
            timing,
        }
        .phase(now)
    }

    fn check(self) -> Option<WakeCheck> {
        match self {
            Self::Idle | Self::UnprotectedRinging => None,
            Self::Ringing(check) => check,
            Self::Waiting(check) | Self::Checking(check) => Some(check),
        }
    }

    pub fn ring(self, protection: bool) -> Self {
        match self {
            Self::Idle if !protection => Self::UnprotectedRinging,
            Self::UnprotectedRinging => self,
            _ => Self::Ringing(self.check()),
        }
    }

    pub fn stop(self, now: Duration, timing: WakeTiming) -> Self {
        match self {
            Self::UnprotectedRinging => Self::Idle,
            Self::Ringing(Some(check)) if now < check.answer_by => check.phase(now),
            Self::Ringing(_) if timing.delay_secs == 0 => Self::Idle,
            Self::Ringing(_) => Self::Waiting(WakeCheck {
                answer_by: now + timing.cycle(),
                timing,
            }),
            other => other.advance(now),
        }
    }

    pub fn advance(self, now: Duration) -> Self {
        match self {
            Self::Waiting(check) | Self::Checking(check) => check.phase(now),
            other => other,
        }
    }

    pub fn confirm(self, now: Duration) -> Self {
        match (self, self.advance(now)) {
            (Self::Checking(_), Self::Checking(_)) => Self::Idle,
            (_, next) => next,
        }
    }

    pub fn is_ringing(self) -> bool {
        matches!(self, Self::Ringing(_) | Self::UnprotectedRinging)
    }

    pub fn protected(self) -> bool {
        matches!(
            self,
            Self::Ringing(_) | Self::Waiting(_) | Self::Checking(_)
        )
    }
}

#[cfg(test)]
#[path = "../tests/unit/wake.rs"]
mod tests;
