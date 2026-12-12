// SPDX-License-Identifier: GPL-3.0-or-later

//! Beam racing for the shader/bezel presentation path (experimental, off by
//! default; `COPPERLINE_BEAM_RACE=1`).
//!
//! A frame is emulated in a few strips. As soon as a strip is done its lines
//! are rendered, run through the very same placement the finished frame gets,
//! composed into the window texture, uploaded (only those rows) and presented
//! through the usual shader and bezel passes, timed so the display's scan
//! reaches the strip just after. Rows the scan has not reached yet still show
//! the previous picture. The finished frame is presented the ordinary way
//! afterwards and compared with what the strips showed.
//!
//! Only a standard 15 kHz scan without interlace, phosphor, tint or overlays
//! on the main-thread present path is raced; everything else keeps the
//! ordinary path. See `docs/internals/beam-racing.md`.

use super::*;
use crate::config::TvCentre;
use crate::timebase::{Duration as TDuration, Instant as TInstant};
use crate::video::FrameGeometry;

/// Strips per frame unless `COPPERLINE_BEAM_STRIPS` says otherwise.
const DEFAULT_STRIPS: u32 = 2;
/// Share of a refresh the display spends outside the picture (a guess; the
/// margin below absorbs the error).
const BLANK_SHARE: f64 = 0.04;
const MIN_LEAD: TDuration = TDuration::from_micros(1500);
const MAX_LEAD: TDuration = TDuration::from_micros(14000);
const START_LEAD: TDuration = TDuration::from_micros(4500);
/// Late frames in a row after which racing stands down for a while.
const LATE_LIMIT: u32 = 90;
/// Lead controller: extra microseconds added on a late strip, and the
/// step taken back per frame whose strips all had slack.
const LEAD_LATE_EXTRA_US: u64 = 100;
const LEAD_STEP_DOWN_US: u64 = 100;
/// Counted in scheduler passes (about a millisecond each while waiting).
const COOLDOWN_FRAMES: u32 = 1200;

/// What a raced present needs from the last ordinary one.
struct Template {
    surface: (u32, u32),
    draws: Vec<scaler::ScalerDraw>,
    /// The shader/bezel pass, or `None` for the plain scaler pass.
    crt: Option<CrtPresent>,
    /// Width and rows of the separately uploaded picture, when the ordinary
    /// present used one.
    picture: Option<(u32, u32)>,
    egui: [Option<Box<egui_paint::EguiSurfaceJob>>; egui_paint::SURFACES],
    /// Where the picture starts and ends on the surface, as fractions of its
    /// height.
    span: (f64, f64),
}

struct ShowSetup {
    aim: TInstant,
    period: TDuration,
    texture_scale: usize,
    aperture: Option<usize>,
    centre: TvCentre,
    tube: bool,
    present_rows: usize,
}

struct Shown {
    slack: f64,
    late: TDuration,
    took: TDuration,
}

#[derive(Default)]
struct Stats {
    frames: u32,
    strips: u32,
    unchanged: u32,
    skipped: u32,
    late: u32,
    slack_sum: f64,
    slack_min: f64,
    work_sum: f64,
    present_sum: f64,
    equal: u32,
    different: u32,
}

pub(super) struct BeamRace {
    pub(super) enabled: bool,
    strips: u32,
    margin: TDuration,
    offset_us: i64,
    lead: TDuration,
    template: Option<Template>,
    field: Vec<u32>,
    work: Vec<u32>,
    strip_fb: Vec<u32>,
    present: Vec<u32>,
    cur: Vec<u32>,
    /// The finished frame was rendered inside the race; tells the
    /// scheduler pass that a new picture exists.
    pub(super) rendered_early: bool,
    /// Reused buffer for pictures handed to the scaler.
    picture_scratch: Vec<u32>,
    present_ema: TDuration,
    blocking_strips: u32,
    mode_switched: bool,
    unarmed_frames: u32,
    cooldown: u32,
    late_run: u32,
    dead: bool,
    reason: Option<&'static str>,
    logged_reason: Option<&'static str>,
    stats: Stats,
    different_logged: u32,
}

impl BeamRace {
    pub(super) fn new(configured: bool) -> Self {
        // `[display] beam_race` (default true); `COPPERLINE_BEAM_RACE=1`
        // forces it on, `COPPERLINE_BEAM_RACE_OFF=1` forces it off.
        let enabled = (configured || crate::envcfg::flag("COPPERLINE_BEAM_RACE"))
            && !crate::envcfg::flag("COPPERLINE_BEAM_RACE_OFF");
        let strips = crate::envcfg::var("COPPERLINE_BEAM_STRIPS")
            .and_then(|v| v.trim().parse::<u32>().ok())
            .map_or(DEFAULT_STRIPS, |n| n.clamp(2, 16));
        let margin_us = crate::envcfg::var("COPPERLINE_BEAM_MARGIN_US")
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(1500);
        let offset_us = crate::envcfg::var("COPPERLINE_BEAM_OFFSET_US")
            .and_then(|v| v.trim().parse::<i64>().ok())
            .unwrap_or(0);
        Self {
            enabled,
            strips,
            margin: TDuration::from_micros(margin_us),
            offset_us,
            lead: START_LEAD,
            template: None,
            field: Vec::new(),
            work: Vec::new(),
            strip_fb: Vec::new(),
            present: Vec::new(),
            cur: Vec::new(),
            rendered_early: false,
            picture_scratch: Vec::new(),
            present_ema: TDuration::from_micros(800),
            blocking_strips: 0,
            mode_switched: false,
            unarmed_frames: 0,
            cooldown: 0,
            late_run: 0,
            dead: false,
            reason: None,
            logged_reason: None,
            stats: Stats {
                slack_min: f64::MAX,
                ..Stats::default()
            },
            different_logged: 0,
        }
    }

    fn live(&self) -> bool {
        self.enabled && !self.dead
    }

    /// Remember how the ordinary present just drawn was set up, when it was
    /// one a raced strip can repeat.
    pub(super) fn capture(&mut self, job: &PresentJob, unclean: Option<&'static str>) {
        if !self.live() {
            return;
        }
        let height = job.surface.1.max(1) as f64;
        let (crt, span) = match &job.pass {
            PresentPass::Crt(crt) => {
                let opening = if crt.bezel_active {
                    bezel::opening_rect(crt.style, crt.viewport)
                } else {
                    crt.viewport
                };
                (
                    Some(crt.clone()),
                    (
                        f64::from(opening.1) / height,
                        f64::from(opening.1 + opening.3) / height,
                    ),
                )
            }
            PresentPass::Plain => {
                let top = job.draws.iter().map(|d| d.dst.1).min();
                let bottom = job.draws.iter().map(|d| d.dst.1 + d.dst.3).max();
                match (top, bottom) {
                    (Some(t), Some(b)) => (None, (f64::from(t) / height, f64::from(b) / height)),
                    _ => {
                        self.template = None;
                        self.reason = Some("the picture has no draw rect");
                        return;
                    }
                }
            }
            PresentPass::Rtg { .. } => {
                self.template = None;
                self.reason = Some("an RTG screen is showing");
                return;
            }
        };
        if let Some(why) = unclean {
            self.template = None;
            self.reason = Some(why);
            return;
        }
        // A picture sampled from its own upload: raced presents upload the
        // picture they show the same way, so the draws keep their maps.
        let picture = job.picture.as_ref().map(|p| (p.width, p.rows));
        let draws = job.draws.clone();
        self.template = Some(Template {
            surface: job.surface,
            draws,
            picture,
            crt,
            egui: std::array::from_fn(|i| {
                job.egui.surfaces[i].as_ref().map(|s| Box::new(s.meshes()))
            }),
            span: (span.0.clamp(0.0, 1.0), span.1.clamp(0.0, 1.0)),
        });
        self.reason = None;
    }

    /// One line for the log, now and then.
    pub(super) fn log_line(&mut self) -> Option<String> {
        if !self.enabled {
            return None;
        }
        if self.reason != self.logged_reason {
            self.logged_reason = self.reason;
            if let Some(reason) = self.reason {
                return Some(format!("beam race: standing by, {reason}"));
            }
            return Some("beam race: ready".to_string());
        }
        let s = &self.stats;
        if s.frames == 0 {
            return None;
        }
        let strips = f64::from(s.strips.max(1));
        let line = format!(
            "beam race: {} frames raced, {} strips ({} unchanged, {} skipped, {} late); slack {:.2} ms on average, {:.2} at worst; per strip {:.2} ms of work and {:.2} ms in the present call; lead {:.1} ms; compared with the finished frame: {} equal, {} different{}",
            s.frames,
            s.strips,
            s.unchanged,
            s.skipped,
            s.late,
            s.slack_sum / strips,
            if s.slack_min == f64::MAX { 0.0 } else { s.slack_min },
            s.work_sum / strips,
            s.present_sum / strips,
            self.lead.as_secs_f64() * 1000.0,
            s.equal,
            s.different,
            if self.dead { "; STOPPED" } else { "" },
        );
        self.stats = Stats {
            slack_min: f64::MAX,
            ..Stats::default()
        };
        Some(line)
    }
}

impl App {
    /// Whether the next frame is raced; also steers the frame lock's lead.
    pub(super) fn race_armed(&mut self, blocked: bool) -> bool {
        if !self.race.live() {
            self.frame_lock.schedule.set_race_lead(None);
            return false;
        }
        let why: Option<&'static str> = if blocked {
            Some("run-ahead or warp is on")
        } else if !self.frame_lock.engaged {
            Some("the frame lock is not engaged")
        } else if !self.powered_on || self.paused || self.cpu_halted {
            Some("the machine is not running")
        } else if self.netplay.is_some() {
            Some("netplay")
        } else if self.headless_capture_active() {
            Some("headless capture")
        } else if self.rtg_present_dims.is_some() {
            Some("an RTG screen is shown")
        } else if self.overscan != Overscan::Tv {
            Some("overscan is not 'tv'")
        } else if self.phosphor > 0.0 {
            Some("phosphor persistence is on")
        } else if self.present_programmable {
            Some("a programmable (multisync) scan")
        } else if self.present_rows == 0 || self.present_width != FB_WIDTH {
            Some("no standard picture yet")
        } else if self.native_display().is_some() {
            Some("a native glass is drawn")
        } else if self.emu.bus().frame_geometry().lace {
            Some("an interlaced screen")
        } else if self.emu.bus().frame_geometry().programmable {
            Some("programmable geometry")
        } else if self.emu.bus().frame_canvas_scale() != 1 {
            Some("a 35 ns canvas")
        } else if self.race_control_attached() {
            Some("a debugger is attached")
        } else if self.race.template.is_none() {
            // The reason came from the capture.
            None
        } else if self
            .render
            .as_ref()
            .is_none_or(|r| r.gpu.is_none() || r.present_worker.is_some() || r.minimized)
        {
            Some("the present path runs on a worker")
        } else if self.race.cooldown > 0 {
            Some("standing down after late frames")
        } else {
            None
        };
        let armed = why.is_none() && self.race.template.is_some();
        if !armed {
            if let Some(why) = why {
                self.race.reason = Some(why);
            } else if self.race.template.is_none() && self.race.reason.is_none() {
                self.race.reason = Some("waiting for an ordinary frame to copy the setup from");
            }
            self.race.cooldown = self.race.cooldown.saturating_sub(1);
            self.race.unarmed_frames += 1;
            if self.race.unarmed_frames > 1200 {
                self.race_restore_present_mode();
            }
            self.frame_lock.schedule.set_race_lead(None);
            return false;
        }
        self.race.unarmed_frames = 0;
        self.frame_lock.schedule.set_race_lead(Some(self.race.lead));
        true
    }

    /// The menu's Beam Racing switch (Video Settings), kept in the config.
    pub(super) fn toggle_beam_race(&mut self) {
        let enabled = !self.race.enabled;
        self.race.enabled = enabled;
        self.machine_config.display.beam_race = Some(enabled);
        if enabled {
            self.race.dead = false;
            self.race.reason = None;
            self.race.cooldown = 0;
            self.show_osd("Beam racing: on (needs frame lock, TV overscan)");
        } else {
            self.frame_lock.schedule.set_race_lead(None);
            self.race_restore_present_mode();
            self.show_osd("Beam racing: off");
        }
        self.request_redraw();
    }

    fn race_control_attached(&self) -> bool {
        #[allow(unused_mut)]
        let mut attached = false;
        #[cfg(feature = "control")]
        {
            attached |= self.control.is_some();
        }
        #[cfg(feature = "gdb")]
        {
            attached |= self.gdb.is_some();
        }
        attached
    }

    fn race_restore_present_mode(&mut self) {
        if !self.race.mode_switched {
            return;
        }
        self.race.mode_switched = false;
        let vsync = self.vsync;
        if let Some(gpu) = self.render.as_mut().and_then(|r| r.gpu.as_deref_mut()) {
            gpu.pixels.set_present_mode(window_present_mode(vsync));
            info!(
                "beam race: presentation back to {:?}",
                gpu.pixels.present_mode()
            );
        }
    }

    fn race_stop(&mut self, why: &'static str) {
        warn!("beam race: stopped, {why}");
        self.race.dead = true;
        self.race.reason = Some(why);
        self.frame_lock.schedule.set_race_lead(None);
        self.race_restore_present_mode();
    }

    /// Switch the surface to a mode that does not wait for the display.
    fn race_enter_present_mode(&mut self) -> bool {
        if self.race.mode_switched {
            return true;
        }
        let Some(gpu) = self.render.as_mut().and_then(|r| r.gpu.as_deref_mut()) else {
            return false;
        };
        let modes = &gpu.pixels.context().surface_capabilities.present_modes;
        let mode = if modes.contains(&pixels::wgpu::PresentMode::Immediate) {
            pixels::wgpu::PresentMode::Immediate
        } else {
            warn!("beam race: the surface offers no tearing present mode ({modes:?})");
            self.race_stop("the surface offers no mode that presents without waiting");
            return false;
        };
        gpu.pixels.set_present_mode(mode);
        info!(
            "beam race: presentation now {:?} (was waiting for the display)",
            gpu.pixels.present_mode()
        );
        self.race.mode_switched = true;
        true
    }

    /// Emulate one frame in strips, presenting each as the scan reaches it.
    /// Leaves the machine exactly where `step_frame` would.
    pub(super) fn race_step_frame(&mut self) -> anyhow::Result<()> {
        let Some((aim, period, _started)) = self.frame_lock.schedule.race_anchor() else {
            return self.emu.step_frame();
        };
        if !self.race_enter_present_mode() {
            return self.emu.step_frame();
        }
        let Some(template) = self.race.template.take() else {
            return self.emu.step_frame();
        };
        let result = self.race_strips(&template, aim, period);
        self.race.template = Some(template);
        result
    }

    fn race_strips(
        &mut self,
        template: &Template,
        aim: TInstant,
        period: TDuration,
    ) -> anyhow::Result<()> {
        let geometry = self.emu.bus().frame_geometry();
        let v0 = self.emu.bus().frame_visible_start_vpos();
        let h_window = self.emu.bus().frame_presentation_h_window();
        let v_window = self.emu.bus().frame_presentation_v_window();
        let rows_field = geometry.visible_lines as u32;
        let strips = self.race.strips.min(rows_field.max(1));
        // The strips share the top three quarters of the picture; the last
        // quarter comes from the finished frame, which needs the time that
        // quarter of the scan gives it (the frame cannot be finished sooner).
        let bound = |j: u32| -> u32 {
            if j >= strips {
                rows_field
            } else {
                rows_field * 3 * j / (4 * (strips - 1).max(1))
            }
        };
        let texture_scale = match self.render.as_ref() {
            Some(r) => r.texture_scale,
            None => return self.emu.step_frame(),
        };
        let aperture = self.window_tv_aperture_rows();
        let centre = self.present_tv_centre;
        let tube = self.bezel.is_on();
        let present_rows = self.present_rows;
        if let Some((w, r)) = template.picture {
            if w as usize != FB_WIDTH || r as usize != present_rows {
                // The picture is something else (a native glass).
                self.race_stop("the picture is not the presentation buffer");
                return self.emu.step_frame();
            }
        }

        // Buffers: the field keeps the last frame's rows until strips
        // replace them; `cur` is what the texture shows now.
        let field_len = self.fb.len();
        if self.race.field.len() != field_len {
            self.race.field.clear();
            self.race.field.resize(field_len, 0);
        }
        if self.present_fb.len() < present_rows * FB_WIDTH {
            return self.emu.step_frame();
        }
        self.race.cur.clear();
        self.race
            .cur
            .extend_from_slice(&self.present_fb[..present_rows * FB_WIDTH]);

        let mut worst_late = TDuration::ZERO;
        let mut min_slack = f64::MAX;
        let mut presented_any = false;
        let mut ended_early = false;
        let setup = ShowSetup {
            aim,
            period,
            texture_scale,
            aperture,
            centre,
            tube,
            present_rows,
        };

        for j in 0..strips {
            let first = v0 + bound(j);
            let last = v0 + bound(j + 1) - 1;
            let ended = self.emu.step_frame_to_line(last + 1)?;
            if ended {
                // The frame ended before this strip could be looked at
                // mid-frame (the picture runs to the last line). The
                // finished frame supplies the rest below.
                ended_early = true;
                break;
            }
            let work_began = TInstant::now();
            let Some(changed) =
                self.race_render_strip(first, last, v0, geometry, h_window, v_window, present_rows)
            else {
                self.race.stats.skipped += 1;
                continue;
            };
            let Some((first_row, last_row)) = changed else {
                self.race.stats.unchanged += 1;
                continue;
            };
            let top = f64::from(bound(j)) / f64::from(rows_field.max(1));
            let Some(shown) = self.race_show(
                template, &setup, false, first_row, last_row, top, work_began,
            ) else {
                self.race.stats.skipped += 1;
                continue;
            };
            presented_any = true;
            worst_late = worst_late.max(shown.late);
            min_slack = min_slack.min(shown.slack);
            if self.race_note_present(shown.took, period) {
                return self.emu.step_frame_to_line(u32::MAX).map(|_| ());
            }
        }

        // The rest of the frame, beyond the picture.
        if !ended_early {
            self.emu.step_frame_to_line(u32::MAX)?;
        }
        self.finish_race_frame(presented_any);

        // The finished frame, rendered now: compare it with what the strips
        // showed, then show whatever still differs (the last strip, which
        // cannot be rendered mid-frame, and any strip that was skipped) the
        // moment the scan gets there.
        self.race.rendered_early |= self.render_emulated_frame_if_needed();
        let mut caught_up = false;
        if self.present_rows == present_rows
            && self.present_width == FB_WIDTH
            && self.present_fb.len() >= present_rows * FB_WIDTH
            && self.race.cur.len() == present_rows * FB_WIDTH
        {
            let mut first_diff = None;
            let mut last_diff = 0;
            for y in 0..present_rows {
                if self.present_fb[y * FB_WIDTH..(y + 1) * FB_WIDTH]
                    != self.race.cur[y * FB_WIDTH..(y + 1) * FB_WIDTH]
                {
                    first_diff.get_or_insert(y);
                    last_diff = y;
                }
            }
            match first_diff {
                None => {
                    self.race.stats.equal += 1;
                    caught_up = true;
                }
                Some(first_row) => {
                    // The last strip always comes from the finished frame;
                    // only differences above it are unexpected.
                    let expected_from = present_rows * 3 / 4 - present_rows / 50;
                    if first_row >= expected_from {
                        self.race.stats.equal += 1;
                    } else {
                        self.race.stats.different += 1;
                    }
                    if first_row < expected_from && self.race.different_logged < 6 {
                        self.race.different_logged += 1;
                        info!(
                            "beam race: strips and finished frame differed in rows {first_row}..={last_diff} of {present_rows}"
                        );
                    }
                    let top = first_row as f64 / present_rows as f64;
                    let began = TInstant::now();
                    if let Some(shown) =
                        self.race_show(template, &setup, true, first_row, last_diff, top, began)
                    {
                        presented_any = true;
                        worst_late = worst_late.max(shown.late);
                        min_slack = min_slack.min(shown.slack);
                        caught_up = true;
                        self.race_note_present(shown.took, period);
                    }
                }
            }
        }
        if caught_up && presented_any && self.black_frames.blacks > 0 {
            self.race_black_frame(aim, period);
        }
        if caught_up && presented_any {
            // The texture already holds the finished picture; the ordinary
            // redraw of it would only repeat the upload and the passes.
            self.main_presentation_dirty = false;
        }

        // The controller: arrive later while strips are ready in good time,
        // earlier the moment one was late.
        if worst_late > TDuration::ZERO {
            // Half of the lateness and a little: a single stray late strip
            // must not push the lead up for good.
            self.race.lead =
                (self.race.lead + worst_late / 2 + TDuration::from_micros(LEAD_LATE_EXTRA_US))
                    .min(MAX_LEAD);
        } else if min_slack != f64::MAX && min_slack > 0.0006 {
            self.race.lead = self
                .race
                .lead
                .checked_sub(TDuration::from_micros(LEAD_STEP_DOWN_US))
                .unwrap_or(MIN_LEAD)
                .max(MIN_LEAD);
        }
        if worst_late > TDuration::from_micros(500) {
            self.race.late_run += 1;
            if self.race.late_run >= LATE_LIMIT && self.race.lead >= MAX_LEAD {
                self.race.late_run = 0;
                self.race.cooldown = COOLDOWN_FRAMES;
                warn!("beam race: standing down, strips stay late even at the longest lead");
            }
        } else {
            self.race.late_run = 0;
        }
        Ok(())
    }

    /// Compose presentation rows `first_row..=last_row` (of the strips'
    /// buffer, or of the finished frame when `exact`) into the window
    /// texture, wait until the scan nears the row at fraction `top` of the
    /// picture, and present. `None` when it could not be done.
    #[allow(clippy::too_many_arguments)]
    fn race_show(
        &mut self,
        template: &Template,
        setup: &ShowSetup,
        exact: bool,
        first_row: usize,
        last_row: usize,
        top: f64,
        work_began: TInstant,
    ) -> Option<Shown> {
        let src: &[u32] = if exact {
            &self.present_fb
        } else {
            &self.race.present
        };
        let window = self.render.as_ref()?.window.clone();
        if template.picture.is_none() {
            let dst = window_dst_rows_for_source(
                first_row,
                last_row + 1,
                setup.present_rows,
                FB_WIDTH,
                setup.texture_scale,
                Overscan::Tv,
                setup.aperture,
                setup.tube,
                setup.centre,
                present_height(),
            );
            let gpu = self.render.as_mut()?.gpu.as_deref_mut()?;
            let frame = gpu.pixels.frame_mut();
            let needed =
                texture_width(setup.texture_scale) * texture_height(setup.texture_scale) * 4;
            if frame.len() != needed || dst.is_empty() {
                return None;
            }
            copy_window_present_frame_rows(
                src,
                setup.present_rows,
                FB_WIDTH,
                frame,
                setup.texture_scale,
                Overscan::Tv,
                setup.centre,
                setup.aperture,
                setup.tube,
                present_height(),
                dst.clone(),
            );
            gpu.pixels
                .upload_rows_next(dst.start as u32, dst.end as u32);
        }
        let from = first_row * FB_WIDTH;
        let to = (last_row + 1) * FB_WIDTH;
        self.race.cur[from..to].copy_from_slice(&src[from..to]);
        // The picture, when it goes to the scaler: all of it, as it stands.
        let picture = template.picture.map(|(width, rows)| {
            let mut fb = std::mem::take(&mut self.race.picture_scratch);
            fb.clear();
            fb.extend_from_slice(&src[..rows as usize * width as usize]);
            PictureFrame {
                copy: None,
                fb,
                width,
                rows,
            }
        });
        let ready = TInstant::now();
        let work = ready.saturating_duration_since(work_began);

        // When the scan reaches that row.
        let blank = setup.period.mul_f64(BLANK_SHARE);
        let active = setup.period.mul_f64(1.0 - BLANK_SHARE);
        let frac = template.span.0 + top * (template.span.1 - template.span.0);
        let mut scan = setup.aim + blank + active.mul_f64(frac.clamp(0.0, 1.0));
        let shift = TDuration::from_micros(self.race.offset_us.unsigned_abs());
        scan = if self.race.offset_us >= 0 {
            scan + shift
        } else {
            scan.checked_sub(shift).unwrap_or(scan)
        };
        let target = scan
            .checked_sub(self.race.margin + self.race.present_ema)
            .unwrap_or(scan);
        let mut late = TDuration::ZERO;
        let slack = if target >= ready {
            frame_lock::wait_until(target);
            (target - ready).as_secs_f64()
        } else {
            late = ready - target;
            if late > TDuration::from_micros(500) {
                self.race.stats.late += 1;
            }
            -late.as_secs_f64()
        };
        self.race.stats.slack_sum += slack * 1000.0;
        self.race.stats.slack_min = self.race.stats.slack_min.min(slack * 1000.0);

        let mut job = PresentJob {
            frame: None,
            emulated_frame: None,
            surface: template.surface,
            draws: template.draws.clone(),
            pass: match &template.crt {
                Some(crt) => PresentPass::Crt(crt.clone()),
                None => PresentPass::Plain,
            },
            picture,
            egui: egui_paint::EguiJob {
                surfaces: std::array::from_fn(|i| {
                    template.egui[i].as_ref().map(|s| Box::new(s.meshes()))
                }),
            },
        };
        let call = TInstant::now();
        let gpu = self.render.as_mut()?.gpu.as_deref_mut()?;
        let result = present_job(gpu, Some(&window), &mut job, None, None);
        let took = TInstant::now().saturating_duration_since(call);
        if let Some(p) = job.picture.take() {
            self.race.picture_scratch = p.fb;
        }
        if let Err(e) = &result {
            log_present_error(e);
        }
        self.race.present_ema = (self.race.present_ema * 7 + took) / 8;
        self.race.stats.strips += 1;
        self.race.stats.work_sum += work.as_secs_f64() * 1000.0;
        self.race.stats.present_sum += took.as_secs_f64() * 1000.0;
        Some(Shown { slack, late, took })
    }

    /// Notes how long a present call took; true when racing was stopped
    /// because the calls wait for the display.
    fn race_note_present(&mut self, took: TDuration, period: TDuration) -> bool {
        if took > period.mul_f64(0.7) {
            self.race.blocking_strips += 1;
            if self.race.blocking_strips >= 24 {
                self.race_stop("present calls wait for the display, so strips cannot tear");
                return true;
            }
        } else {
            self.race.blocking_strips = 0;
        }
        false
    }

    /// Black frame insertion on a raced frame: the picture is on the glass
    /// from the strips and the finished frame; when the scan has reached the
    /// foot of it, flip to black so the next refresh is dark. The black goes
    /// out as the vertical blank begins, as the strips do, so it does not
    /// tear into the picture's last rows. The window texture is untouched:
    /// the next frame's strips build on it as before.
    fn race_black_frame(&mut self, aim: TInstant, period: TDuration) {
        let blank = period.mul_f64(BLANK_SHARE);
        let flip = aim + period - blank / 2;
        let target = flip
            .checked_sub(self.race.margin + self.race.present_ema)
            .unwrap_or(flip);
        frame_lock::wait_until(target);
        let Some(render) = self.render.as_mut() else {
            return;
        };
        let window = render.window.clone();
        let Some(gpu) = render.gpu.as_deref_mut() else {
            return;
        };
        // Only in the race's own mode, where a present flips at once.
        if matches!(
            gpu.pixels.present_mode(),
            pixels::wgpu::PresentMode::Fifo
                | pixels::wgpu::PresentMode::FifoRelaxed
                | pixels::wgpu::PresentMode::AutoVsync
        ) {
            return;
        }
        let _ = present_black(gpu, Some(&window));
    }

    fn finish_race_frame(&mut self, any: bool) {
        self.frame_lock
            .schedule
            .race_done(crate::timebase::Instant::now());
        if any {
            self.race.stats.frames += 1;
        }
    }

    /// Render the lines `first..=last` of the frame in progress into the
    /// raced field and bring the presentation buffer up to date. Returns
    /// `None` when the strip cannot stand for the finished frame's rows (the
    /// picture setup changed), `Some(None)` when it changes nothing on
    /// screen and `Some(Some((first_row, last_row)))` for the changed
    /// presentation rows.
    #[allow(clippy::too_many_arguments)]
    fn race_render_strip(
        &mut self,
        first: u32,
        last: u32,
        v0: u32,
        geometry: FrameGeometry,
        h_window: Option<(i32, u32)>,
        v_window: Option<(i32, u32)>,
        present_rows: usize,
    ) -> Option<Option<(usize, usize)>> {
        let input = bitplane::RenderInput::from_bus_strip(self.emu.bus(), first, last);
        let g = input.geometry();
        let expected_start = if first > v0 { first - 1 } else { first };
        if input.canvas_scale() != 1
            || g.programmable
            || g.lace != geometry.lace
            || g.line_cck != geometry.line_cck
            || input.visible_start_vpos() != expected_start
            || input.presentation_h_window() != h_window
            || input.presentation_v_window() != v_window
        {
            return None;
        }
        let rows = (last + 1 - input.visible_start_vpos()) as usize;
        let lead = (first - input.visible_start_vpos()) as usize;
        let race = &mut self.race;
        race.strip_fb.clear();
        race.strip_fb.resize(FB_WIDTH * rows, 0);
        let _ = bitplane::render_from_input(&input, &mut race.strip_fb);
        let into = (first - v0) as usize;
        let count = rows - lead;
        let field_rows = race.field.len() / FB_WIDTH;
        if into + count > field_rows {
            return None;
        }
        race.field[into * FB_WIDTH..(into + count) * FB_WIDTH]
            .copy_from_slice(&race.strip_fb[lead * FB_WIDTH..rows * FB_WIDTH]);

        // The finished frame's own placement, from the same functions.
        race.work.clear();
        race.work.extend_from_slice(&race.field);
        let placement = post_process_rendered_field(
            &mut race.work,
            geometry,
            1,
            h_window,
            v_window,
            v0,
            0,
            Overscan::Tv,
        );
        let out_rows = placement.rows * 2;
        if out_rows != present_rows || race.cur.len() != present_rows * FB_WIDTH {
            return None;
        }
        race.present.clear();
        race.present.resize(out_rows * FB_WIDTH, 0);
        for y in 0..placement.rows {
            let row = &race.work[y * FB_WIDTH..(y + 1) * FB_WIDTH];
            race.present[2 * y * FB_WIDTH..(2 * y + 1) * FB_WIDTH].copy_from_slice(row);
            race.present[(2 * y + 1) * FB_WIDTH..(2 * y + 2) * FB_WIDTH].copy_from_slice(row);
        }
        // Rows below this strip were not rendered in this frame: `field`
        // holds nothing current there. Take them from the previous exact
        // frame (what the picture shows now), or they would be uploaded
        // stale and flicker until the catch-up.
        let shift = crate::video::present_common::presentation_source_y_offset(v0);
        let tail = (2 * (into + count + shift)).min(out_rows);
        if self.present_fb.len() >= out_rows * FB_WIDTH {
            race.present[tail * FB_WIDTH..out_rows * FB_WIDTH]
                .copy_from_slice(&self.present_fb[tail * FB_WIDTH..out_rows * FB_WIDTH]);
        }
        let mut first_row = None;
        let mut last_row = 0;
        for y in 0..out_rows {
            let a = &race.present[y * FB_WIDTH..(y + 1) * FB_WIDTH];
            let b = &race.cur[y * FB_WIDTH..(y + 1) * FB_WIDTH];
            if a != b {
                first_row.get_or_insert(y);
                last_row = y;
            }
        }
        Some(first_row.map(|f| (f, last_row)))
    }
}
