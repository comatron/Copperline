// SPDX-License-Identifier: GPL-3.0-or-later

//! Android frontend: the JNI surface the Kotlin app talks to. The emulator
//! runs on its own thread; the app hands it a `Surface`, the controller
//! state and the paths of the ROM and disk, and gets video and sound out.
//!
//! The machine itself is the libretro core's `Core` (media loading, input
//! latching, the renderer to a pixel buffer), so a game behaves here as it
//! does in the libretro build.

#![cfg(target_os = "android")]

mod audio;
mod render;
mod runner;
mod scene;
mod video;

use jni::objects::{JClass, JObject, JString};
use jni::sys::{jboolean, jint, jstring};
use jni::JNIEnv;

fn text(env: &mut JNIEnv, s: &JString) -> Option<String> {
    if s.as_raw().is_null() {
        return None;
    }
    env.get_string(s).ok().map(Into::into)
}

fn reply(env: &mut JNIEnv, error: Option<String>) -> jstring {
    match error {
        Some(e) => env
            .new_string(e)
            .map(|s| s.into_raw())
            .unwrap_or(std::ptr::null_mut()),
        None => std::ptr::null_mut(),
    }
}

/// `Native.init(systemDir, saveDir)`: where Kickstart images live and where
/// saves go. Called once before `start`.
#[no_mangle]
pub extern "system" fn Java_de_comatron_copperline_Native_init(
    mut env: JNIEnv,
    _class: JClass,
    system: JString,
    save: JString,
) {
    android_logger::init_once(
        android_logger::Config::default()
            .with_max_level(log::LevelFilter::Info)
            .with_tag("copperline"),
    );
    if let (Some(system), Some(save)) = (text(&mut env, &system), text(&mut env, &save)) {
        runner::set_dirs(system.into(), save.into());
    }
}

/// `Native.start(model, video, content)`: builds the machine and starts
/// running it. `content` is the disk or CD image, or null for none. Returns
/// null on success, else the error text.
#[no_mangle]
pub extern "system" fn Java_de_comatron_copperline_Native_start(
    mut env: JNIEnv,
    _class: JClass,
    model: JString,
    video: JString,
    content: JString,
    options: JString,
) -> jstring {
    let model = text(&mut env, &model).unwrap_or_else(|| "A500".into());
    let video = text(&mut env, &video).unwrap_or_else(|| "PAL".into());
    let content = text(&mut env, &content);
    let options = text(&mut env, &options).unwrap_or_default();
    let error = runner::start(&model, &video, content.as_deref().map(Into::into), &options).err();
    reply(&mut env, error.map(|e| format!("{e:#}")))
}

#[no_mangle]
pub extern "system" fn Java_de_comatron_copperline_Native_stop(_env: JNIEnv, _class: JClass) {
    runner::stop();
}

#[no_mangle]
pub extern "system" fn Java_de_comatron_copperline_Native_pause(
    _env: JNIEnv,
    _class: JClass,
    paused: jboolean,
) {
    runner::pause(paused != 0);
}

/// `Native.setSurface(surface)`: the picture goes to this surface; null
/// detaches it (the app went to the background).
#[no_mangle]
pub extern "system" fn Java_de_comatron_copperline_Native_setSurface(
    env: JNIEnv,
    _class: JClass,
    surface: JObject,
) {
    video::set_surface(&env, &surface);
}

/// `Native.setButtons(mask)`: the joypad as libretro numbers it (bit 0 B,
/// 1 Y, 2 select, 3 start, 4 up, 5 down, 6 left, 7 right, 8 A, 9 X, 10 L,
/// 11 R).
#[no_mangle]
pub extern "system" fn Java_de_comatron_copperline_Native_setButtons(
    _env: JNIEnv,
    _class: JClass,
    mask: jint,
) {
    runner::set_buttons(mask as u32);
}

/// `Native.setKey(code, down)`: a keyboard key by its libretro code.
#[no_mangle]
pub extern "system" fn Java_de_comatron_copperline_Native_setKey(
    _env: JNIEnv,
    _class: JClass,
    code: jint,
    down: jboolean,
) {
    runner::set_key(code as u32, down != 0);
}

/// `Native.mouseMove(dx, dy)`: relative mouse motion in Amiga mouse units.
#[no_mangle]
pub extern "system" fn Java_de_comatron_copperline_Native_mouseMove(
    _env: JNIEnv,
    _class: JClass,
    dx: jint,
    dy: jint,
) {
    runner::mouse_move(dx, dy);
}

/// `Native.mouseStick(x, y)`: a stick driving the mouse, -1000..=1000.
#[no_mangle]
pub extern "system" fn Java_de_comatron_copperline_Native_mouseStick(
    _env: JNIEnv,
    _class: JClass,
    x: jint,
    y: jint,
) {
    runner::mouse_stick(x, y);
}

/// `Native.mouseButton(button, down)`: 0 left, 1 right, 2 middle.
#[no_mangle]
pub extern "system" fn Java_de_comatron_copperline_Native_mouseButton(
    _env: JNIEnv,
    _class: JClass,
    button: jint,
    down: jboolean,
) {
    runner::mouse_button(button as u32, down != 0);
}

/// `Native.insertDisk(path)`: change the disk in DF0 while running. Returns
/// null on success, else the error text.
#[no_mangle]
pub extern "system" fn Java_de_comatron_copperline_Native_insertDisk(
    mut env: JNIEnv,
    _class: JClass,
    path: JString,
) -> jstring {
    let error = match text(&mut env, &path) {
        Some(path) => runner::insert(path.into()).err(),
        None => None,
    };
    reply(&mut env, error.map(|e| format!("{e:#}")))
}

/// `Native.setPicture(x, y, w, h)`: where the picture goes on the surface,
/// in pixels.
#[no_mangle]
pub extern "system" fn Java_de_comatron_copperline_Native_setPicture(
    _env: JNIEnv,
    _class: JClass,
    x: jni::sys::jfloat,
    y: jni::sys::jfloat,
    w: jni::sys::jfloat,
    h: jni::sys::jfloat,
) {
    video::set_picture(x, y, w, h);
}

/// `Native.idle(image, options)`: no machine, just this picture in the
/// monitor. Returns null on success, else the error text.
#[no_mangle]
pub extern "system" fn Java_de_comatron_copperline_Native_idle(
    mut env: JNIEnv,
    _class: JClass,
    image: JString,
    options: JString,
) -> jstring {
    let image = text(&mut env, &image).unwrap_or_default();
    let options = text(&mut env, &options).unwrap_or_default();
    let error = runner::idle(image.into(), &options).err();
    reply(&mut env, error.map(|e| format!("{e:#}")))
}

/// `Native.setLook(options)`: change the artwork and the CRT shader while
/// the machine runs.
#[no_mangle]
pub extern "system" fn Java_de_comatron_copperline_Native_setLook(
    mut env: JNIEnv,
    _class: JClass,
    options: JString,
) {
    let options = text(&mut env, &options).unwrap_or_default();
    runner::video_options(&options);
}

/// `Native.netplayStart(role, code, model, video, content, options, delay, rollback, relayOnly)`:
/// "host" or "guest". Returns `!error`, else the host's invitation code (empty for a guest).
#[no_mangle]
pub extern "system" fn Java_de_comatron_copperline_Native_netplayStart(
    mut env: JNIEnv,
    _class: JClass,
    role: JString,
    code: JString,
    model: JString,
    video: JString,
    content: JString,
    options: JString,
    delay: jint,
    rollback: jint,
    relay_only: jboolean,
) -> jstring {
    let answer = (|| {
        let role = text(&mut env, &role).unwrap_or_default();
        let code = text(&mut env, &code).unwrap_or_default();
        let model = text(&mut env, &model).unwrap_or_default();
        let video = text(&mut env, &video).unwrap_or_default();
        let content = text(&mut env, &content).map(std::path::PathBuf::from);
        let options = text(&mut env, &options).unwrap_or_default();
        runner::netplay_start(
            &role,
            &code,
            &model,
            &video,
            content,
            &options,
            delay as u8,
            rollback as u8,
            relay_only != 0,
        )
    })();
    let out = match answer {
        Ok(code) => code,
        Err(e) => format!("!{e:#}"),
    };
    env.new_string(out)
        .map(|s| s.into_raw())
        .unwrap_or(std::ptr::null_mut())
}

/// `Native.netplayStatus()`: `state|text`, see `runner::net_status`.
#[no_mangle]
pub extern "system" fn Java_de_comatron_copperline_Native_netplayStatus(
    mut env: JNIEnv,
    _class: JClass,
) -> jstring {
    env.new_string(runner::net_status())
        .map(|s| s.into_raw())
        .unwrap_or(std::ptr::null_mut())
}
