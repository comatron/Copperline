// SPDX-License-Identifier: GPL-3.0-or-later

//! The emulation thread and the state the JNI calls share with it.

use crate::audio::{Output, Ring, TARGET_FRAMES};
use anyhow::{anyhow, Result};
use copperline_libretro::abi;
use copperline_libretro::core::{configuration, Core};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{mpsc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

static DIRS: Mutex<Option<(PathBuf, PathBuf)>> = Mutex::new(None);
static BUTTONS: AtomicU32 = AtomicU32::new(0);
static KEYS: [AtomicBool; 323] = [const { AtomicBool::new(false) }; 323];
static PAUSED: AtomicBool = AtomicBool::new(false);
static RUNNING: Mutex<Option<(mpsc::Sender<()>, JoinHandle<()>)>> = Mutex::new(None);

pub fn set_dirs(system: PathBuf, save: PathBuf) {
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
pub fn pause(paused: bool) {
    PAUSED.store(paused, Ordering::Relaxed);
}

pub fn stop() {
    if let Some((tx, join)) = RUNNING.lock().unwrap().take() {
        let _ = tx.send(());
        let _ = join.join();
    }
}

pub fn start(model: &str, video: &str, content: Option<PathBuf>) -> Result<()> {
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
    let config = configuration(model, video, kickstart, &system)?;
    let (stop_tx, stop_rx) = mpsc::channel::<()>();
    let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
    let model = model.to_string();
    let join = std::thread::Builder::new()
        .name("copperline-emu".into())
        .spawn(move || {
            let mut core = match Core::load_with_system(
                &config,
                content.as_deref(),
                save,
                false,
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

fn run(core: &mut Core, ring: &Ring, stop: &mpsc::Receiver<()>) {
    loop {
        if stop.try_recv().is_ok() {
            return;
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
                _ => 0,
            });
        if let Err(e) = core.advance() {
            log::error!("the machine stopped: {e:#}");
            return;
        }
        let samples = std::mem::take(&mut *core.audio.borrow_mut());
        ring.push(&samples);
        crate::video::present(&core.pixels, core.width, core.height);
    }
}
