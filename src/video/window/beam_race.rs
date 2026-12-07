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
use crate::timebase::{Duration as TDuration, Instant as TInstant};
use crate::video::FrameGeometry;

/// Strips per frame unless `COPPERLINE_BEAM_STRIPS` says otherwise.
const DEFAULT_STRIPS: u32 = 4;
/// Share of a refresh the display spends outside the picture (a guess; the
/// margin below absorbs the error).
const BLANK_SHARE: f64 = 0.04;
const MIN_LEAD: TDuration = TDuration::from_micros(1500);
const MAX_LEAD: TDuration = TDuration::from_micros(14000);
const START_LEAD: TDuration = TDuration::from_micros(4500);
/// Late frames in a row after which racing stands down for a while.
const LATE_LIMIT: u32 = 90;
/// Counted in scheduler passes (about a millisecond each while waiting).
const COOLDOWN_FRAMES: u32 = 1200;

/// What a raced present needs from the last ordinary one.
struct Template {
    surface: (u32, u32),
    draws: Vec<scaler::ScalerDraw>,
    crt: CrtPresent,
    egui: [Option<Box<egui_paint::EguiSurfaceJob>>; egui_paint::SURFACES],
    /// Where the picture starts and ends on the surface, as fractions of its
    /// height.
    span: (f64, f64),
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
    /// What the raced frame left on screen, for the check against the
    /// finished frame.
    shown: Vec<u32>,
    shown_dims: (usize, usize),
    check_pending: bool,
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
    pub(super) fn new() -> Self {
        let enabled = crate::envcfg::flag("COPPERLINE_BEAM_RACE");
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
            shown: Vec::new(),
            shown_dims: (0, 0),
            check_pending: false,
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
        let PresentPass::Crt(crt) = &job.pass else {
            self.template = None;
            self.reason = Some("no shader or bezel pass (only that path is raced)");
            return;
        };
        if let Some(why) = unclean {
            self.template = None;
            self.reason = Some(why);
            return;
        }
        let opening = if crt.bezel_active {
            bezel::opening_rect(crt.style, crt.viewport)
        } else {
            crt.viewport
        };
        let height = job.surface.1.max(1) as f64;
        let span = (
            f64::from(opening.1) / height,
            f64::from(opening.1 + opening.3) / height,
        );
        self.template = Some(Template {
            surface: job.surface,
            draws: job.draws.clone(),
            crt: crt.clone(),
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
        let texture_scale = match self.render.as_ref() {
            Some(r) => r.texture_scale,
            None => return self.emu.step_frame(),
        };
        let aperture = self.window_tv_aperture_rows();
        let centre = self.present_tv_centre;
        let tube = self.bezel.is_on();
        let present_rows = self.present_rows;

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

        let blank = period.mul_f64(BLANK_SHARE);
        let active = period.mul_f64(1.0 - BLANK_SHARE);
        let offset = |us: i64| -> TDuration { TDuration::from_micros(us.unsigned_abs()) };
        let mut worst_late = TDuration::ZERO;
        let mut min_slack = f64::MAX;
        let mut presented_any = false;

        for j in 0..strips {
            let first = v0 + rows_field * j / strips;
            let last = v0 + rows_field * (j + 1) / strips - 1;
            let ended = self.emu.step_frame_to_line(last + 1)?;
            if ended {
                // The frame ran out sooner than the picture height said.
                self.race.stats.skipped += 1;
                self.finish_race_frame(presented_any);
                return Ok(());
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
            // Compose the changed rows into the window texture.
            let dst = window_dst_rows_for_source(
                first_row,
                last_row + 1,
                present_rows,
                FB_WIDTH,
                texture_scale,
                Overscan::Tv,
                aperture,
                tube,
                centre,
                present_height(),
            );
            let Some(r) = self.render.as_mut() else {
                break;
            };
            let window = r.window.clone();
            let Some(gpu) = r.gpu.as_deref_mut() else {
                break;
            };
            let frame = gpu.pixels.frame_mut();
            let needed = texture_width(texture_scale) * texture_height(texture_scale) * 4;
            if frame.len() != needed || dst.is_empty() {
                self.race.stats.skipped += 1;
                continue;
            }
            copy_window_present_frame_rows(
                &self.race.present,
                present_rows,
                FB_WIDTH,
                frame,
                texture_scale,
                Overscan::Tv,
                centre,
                aperture,
                tube,
                present_height(),
                dst.clone(),
            );
            gpu.pixels
                .upload_rows_next(dst.start as u32, dst.end as u32);
            let from = first_row * FB_WIDTH;
            let to = (last_row + 1) * FB_WIDTH;
            self.race.cur[from..to].copy_from_slice(&self.race.present[from..to]);
            let ready = TInstant::now();
            let work = ready.saturating_duration_since(work_began);

            // When the scan reaches the strip's first row.
            let top = f64::from(j) / f64::from(strips);
            let frac = template.span.0 + top * (template.span.1 - template.span.0);
            let scan = aim + blank + active.mul_f64(frac.clamp(0.0, 1.0));
            let scan = if self.race.offset_us >= 0 {
                scan + offset(self.race.offset_us)
            } else {
                scan - offset(self.race.offset_us)
            };
            let target = scan
                .checked_sub(self.race.margin + self.race.present_ema)
                .unwrap_or(scan);
            let slack = if target >= ready {
                (target - ready).as_secs_f64()
            } else {
                -(ready - target).as_secs_f64()
            };
            if target > ready {
                frame_lock::wait_until(target);
            } else {
                let late = ready - target;
                worst_late = worst_late.max(late);
                if late > TDuration::from_micros(500) {
                    self.race.stats.late += 1;
                }
            }
            min_slack = min_slack.min(slack);
            self.race.stats.slack_sum += slack * 1000.0;
            self.race.stats.slack_min = self.race.stats.slack_min.min(slack * 1000.0);

            let mut job = PresentJob {
                frame: None,
                emulated_frame: None,
                surface: template.surface,
                draws: template.draws.clone(),
                pass: PresentPass::Crt(template.crt.clone()),
                picture: None,
                egui: egui_paint::EguiJob {
                    surfaces: std::array::from_fn(|i| {
                        template.egui[i].as_ref().map(|s| Box::new(s.meshes()))
                    }),
                },
            };
            let call = TInstant::now();
            let Some(gpu) = self.render.as_mut().and_then(|r| r.gpu.as_deref_mut()) else {
                break;
            };
            let result = present_job(gpu, Some(&window), &mut job, None, None);
            let took = TInstant::now().saturating_duration_since(call);
            if let Err(e) = &result {
                log_present_error(e);
            }
            self.race.present_ema = (self.race.present_ema * 7 + took) / 8;
            self.race.stats.strips += 1;
            self.race.stats.work_sum += work.as_secs_f64() * 1000.0;
            self.race.stats.present_sum += took.as_secs_f64() * 1000.0;
            presented_any = true;
            if took > period.mul_f64(0.7) {
                self.race.blocking_strips += 1;
                if self.race.blocking_strips >= 24 {
                    self.race_stop("present calls wait for the display, so strips cannot tear");
                    return self.emu.step_frame_to_line(u32::MAX).map(|_| ());
                }
            } else {
                self.race.blocking_strips = 0;
            }
        }

        // The rest of the frame, beyond the picture.
        self.emu.step_frame_to_line(u32::MAX)?;
        self.finish_race_frame(presented_any);

        // The controller: arrive later while strips are ready in good time,
        // earlier the moment one was late.
        if worst_late > TDuration::ZERO {
            self.race.lead =
                (self.race.lead + worst_late + TDuration::from_micros(300)).min(MAX_LEAD);
        } else if min_slack != f64::MAX && min_slack > 0.0006 {
            self.race.lead = self
                .race
                .lead
                .checked_sub(TDuration::from_micros(40))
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

    fn finish_race_frame(&mut self, any: bool) {
        self.frame_lock
            .schedule
            .race_done(crate::timebase::Instant::now());
        if any {
            self.race.stats.frames += 1;
            let rows = self.present_rows;
            let race = &mut self.race;
            race.shown.clear();
            race.shown.extend_from_slice(&race.cur[..rows * FB_WIDTH]);
            race.shown_dims = (rows, FB_WIDTH);
            race.check_pending = true;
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

    /// After the finished frame was rendered the ordinary way: did the
    /// strips show what it shows?
    pub(super) fn race_check_finished_frame(&mut self) {
        if !self.race.check_pending {
            return;
        }
        self.race.check_pending = false;
        let (rows, width) = self.race.shown_dims;
        let equal = presentation_pixels_equal(
            &self.present_fb,
            self.present_rows,
            self.present_width,
            &self.race.shown,
            rows,
            width,
        );
        if equal {
            self.race.stats.equal += 1;
            return;
        }
        self.race.stats.different += 1;
        if self.race.different_logged < 6 && rows == self.present_rows {
            self.race.different_logged += 1;
            let mut first = None;
            let mut last = 0;
            for y in 0..rows {
                if self.present_fb[y * width..(y + 1) * width]
                    != self.race.shown[y * width..(y + 1) * width]
                {
                    first.get_or_insert(y);
                    last = y;
                }
            }
            info!(
                "beam race: a raced frame differed from the finished one in rows {:?}..={}",
                first, last
            );
        }
    }
}
