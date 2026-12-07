// SPDX-License-Identifier: GPL-3.0-or-later

//! Latency auto-tune: while a program runs, try run-ahead depths and then
//! live audio leads, and keep the tightest pair this host sustains.
//!
//! This module is the plan and the judging; the window applies each setting
//! and reports what it saw.

use crate::timebase::{Duration, Instant};

/// Time a new setting is given before anything counts.
const SETTLE: Duration = Duration::from_millis(1500);
/// How long a run-ahead depth is measured.
const RUN_AHEAD_MEASURE: Duration = Duration::from_secs(4);
/// How long an audio lead is measured; dropouts are rarer than slow frames.
const LEAD_MEASURE: Duration = Duration::from_secs(6);
/// How long to wait for sound before giving up.
const SOUND_TIMEOUT: Duration = Duration::from_secs(30);
/// Share of the frame period that emulating and rendering may take (99th
/// percentile); presentation and the host need the rest.
const WORK_SHARE: f64 = 0.65;
/// Deeper run-ahead than this is not chosen even when the host could compute
/// it: past a program's own input delay it shows as jumps.
const RUN_AHEAD_CHOICE_CAP: u8 = 2;
/// Lead held while run-ahead is measured, so audio is not the limit there.
const RUN_AHEAD_PHASE_LEAD_MS: u32 = 60;
/// First lead tried, then downwards while clean.
const FIRST_LEAD_MS: u32 = 40;
const LOWER_LEADS_MS: [u32; 4] = [35, 30, 25, 20];
/// Tried upwards when the first lead already drops out.
const HIGHER_LEADS_MS: [u32; 4] = [50, 60, 80, 100];
/// Added to the tightest clean lead.
const LEAD_MARGIN_MS: u32 = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Setting {
    pub run_ahead: u8,
    pub lead_ms: u32,
}

/// What the window saw this pass.
#[derive(Clone, Copy, Debug)]
pub(super) struct Observation {
    /// The machine is advancing in real time.
    pub running: bool,
    /// The live output is playing (not filling its queue).
    pub playing: bool,
    /// Underrun frames the current output has counted.
    pub underrun_frames: u64,
    /// The run-ahead depth in force; the window drops one it cannot render.
    pub run_ahead: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Failure {
    /// Nothing audible arrived, so dropouts could not be judged.
    NoSound,
    /// Even the longest lead dropped out.
    NeverClean,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Report {
    pub chosen: Setting,
    /// Deepest run-ahead the host computed in time.
    pub sustainable_run_ahead: u8,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Step {
    Continue,
    /// Put this setting in force.
    Apply(Setting),
    Done(Report),
    /// Give up; the window restores what was set before.
    Failed(Failure),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    RunAhead,
    Lead,
}

struct Measure {
    since: Instant,
    underruns_at_start: u64,
}

pub(super) struct AutoTune {
    /// The settings to go back to.
    pub original: Setting,
    current: Setting,
    phase: Phase,
    max_run_ahead: u8,
    /// `false` with sound disabled: only run-ahead is tuned.
    tune_audio: bool,
    applied: Option<Instant>,
    measure: Option<Measure>,
    work: Vec<Duration>,
    sustainable: u8,
    clean_lead: Option<u32>,
    /// Since when the machine has not been running the depth being tried.
    mismatch_since: Option<Instant>,
}

impl AutoTune {
    /// `max_run_ahead` is 0 where run-ahead is unavailable.
    pub fn new(original: Setting, max_run_ahead: u8, tune_audio: bool) -> Self {
        let (phase, current) = if max_run_ahead > 0 {
            let lead_ms = if tune_audio {
                original.lead_ms.max(RUN_AHEAD_PHASE_LEAD_MS)
            } else {
                original.lead_ms
            };
            (
                Phase::RunAhead,
                Setting {
                    run_ahead: 1,
                    lead_ms,
                },
            )
        } else {
            (
                Phase::Lead,
                Setting {
                    run_ahead: original.run_ahead,
                    lead_ms: FIRST_LEAD_MS,
                },
            )
        };
        Self {
            original,
            current,
            phase,
            max_run_ahead,
            tune_audio,
            applied: None,
            measure: None,
            work: Vec::new(),
            sustainable: 0,
            clean_lead: None,
            mismatch_since: None,
        }
    }

    /// A short line for the on-screen message.
    pub fn status_line(&self) -> String {
        match self.phase {
            Phase::RunAhead => format!("Auto-tune: testing run ahead {}", self.current.run_ahead),
            Phase::Lead => format!("Auto-tune: testing audio lead {} ms", self.current.lead_ms),
        }
    }

    /// Host time one pass spent emulating and rendering.
    pub fn note_work(&mut self, work: Duration) {
        if self.measure.is_some() && self.phase == Phase::RunAhead {
            self.work.push(work);
        }
    }

    pub fn step(&mut self, now: Instant, seen: Observation, frame: Duration) -> Step {
        let Some(applied) = self.applied else {
            self.applied = Some(now);
            return Step::Apply(self.current);
        };
        // A pause or a warp spoils whatever was being measured.
        if !seen.running {
            self.applied = Some(now);
            self.measure = None;
            self.work.clear();
            return Step::Continue;
        }
        if self.phase == Phase::RunAhead && seen.run_ahead != self.current.run_ahead {
            // A stall (a dialog, a media change) drops run-ahead for a
            // moment; only a lasting refusal ends the phase.
            let since = *self.mismatch_since.get_or_insert(now);
            self.measure = None;
            self.work.clear();
            self.applied = Some(now);
            if now.saturating_duration_since(since) > SOUND_TIMEOUT {
                return self.end_run_ahead(now);
            }
            return Step::Continue;
        }
        self.mismatch_since = None;
        let waited = now.saturating_duration_since(applied);
        if waited < SETTLE {
            return Step::Continue;
        }
        let Some(measure) = &self.measure else {
            if self.phase == Phase::Lead && !seen.playing {
                return if waited > SOUND_TIMEOUT {
                    Step::Failed(Failure::NoSound)
                } else {
                    Step::Continue
                };
            }
            self.work.clear();
            self.measure = Some(Measure {
                since: now,
                underruns_at_start: seen.underrun_frames,
            });
            return Step::Continue;
        };
        let measured = now.saturating_duration_since(measure.since);
        match self.phase {
            Phase::RunAhead => {
                if measured < RUN_AHEAD_MEASURE {
                    return Step::Continue;
                }
                if !self.work_fits(frame) {
                    return self.end_run_ahead(now);
                }
                self.sustainable = self.current.run_ahead;
                if self.current.run_ahead >= self.max_run_ahead {
                    return self.end_run_ahead(now);
                }
                let mut next = self.current;
                next.run_ahead += 1;
                self.apply(now, next)
            }
            Phase::Lead => {
                if seen.underrun_frames > measure.underruns_at_start {
                    return self.lead_dropped_out(now);
                }
                if measured < LEAD_MEASURE {
                    return Step::Continue;
                }
                self.lead_was_clean(now)
            }
        }
    }

    fn work_fits(&mut self, frame: Duration) -> bool {
        if self.work.is_empty() {
            return false;
        }
        self.work.sort_unstable();
        let p99 = self.work[(self.work.len() - 1) * 99 / 100];
        p99 <= frame.mul_f64(WORK_SHARE)
    }

    fn apply(&mut self, now: Instant, setting: Setting) -> Step {
        self.current = setting;
        self.applied = Some(now);
        self.measure = None;
        self.work.clear();
        Step::Apply(setting)
    }

    fn chosen_run_ahead(&self) -> u8 {
        if self.max_run_ahead == 0 {
            self.original.run_ahead
        } else {
            self.sustainable.min(RUN_AHEAD_CHOICE_CAP)
        }
    }

    fn end_run_ahead(&mut self, now: Instant) -> Step {
        self.phase = Phase::Lead;
        let run_ahead = self.chosen_run_ahead();
        if !self.tune_audio {
            return self.done(Setting {
                run_ahead,
                lead_ms: self.original.lead_ms,
            });
        }
        self.apply(
            now,
            Setting {
                run_ahead,
                lead_ms: FIRST_LEAD_MS,
            },
        )
    }

    fn lead_was_clean(&mut self, now: Instant) -> Step {
        let lead = self.current.lead_ms;
        self.clean_lead = Some(lead);
        // Upwards, the first clean lead is the answer.
        if lead <= FIRST_LEAD_MS {
            if let Some(&lower) = LOWER_LEADS_MS.iter().find(|&&l| l < lead) {
                let mut next = self.current;
                next.lead_ms = lower;
                return self.apply(now, next);
            }
        }
        self.finish_leads()
    }

    fn lead_dropped_out(&mut self, now: Instant) -> Step {
        if self.clean_lead.is_some() {
            return self.finish_leads();
        }
        let lead = self.current.lead_ms;
        match HIGHER_LEADS_MS.iter().find(|&&l| l > lead) {
            Some(&higher) => {
                let mut next = self.current;
                next.lead_ms = higher;
                self.apply(now, next)
            }
            None => Step::Failed(Failure::NeverClean),
        }
    }

    fn finish_leads(&mut self) -> Step {
        let clean = self.clean_lead.unwrap_or(FIRST_LEAD_MS);
        self.done(Setting {
            run_ahead: self.current.run_ahead,
            lead_ms: clean + LEAD_MARGIN_MS,
        })
    }

    fn done(&self, chosen: Setting) -> Step {
        Step::Done(Report {
            chosen,
            sustainable_run_ahead: self.sustainable,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: Duration = Duration::from_micros(16_715);

    /// Run a tune against a host that costs `per_frame` per emulated frame
    /// and drops out below `needs_ms` of lead.
    fn run(mut tune: AutoTune, per_frame: Duration, needs_ms: u32) -> Step {
        let start = Instant::now();
        let mut setting = tune.original;
        let mut underruns = 0;
        for tick in 0..100_000u64 {
            let now = start + Duration::from_millis(tick * 100);
            if setting.lead_ms < needs_ms && tick % 20 == 0 {
                underruns += 1;
            }
            tune.note_work(per_frame * u32::from(setting.run_ahead + 1));
            let seen = Observation {
                running: true,
                playing: true,
                underrun_frames: underruns,
                run_ahead: setting.run_ahead,
            };
            match tune.step(now, seen, FRAME) {
                Step::Continue => {}
                Step::Apply(next) => setting = next,
                end => return end,
            }
        }
        panic!("the tune never ended");
    }

    fn original() -> Setting {
        Setting {
            run_ahead: 0,
            lead_ms: 40,
        }
    }

    fn done(run_ahead: u8, lead_ms: u32, sustainable_run_ahead: u8) -> Step {
        Step::Done(Report {
            chosen: Setting { run_ahead, lead_ms },
            sustainable_run_ahead,
        })
    }

    #[test]
    fn picks_the_tightest_clean_lead_with_a_margin() {
        let tune = AutoTune::new(original(), 4, true);
        // 3 ms a frame: two frames of run-ahead fit in 65% of 16.7 ms.
        assert_eq!(run(tune, Duration::from_millis(3), 28), done(2, 35, 2));
    }

    #[test]
    fn a_fast_host_is_still_capped_and_reaches_the_floor() {
        let tune = AutoTune::new(original(), 4, true);
        assert_eq!(run(tune, Duration::from_millis(1), 0), done(2, 25, 4));
    }

    #[test]
    fn goes_upwards_when_the_first_lead_drops_out() {
        let tune = AutoTune::new(original(), 4, true);
        assert_eq!(run(tune, Duration::from_millis(12), 55), done(0, 65, 0));
    }

    #[test]
    fn gives_up_when_nothing_is_clean() {
        let tune = AutoTune::new(original(), 0, true);
        assert_eq!(
            run(tune, Duration::from_millis(1), 500),
            Step::Failed(Failure::NeverClean)
        );
    }

    #[test]
    fn without_sound_only_run_ahead_is_tuned() {
        let tune = AutoTune::new(original(), 4, false);
        assert_eq!(run(tune, Duration::from_millis(5), 0), done(1, 40, 1));
    }

    #[test]
    fn a_silent_machine_cannot_be_judged() {
        let mut tune = AutoTune::new(original(), 0, true);
        let start = Instant::now();
        let silent = Observation {
            running: true,
            playing: false,
            underrun_frames: 0,
            run_ahead: 0,
        };
        let ended = (0..100u64)
            .map(|s| tune.step(start + Duration::from_secs(s), silent, FRAME))
            .find(|step| matches!(step, Step::Done(_) | Step::Failed(_)));
        assert_eq!(ended, Some(Step::Failed(Failure::NoSound)));
    }
}
