// SPDX-License-Identifier: GPL-3.0-or-later

//! The window's side of the latency auto-tune ([`super::auto_tune`]).

use super::auto_tune::{AutoTune, Failure, Observation, Setting, Step};
use super::*;

/// Long enough to stay up through the longest measurement.
const STATUS_DURATION: std::time::Duration = std::time::Duration::from_secs(20);
const RESULT_DURATION: std::time::Duration = std::time::Duration::from_secs(15);

impl App {
    pub(super) fn toggle_auto_tune(&mut self) {
        if self.auto_tune.is_some() {
            self.abandon_auto_tune("Auto-tune: cancelled");
            return;
        }
        if self.netplay.is_some()
            || !self.powered_on
            || !self.emu.paced()
            || !self.emu.steps_whole_frames()
        {
            self.show_osd("Auto-tune needs a running machine at normal speed");
            return;
        }
        let audio = !matches!(self.audio_output, crate::audio::AudioOutput::Disabled)
            && self.emu.bus().paula.audio.master_is_live_device();
        let max_run_ahead = match self.runahead_block_reason() {
            Some(reason) => {
                info!("auto-tune: run-ahead left alone ({reason})");
                0
            }
            None => crate::config::RUN_AHEAD_MAX_FRAMES,
        };
        if max_run_ahead == 0 && !audio {
            self.show_osd("Auto-tune: nothing to test (no sound, no run-ahead)");
            return;
        }
        let original = Setting {
            run_ahead: self.run_ahead_frames,
            lead_ms: crate::audio::live_lead_ms(),
        };
        info!(
            "auto-tune: started (run ahead {}, audio lead {} ms)",
            original.run_ahead, original.lead_ms
        );
        self.auto_tune = Some(AutoTune::new(original, max_run_ahead, audio));
    }

    /// Forget a tune in progress without touching any setting, for a machine
    /// that is being replaced.
    pub(super) fn drop_auto_tune(&mut self) {
        self.auto_tune = None;
    }

    /// Stop a tune in progress and put the earlier settings back.
    fn abandon_auto_tune(&mut self, message: &str) {
        let Some(tune) = self.auto_tune.take() else {
            return;
        };
        self.apply_tune_setting(tune.original);
        info!("{message}");
        self.show_result(message.to_string());
    }

    /// Advance the tune after a pass; `work` is what the pass spent emulating
    /// and rendering.
    pub(super) fn tick_auto_tune(&mut self, running: bool, work: std::time::Duration) {
        if self.auto_tune.is_none() {
            return;
        }
        if self.netplay.is_some() || !self.powered_on {
            self.abandon_auto_tune("Auto-tune: cancelled");
            return;
        }
        let audio = self.emu.bus().live_audio_status();
        let seen = Observation {
            running: running && self.emu.paced(),
            playing: !audio.prebuffering && audio.queue_depth_frames > 0,
            underrun_frames: audio.callback_underrun_frames,
            run_ahead: self.runahead_effective_frames(),
        };
        let frame = self.frame_lock.frame_length();
        let Some(tune) = self.auto_tune.as_mut() else {
            return;
        };
        if seen.running {
            tune.note_work(work);
        }
        match tune.step(crate::timebase::Instant::now(), seen, frame) {
            Step::Continue => {}
            Step::Apply(setting) => {
                let status = tune.status_line();
                info!("{status}");
                self.apply_tune_setting(setting);
                self.show_osd(status);
                self.keep_osd_for(STATUS_DURATION);
            }
            Step::Done(report) => {
                self.auto_tune = None;
                self.apply_tune_setting(report.chosen);
                self.tuned_lead_ms = Some(report.chosen.lead_ms);
                self.machine_config.audio.live_lead_ms = Some(report.chosen.lead_ms);
                self.persist_settings();
                let message = format!(
                    "Auto-tune done: run ahead {} (host manages {}), audio lead {} ms",
                    report.chosen.run_ahead, report.sustainable_run_ahead, report.chosen.lead_ms
                );
                info!("{message}");
                self.show_result(message);
            }
            Step::Failed(failure) => self.abandon_auto_tune(match failure {
                Failure::NoSound => "Auto-tune: no sound heard; start it while sound is playing",
                Failure::NeverClean => "Auto-tune: sound drops out even at 100 ms; nothing changed",
            }),
        }
    }

    fn apply_tune_setting(&mut self, setting: Setting) {
        self.run_ahead_frames = setting.run_ahead;
        if setting.lead_ms == crate::audio::live_lead_ms() {
            return;
        }
        // The lead is fixed when an output is opened, so open it again.
        crate::audio::set_live_lead_ms(setting.lead_ms);
        self.reopen_audio_output();
    }

    /// Open the chosen audio output afresh, so a changed lead, buffer or rate
    /// takes effect.
    pub(super) fn reopen_audio_output(&mut self) {
        if !self.emu.bus().paula.audio.master_is_live_device() {
            return;
        }
        let realtime = crate::priority::requested(self.realtime_priority);
        match crate::audio::open_output_sink(realtime, &self.audio_output) {
            Ok(sink) => {
                self.emu.bus_mut().paula.audio.set_master(sink);
                self.sync_live_audio_suspension();
            }
            Err(e) => warn!("could not reopen the audio output: {e:#}"),
        }
    }

    fn show_result(&mut self, message: String) {
        self.show_osd(message);
        self.keep_osd_for(RESULT_DURATION);
    }

    fn keep_osd_for(&mut self, duration: std::time::Duration) {
        if let Some(osd) = self.osd.as_mut() {
            osd.expires_at = Instant::now() + duration;
        }
    }
}
