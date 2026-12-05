/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! Per-environment game time. Host UI, audio and diagnostics keep real time.
//! Rebase at each speed change so guest clocks never jump backwards.

use std::time::{Duration, Instant, SystemTime};

/// Guest game speed, stored in tenths: 1 is 0.1x, 10 is 1x, 20 is 2.0x.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Speed(u8);

impl Default for Speed {
    fn default() -> Self {
        Self::Normal
    }
}

impl Speed {
    pub const MIN_TENTHS: u8 = 1;
    pub const MAX_TENTHS: u8 = 20;

    #[allow(non_upper_case_globals)]
    pub const Normal: Speed = Speed(10);

    pub const fn from_tenths(tenths: u8) -> Self {
        Speed(tenths)
    }

    pub fn multiplier(self) -> f64 {
        f64::from(self.0) / 10.0
    }

    pub fn label(self) -> String {
        format!("{}.{}x", self.0 / 10, self.0 % 10)
    }

    /// Move one tenth faster or slower, clamped to 0.1x..=2.0x.
    pub fn step(self, faster: bool) -> Self {
        let tenths = if faster {
            (self.0 + 1).min(Self::MAX_TENTHS)
        } else {
            self.0.saturating_sub(1).max(Self::MIN_TENTHS)
        };
        Speed(tenths)
    }
}

pub struct GuestClock {
    host_anchor: Instant,
    guest_anchor: Instant,
    wall_anchor: SystemTime,
    speed: Speed,
}

impl Default for GuestClock {
    fn default() -> Self {
        Self::new()
    }
}

impl GuestClock {
    pub fn new() -> Self {
        Self::at(Instant::now(), SystemTime::now())
    }

    fn at(host: Instant, wall: SystemTime) -> Self {
        Self { host_anchor: host, guest_anchor: host, wall_anchor: wall, speed: Speed::Normal }
    }

    fn elapsed_at(&self, host: Instant) -> Duration {
        host.saturating_duration_since(self.host_anchor).mul_f64(self.speed.multiplier())
    }

    pub fn now(&self) -> Instant {
        self.guest_anchor + self.elapsed_at(Instant::now())
    }

    pub fn system_time(&self) -> SystemTime {
        self.wall_anchor + self.elapsed_at(Instant::now())
    }

    /// Same as [now], against a host timestamp the caller already took.
    /// Lets scheduler passes that need one timestamp per thread reuse it
    /// instead of making one VDSO `clock_gettime` call per sleeping thread.
    pub(crate) fn now_at(&self, host: Instant) -> Instant {
        self.guest_anchor + self.elapsed_at(host)
    }

    /// Same as [system_time], against a host timestamp the caller already took.
    pub(crate) fn system_time_at(&self, host: Instant) -> SystemTime {
        self.wall_anchor + self.elapsed_at(host)
    }

    pub fn speed(&self) -> Speed {
        self.speed
    }

    pub fn set_speed(&mut self, speed: Speed) {
        self.set_speed_at(speed, Instant::now());
    }

    fn set_speed_at(&mut self, speed: Speed, host: Instant) {
        let elapsed = self.elapsed_at(host);
        self.guest_anchor += elapsed;
        self.wall_anchor += elapsed;
        self.host_anchor = host;
        self.speed = speed;
    }

    /// Convert a guest deadline to host time before comparing with audio,
    /// composition or scheduler deadlines. Recompute after a speed change.
    pub fn host_deadline(&self, guest: Instant) -> Instant {
        self.host_deadline_at(guest, Instant::now())
    }

    pub(crate) fn host_deadline_at(&self, guest: Instant, host: Instant) -> Instant {
        let remaining = guest.saturating_duration_since(self.guest_anchor + self.elapsed_at(host));
        host + remaining.div_f64(self.speed.multiplier())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rates_and_speed_changes_preserve_continuity() {
        let start = Instant::now();
        let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(1000);
        let mut clock = GuestClock::at(start, wall);
        for tenths in [Speed::MIN_TENTHS, 5, 10, 15, Speed::MAX_TENTHS] {
            let speed = Speed::from_tenths(tenths);
            clock.set_speed_at(speed, start);
            assert_eq!(clock.guest_anchor, start);
            assert_eq!(clock.wall_anchor, wall);
            assert_eq!(clock.elapsed_at(start + Duration::from_secs(4)),
                       Duration::from_secs_f64(4.0 * speed.multiplier()));
        }
        clock.set_speed_at(Speed::from_tenths(20), start);
        clock.set_speed_at(Speed::from_tenths(5), start + Duration::from_secs(10));
        assert_eq!(clock.guest_anchor, start + Duration::from_secs(20));
        assert_eq!(clock.wall_anchor, wall + Duration::from_secs(20));
        clock.set_speed_at(Speed::Normal, start + Duration::from_secs(14));
        assert_eq!(clock.guest_anchor, start + Duration::from_secs(22));
        assert_eq!(clock.wall_anchor, wall + Duration::from_secs(22));
    }

    #[test]
    fn pending_deadlines_follow_new_speed() {
        let start = Instant::now();
        let mut clock = GuestClock::at(start, SystemTime::UNIX_EPOCH);
        let due = start + Duration::from_secs(10);
        clock.set_speed_at(Speed::from_tenths(20), start + Duration::from_secs(2));
        assert_eq!(clock.host_deadline_at(due, start + Duration::from_secs(2)),
                   start + Duration::from_secs(6));
        clock.set_speed_at(Speed::from_tenths(5), start + Duration::from_secs(4));
        assert_eq!(clock.host_deadline_at(due, start + Duration::from_secs(4)),
                   start + Duration::from_secs(12));
        assert_eq!(clock.host_deadline_at(due, start + Duration::from_secs(13)),
                   start + Duration::from_secs(13));
    }

    #[test]
    fn speed_buttons_are_bounded_in_tenths_and_new_clock_is_normal() {
        assert_eq!(Speed::from_tenths(1).step(false), Speed::from_tenths(1));
        assert_eq!(Speed::from_tenths(20).step(true), Speed::from_tenths(20));
        assert_eq!(Speed::Normal.step(false), Speed::from_tenths(9));
        assert_eq!(Speed::Normal.step(true), Speed::from_tenths(11));
        assert_eq!(Speed::from_tenths(15).label(), "1.5x");
        assert_eq!(GuestClock::new().speed(), Speed::Normal);
    }
}
