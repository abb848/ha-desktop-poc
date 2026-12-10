//! Built-in notifications module.
//!
//! The engine does the I/O (HA connection, ui process); this crate decides what happens to
//! each notification and shows native OS notifications. In phase 4 it is ported to the plugin
//! API so it uses the same interface as plugins.

pub mod native;
pub mod plugin;
pub mod popup;

use std::collections::{HashSet, VecDeque};

use chrono::{DateTime, Duration, Local, NaiveTime, TimeZone, Utc};
use ipc::{NotificationStyle, PauseChoice};
use serde::{Deserialize, Serialize};

/// How many notification ids are remembered for de-duplication (HA resends until acked).
const SEEN_CAP: usize = 1000;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NotificationSettings {
    pub style: NotificationStyle,
    pub popup_take_focus: bool,
    pub popup_always_on_top: bool,
    /// Seconds each popup notification stays before closing itself; 0 = until closed.
    pub popup_seconds: u32,
    pub paused: Option<Pause>,
}

/// Upper limit for `popup_seconds` (one hour).
pub const POPUP_SECONDS_MAX: u32 = 3600;

impl Default for NotificationSettings {
    fn default() -> Self {
        Self {
            style: NotificationStyle::Native,
            popup_take_focus: false,
            popup_always_on_top: false,
            popup_seconds: 0,
            paused: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Pause {
    Until { until: DateTime<Utc> },
    UntilResumed,
}

impl Pause {
    /// "Until tomorrow" means until the next local midnight.
    pub fn from_choice(choice: PauseChoice, now: DateTime<Local>) -> Pause {
        match choice {
            PauseChoice::OneHour => Pause::Until { until: (now + Duration::hours(1)).with_timezone(&Utc) },
            PauseChoice::UntilTomorrow => {
                let tomorrow = now.date_naive().succ_opt().expect("date in range");
                let midnight = tomorrow.and_time(NaiveTime::MIN);
                let local = Local.from_local_datetime(&midnight).earliest().unwrap_or(now + Duration::days(1));
                Pause::Until { until: local.with_timezone(&Utc) }
            }
            PauseChoice::UntilResumed => Pause::UntilResumed,
        }
    }

    pub fn is_active(&self, now: DateTime<Utc>) -> bool {
        match self {
            Pause::Until { until } => now < *until,
            Pause::UntilResumed => true,
        }
    }

    pub fn describe(&self) -> String {
        match self {
            Pause::UntilResumed => "until resumed".into(),
            Pause::Until { until } => {
                let local = until.with_timezone(&Local);
                if local.date_naive() == Local::now().date_naive() {
                    format!("until {}", local.format("%H:%M"))
                } else {
                    format!("until {}", local.format("%a %H:%M"))
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Show(NotificationStyle),
    /// Already seen (HA resent it before our ack arrived). Ack, don't show.
    Duplicate,
    /// Paused. Ack, don't show.
    Paused,
}

#[derive(Default)]
pub struct NotificationsModule {
    seen: HashSet<String>,
    order: VecDeque<String>,
}

impl NotificationsModule {
    pub fn new() -> Self {
        Self::default()
    }

    /// Decides what to do with a notification. Expired pauses are cleared from `settings`.
    pub fn decide(&mut self, id: &str, settings: &mut NotificationSettings, now: DateTime<Utc>) -> Decision {
        if self.seen.contains(id) {
            return Decision::Duplicate;
        }
        self.seen.insert(id.to_string());
        self.order.push_back(id.to_string());
        if self.order.len() > SEEN_CAP
            && let Some(old) = self.order.pop_front()
        {
            self.seen.remove(&old);
        }
        if let Some(p) = &settings.paused {
            if p.is_active(now) {
                return Decision::Paused;
            }
            settings.paused = None;
        }
        Decision::Show(settings.style)
    }
}

/// Untrusted text from HA: drop control characters (keeping newlines and tabs) and cap the length.
pub fn clean_text(s: &str, max_chars: usize) -> String {
    s.chars().filter(|c| !c.is_control() || *c == '\n' || *c == '\t').take(max_chars).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dedupe_and_pause() {
        let mut m = NotificationsModule::new();
        let mut s = NotificationSettings::default();
        let now = Utc::now();
        assert_eq!(m.decide("a", &mut s, now), Decision::Show(NotificationStyle::Native));
        assert_eq!(m.decide("a", &mut s, now), Decision::Duplicate);

        s.paused = Some(Pause::Until { until: now + Duration::minutes(5) });
        assert_eq!(m.decide("b", &mut s, now), Decision::Paused);
        assert_eq!(m.decide("c", &mut s, now + Duration::minutes(6)), Decision::Show(NotificationStyle::Native));
        assert!(s.paused.is_none(), "expired pause is cleared");

        s.paused = Some(Pause::UntilResumed);
        s.style = NotificationStyle::Custom;
        assert_eq!(m.decide("d", &mut s, now + Duration::days(400)), Decision::Paused);
    }

    #[test]
    fn until_tomorrow_is_next_midnight() {
        let now = Local.with_ymd_and_hms(2026, 12, 10, 18, 30, 0).unwrap();
        let Pause::Until { until } = Pause::from_choice(PauseChoice::UntilTomorrow, now) else { panic!() };
        let local = until.with_timezone(&Local);
        assert_eq!(local.format("%Y-%m-%d %H:%M").to_string(), "2026-12-11 00:00");
    }

    #[test]
    fn clean_text_strips_controls() {
        assert_eq!(clean_text("a\u{1b}[31mb\nc", 100), "a[31mb\nc");
        assert_eq!(clean_text("abcdef", 3), "abc");
    }
}
