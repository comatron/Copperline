// SPDX-License-Identifier: GPL-3.0-or-later

//! The emulation thread and the state the JNI calls share with it.

use crate::audio::{Output, Ring, TARGET_FRAMES};
use anyhow::{anyhow, Result};
use copperline_libretro::abi;
use copperline_libretro::core::{configuration, Core};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::sync::{mpsc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

static DIRS: Mutex<Option<(PathBuf, PathBuf)>> = Mutex::new(None);
static BUTTONS: AtomicU32 = AtomicU32::new(0);
static KEYS: [AtomicBool; 323] = [const { AtomicBool::new(false) }; 323];
static MOUSE_D: [AtomicI32; 2] = [AtomicI32::new(0), AtomicI32::new(0)];
/// Right-stick mouse, -1000..=1000 per axis.
static MOUSE_STICK: [AtomicI32; 2] = [AtomicI32::new(0), AtomicI32::new(0)];
static MOUSE_HELD: AtomicU32 = AtomicU32::new(0);
/// Frames a press stays down at least, so a quick tap is not lost between
/// two frames.
static MOUSE_LATCH: [AtomicU32; 3] = [AtomicU32::new(0), AtomicU32::new(0), AtomicU32::new(0)];
static PAUSED: AtomicBool = AtomicBool::new(false);
/// Extra frames emulated ahead of the one shown (0 = off), then rolled back.
static RUN_AHEAD: AtomicU32 = AtomicU32::new(0);
static RUNNING: Mutex<Option<(mpsc::Sender<Command>, JoinHandle<()>)>> = Mutex::new(None);

enum Command {
    Stop,
    Insert(PathBuf),
}

pub fn set_dirs(system: PathBuf, save: PathBuf) {
    // Netplay stages the host's machine in a temporary directory; Android has no /tmp.
    let tmp = save.join("tmp");
    let _ = std::fs::create_dir_all(&tmp);
    std::env::set_var("TMPDIR", &tmp);
    *DIRS.lock().unwrap() = Some((system, save));
}
pub fn set_buttons(mask: u32) {
    BUTTONS.store(mask, Ordering::Relaxed);
}
pub fn set_key(code: u32, down: bool) {
    if let Some(key) = KEYS.get(code as usize) {
        key.store(down, Ordering::Relaxed);
    }
}
pub fn mouse_move(dx: i32, dy: i32) {
    MOUSE_D[0].fetch_add(dx, Ordering::Relaxed);
    MOUSE_D[1].fetch_add(dy, Ordering::Relaxed);
}
pub fn mouse_stick(x: i32, y: i32) {
    MOUSE_STICK[0].store(x, Ordering::Relaxed);
    MOUSE_STICK[1].store(y, Ordering::Relaxed);
}
/// Button 0 left, 1 right, 2 middle.
pub fn mouse_button(button: u32, down: bool) {
    if button > 2 {
        return;
    }
    if down {
        MOUSE_HELD.fetch_or(1 << button, Ordering::Relaxed);
        MOUSE_LATCH[button as usize].store(3, Ordering::Relaxed);
    } else {
        MOUSE_HELD.fetch_and(!(1 << button), Ordering::Relaxed);
    }
}
fn mouse_down(button: usize) -> bool {
    MOUSE_HELD.load(Ordering::Relaxed) >> button & 1 != 0
        || MOUSE_LATCH[button].load(Ordering::Relaxed) > 0
}
pub fn pause(paused: bool) {
    PAUSED.store(paused, Ordering::Relaxed);
}

pub fn stop() {
    if let Some((tx, join)) = RUNNING.lock().unwrap().take() {
        let _ = tx.send(Command::Stop);
        let _ = join.join();
    }
}

/// Put another disk into DF0 while the machine runs.
pub fn insert(path: PathBuf) -> Result<()> {
    let running = RUNNING.lock().unwrap();
    let (tx, _) = running
        .as_ref()
        .ok_or_else(|| anyhow!("the machine is not running"))?;
    tx.send(Command::Insert(path))
        .map_err(|_| anyhow!("the machine has stopped"))
}

/// `chip=1024;slow=0;fast=2048` (KB) and `wp=1`: what the settings screen
/// changes from the machine's defaults. Returns whether disks are write
/// protected.
fn apply_options(config: &mut copperline::config::Config, options: &str) -> Result<bool> {
    let mut protected = false;
    video_options(options);
    RUN_AHEAD.store(0, Ordering::Relaxed);
    for pair in options.split(';').filter(|p| !p.is_empty()) {
        let (key, value) = pair
            .split_once('=')
            .ok_or_else(|| anyhow!("bad option {pair}"))?;
        let kb = || -> Result<usize> { Ok(value.parse::<usize>()? * 1024) };
        match key {
            "chip" => config.chip_ram_bytes = kb()?,
            "slow" => config.slow_ram_bytes = kb()?,
            "fast" => config.fast_ram_bytes = kb()?,
            "wp" => protected = value == "1",
            "ra" => RUN_AHEAD.store(value.parse::<u32>().unwrap_or(0).min(2), Ordering::Relaxed),
            "fs" if !value.is_empty() => {
                config.audio.floppy_sounds = true;
                config.audio.floppy_sounds_set = Some(value.to_string());
            }
            _ => {}
        }
    }
    Ok(protected)
}

/// The options that only concern the picture: the artwork and the CRT shader.
pub fn video_options(options: &str) {
    let (mut scene, mut backdrop) = (None, None);
    crate::video::set_crt(true);
    for pair in options.split(';').filter(|p| !p.is_empty()) {
        match pair.split_once('=') {
            Some(("scene", v)) if !v.is_empty() => scene = Some(PathBuf::from(v)),
            Some(("bd", v)) if !v.is_empty() => backdrop = Some(PathBuf::from(v)),
            Some(("crt", v)) => crate::video::set_crt(v == "1"),
            _ => {}
        }
    }
    crate::video::set_scene(if scene.is_none() && backdrop.is_none() {
        None
    } else {
        Some(crate::render::SceneSpec {
            image: scene,
            backdrop,
        })
    });
}

/// No machine: show a picture (the "insert Kickstart" screen) in the
/// monitor until something else is started.
pub fn idle(image: PathBuf, options: &str) -> Result<()> {
    stop();
    video_options(options);
    // Built in: the screen must show even when no file could be unpacked.
    let _ = image;
    let img = image::load_from_memory(include_bytes!(
        "../../../android/app/src/main/assets/scenes/insertkick.png"
    ))
    .map_err(|e| anyhow!("insert-Kickstart screen: {e}"))?
    .to_rgba8();
    let (w, h) = (img.width() as usize, img.height() as usize);
    let pixels: Vec<u32> = img
        .pixels()
        .map(|p| u32::from(p[0]) << 16 | u32::from(p[1]) << 8 | u32::from(p[2]))
        .collect();
    let (tx, rx) = mpsc::channel::<Command>();
    let join = std::thread::Builder::new()
        .name("copperline-idle".into())
        .spawn(move || loop {
            match rx.recv_timeout(Duration::from_millis(33)) {
                Ok(Command::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => return,
                _ => {}
            }
            crate::video::present(&pixels, w, h);
        })?;
    *RUNNING.lock().unwrap() = Some((tx, join));
    Ok(())
}

pub fn start(model: &str, video: &str, content: Option<PathBuf>, options: &str) -> Result<()> {
    stop();
    let (system, save) = DIRS
        .lock()
        .unwrap()
        .clone()
        .ok_or_else(|| anyhow!("init was not called"))?;
    let kickstart = {
        let lower = model.to_ascii_lowercase();
        system.join(format!("kickstart-{lower}.rom")).is_file()
            || system.join("kickstart.rom").is_file()
    };
    let mut config = configuration(model, video, kickstart, &system)?;
    let protected = apply_options(&mut config, options)?;
    let (stop_tx, stop_rx) = mpsc::channel::<Command>();
    let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
    let model = model.to_string();
    let join = std::thread::Builder::new()
        .name("copperline-emu".into())
        .spawn(move || {
            let mut core = match Core::load_with_system(
                &config,
                content.as_deref(),
                save,
                protected,
                &system,
                false,
            ) {
                Ok(core) => core,
                Err(e) => {
                    let _ = ready_tx.send(Err(format!("{e:#}")));
                    return;
                }
            };
            let ring = Ring::default();
            let _output = match Output::start(ring.clone()) {
                Ok(o) => Some(o),
                Err(e) => {
                    log::warn!("no audio: {e:#}");
                    None
                }
            };
            let _ = ready_tx.send(Ok(()));
            log::info!("running {model}");
            run(&mut core, &ring, &stop_rx);
        })?;
    match ready_rx.recv() {
        Ok(Ok(())) => {
            *RUNNING.lock().unwrap() = Some((stop_tx, join));
            Ok(())
        }
        Ok(Err(e)) => {
            let _ = join.join();
            Err(anyhow!(e))
        }
        Err(_) => Err(anyhow!("the emulation thread ended at once")),
    }
}

fn insert_disk(core: &mut Core, path: &std::path::Path) -> Result<()> {
    core.set_ejected(true)?;
    if core.disks.is_empty() {
        core.add()?;
    }
    core.replace(0, Some(path))?;
    core.select(0)?;
    core.set_ejected(false)
}

fn run(core: &mut Core, ring: &Ring, commands: &mpsc::Receiver<Command>) {
    let mut state: Vec<u8> = Vec::new();
    loop {
        match commands.try_recv() {
            Ok(Command::Stop) | Err(mpsc::TryRecvError::Disconnected) => return,
            Ok(Command::Insert(path)) => {
                if let Err(e) = insert_disk(core, &path) {
                    log::warn!("disk change failed: {e:#}");
                }
            }
            Err(mpsc::TryRecvError::Empty) => {}
        }
        // The sound card is the clock: run a frame when the ring has room.
        let sound_frames = core.av_info().timing.sample_rate / core.av_info().timing.fps;
        if PAUSED.load(Ordering::Relaxed)
            || ring.fill() as f64 > TARGET_FRAMES as f64 - sound_frames * 0.5 + sound_frames
        {
            std::thread::sleep(Duration::from_micros(500));
            continue;
        }
        let buttons = BUTTONS.load(Ordering::Relaxed);
        core.controls
            .poll(&mut core.emu, |port, device, id| match device {
                abi::KEYBOARD => KEYS
                    .get(id as usize)
                    .map_or(0, |k| i16::from(k.load(Ordering::Relaxed))),
                abi::JOYPAD if port == 0 => i16::from(buttons >> id & 1 != 0),
                abi::MOUSE if port == 0 => match id {
                    0 | 1 => {
                        let axis = id as usize;
                        let moved = MOUSE_D[axis].swap(0, Ordering::Relaxed)
                            + MOUSE_STICK[axis].load(Ordering::Relaxed) / 100;
                        moved.clamp(-32768, 32767) as i16
                    }
                    2 => i16::from(mouse_down(0)),
                    3 => i16::from(mouse_down(1)),
                    6 => i16::from(mouse_down(2)),
                    _ => 0,
                },
                _ => 0,
            });
        for latch in &MOUSE_LATCH {
            let _ = latch.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1));
        }
        if let Err(e) = core.advance() {
            log::error!("the machine stopped: {e:#}");
            return;
        }
        let samples = std::mem::take(&mut *core.audio.borrow_mut());
        let ahead = RUN_AHEAD.load(Ordering::Relaxed);
        if ahead > 0 {
            // Run-ahead: remember this frame, emulate `ahead` more with the same input, show
            // the last of them (the picture the input will produce) and go back.
            state.resize(core.state_capacity, 0);
            let result = core.serialize(&mut state).and_then(|()| {
                for _ in 0..ahead {
                    core.advance()?;
                }
                crate::video::present(&core.pixels, core.width, core.height);
                core.unserialize(&state)
            });
            core.audio.borrow_mut().clear();
            if let Err(e) = result {
                log::error!("run-ahead off: {e:#}");
                RUN_AHEAD.store(0, Ordering::Relaxed);
                crate::video::present(&core.pixels, core.width, core.height);
            }
            ring.push(&samples);
            continue;
        }
        ring.push(&samples);
        crate::video::present(&core.pixels, core.width, core.height);
    }
}

/// What a netplay session is doing, for the screen: `state|text` with state 0 = none,
/// 1 = setting up, 2 = playing, 3 = failed.
static NET_STATUS: Mutex<String> = Mutex::new(String::new());

pub fn net_status() -> String {
    NET_STATUS.lock().unwrap().clone()
}

fn set_net_status(state: u8, text: impl AsRef<str>) {
    *NET_STATUS.lock().unwrap() = format!("{state}|{}", text.as_ref());
}

/// Start a netplay session as `host` or `guest`. A host returns its invitation code, a guest
/// pastes the host's. The guest needs no Kickstart or disk: the host sends its whole machine.
#[allow(clippy::too_many_arguments)]
pub fn netplay_start(
    role: &str,
    code: &str,
    model: &str,
    video: &str,
    content: Option<PathBuf>,
    options: &str,
    delay: u8,
    rollback: u8,
    relay_only: bool,
) -> Result<String> {
    use copperline::netplay::{internet, ConnectionOptions, Session};
    stop();
    let (system, save) = DIRS
        .lock()
        .unwrap()
        .clone()
        .ok_or_else(|| anyhow!("init was not called"))?;
    let host = role == "host";
    let (mut config, protected, net, invitation) = if host {
        let kickstart = {
            let lower = model.to_ascii_lowercase();
            system.join(format!("kickstart-{lower}.rom")).is_file()
                || system.join("kickstart.rom").is_file()
        };
        let mut config = configuration(model, video, kickstart, &system)?;
        let protected = apply_options(&mut config, options)?;
        let net = internet::Options::host(delay, rollback, 2, "", relay_only, 0)?;
        let invitation = net.invitation.encode()?;
        (config, protected, net, invitation)
    } else {
        video_options(options);
        RUN_AHEAD.store(0, Ordering::Relaxed);
        let config = copperline::netplay::guest_config(&copperline::config::RawConfig::default())?;
        (
            config,
            true,
            internet::Options::join(code, relay_only)?,
            String::new(),
        )
    };
    // Both sides play with joysticks, on the interpreter and the deterministic clock.
    config.port_devices = [
        copperline::bus::PortDevice::Joystick,
        copperline::bus::PortDevice::Joystick,
    ];
    config.cpu_jit = false;
    copperline::netplay::prepare_config(&mut config)?;
    let (stop_tx, stop_rx) = mpsc::channel::<Command>();
    let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
    set_net_status(1, "Verbindung wird aufgebaut ...");
    let join = std::thread::Builder::new()
        .name("copperline-emu".into())
        .spawn(move || {
            let mut core = match Core::load_with_system(
                &config,
                content.as_deref().filter(|_| host),
                save,
                protected,
                &system,
                true,
            ) {
                Ok(core) => core,
                Err(e) => {
                    let _ = ready_tx.send(Err(format!("{e:#}")));
                    return;
                }
            };
            let mut session = match Session::new(
                ConnectionOptions::Internet(Box::new(net)),
                &mut core.emu,
                &config,
            ) {
                Ok(session) => session,
                Err(e) => {
                    let _ = ready_tx.send(Err(format!("{e:#}")));
                    return;
                }
            };
            let ring = Ring::default();
            let _output = match Output::start(ring.clone()) {
                Ok(o) => Some(o),
                Err(e) => {
                    log::warn!("no audio: {e:#}");
                    None
                }
            };
            let _ = ready_tx.send(Ok(()));
            run_netplay(&mut core, &mut session, &ring, &stop_rx);
        })?;
    match ready_rx.recv() {
        Ok(Ok(())) => {
            *RUNNING.lock().unwrap() = Some((stop_tx, join));
            Ok(invitation)
        }
        Ok(Err(e)) => {
            let _ = join.join();
            set_net_status(3, &e);
            Err(anyhow!(e))
        }
        Err(_) => Err(anyhow!("the emulation thread ended at once")),
    }
}

fn run_netplay(
    core: &mut Core,
    session: &mut copperline::netplay::Session,
    ring: &Ring,
    commands: &mpsc::Receiver<Command>,
) {
    let mut local = copperline::netplay::LocalInput::default();
    let mut last_text = String::new();
    let mut last_report = std::time::Instant::now();
    loop {
        match commands.try_recv() {
            Ok(Command::Stop) | Err(mpsc::TryRecvError::Disconnected) => {
                set_net_status(0, "");
                return;
            }
            Ok(Command::Insert(_)) | Err(mpsc::TryRecvError::Empty) => {}
        }
        let sound_frames = core.av_info().timing.sample_rate / core.av_info().timing.fps;
        let room = !PAUSED.load(Ordering::Relaxed)
            && (ring.fill() as f64) <= TARGET_FRAMES as f64 - sound_frames * 0.5 + sound_frames;
        // Libretro ids to the wire order: up, down, left, right, fire, second button.
        let pad = BUTTONS.load(Ordering::Relaxed);
        let mut buttons = 0u16;
        for (bit, id) in [4, 5, 6, 7, 0, 8].into_iter().enumerate() {
            buttons |= u16::from(pad >> id & 1 != 0) << bit;
        }
        local.held.buttons = buttons;
        for (code, key) in KEYS.iter().enumerate() {
            if let Some(raw) = copperline_libretro::input::raw_key(code as u32) {
                if raw < 128 {
                    local.held.set_key(raw, key.load(Ordering::Relaxed));
                }
            }
        }
        match session.step_local(&mut core.emu, &mut local, room) {
            Ok(true) => {
                core.render();
                let samples = std::mem::take(&mut *core.audio.borrow_mut());
                ring.push(&samples);
                crate::video::present(&core.pixels, core.width, core.height);
            }
            Ok(false) => std::thread::sleep(Duration::from_micros(400)),
            Err(e) => {
                log::error!("netplay stopped: {e:#}");
                set_net_status(3, format!("{e:#}"));
                return;
            }
        }
        if let Some(progress) = session.take_progress() {
            last_text = progress;
        }
        if last_report.elapsed() >= Duration::from_millis(500) {
            last_report = std::time::Instant::now();
            let status = session.status();
            if status.connected {
                set_net_status(
                    2,
                    format!(
                        "Verbunden ({}) - Bild {}, Rollbacks {}",
                        session.route(),
                        status.frame,
                        status.rollbacks
                    ),
                );
            } else {
                set_net_status(1, &last_text);
            }
        }
    }
}
