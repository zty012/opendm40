//! Bench-only DC voltage / continuity classifier. Codes and windows need
//! validation on the V/COM terminals before this can become a default mode.

const SETTLE_MS: u64 = 25;
const QUIET_MS: u64 = 65;
const PROBE_MS: u64 = 80;
const MAX_SOURCE_MS: u64 = 1000;
const RETRY_MS: u64 = 600;
const SAMPLE_MS: u64 = 10;
const PROBE_WINDOW_MS: u64 = 5;
// AD2 peak codes. The voltage path sees the /10 divider; the continuity
// path uses OP1O - PB3 at gain 0.5. Treat any overrange/empty hold as bad.
const QUIET_CODE: i32 = 1000;
const SHORT_CODE: i32 = 8400;

#[derive(Clone, Copy)]
pub(crate) struct Peaks(pub i32, pub i32);

impl Peaks {
    fn within(self, limit: i32) -> bool {
        -limit <= self.0 && self.0 <= self.1 && self.1 <= limit
    }
}

#[derive(Clone, Copy)]
pub(crate) enum State {
    Off,
    Voltage { next: u64, quiet: u64, retry: u64 },
    ProbeSettle { since: u64 },
    Probe { since: u64, next: u64 },
    Short { until: u64, next: u64 },
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Action {
    None,
    ResetPeaks,
    StartProbe,
    Sound,
    Stop,
}

impl State {
    pub fn voltage(now: u64, retry: u64) -> Self {
        let next = now + SETTLE_MS;
        Self::Voltage { next, quiet: next, retry }
    }

    pub fn rearm_voltage(&mut self, now: u64) {
        if let Self::Voltage { retry, .. } = *self {
            *self = Self::voltage(now, retry);
        }
    }

    pub fn probe(now: u64) -> Self {
        Self::ProbeSettle { since: now }
    }

    pub fn enabled(self) -> bool {
        !matches!(self, Self::Off)
    }

    pub fn probing(self) -> bool {
        matches!(self, Self::ProbeSettle { .. } | Self::Probe { .. })
    }

    pub fn source_on(self) -> bool {
        self.probing() || matches!(self, Self::Short { .. })
    }

    pub fn due(self, now: u64) -> bool {
        match self {
            Self::Off => false,
            Self::ProbeSettle { since } => now >= since + SETTLE_MS,
            Self::Voltage { next, .. } | Self::Probe { next, .. } | Self::Short { next, .. } => now >= next,
        }
    }

    pub fn sample(&mut self, now: u64, peaks: Peaks, cmp: bool) -> Action {
        match *self {
            Self::Off => Action::None,
            Self::Voltage { quiet, retry, .. } => {
                let quiet = if peaks.within(QUIET_CODE) { quiet } else { now };
                if now >= retry && now - quiet >= QUIET_MS {
                    return Action::StartProbe;
                }
                *self = Self::Voltage { next: now + SAMPLE_MS, quiet, retry };
                Action::ResetPeaks
            }
            Self::ProbeSettle { since } | Self::Probe { since, .. } if now - since >= PROBE_MS => Action::Stop,
            Self::ProbeSettle { since } => {
                *self = Self::Probe { since, next: now + PROBE_WINDOW_MS };
                Action::ResetPeaks
            }
            Self::Probe { .. } if !peaks.within(SHORT_CODE) || !cmp => Action::Stop,
            Self::Probe { since, .. } => {
                *self = Self::Short { until: since + MAX_SOURCE_MS, next: now + SAMPLE_MS };
                Action::Sound
            }
            Self::Short { until, .. } if now >= until || !cmp || !peaks.within(SHORT_CODE) => Action::Stop,
            Self::Short { until, .. } => {
                *self = Self::Short { until, next: now + SAMPLE_MS };
                Action::ResetPeaks
            }
        }
    }

    pub fn after_stop(self, now: u64) -> Self {
        Self::voltage(now, if self.probing() { now + RETRY_MS } else { now })
    }
}

#[cfg(test)]
mod tests {
    use super::{Action::*, *};

    const QUIET: Peaks = Peaks(-20, 30);
    const OPEN: Peaks = Peaks(-50_000, -45_000);

    #[test]
    fn both_polarities_and_zero_average_ac_block_probe() {
        for live in [Peaks(1400, 1500), Peaks(-1500, -1400), Peaks(-1500, 1500), Peaks(1, -1)] {
            let mut state = State::voltage(0, 0);
            for now in (25..1000).step_by(10) {
                assert_eq!(state.sample(now, live, false), ResetPeaks);
            }
        }
    }

    #[test]
    fn quiet_input_and_short_sound_then_live_input_stops() {
        let mut state = State::voltage(0, 0);
        assert_eq!(state.sample(25, QUIET, false), ResetPeaks);
        assert_eq!(state.sample(85, QUIET, false), ResetPeaks);
        assert_eq!(state.sample(95, QUIET, false), StartProbe);
        state = State::probe(105);
        assert_eq!(state.sample(130, OPEN, true), ResetPeaks);
        assert!(!state.due(134));
        assert!(state.due(135));
        assert_eq!(state.sample(135, QUIET, true), Sound);
        assert_eq!(state.sample(150, QUIET, true), ResetPeaks);
        assert_eq!(state.sample(160, Peaks(-100, 22_000), true), Stop);
    }

    #[test]
    fn open_or_missing_samples_cannot_sound_and_open_probes_back_off() {
        for (peaks, cmp) in [(OPEN, true), (Peaks(1, -1), true), (QUIET, false)] {
            let mut state = State::probe(100);
            assert_eq!(state.sample(125, QUIET, true), ResetPeaks);
            assert_eq!(state.sample(135, peaks, cmp), Stop);
            state = state.after_stop(135);
            assert_eq!(state.sample(734, QUIET, false), ResetPeaks);
            assert_eq!(state.sample(745, QUIET, false), StartProbe);
        }
    }

    #[test]
    fn stalled_probe_and_held_short_must_turn_the_source_off() {
        let mut state = State::probe(100);
        assert_eq!(state.sample(180, QUIET, true), Stop);
        let mut state = State::probe(100);
        assert_eq!(state.sample(125, QUIET, true), ResetPeaks);
        assert_eq!(state.sample(130, QUIET, true), Sound);
        assert_eq!(state.sample(1099, QUIET, true), ResetPeaks);
        assert_eq!(state.sample(1109, QUIET, true), Stop);
    }
}
