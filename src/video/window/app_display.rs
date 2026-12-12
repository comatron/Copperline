// SPDX-License-Identifier: GPL-3.0-or-later

//! Presentation and display: surface sizing, canvas following, bezel, overlays, shaders, render pipeline.

use super::*;

impl App {
    /// Smart autocrop selects from the unmasked raster, before the fixed TV
    /// aperture can discard artwork. Captures retain their configured view.
    pub(super) fn window_tv_aperture_rows(&self) -> Option<usize> {
        self.window_tv_aperture_rows_for(crate::video::autocrop())
    }

    fn window_tv_aperture_rows_for(&self, autocrop: bool) -> Option<usize> {
        self.present_tv_aperture_rows
            .filter(|_| !(self.overscan == Overscan::Smart && autocrop && !self.bezel.is_on()))
    }

    pub(super) fn refresh_tv_centre(&mut self) {
        let centre = self
            .presentation_latch
            .tv_centre(self.overscan, self.tv_centre);
        if centre != self.present_tv_centre {
            self.present_tv_centre = centre;
            self.main_presentation_dirty = true;
        }
    }

    pub(super) fn apply_overscan(&mut self, overscan: Overscan) {
        if self.overscan == overscan {
            return;
        }
        self.overscan = overscan;
        self.reset_render_pipeline();
        self.render_emulated_frame_if_needed();
        self.show_osd(format!("Framing: {}", overscan.label()));
        self.request_redraw();
    }

    /// Re-plan the presentation after the canvas height changed, and resize
    /// every buffer that indexes by it. False when the texture could not be
    /// resized, in which case the caller has to put its flag back: the draw
    /// helpers size themselves from the flag, so a taller canvas over a
    /// shorter buffer would index past it.
    ///
    /// Shared by every strip that takes a slice of the canvas -- the MT-32
    /// panel and the on-screen keyboard -- since what has to follow the
    /// change is the same in each case.
    pub(super) fn resync_canvas_height(&mut self) -> bool {
        if let Some(r) = self.render.as_mut() {
            let surface = r.window.inner_size();
            if let Err(e) = sync_main_present_scaling(r, (surface.width, surface.height)) {
                warn!("resize texture buffer for a canvas-height change failed: {e}");
                return false;
            }
        }
        true
    }

    /// Resize the presentation surface to a new window size. Shared by the
    /// Resized event and by the synchronous path of request_inner_size (see
    /// snap_window_to_canvas), which on some backends returns the applied
    /// size instead of delivering an event.
    pub(super) fn apply_surface_size(&mut self, size: PhysicalSize<u32>) {
        if let Some(r) = self.render.as_mut() {
            // A zero-sized resize is minimization (Windows reports the
            // minimized client area as 0x0). Leave the surface untouched and
            // stop rendering until the restore delivers a nonzero size (see
            // Render::minimized).
            r.minimized = size.width == 0 || size.height == 0;
            if r.minimized {
                return;
            }
            // The integer fit (and with it the supersample factor) follows
            // the surface size, so re-plan for the new one; the surface
            // resize below is what recomputes the scaling matrix and clip
            // rect from it.
            if let Err(e) = sync_main_present_scaling(r, (size.width, size.height)) {
                warn!("resize texture buffer for new surface size failed: {e}");
            }
            if let Err(e) = r.resize_surface(size) {
                warn!("resize surface failed: {e}");
            }
        }
        // Resizing the surface discards its contents, leaving it blank (white)
        // until the next present. When the machine is powered off (or paused)
        // the event loop is in Wait mode and produces no frames, so without an
        // explicit repaint here the window can sit white after the
        // scale-factor/resize event that macOS delivers right after window
        // creation.
        self.request_redraw();
    }

    /// Bring the surface up to the host window's current size before drawing,
    /// when a resize has not reached us as a Resized event yet.
    ///
    /// `pixels` reconfigures its swapchain from the size the last
    /// `resize_surface` gave it, and its render retries the acquire in an
    /// unbounded loop: on a driver that rejects a swapchain whose extent
    /// disagrees with the window (Mesa's X11 Vulkan WSI returns
    /// VK_ERROR_OUT_OF_DATE_KHR), a stale size makes that loop rebuild the
    /// swapchain forever instead of hanging on to a wrongly-scaled frame.
    /// Rendering runs inside the event callback, so the loop also starves the
    /// Resized event that would have corrected the size: the window never
    /// comes back, and the churn goes on until the display server runs the
    /// client out of resource ids. Entering or leaving fullscreen is the
    /// common way in, the window manager resizing the window a moment before
    /// the event reaches us (issue #362, upstream parasyte/pixels#460).
    pub(super) fn resync_surface_size(&mut self) {
        // Some platforms deliver the restore resize before clearing their
        // maximized state. Settle deferred sizing on the next redraw too.
        self.follow_restored_canvas();
        let Some(r) = self.render.as_ref() else {
            return;
        };
        let Some(size) = surface_resize_for_draw(r.surface_size, r.window.inner_size()) else {
            return;
        };
        self.apply_surface_size(size);
    }

    /// Pay a deferred canvas change once the host has restored the window.
    /// A resize event may arrive while the host still reports maximization,
    /// so both resize handling and the redraw path call this.
    fn follow_restored_canvas(&mut self) -> bool {
        if self.debug_layout_active
            || self
                .render
                .as_ref()
                .is_none_or(|r| r.window.fullscreen().is_some() || r.window.is_maximized())
        {
            return false;
        }
        let Some(follow) = self.pending_canvas_follow.take() else {
            return false;
        };
        match follow {
            CanvasFollow::Snap => self.snap_window_to_canvas(),
            CanvasFollow::Nudge(delta) => self.nudge_window_height(delta),
        }
        true
    }

    /// Size the window to its configured canvas multiple, unless fullscreen,
    /// maximized, or owned by Debug. A fullscreen request resizes nothing there
    /// and instead shrinks the drawable into a
    /// corner (macOS and Windows; Linux window managers ignore it), so leave the
    /// display-sized surface alone and let the presentation scale into it.
    ///
    /// Canvas changes and a newly configured startup scale call this. A canvas
    /// change may only take a window still following its configured multiple.
    ///
    /// `request_inner_size` is only asynchronous when it returns `None`. Wayland
    /// applies the resize client-side and returns the new size with no `Resized`
    /// event to follow, so the surface must be resized here or the stale extent
    /// misplaces every click through `main_cursor_position`.
    pub(super) fn snap_window_to_canvas(&mut self) {
        let Some(window) = self.render.as_ref().map(|r| r.window.clone()) else {
            return;
        };
        if self.debug_layout_active || window.fullscreen().is_some() || window.is_maximized() {
            return;
        }
        let canvas_height = window_canvas_height();
        // A shorter canvas may otherwise be clamped to the minimum from
        // before a status-bar or pixel-aspect change, especially at 0.5x.
        window.set_min_inner_size(Some(canvas_window_size(canvas_height, 0.5)));
        let size = canvas_window_size(canvas_height, self.window_scale);
        if let Some(applied) = window.request_inner_size(size) {
            self.apply_surface_size(applied);
            // This backend applied the request synchronously, so no Resized
            // event remains to consume it.
            self.snap_request_deadline = None;
            self.window_manually_sized = false;
        } else {
            self.snap_request_deadline = Some(Instant::now() + CANVAS_SNAP_RESPONSE_TIMEOUT);
        }
    }

    /// Follow a canvas-height change with the window, or arrange to when
    /// fullscreen or maximization gives the window back.
    ///
    /// `was_canvas_sized` is the verdict taken before the change and
    /// `canvas_before` the canvas height it was taken at. Three cases:
    ///
    /// - The window was the canvas's: put it on the new canvas size.
    /// - Fullscreen or maximization is holding it: nothing can be resized now, and on the
    ///   way out the window returns at the size the *old* canvas gave it.
    ///   Remember what is owed and take it when the window comes back.
    /// - The window is the user's own size: their size is not ours to
    ///   take, but the strip the canvas just gained or lost is theirs to
    ///   gain or lose with it. Move the height by exactly that and leave
    ///   the width alone. Doing nothing here -- as this used to -- leaves
    ///   the canvas a different shape inside an unchanged window, and the
    ///   picture letterboxes on whichever axis has come up short.
    pub(super) fn follow_canvas_change(&mut self, was_canvas_sized: bool, canvas_before: usize) {
        // Debug owns its pane layout; canvas changes only affect the picture
        // fitted into that pane, never the size of the inspector workspace.
        if self.debug_layout_active {
            return;
        }
        if was_canvas_sized {
            self.snap_window_to_canvas();
            return;
        }
        let delta = window_canvas_height() as i32 - canvas_before as i32;
        let desktop_sized = self
            .render
            .as_ref()
            .is_some_and(|r| r.window.fullscreen().is_some() || r.window.is_maximized());
        if desktop_sized {
            // A second change while still desktop-sized adds to the first.
            self.pending_canvas_follow = Some(if self.window_manually_sized {
                let owed = match self.pending_canvas_follow {
                    Some(CanvasFollow::Nudge(d)) => d,
                    _ => 0,
                };
                CanvasFollow::Nudge(owed + delta)
            } else {
                CanvasFollow::Snap
            });
            return;
        }
        self.nudge_window_height(delta);
    }

    /// Move the main window's height by `delta` logical pixels, keeping the
    /// width. Unlike a snap this leaves the window the user's -- it is
    /// still their size, less or plus the strip the canvas changed by -- so
    /// the resize it provokes is classified as any other.
    pub(super) fn nudge_window_height(&mut self, delta: i32) {
        if delta == 0 {
            return;
        }
        let Some(window) = self.render.as_ref().map(|r| r.window.clone()) else {
            return;
        };
        if window.fullscreen().is_some() || window.is_maximized() {
            return;
        }
        let scale = window.scale_factor();
        let size = window.inner_size();
        let logical_w = f64::from(size.width) / scale;
        let logical_h = f64::from(size.height) / scale;
        let want = (logical_h + f64::from(delta)).max(1.0);
        window.set_min_inner_size(Some(canvas_window_size(window_canvas_height(), 0.5)));
        if let Some(applied) = window.request_inner_size(LogicalSize::new(logical_w, want)) {
            // Applied client-side, with no Resized event to follow.
            self.apply_surface_size(applied);
        }
    }

    /// Classify a resize of the main window: the user's own drag, or the
    /// window following a canvas change.
    ///
    /// A snap asks for the canvas size; what comes back may be clamped by
    /// the platform or rounded by the scale factor, and that near miss must
    /// not read as a drag or the window stops following the canvas for the
    /// rest of the run. A drag onto the canvas size hands it back.
    pub(super) fn note_window_resize(&mut self, size: PhysicalSize<u32>) {
        if self.debug_layout_active || self.restore_play_geometry() {
            return;
        }
        // Read what is needed and let the borrow go: a drag delivers these
        // continuously, so this takes nothing it has to hold on to.
        let Some((desktop_sized, scale)) = self.render.as_ref().map(|r| {
            (
                r.window.fullscreen().is_some() || r.window.is_maximized(),
                r.window.scale_factor(),
            )
        }) else {
            return;
        };
        // Fullscreen and maximization size the window; keep its ownership.
        if desktop_sized {
            return;
        }
        // The window is restored with a canvas change owing:
        // this size is the old canvas's, not a drag. Settle up instead of
        // classifying it, or the stale size is what gets remembered.
        if self.follow_restored_canvas() {
            return;
        }
        let logical_w = f64::from(size.width) / scale;
        let logical_h = f64::from(size.height) / scale;
        if resize_is_canvas_owned(
            &mut self.snap_request_deadline,
            Instant::now(),
            logical_w,
            logical_h,
            window_canvas_height(),
            self.window_scale,
        ) {
            self.window_manually_sized = false;
            return;
        }
        self.window_manually_sized = true;
    }

    /// Whether the main window still belongs to the canvas rather than to the
    /// user -- i.e. it has not been manually resized (fullscreen and
    /// maximization defer sizing). Lets a canvas change snap an untouched window to the new
    /// size while leaving a resized one alone.
    pub(super) fn window_is_canvas_sized(&self) -> bool {
        let Some(window) = self.render.as_ref().map(|r| r.window.clone()) else {
            return false;
        };
        if window.fullscreen().is_some() || window.is_maximized() {
            return false;
        }
        !self.window_manually_sized
    }

    /// Cmd/Alt+M: turn the monitor bezel off, or back on to whichever
    /// front was last chosen. Picking a style is the menu's job; this is
    /// the on-off for the one already picked, so it never changes which.
    pub(super) fn toggle_bezel(&mut self) {
        let style = if self.bezel.is_on() {
            BezelStyle::None
        } else {
            self.bezel_last
        };
        self.set_bezel(style);
    }

    /// Draw a given monitor front for the rest of the run (the config file
    /// default is unchanged; set `[display] bezel` to make it stick).
    /// Step through the scene library: a monitor (`Device`) or a
    /// whole-window theme, `step` entries on from the one showing. Switches
    /// the bezel to the scene on the way. Q/W and A/S call this.
    pub(super) fn cycle_scene(&mut self, kind: scene::SceneKind, step: i32) {
        let label = match kind {
            scene::SceneKind::Device => "Device",
            scene::SceneKind::Theme => "Theme",
        };
        let Some(root) = crate::config::scene_library() else {
            return;
        };
        let lib = scene::scan_library(&root);
        let list = lib.list(kind);
        if list.is_empty() {
            self.show_osd(format!(
                "No {} found in {}",
                label.to_lowercase(),
                root.display()
            ));
            self.request_redraw();
            return;
        }
        let n = list.len() as i32;
        let current = crate::config::scene_path()
            .and_then(|p| list.iter().position(|q| *q == p))
            .map(|i| i as i32);
        let next = match current {
            Some(i) => (i + step).rem_euclid(n),
            None if step >= 0 => 0,
            None => n - 1,
        } as usize;
        self.select_scene(kind, next);
        self.request_redraw();
    }

    /// Show entry `index` of the library's monitors (`Device`) or
    /// whole-window bezels (`Theme`), and switch the bezel to the scene.
    /// A monitor shows with the backdrop shader behind it; a whole-window
    /// bezel never has one, since the artwork covers the window.
    pub(super) fn select_scene(&mut self, kind: scene::SceneKind, index: usize) {
        let label = match kind {
            scene::SceneKind::Device => "Device",
            scene::SceneKind::Theme => "Theme",
        };
        let Some(root) = crate::config::scene_library() else {
            return;
        };
        let lib = scene::scan_library(&root);
        let list = lib.list(kind);
        let Some(path) = list.get(index).cloned() else {
            return;
        };
        let n = list.len();
        let name = scene::display_name(&path);
        crate::config::set_scene_path(Some(path));
        match self.reload_scene() {
            Ok(()) => {
                if self.bezel != BezelStyle::Scene {
                    self.set_bezel(BezelStyle::Scene);
                }
                self.show_osd(format!("{label} {}/{n}: {name}", index + 1));
            }
            Err(msg) => self.show_osd(format!("{label} {name}: {msg}")),
        }
        self.request_redraw();
    }

    /// The library's entries as the Bezel menu lists them: monitors, then
    /// whole-window bezels. Empty without a library.
    pub(super) fn scene_menu_entries(
        &self,
    ) -> (
        Vec<crate::video::menu::MenuScene>,
        Vec<crate::video::menu::MenuScene>,
    ) {
        let Some(root) = crate::config::scene_library() else {
            return (Vec::new(), Vec::new());
        };
        let lib = scene::scan_library(&root);
        let current = crate::config::scene_path();
        let build = |list: &[std::path::PathBuf]| -> Vec<crate::video::menu::MenuScene> {
            list.iter()
                .enumerate()
                .map(|(index, path)| {
                    let (name, look) = scene::split_variant(&scene::display_name(path));
                    crate::video::menu::MenuScene {
                        name,
                        look,
                        index,
                        current: current.as_ref() == Some(path),
                    }
                })
                .collect()
        };
        (build(&lib.devices), build(&lib.themes))
    }

    /// The Scene Image menu row: pick a PNG, load it, and show it.
    pub(super) fn pick_scene(&mut self) {
        let start =
            crate::config::scene_path().and_then(|p| p.parent().map(std::path::Path::to_path_buf));
        let dialog = PickRequest::file("Select scene image")
            .filter("PNG image", &["png", "PNG"])
            .directory(start);
        self.pick_path(dialog, |app, picked| {
            let Some(path) = picked else { return };
            crate::config::set_scene_path(Some(path));
            match app.reload_scene() {
                Ok(()) => app.set_bezel(BezelStyle::Scene),
                Err(msg) => {
                    app.show_osd(format!("Scene: {msg}"));
                    app.request_redraw();
                }
            }
        });
    }

    pub(super) fn set_bezel(&mut self, style: BezelStyle) {
        if !self.apply_bezel_style(style) {
            self.show_osd("Monitor bezel unchanged: the display texture could not be resized");
            self.request_redraw();
            return;
        }
        info!("monitor bezel: {}", style.label());
        self.show_osd(format!("Monitor bezel: {}", style.menu_label()));
        self.request_redraw();
    }

    /// Adopt a bezel style: the window's own field, the canvas rule's
    /// mirror of it (`video::set_bezel_shown`), and -- when that moves
    /// the canvas between the tv and the square geometry, which it does
    /// under the tv aspect (`video::square_canvas`) -- the texture and,
    /// under integer scaling, the window that follow the canvas. Says nothing on
    /// screen: the toggle announces itself, a machine start does not.
    /// False, with the previous style back in force, when the texture
    /// could not follow the canvas change.
    pub(super) fn apply_bezel_style(&mut self, style: BezelStyle) -> bool {
        let was_canvas_sized = self.window_is_canvas_sized();
        let geometry_before = canvas_geometry();
        let native_before = self.native_glass_rows();
        let previous = (self.bezel, self.bezel_last);
        self.bezel = style;
        if style.is_on() {
            self.bezel_last = style;
        }
        crate::video::set_bezel_shown(style.is_on());
        if canvas_geometry() != geometry_before
            && !self.resync_canvas_geometry(was_canvas_sized, geometry_before.0)
        {
            (self.bezel, self.bezel_last) = previous;
            crate::video::set_bezel_shown(self.bezel.is_on());
            self.replan_main_texture();
            return false;
        }
        self.refresh_native_glass(native_before);
        true
    }

    /// Present the current frame again when what render jobs ask of the
    /// native glass (`native_glass_rows`, which was `before`) changed --
    /// integer scaling or the bezel toggled -- while a programmable scan
    /// is showing, as an overscan change does: a paused machine would
    /// otherwise keep showing the other kind of picture until its next
    /// frame.
    pub(super) fn refresh_native_glass(&mut self, before: Option<usize>) {
        if self.native_glass_rows() == before
            || !self.present_programmable
            || self.rtg_present_dims.is_some()
        {
            return;
        }
        self.reset_render_pipeline();
        self.render_emulated_frame_if_needed();
    }

    /// Cmd/Alt+P: toggle the performance overlay for the rest of the run
    /// (the config file default is unchanged; set `[display] perf_overlay`
    /// to make it stick).
    pub(super) fn toggle_perf_overlay(&mut self) {
        self.perf_overlay = !self.perf_overlay;
        self.perf = PerfOverlay::default();
        let label = if self.perf_overlay { "on" } else { "off" };
        info!("performance overlay: {label}");
        self.show_osd(format!("Performance overlay: {label}"));
        self.request_redraw();
    }

    /// Resample the performance overlay counters and reformat its lines
    /// when the interval has elapsed. A run-state flip (pause, power-off,
    /// halt) publishes the idle readout immediately and re-baselines, so
    /// rates are never computed across the boundary.
    pub(super) fn update_perf_overlay(&mut self, running: bool) {
        // The counters are sampled with the overlay off too: they feed the
        // latency log line.
        let now = Instant::now();
        if let Some(base) = &self.perf.baseline {
            if base.running == running && now.duration_since(base.at) < PERF_SAMPLE_INTERVAL {
                return;
            }
        }
        let audio = self.emu.bus().live_audio_status();
        let counters = self.emu.perf_counters();
        let current = PerfBaseline {
            at: now,
            running,
            emulated_frames: self.emu.bus().emulated_frames(),
            emulated_seconds: self.emu.bus().emulated_seconds(),
            busy: counters.busy,
            audio_underrun_frames: audio.callback_underrun_frames,
        };
        let audio_lead_ms = audio.output_lead_seconds * 1000.0;
        let mut readout = match &self.perf.baseline {
            Some(base) if base.running == running && running => {
                perf_readout(base, &current, audio_lead_ms, counters.pacer_slips)
            }
            // First sample after enabling, a run-state flip, or an idle
            // machine: rates are zero by definition, only the levels show.
            _ => PerfReadout {
                audio_lead_ms,
                pacer_slips: counters.pacer_slips,
                ..Default::default()
            },
        };
        readout.jit_mhz = counters.jit_mhz;
        self.perf.baseline = Some(current);
        let mut lines = perf_overlay_lines(&readout);
        if self.frame_lock.engaged {
            lines.extend(self.frame_lock.schedule.overlay_line());
        } else if self.frame_lock.enabled {
            if let Some(reason) = self.frame_lock.aside {
                lines.push(format!("lock off: {reason}"));
            }
        }
        if running {
            // One line a second in the log, so a run can be read afterwards.
            self.perf.log_samples = self.perf.log_samples.wrapping_add(1);
            if self.perf.log_samples.is_multiple_of(2) {
                log::info!(
                    "latency: {} | vsync {} runahead {} asio {}f/{}Hz lead {}ms | lock {}",
                    lines.join(", "),
                    self.vsync,
                    self.run_ahead_frames,
                    crate::audio::asio_buffer_frames(),
                    crate::audio::asio_sample_rate(),
                    crate::audio::live_lead_ms(),
                    self.frame_lock.diag,
                );
            }
        }
        if !self.perf_overlay {
            return;
        }
        if lines != self.perf.lines {
            self.perf.lines = lines;
            self.perf.revision = self.perf.revision.wrapping_add(1);
        }
    }

    /// Install a screen tint and its presentation table together.
    pub(super) fn set_tint(&mut self, tint: crate::config::Tint) {
        self.tint = tint;
        self.tint_lut = tint_lut(tint);
    }

    /// Load the configured sticker folder into the decal pass, or clear it
    /// when none is configured. The full message goes to the log; the
    /// returned one-line summary is for the caller's overlay, exactly as
    /// [`Self::reload_custom_shader`] reports. A failure leaves no sheet,
    /// so the front falls back to bare plastic rather than a stale set.
    pub(super) fn reload_bezel_stickers(&mut self) -> Result<(), String> {
        let path = self.bezel_stickers_path.clone();
        let Some(gpu) = self.render.as_mut().and_then(Render::gpu_mut) else {
            return Ok(());
        };
        match path {
            None => {
                gpu.sticker_pass.set_sheet(None);
                Ok(())
            }
            Some(dir) => match stickers::load_sheet(&dir) {
                Ok(sheet) => {
                    gpu.sticker_pass.set_sheet(Some(sheet));
                    Ok(())
                }
                Err(msg) => {
                    gpu.sticker_pass.set_sheet(None);
                    error!("[display] bezel_stickers: {msg}");
                    Err(msg.lines().next().unwrap_or_default().to_string())
                }
            },
        }
    }

    /// Load the configured scene image into the scene pass, or clear it
    /// when none is configured. Reports like [`Self::reload_bezel_stickers`]:
    /// the full message to the log, a one-line summary for the caller. A
    /// failure leaves no scene, so the picture falls back to a plain
    /// window rather than a stale artwork.
    pub(super) fn reload_scene(&mut self) -> Result<(), String> {
        let path = crate::config::scene_path();
        let Some(gpu) = self.render.as_mut().and_then(Render::gpu_mut) else {
            return Ok(());
        };
        let mut problems = Vec::new();
        match path {
            None => gpu.scene_pass.set_scene(None),
            Some(file) => match scene::load(&file) {
                Ok(loaded) => gpu.scene_pass.set_scene(Some(loaded)),
                Err(msg) => {
                    gpu.scene_pass.set_scene(None);
                    error!("[display] scene: {msg}");
                    problems.push(msg.lines().next().unwrap_or_default().to_string());
                }
            },
        }
        // A whole-window bezel and a backdrop never run together: a theme
        // puts the backdrop aside (the menus then read "Off"), a monitor
        // brings it back.
        match gpu.scene_pass.kind() {
            Some(scene::SceneKind::Theme) => crate::config::park_scene_backdrop(),
            Some(scene::SceneKind::Device) => crate::config::unpark_scene_backdrop(),
            None => {}
        }
        let backdrop = crate::config::scene_backdrop();
        // The backdrop is its own failure: a scene still draws without one.
        let is_device = gpu.scene_pass.kind() == Some(scene::SceneKind::Device);
        let mut live_fps = None;
        match backdrop.as_deref().map(backdrop::source_for).transpose() {
            Ok(source) => {
                if is_device {
                    live_fps = source.as_ref().map(|s| s.fps);
                }
                gpu.scene_pass.set_backdrop(source)
            }
            Err(msg) => {
                gpu.scene_pass.set_backdrop(None);
                error!("[display] scene_backdrop: {msg}");
                problems.push(msg.lines().next().unwrap_or_default().to_string());
            }
        }
        self.backdrop_fps = live_fps;
        if problems.is_empty() {
            Ok(())
        } else {
            Err(problems.join("; "))
        }
    }

    /// Compile the configured user shader against the live device. The full
    /// message goes to the log; the returned one-line summary is for the
    /// caller to fold into whatever overlay it is already showing. A failure
    /// leaves no pipeline, so the caller falls back to no shader rather than
    /// to a stale one.
    pub(super) fn reload_custom_shader(&mut self) -> Result<(), String> {
        let fail = |msg: String| {
            error!("[display] shader: {msg}");
            Err(msg.lines().next().unwrap_or_default().to_string())
        };
        let Some(path) = self.custom_shader_path.clone() else {
            return fail("no custom shader configured".to_string());
        };
        let Some(gpu) = self.render.as_mut().and_then(Render::gpu_mut) else {
            return fail(format!(
                "cannot load shader {} before the window exists",
                path.display()
            ));
        };
        let format = gpu.pixels.render_texture_format();
        match gpu
            .crt_shader
            .load_custom(gpu.pixels.device(), format, &path)
        {
            Ok(()) => Ok(()),
            Err(msg) => fail(msg),
        }
    }

    /// Switch the presentation pixel aspect live: the canvas height (and
    /// with it the backing texture and the window) changes between the
    /// 4:3 and the square-pixel size, so the texture must be rebuilt and the
    /// window resized. Inspector geometry is independent of the display.
    pub(super) fn apply_pixel_aspect(&mut self, aspect: PixelAspect) {
        if aspect == crate::video::pixel_aspect() {
            return;
        }
        // A video recording's frame size is fixed when the encoder is
        // created; refuse to change the presentation under it.
        if self.recorder.is_some() {
            self.show_osd("Stop the video recording before changing pixel aspect");
            return;
        }
        // Decide before the change (it feeds window_canvas_height) whether the
        // window is still canvas-sized, so a manual resize survives, and
        // note the height that verdict is measured against.
        let was_canvas_sized = self.window_is_canvas_sized();
        let canvas_before = window_canvas_height();
        let previous = crate::video::pixel_aspect();
        crate::video::set_pixel_aspect(aspect);
        // Both aspects share the square canvas unless a bezel is drawn, and
        // integer scaling keeps its height in the window, so the height need
        // not change; the geometry resync is a no-op then, and the texture
        // is re-planned regardless.
        if !self.resync_canvas_geometry(was_canvas_sized, canvas_before) {
            crate::video::set_pixel_aspect(previous);
            self.replan_main_texture();
            self.show_osd("Pixel aspect unchanged: the display texture could not be resized");
            return;
        }
        self.request_redraw();
    }

    /// Change the host swapchain without restarting or changing guest pacing.
    /// Keep the configuration screen in sync so Save retains the live choice.
    /// `[display] hidpi_texture` for a machine started from the launcher:
    /// set the global and replan the backing texture to the new density.
    pub(super) fn apply_hidpi_texture(&mut self, enabled: bool) {
        if enabled == crate::video::hidpi_texture() {
            return;
        }
        crate::video::set_hidpi_texture(enabled);
        self.replan_main_texture();
    }

    pub(super) fn toggle_frame_lock(&mut self) {
        let enabled = !self.frame_lock.enabled;
        self.set_frame_lock(enabled);
        self.machine_config.display.frame_lock = Some(enabled);
        self.show_osd(if !enabled {
            "Frame lock: off"
        } else if !cfg!(target_os = "macos") {
            "Frame lock: on (macOS only so far)"
        } else {
            "Frame lock: on (fullscreen, VSync, 100/120 Hz)"
        });
        self.request_redraw();
    }

    pub(super) fn set_frame_lock(&mut self, enabled: bool) {
        self.frame_lock.enabled = enabled;
        if !enabled {
            self.frame_lock.switch_off();
            self.emu.set_external_pacing(None);
        }
    }

    /// The display clock and cadence the next frame is to be timed against,
    /// or `None` while the frame lock has to stand aside.
    /// Once, a few emulated seconds in: say whether the display's refresh
    /// suits the machine's frame rate (see `refresh_hint`).
    pub(super) fn check_refresh_hint(&mut self, running: bool) {
        if self.refresh_hint.shown || !running || self.headless_capture_active() {
            return;
        }
        let bus = self.emu.bus();
        let (frames, seconds) = (bus.emulated_frames(), bus.emulated_seconds());
        if seconds < 4.0 || frames == 0 {
            return;
        }
        let pal = frames as f64 / seconds < 55.0;
        let Some(render) = self.render.as_ref() else {
            return;
        };
        let Some(millihertz) = render
            .window
            .current_monitor()
            .and_then(|monitor| monitor.refresh_rate_millihertz())
        else {
            return;
        };
        self.refresh_hint.shown = true;
        let rates = self.display_rates();
        let advice = refresh_hint::advise(pal, f64::from(millihertz) / 1000.0, &rates);
        let can_switch = cfg!(windows) && advice.better.is_some();
        self.refresh_hint.offer = advice.better.filter(|_| can_switch);
        let (text, short) = advice.message(pal, can_switch);
        info!("refresh hint: {text}");
        self.show_osd_with_short(text, &short);
        if let Some(osd) = self.osd.as_mut() {
            osd.expires_at = Instant::now() + std::time::Duration::from_secs(9);
            osd.warning = advice.verdict != refresh_hint::Verdict::Optimal;
        }
    }

    /// The refresh rates the window's display offers at its resolution
    /// (Windows only; empty elsewhere).
    fn display_rates(&self) -> Vec<u32> {
        #[cfg(windows)]
        if let Some(display) = self.window_display() {
            return refresh_hint::host::rates(&display);
        }
        Vec::new()
    }

    #[cfg(windows)]
    fn window_display(&self) -> Option<refresh_hint::host::Display> {
        let id = window_hwnd(&self.render.as_ref()?.window)?;
        refresh_hint::host::display_of(id)
    }

    /// Black frame insertion on or off (Cmd/Alt+N, Low Latency menu).
    pub(super) fn toggle_black_frames(&mut self) {
        let enabled = !self.black_frames.enabled;
        self.black_frames.enabled = enabled;
        self.machine_config.display.black_frame_insertion = Some(enabled);
        // Beam racing draws a frame in strips over the one before it; black
        // frames in between would wipe what it builds on. One or the other.
        if enabled && self.race.enabled {
            self.toggle_beam_race();
        }
        self.show_osd(if enabled {
            "Black frames: on, beam racing off (needs 100 Hz PAL or 120/240 Hz NTSC)"
        } else {
            "Black frames: off"
        });
        self.request_redraw();
    }

    /// Alt+H: switch the display to the refresh the hint offered.
    pub(super) fn switch_display_refresh(&mut self) {
        let Some(hz) = self.refresh_hint.offer else {
            self.show_osd("No display refresh switch on offer");
            return;
        };
        #[cfg(windows)]
        {
            let done = self
                .window_display()
                .is_some_and(|display| refresh_hint::host::set_rate(&display, hz));
            if done {
                self.refresh_hint.offer = None;
                self.show_osd(format!(
                    "Display switched to {hz} Hz until Copperline exits"
                ));
            } else {
                self.warn_osd_any(format!("The display would not switch to {hz} Hz"));
            }
        }
        #[cfg(not(windows))]
        let _ = hz;
    }

    pub(super) fn frame_lock_timing(
        &mut self,
        running: bool,
    ) -> Option<(frame_lock::DisplayTiming, frame_lock::Cadence)> {
        let result = self.frame_lock_timing_inner(running);
        self.frame_lock.note_reason(result.is_some());
        result
    }

    fn frame_lock_timing_inner(
        &mut self,
        running: bool,
    ) -> Option<(frame_lock::DisplayTiming, frame_lock::Cadence)> {
        let bus = self.emu.bus();
        let (frames, seconds) = (bus.emulated_frames(), bus.emulated_seconds());
        // Measured whether or not the lock is on: the auto-tune reads it too.
        self.frame_lock.note_machine(frames, seconds);
        if !self.frame_lock.enabled {
            self.frame_lock.aside = Some("setting off");
            return None;
        }
        let blocked = if !running {
            Some("machine not running")
        } else if !self.vsync {
            Some("vsync off")
        } else if !self.emu.paced() {
            Some("warp or unpaced")
        } else if !self.emu.steps_whole_frames() {
            Some("not frame-aligned")
        } else if self.netplay.is_some() {
            Some("netplay")
        } else if self.headless_capture_active() {
            Some("capture")
        // The deadline was measured in fullscreen on macOS; Windows
        // composes a window and a fullscreen one the same way.
        } else if cfg!(target_os = "macos") && !self.window_fullscreen() {
            Some("needs fullscreen")
        } else {
            None
        };
        if blocked.is_some() {
            self.frame_lock.aside = blocked;
            return None;
        }
        let Some(render) = self.render.as_ref() else {
            self.frame_lock.aside = Some("no window");
            return None;
        };
        if render.minimized {
            self.frame_lock.aside = Some("minimized");
            return None;
        }
        if render.present_worker.is_some() {
            self.frame_lock.aside = Some("threaded present");
            return None;
        }
        let now = Instant::now();
        if self.frame_lock.display_stale(now) {
            let Some(display) = window_display_id(&render.window) else {
                self.frame_lock.aside = Some("no display id");
                return None;
            };
            self.frame_lock.note_display(display, now);
        }
        let timing = self.frame_lock.timing();
        if timing.is_none() {
            self.frame_lock.aside = Some(self.frame_lock.why_no_timing());
        }
        timing
    }

    pub(super) fn apply_vsync(&mut self, enabled: bool) {
        if self.vsync == enabled {
            return;
        }
        self.vsync = enabled;
        self.machine_config.display.vsync = Some(enabled);
        if let Some(gpu) = self.render.as_mut().and_then(Render::gpu_mut) {
            gpu.pixels.set_present_mode(window_present_mode(enabled));
            info!("window presentation: mode={:?}", gpu.pixels.present_mode());
        }
        self.request_redraw();
    }

    /// Follow a change of the canvas height that came from a presentation
    /// setting -- the pixel aspect, integer scaling under the tv aspect,
    /// the bezel (`video::present_height`): re-plan the main texture for
    /// the new canvas (the integer fit and its supersample factor are
    /// re-decided for it), and move the main window with it
    /// (`follow_canvas_change`). Inspector geometry stays independent.
    ///
    /// False when the main texture could not be resized for the new
    /// canvas, and then nothing else is touched. The draw helpers slice
    /// the texture by the live canvas height, so a taller canvas over the
    /// old, shorter texture would index past it on the next redraw: the
    /// caller must put its setting back and re-plan for the canvas it
    /// went back to ([`Self::replan_main_texture`]), as the status-bar
    /// toggle does.
    pub(super) fn resync_canvas_geometry(
        &mut self,
        was_canvas_sized: bool,
        canvas_before: usize,
    ) -> bool {
        if let Some(r) = self.render.as_mut() {
            let surface = r.window.inner_size();
            if let Err(e) = sync_main_present_scaling(r, (surface.width, surface.height)) {
                warn!("resize texture buffer for the canvas change failed: {e}");
                return false;
            }
        }
        self.follow_canvas_change(was_canvas_sized, canvas_before);
        true
    }

    /// Re-plan the main texture for the canvas a reverted setting went
    /// back to. The plan taken for the canvas that never materialised is
    /// stale; the texture kept its old extent (`resize_buffer` leaves it
    /// on failure), so this re-take is what makes texture and canvas
    /// agree again before the next redraw.
    pub(super) fn replan_main_texture(&mut self) {
        if let Some(r) = self.render.as_mut() {
            let surface = r.window.inner_size();
            let _ = sync_main_present_scaling(r, (surface.width, surface.height));
        }
    }

    /// Mirror whether a host menu or panel is open into the canvas rule
    /// (`video::set_host_ui_shown`) before a redraw composes, and resize
    /// the texture when that moves a smooth tv fit between the square and
    /// the tv canvas. The window keeps its size: both canvases fill the
    /// same glass (`video::display_height`). Taken per redraw, so the
    /// frame that first shows an overlay already has the canvas it is
    /// drawn on. Windowless runs never get here, so the mirror stays off
    /// for them. When the texture cannot follow, the mirror goes back and
    /// the overlay is drawn over the glass draw's whole canvas instead.
    pub(super) fn sync_host_ui_canvas(&mut self) {
        let shown = self.ui.active();
        if crate::video::host_ui_shown() == shown {
            return;
        }
        let Some(r) = self.render.as_mut() else {
            return;
        };
        let rows_before = window_present_height();
        crate::video::set_host_ui_shown(shown);
        if window_present_height() == rows_before {
            return;
        }
        let surface = r.window.inner_size();
        if let Err(e) = sync_main_present_scaling(r, (surface.width, surface.height)) {
            warn!("resize texture buffer for the overlay canvas failed: {e}");
            crate::video::set_host_ui_shown(!shown);
            let _ = sync_main_present_scaling(r, (surface.width, surface.height));
        }
    }

    /// Switch how the presentation canvas is scaled into the window live.
    ///
    /// The canvas itself never changes -- integer mode may re-render it at
    /// a different supersample factor, but its pixel content carries on --
    /// so the plan is re-taken. Under the tv aspect the window does
    /// change: a smooth fit draws the square canvas at the 4:3 glass's
    /// height (`video::display_height`), integer scaling at whole-number
    /// factors of the canvas's own, so the window follows a
    /// pixel-aspect-sized change. A video recording carries on either way:
    /// its frames are the aspect's capture canvas, never the window's.
    pub(super) fn apply_display_scaling(&mut self, scaling: DisplayScaling) {
        if scaling == crate::video::display_scaling() {
            return;
        }
        let was_canvas_sized = self.window_is_canvas_sized();
        let geometry_before = canvas_geometry();
        let native_before = self.native_glass_rows();
        let previous = crate::video::display_scaling();
        crate::video::set_display_scaling(scaling);
        if canvas_geometry() != geometry_before {
            if !self.resync_canvas_geometry(was_canvas_sized, geometry_before.0) {
                crate::video::set_display_scaling(previous);
                self.replan_main_texture();
                self.show_osd("Scaling unchanged: the display texture could not be resized");
                return;
            }
        } else if let Some(r) = self.render.as_mut() {
            // A minimized window has no surface to re-plan against; the
            // Resized event that restores it re-plans itself.
            if !r.minimized {
                let size = r.window.inner_size();
                if let Err(e) = sync_main_present_scaling(r, (size.width, size.height)) {
                    warn!("resize texture buffer for display scaling failed: {e}");
                }
                // The sync only stores the mode (and resizes the texture), so
                // re-apply the current surface size: that is what recomputes
                // the scaling matrix and the clip rect the cursor mapping,
                // the shader passes and the RTG pass all read.
                if let Err(e) = r.resize_surface(size) {
                    warn!("resize surface for display scaling failed: {e}");
                }
            }
        }
        self.refresh_native_glass(native_before);
        self.show_osd(format!("Scaling: {}", scaling.label()));
        self.request_redraw();
    }

    /// The sub-rect of the display region the presentation shows, in
    /// canvas pixels, with the pixel shape it is drawn at -- or `None`
    /// whenever the classic whole-canvas layout must present instead.
    /// Two modes show a sub-rect: autocrop (the content rect the hardware
    /// fetches), and the glass draw of the tv aspect, which draws the
    /// square canvas at the glass's pixel shape (`glass_par`) -- with its
    /// own whole-number factor per axis under integer scaling, with the
    /// sharp filter in a smooth fit -- and shows the TV aperture's rect of
    /// that canvas (`aperture_canvas_rect`) unless autocrop tightens it to
    /// the content. Neither applies to a frame it cannot draw: the bezel
    /// frames the whole glass with a fixed opening (and keeps the tv
    /// canvas, so there is no glass draw to make), and RTG board frames
    /// present their own geometry. A programmable (multisync) scan's
    /// resampled glass crops like a standard one -- its envelope arrives
    /// mapped through the scan's own glass window -- but takes the uniform
    /// multiple rather than the per-axis glass shape under integer
    /// scaling, where its natively placed glass (`native_canvas_src`) is
    /// shown instead whenever the window can draw it. The CRT presets
    /// compose: the pass re-draws whatever rect the layout shows.
    ///
    /// While a mode is on, the layout never falls back to the classic
    /// letterbox: an open menu or panel, or the overlay of a file drag,
    /// widens the rect to the full display region instead, as does a
    /// session with no content yet under autocrop alone. The overlays draw
    /// into the display region against the full canvas mapping, so this
    /// keeps them entirely visible -- and it keeps the status-bar band
    /// pinned to the window bottom, rather than hopping between the
    /// bottom-anchored band and the letterbox's centred bar every time a
    /// menu opens. A smooth fit of the tv aspect is the exception: an open
    /// menu or panel moves it to the tv canvas (`video::square_canvas`),
    /// which fills the glass edge to edge, so there is no glass draw to
    /// widen.
    pub(super) fn display_canvas_src(&self) -> Option<DisplaySrc> {
        if let Some(native) = self.native_display() {
            return Some(self.native_canvas_src(native, crate::video::autocrop()));
        }
        self.display_canvas_src_for(integer_scaling_requested(), crate::video::autocrop())
    }

    /// The window canvas's rows when render jobs should build the native
    /// glass of a programmable scan: under integer scaling, unless a bezel
    /// frames the glass (its fixed opening shows the resampled glass on
    /// the tv canvas).
    pub(super) fn native_glass_rows(&self) -> Option<usize> {
        self.native_glass_rows_for(integer_scaling_requested())
    }

    /// [`Self::native_glass_rows`] for the given scaling request, pure of
    /// that live global.
    pub(super) fn native_glass_rows_for(&self, integer: bool) -> Option<usize> {
        (integer && !self.bezel.is_on()).then(present_height)
    }

    /// The native glass the window draws this redraw in place of the
    /// resampled presentation buffer, if any: the presented frame's,
    /// under integer scaling with no bezel, RTG board or overlay in the
    /// way. An open menu, panel or file drag draws over the whole canvas
    /// in canvas pixels, so it brings back the resampled glass, whose
    /// canvas pixels are square, instead of stretching the overlay to the
    /// glass's pixel shape. The texture must also hold whole texels per
    /// native column (`native_glass_pitch`), or the copy would fold a
    /// 35 ns canvas's columns.
    pub(super) fn native_display(&self) -> Option<NativeGlassFrame> {
        self.native_display_for(integer_scaling_requested())
    }

    /// [`Self::native_display`] for the given scaling request, pure of
    /// that live global.
    pub(super) fn native_display_for(&self, integer: bool) -> Option<NativeGlassFrame> {
        let native = self.present_native?;
        let texture_holds_it = self
            .render
            .as_ref()
            .is_none_or(|r| r.texture_scale % native.placement.canvas_scale() == 0);
        (texture_holds_it
            && native.rows == present_height()
            && self.native_glass_rows_for(integer).is_some()
            && self.rtg_present_dims.is_none()
            && !self.ui.active()
            && !self.drop_hover)
            .then_some(native)
    }

    /// The canvas pitch the main texture has to hold whole texels of: the
    /// presented native glass's, while the window would draw it, so the
    /// texture plan keeps that whole through an overlay opening over it
    /// (1 when there is none).
    pub(super) fn wanted_native_glass_pitch(&self) -> usize {
        self.present_native
            .filter(|_| self.native_glass_rows().is_some() && self.rtg_present_dims.is_none())
            .map_or(1, |native| native.placement.canvas_scale())
    }

    /// Re-plan the main texture when the native glass's pitch it has to
    /// hold changed: a 35 ns glass needs an even texture factor.
    pub(super) fn sync_native_glass_pitch(&mut self) {
        let pitch = self.wanted_native_glass_pitch();
        if pitch == native_glass_pitch() {
            return;
        }
        set_native_glass_pitch(pitch);
        if let Some(r) = self.render.as_mut() {
            if !r.minimized {
                let size = r.window.inner_size();
                if let Err(e) = sync_main_present_scaling(r, (size.width, size.height)) {
                    warn!("resize texture buffer for the native glass failed: {e}");
                }
            }
        }
        self.main_presentation_dirty = true;
    }

    /// The display source for a natively placed glass: its rect on the
    /// canvas -- or, under autocrop, the content envelope's, which the
    /// native placement maps one to one -- at the native pixel shape,
    /// fitted in native units (`native_glass_fit`).
    pub(super) fn native_canvas_src(&self, native: NativeGlassFrame, autocrop: bool) -> DisplaySrc {
        let glass = native
            .canvas_glass_rect()
            .unwrap_or((0, 0, FB_WIDTH, present_height()));
        let rect = if autocrop {
            self.native_content_rect
                .and_then(|content| {
                    canvas_content_rect(
                        content,
                        native.rows,
                        native.width,
                        self.overscan,
                        self.present_tv_centre,
                        None,
                        present_height(),
                    )
                })
                .unwrap_or(glass)
        } else {
            glass
        };
        DisplaySrc {
            rect,
            par: native.par(),
            horizontal_repeat: 1,
            native_pitch: Some(native.placement.canvas_scale()),
        }
    }

    /// [`Self::display_canvas_src`] for the given scaling and autocrop
    /// requests, pure of the live scaling and autocrop globals.
    pub(super) fn display_canvas_src_for(
        &self,
        integer: bool,
        autocrop: bool,
    ) -> Option<DisplaySrc> {
        if self.rtg_present_dims.is_some() || self.bezel.is_on() {
            return None;
        }
        // Past the bezel check the canvas is the square one under either
        // aspect (`video::square_canvas`), so the tv aspect draws it at
        // the glass's shape -- except while a host menu or panel is open
        // over a smooth fit, which presents the tv canvas, already the
        // glass's shape, as the classic letterbox.
        let glass = glass_draw_requested() && crate::video::square_canvas();
        if !glass && !autocrop {
            return None;
        }
        // A programmable scan's resampled glass is the whole canvas, with
        // no woven pairs for a per-line factor to step by half a row:
        // integer scaling keeps the uniform multiple of the square canvas,
        // so only the tv canvas of a standard scan asks for the glass
        // shape there. (Its native glass, which integer scaling draws when
        // it can, has a fit of its own: `native_canvas_src`.) A smooth fit
        // keeps the scan's whole canvas on the 4:3 glass, as the tv canvas
        // showed it.
        let native_crop = self.overscan == Overscan::Smart && autocrop;
        let par = if glass && !self.present_programmable {
            glass_par(
                self.overscan,
                self.present_tv_aperture_rows,
                self.present_rows,
            )
        } else if glass && !integer {
            (
                present_height() as u32,
                crate::video::PRESENT_HEIGHT_TV as u32,
            )
        } else {
            (1, 1)
        };
        let full = (0, 0, FB_WIDTH, present_height());
        if self.ui.active() || self.drop_hover {
            return Some(DisplaySrc {
                rect: full,
                par,
                horizontal_repeat: 1,
                native_pitch: None,
            });
        }
        // What the glass draw shows with nothing tighter to show: the
        // aperture the tv canvas fills its glass with, not the pads
        // around it. (The full-overscan canvas is its own aperture.)
        let base = match self.window_tv_aperture_rows_for(autocrop) {
            Some(rows) if glass && self.overscan.is_tv() => aperture_canvas_rect(rows),
            _ => full,
        };
        let rect = if autocrop {
            self.present_content_rect
                .and_then(|content| {
                    canvas_content_rect(
                        content,
                        self.present_rows,
                        self.present_width,
                        self.overscan,
                        self.present_tv_centre,
                        self.window_tv_aperture_rows_for(autocrop),
                        present_height(),
                    )
                })
                .unwrap_or(base)
        } else {
            base
        };
        Some(DisplaySrc {
            rect,
            par,
            horizontal_repeat: if native_crop {
                self.present_horizontal_repeat
            } else {
                1
            },
            native_pitch: None,
        })
    }

    /// Switch the autocrop presentation live. Purely a scaler-pass
    /// input -- the canvas, texture and window are untouched -- so
    /// nothing needs rebuilding; the next redraw draws the other layout.
    pub(super) fn apply_autocrop(&mut self, autocrop: bool) {
        if autocrop == crate::video::autocrop() {
            return;
        }
        crate::video::set_autocrop(autocrop);
        // Turning it on under a bezel changes nothing on screen (the
        // front's fixed opening owns the glass and the crop suspends
        // itself); say so, or the toggle looks broken.
        let suspended = self.bezel.is_on();
        self.show_osd(match (autocrop, suspended) {
            (true, true) => "Autocrop: on (suspended while a bezel is on)",
            (true, false) => "Autocrop: on",
            (false, _) => "Autocrop: off",
        });
        self.main_presentation_dirty = true;
        self.request_redraw();
    }

    /// Nudge the TV-presentation centring (Video Settings -> Screen
    /// Centring), the front-panel H-CENTER/V-CENTER knobs of a real
    /// monitor. A live presentation change like the bezel toggle: captures
    /// follow it, the configured start-up value is untouched.
    pub(super) fn step_tv_centre(&mut self, dh: i32, dv: i32) {
        use crate::config::{TV_H_CENTRE_RANGE, TV_V_CENTRE_RANGE};
        let centre = &mut self.tv_centre;
        centre.h = (centre.h + dh).clamp(-TV_H_CENTRE_RANGE, TV_H_CENTRE_RANGE);
        centre.v = (centre.v + dv).clamp(-TV_V_CENTRE_RANGE, TV_V_CENTRE_RANGE);
        let centre = *centre;
        self.refresh_tv_centre();
        self.show_osd(format!("Centring: H {:+}, V {:+}", centre.h, centre.v));
        self.main_presentation_dirty = true;
        self.request_redraw();
    }

    /// Show or hide the status bar. An untouched window resizes to gain or lose
    /// the bar's strip; a window the user has manually resized keeps its size
    /// (and fullscreen keeps its size too), with the display reflowing to fit --
    /// the presentation already letterboxes any window shape. Only the display
    /// is recorded, so a recording is unaffected. Bound to the shortcut and menu.
    pub(super) fn toggle_status_bar(&mut self) {
        // Decide before the flag flips (it feeds window_canvas_height) whether
        // the window is still canvas-sized, so a manual resize survives.
        let was_canvas_sized = self.window_is_canvas_sized();
        let canvas_before = window_canvas_height();
        let hidden = !crate::video::status_bar_hidden();
        crate::video::set_status_bar_hidden(hidden);
        if let Some(r) = self.render.as_mut() {
            // The canvas gains or loses the bar's strip, so re-plan: the
            // integer fit is re-decided for the new canvas height and the
            // texture resized to it (see apply_pixel_aspect).
            let surface = r.window.inner_size();
            if let Err(e) = sync_main_present_scaling(r, (surface.width, surface.height)) {
                // The draw helpers size themselves from the hidden flag, so a
                // failed resize must not commit the toggle: a taller canvas over
                // an unchanged, shorter buffer would index past it. Revert and
                // leave the flag and buffer consistent.
                warn!("resize texture buffer for status bar toggle failed: {e}");
                crate::video::set_status_bar_hidden(!hidden);
                // The plan above was made for a canvas that never
                // materialised; re-plan for the one the flag went back to.
                let _ = sync_main_present_scaling(r, (surface.width, surface.height));
                return;
            }
        }
        // An unresized window goes on the new canvas size; a resized one
        // keeps the width the user chose and moves by the bar's height.
        self.follow_canvas_change(was_canvas_sized, canvas_before);
        self.request_redraw();
        if hidden {
            self.show_osd(format!(
                "Status bar hidden ({HOST_SHORTCUT_MODIFIER_LABEL}+Shift+F restores)"
            ));
            self.capture_if_display_left_bare();
        } else {
            self.show_osd("Status bar restored");
        }
    }

    pub(super) fn request_main_redraw(&self) {
        if let Some(render) = self.render.as_ref() {
            if !render.minimized {
                render.window.request_redraw();
            }
        }
    }

    pub(super) fn request_redraw(&self) {
        self.debug_snapshot_dirty.set(true);
        self.request_main_redraw();
    }

    pub(super) fn refresh_present_from_deinterlacer(&mut self) {
        let rows = self.deinterlacer.output_rows();
        let width = self.deinterlacer.output_width();
        let active = rows * width;
        self.rtg_present_dims = None;
        self.present_fb.resize(active, 0);
        self.present_fb
            .copy_from_slice(&self.deinterlacer.output()[..active]);
        self.note_present_fb_changed();
        self.present_rows = rows;
        self.present_width = width;
        // The main deinterlacer carries no native glass: a frame painted
        // straight into it (the powered-off test screen) must not leave
        // the last emulated frame's glass drawn over it.
        self.present_native = None;
    }

    /// A different scan geometry is a different coordinate space for the
    /// content envelope -- a programmable scan's own glass rows against
    /// the standard woven field, a 35 ns canvas against the classic one,
    /// a mode's LACE toggling its rows -- so the latch's union and shrink
    /// clock start over across one, the way the deinterlacer drops its
    /// weave history there. The screen changes wholesale at such a switch
    /// anyway; there is no zoom to hold steady through it.
    fn reset_autocrop_latch_across_scan_change(
        &mut self,
        programmable: bool,
        present_rows: usize,
        present_width: usize,
    ) {
        if (programmable, present_rows, present_width)
            != (
                self.present_programmable,
                self.present_rows,
                self.present_width,
            )
        {
            self.autocrop_latch.reset();
        }
    }

    /// Build the native glass of the field in `self.fb` -- rendered from
    /// the bus's last frame, not post-processed yet -- into `out`, when the
    /// window draws one (`native_glass_rows`); `None` otherwise. The
    /// synchronous counterpart of the render worker's build.
    pub(super) fn build_native_glass(
        &mut self,
        h_shift: usize,
        content: Option<bitplane::ContentRect>,
        out: &mut Vec<u32>,
    ) -> Option<NativeGlassFrame> {
        let canvas_rows = self.native_glass_rows();
        let bus = self.emu.bus();
        let geometry = bus.frame_geometry();
        let canvas_scale = bus.frame_canvas_scale();
        let base = bus.frame_render_base();
        let placement = FieldPlacement::for_field(
            geometry,
            canvas_scale,
            self.fb.len() / (FB_WIDTH * canvas_scale),
            bus.frame_presentation_h_window(),
            bus.frame_presentation_v_window(),
            bus.frame_visible_start_vpos(),
            h_shift,
        );
        let request = NativeGlassRequest {
            canvas_rows,
            lace: base.bplcon0 & 0x0004 != 0,
            long_field: base.long_field,
            deinterlace: self.deinterlace,
            phosphor: self.phosphor,
        };
        self.native_glass
            .build(&self.fb, placement, request, content, out)
    }

    /// Advance the native glass's autocrop smoothing with a rendered
    /// frame's glass, starting it over when the glass moved or came or
    /// went (its buffer is a different coordinate space then), like
    /// `reset_autocrop_latch_across_scan_change` does for the
    /// presentation buffer.
    pub(super) fn smooth_native_content_rect(&mut self, native: Option<NativeGlassFrame>) {
        let glass = |n: NativeGlassFrame| (n.rows, n.width, n.placement.native_glass_rect(n.rows));
        if native.map(glass) != self.present_native.map(glass) {
            self.native_autocrop_latch.reset();
        }
        let smoothed = match native {
            Some(native) => self.native_autocrop_latch.resolve(native.content_rect),
            None => None,
        };
        if smoothed != self.native_content_rect {
            self.native_content_rect = smoothed;
            self.main_presentation_dirty = true;
        }
    }

    /// Whether a rendered frame's native glass (`native`, pixels in `fb`)
    /// shows exactly what the presented one does.
    pub(super) fn native_glass_unchanged(
        &self,
        native: Option<NativeGlassFrame>,
        fb: &[u32],
    ) -> bool {
        match (self.present_native, native) {
            (None, None) => true,
            (Some(current), Some(next)) => {
                current.placement == next.placement
                    && presentation_pixels_equal(
                        &self.native_fb,
                        current.rows,
                        current.width,
                        fb,
                        next.rows,
                        next.width,
                    )
            }
            _ => false,
        }
    }

    /// Present a rendered frame's native glass (`native`, pixels in `fb`),
    /// recycling whichever buffer is spare.
    pub(super) fn take_native_glass(&mut self, native: Option<NativeGlassFrame>, fb: Vec<u32>) {
        if native.is_some() {
            self.native_recycle_fb = std::mem::replace(&mut self.native_fb, fb);
        } else {
            self.native_recycle_fb = fb;
        }
        self.present_native = native;
    }

    pub(super) fn reset_render_pipeline(&mut self) {
        // Every caller is a timeline discontinuity (cold reset, ROM or
        // state load, a new machine): the GIF clip ring cannot span one,
        // and a new machine may pick another clip rate, so it is rebuilt
        // on the next presented frame.
        self.drain_recording_renders();
        self.clip_ring = None;
        self.rtg_fb.valid = false;
        self.render_generation = self.render_generation.wrapping_add(1);
        self.last_rendered_emulated_frame = None;
        self.last_submitted_render_frame = None;
        self.presentation_latch.reset();
        self.refresh_tv_centre();
        self.autocrop_latch.reset();
        self.present_content_rect = None;
        self.native_autocrop_latch.reset();
        self.native_content_rect = None;
        self.native_glass.reset();
        self.last_main_redraw_state = None;
        self.main_presentation_dirty = true;
        let _ = self.collect_threaded_render_results(false);
    }

    pub(super) fn apply_threaded_render_result(&mut self, result: RenderWorkerResult) -> bool {
        // Only one job is in flight at a time, so the returned snapshot is
        // always the freshest one to recycle.
        let mut input = result.input;
        input.release_shared_frame_data();
        self.render_recycle_input = Some(input);
        if result.generation != self.render_generation {
            if self.render_recycle_fb.is_empty() {
                self.render_recycle_fb = result.presentation_fb;
            }
            if self.native_recycle_fb.is_empty() {
                self.native_recycle_fb = result.native_fb;
            }
            return false;
        }

        // Advance the autocrop smoothing on every rendered frame, reused
        // ones included: a static screen is exactly what lets a smaller
        // envelope prove itself stable. A change to the *presented* crop
        // must repaint even when the pixels themselves are unchanged
        // (the shrink adoption fires on the Nth identical frame).
        self.reset_autocrop_latch_across_scan_change(
            result.programmable,
            result.present_rows,
            result.present_width,
        );
        let smoothed = self.autocrop_latch.resolve(result.content_rect);
        self.present_placement = Some(result.placement);
        if result.content_rect.is_some()
            && self.present_horizontal_repeat != result.horizontal_repeat
        {
            self.present_horizontal_repeat = result.horizontal_repeat;
            self.main_presentation_dirty = true;
        }
        if self.overscan == Overscan::Smart {
            self.presentation_latch.resolve_smart_centre(
                result.content_rect,
                result.emulated_frame,
                result.programmable,
            );
            self.refresh_tv_centre();
        }
        if smoothed != self.present_content_rect {
            self.present_content_rect = smoothed;
            self.main_presentation_dirty = true;
        }
        self.smooth_native_content_rect(result.native);

        if result.reused_previous {
            self.render_recycle_fb = result.presentation_fb;
            self.native_recycle_fb = result.native_fb;
            self.last_rendered_emulated_frame = Some(result.emulated_frame);
            return true;
        }

        self.emu.bus_mut().record_video_render_frame(result.timing);
        let next_tv_aperture_rows = self
            .presentation_latch
            .resolve_tv_aperture(result.tv_aperture);
        let unchanged = self.rtg_present_dims.is_none()
            && self.present_tv_aperture_rows == next_tv_aperture_rows
            && self.present_programmable == result.programmable
            && presentation_pixels_equal(
                &self.present_fb,
                self.present_rows,
                self.present_width,
                &result.presentation_fb,
                result.present_rows,
                result.present_width,
            )
            && self.native_glass_unchanged(result.native, &result.native_fb);
        if unchanged {
            self.render_recycle_fb = result.presentation_fb;
            self.native_recycle_fb = result.native_fb;
            self.last_rendered_emulated_frame = Some(result.emulated_frame);
            return true;
        }

        self.main_presentation_dirty = true;
        let old = std::mem::replace(&mut self.present_fb, result.presentation_fb);
        self.render_recycle_fb = old;
        self.take_native_glass(result.native, result.native_fb);
        self.note_present_fb_changed();
        self.present_rows = result.present_rows;
        self.present_width = result.present_width;
        self.present_tv_aperture_rows = next_tv_aperture_rows;
        self.present_programmable = result.programmable;
        self.rtg_present_dims = None;
        self.last_rendered_emulated_frame = Some(result.emulated_frame);
        true
    }

    pub(super) fn collect_threaded_render_results(&mut self, wait: bool) -> bool {
        let mut rendered = false;
        loop {
            let result = match self.render_worker.as_ref() {
                Some(worker) if wait => match worker.recv() {
                    Ok(result) => result,
                    Err(_) => {
                        self.render_worker = None;
                        self.discard_missing_recording_frames();
                        return rendered;
                    }
                },
                Some(worker) => match worker.try_recv() {
                    Ok(result) => result,
                    Err(TryRecvError::Empty) => return rendered,
                    Err(TryRecvError::Disconnected) => {
                        self.render_worker = None;
                        self.discard_missing_recording_frames();
                        return rendered;
                    }
                },
                None => return rendered,
            };
            // Retire the audio with its job, even if a generation change
            // discarded the render. That interval held the displayed picture.
            let audio = self.recording_audio.pop_front_if(|audio| {
                audio.generation == result.generation
                    && audio.emulated_frame == result.emulated_frame
            });
            let applied = self.apply_threaded_render_result(result);
            if let Some(audio) = audio {
                self.record_presented_picture(audio.samples);
            }
            rendered |= applied;
            if wait {
                return rendered;
            }
        }
    }

    pub(super) fn render_emulated_frame_threaded(&mut self) -> bool {
        let mut rendered = self.collect_threaded_render_results(false);
        let emulated_frame = self.emu.bus().emulated_frames();
        if !should_render_emulated_frame(self.last_submitted_render_frame, emulated_frame) {
            return rendered;
        }

        let input = match self.render_recycle_input.take() {
            Some(mut input) => {
                input.refill_from_bus(self.emu.bus());
                input
            }
            None => bitplane::RenderInput::from_bus(self.emu.bus()),
        };
        let h_shift = if self.hcenter {
            self.presentation_latch
                .presentation_h_shift(&input.render_base(), self.overscan)
        } else {
            0
        };
        let job = RenderJob {
            generation: self.render_generation,
            input,
            h_shift,
            overscan: self.overscan,
            deinterlace: self.deinterlace,
            phosphor: self.phosphor,
            native_rows: self.native_glass_rows(),
            presentation_fb: std::mem::take(&mut self.render_recycle_fb),
            native_fb: std::mem::take(&mut self.native_recycle_fb),
        };
        let send_result = self
            .render_worker
            .as_ref()
            .expect("threaded render path without worker")
            .send(job);
        match send_result {
            Ok(()) => {
                if let Some(samples) = self.take_recording_frame_audio() {
                    self.recording_audio.push_back(RecordingFrameAudio {
                        generation: self.render_generation,
                        emulated_frame,
                        samples,
                    });
                }
                self.last_submitted_render_frame = Some(emulated_frame);
            }
            Err(job) => {
                warn!("render worker stopped; falling back to synchronous rendering");
                self.render_recycle_fb = job.presentation_fb;
                self.native_recycle_fb = job.native_fb;
                self.render_recycle_input = Some(job.input);
                self.render_worker = None;
                self.discard_missing_recording_frames();
                rendered |= self.render_emulated_frame_sync();
            }
        }
        rendered | self.collect_threaded_render_results(false)
    }

    pub(super) fn finish_render_for_current_frame(&mut self) -> bool {
        if !self.powered_on {
            return false;
        }
        if !self.emu.bus().frame_render_available() {
            return false;
        }
        let target = self.emu.bus().emulated_frames();
        let mut rendered = self.render_emulated_frame_if_needed();
        while self.render_worker.is_some() && self.last_rendered_emulated_frame != Some(target) {
            rendered |= self.collect_threaded_render_results(true);
        }
        rendered
    }

    /// Present the RTG board frame when one is driving the display: the
    /// window samples native pixels directly. Captures build the
    /// FB_WIDTH-stride picture on demand. Returns `None` when no RTG board
    /// is active (native chipset presentation as usual).
    pub(super) fn render_rtg_frame_if_active(&mut self) -> Option<bool> {
        if !self.emu.bus().rtg_active() {
            return None;
        }
        let emulated_frame = self.emu.bus().emulated_frames();
        if !should_render_emulated_frame(self.last_rendered_emulated_frame, emulated_frame) {
            return Some(false);
        }
        self.drain_recording_renders();
        let chipset_pending = self.last_submitted_render_frame != self.last_rendered_emulated_frame;
        if !self.emu.bus_mut().take_rtg_scanout_dirty()
            && self.rtg_present_dims.is_some()
            && self.rtg_fb.valid
            && !chipset_pending
        {
            self.last_rendered_emulated_frame = Some(emulated_frame);
            self.last_submitted_render_frame = Some(emulated_frame);
            self.record_synchronous_frame();
            return Some(true);
        }
        let (native_w, native_h) = self.rtg_fb.update(self.emu.bus())?;
        self.note_present_fb_changed();
        if self.rtg_present_dims.is_none() || chipset_pending {
            // Entering RTG is a presentation discontinuity. Advance the
            // generation so the render worker clears its chipset repeated-
            // frame and deinterlace history before native output resumes;
            // otherwise an exact pre-RTG input match could retain this RTG
            // buffer instead of producing the first returning chipset frame.
            self.render_generation = self.render_generation.wrapping_add(1);
            self.presentation_latch.reset();
            self.refresh_tv_centre();
            self.autocrop_latch.reset();
            self.present_content_rect = None;
        }
        self.rtg_present_dims = Some((native_w, native_h));
        self.main_presentation_dirty = true;
        self.present_rows = native_h as usize;
        self.present_width = FB_WIDTH;
        self.present_tv_aperture_rows = None;
        self.present_programmable = false;
        self.last_rendered_emulated_frame = Some(emulated_frame);
        self.last_submitted_render_frame = Some(emulated_frame);
        self.record_synchronous_frame();
        Some(true)
    }

    pub(super) fn render_emulated_frame_if_needed(&mut self) -> bool {
        if !self.emu.bus().frame_render_available() {
            return false;
        }
        // Drain in-flight chipset render results first (recycling their
        // buffers) so a stale result cannot land on top of an RTG frame.
        // Their "new frame applied" outcome must propagate to the caller,
        // which uses it to schedule the window redraw.
        let mut rendered = false;
        if self.render_worker.is_some() {
            rendered = self.collect_threaded_render_results(false);
        }
        if let Some(rtg_rendered) = self.render_rtg_frame_if_active() {
            return rendered | rtg_rendered;
        }
        if self.render_worker.is_some() {
            return rendered | self.render_emulated_frame_threaded();
        }
        rendered | self.render_emulated_frame_sync()
    }

    pub(super) fn render_emulated_frame_sync(&mut self) -> bool {
        let emulated_frame = self.emu.bus().emulated_frames();
        if !should_render_emulated_frame(self.last_rendered_emulated_frame, emulated_frame) {
            return false;
        }

        let visible_start_vpos = self.emu.bus().frame_visible_start_vpos();
        let h_shift = if self.hcenter {
            self.presentation_latch
                .presentation_h_shift(&self.emu.bus().frame_render_base(), self.overscan)
        } else {
            0
        };
        let field_content = bitplane::render_for_presentation(self.emu.bus_mut(), &mut self.fb);
        let geometry = self.emu.bus().frame_geometry();
        let canvas_scale = self.emu.bus().frame_canvas_scale();
        let mut next_native_fb = std::mem::take(&mut self.native_recycle_fb);
        let native = self.build_native_glass(h_shift, field_content, &mut next_native_fb);
        let placement = post_process_rendered_field(
            &mut self.fb,
            geometry,
            canvas_scale,
            self.emu.bus().frame_presentation_h_window(),
            self.emu.bus().frame_presentation_v_window(),
            visible_start_vpos,
            h_shift,
            self.overscan,
        );
        // Kept so a host pointer over the picture can be traced back to
        // the rendered pixel under it (the light pen's position).
        self.present_placement = Some(placement);
        let base = self.emu.bus().frame_render_base();
        // Standard 15 kHz fields line-double / weave to 2x rows; a
        // programmable progressive scan already carries every line.
        let mut next_present_fb = std::mem::take(&mut self.render_recycle_fb);
        let (rows, width) = self.deinterlacer.present_field_into(
            &self.fb,
            placement.rows,
            FB_WIDTH * canvas_scale,
            base.bplcon0 & 0x0004 != 0,
            base.long_field,
            !geometry.programmable,
            &mut next_present_fb,
        );
        self.reset_autocrop_latch_across_scan_change(geometry.programmable, rows, width);
        if field_content.is_some() {
            let repeat = if self.overscan == Overscan::Smart && !geometry.programmable {
                content_horizontal_repeat(
                    &next_present_fb,
                    width,
                    rows,
                    field_content.and_then(|rect| placement.content_rect(rect, rows)),
                )
            } else {
                1
            };
            if repeat != self.present_horizontal_repeat {
                self.present_horizontal_repeat = repeat;
                self.main_presentation_dirty = true;
            }
        }
        if self.overscan == Overscan::Smart {
            self.presentation_latch.resolve_smart_centre(
                field_content.and_then(|rect| placement.content_rect(rect, rows)),
                emulated_frame,
                geometry.programmable,
            );
            self.refresh_tv_centre();
        }
        let smoothed = self
            .autocrop_latch
            .resolve(field_content.and_then(|rect| placement.content_rect(rect, rows)));
        if smoothed != self.present_content_rect {
            self.present_content_rect = smoothed;
            self.main_presentation_dirty = true;
        }
        self.smooth_native_content_rect(native);
        let next_tv_aperture_rows = self
            .presentation_latch
            .resolve_tv_aperture(standard_tv_aperture_frame(geometry, rows, &base));
        let unchanged = self.rtg_present_dims.is_none()
            && self.present_tv_aperture_rows == next_tv_aperture_rows
            && self.present_programmable == geometry.programmable
            && presentation_pixels_equal(
                &self.present_fb,
                self.present_rows,
                self.present_width,
                &next_present_fb,
                rows,
                width,
            )
            && self.native_glass_unchanged(native, &next_native_fb);
        if unchanged {
            self.render_recycle_fb = next_present_fb;
            self.native_recycle_fb = next_native_fb;
        } else {
            self.main_presentation_dirty = true;
            let old = std::mem::replace(&mut self.present_fb, next_present_fb);
            self.render_recycle_fb = old;
            self.take_native_glass(native, next_native_fb);
            self.note_present_fb_changed();
            self.present_rows = rows;
            self.present_width = width;
            self.present_tv_aperture_rows = next_tv_aperture_rows;
            self.present_programmable = geometry.programmable;
        }
        self.rtg_present_dims = None;
        self.last_rendered_emulated_frame = Some(emulated_frame);
        self.last_submitted_render_frame = Some(emulated_frame);
        self.record_synchronous_frame();
        true
    }
}

/// The system's identifier for the display a window is on.
#[cfg(target_os = "macos")]
fn window_display_id(window: &Window) -> Option<u32> {
    use winit::platform::macos::MonitorHandleExtMacOS;
    window.current_monitor().map(|monitor| monitor.native_id())
}

/// On Windows the window handle stands for the display: the compositor
/// reports the refresh of the monitor the window is on.
#[cfg(windows)]
fn window_display_id(window: &Window) -> Option<u32> {
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match window.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(handle.hwnd.get() as u32),
        _ => None,
    }
}

#[cfg(windows)]
fn window_hwnd(window: &Window) -> Option<isize> {
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match window.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(handle.hwnd.get()),
        _ => None,
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
fn window_display_id(_window: &Window) -> Option<u32> {
    None
}
