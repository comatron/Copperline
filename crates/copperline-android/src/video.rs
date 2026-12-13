// SPDX-License-Identifier: GPL-3.0-or-later

//! The picture: drawn on the GPU through the CRT shader; if no GPU path
//! can be had, the pixel buffer is fitted at 4:3 and written straight into
//! the window's buffer.

use crate::render::{Renderer, SceneSpec};
use jni::objects::JObject;
use jni::JNIEnv;
use ndk::hardware_buffer_format::HardwareBufferFormat;
use ndk::native_window::NativeWindow;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;

struct Presenter {
    window: Option<NativeWindow>,
    renderer: Option<Renderer>,
    /// The GPU path failed for this window; use the software blit.
    software: bool,
}

static PRESENTER: Mutex<Presenter> = Mutex::new(Presenter {
    window: None,
    renderer: None,
    software: false,
});
/// The artwork around the picture, if any.
static SCENE: Mutex<Option<SceneSpec>> = Mutex::new(None);
/// Where the app wants the picture: x, y, width, height in surface pixels.
static PICTURE: Mutex<Option<(f32, f32, f32, f32)>> = Mutex::new(None);
/// CRT strength in percent (0 = plain picture).
static CRT: AtomicU32 = AtomicU32::new(100);

pub fn set_crt(on: bool) {
    CRT.store(if on { 100 } else { 0 }, Ordering::Relaxed);
}

pub fn set_picture(x: f32, y: f32, w: f32, h: f32) {
    *PICTURE.lock().unwrap() = Some((x, y, w, h));
}

/// Choose the artwork; takes effect from the next frame.
pub fn set_scene(spec: Option<SceneSpec>) {
    let changed = {
        let mut scene = SCENE.lock().unwrap();
        let changed = *scene != spec;
        *scene = spec;
        changed
    };
    if changed {
        let mut p = PRESENTER.lock().unwrap();
        p.renderer = None;
        p.software = false;
    }
}

pub fn set_surface(env: &JNIEnv, surface: &JObject) {
    let window = if surface.as_raw().is_null() {
        None
    } else {
        // SAFETY: both pointers come from the JNI call that is running.
        unsafe { NativeWindow::from_surface(env.get_raw().cast(), surface.as_raw().cast()) }
    };
    let mut p = PRESENTER.lock().unwrap();
    // The GPU surface must be gone before the window it draws on.
    p.renderer = None;
    p.software = false;
    p.window = window;
}

/// Draw one frame (`width` x `height`, 0x00RRGGBB) fitted to the window.
fn blit(window: &NativeWindow, pixels: &[u32], width: usize, height: usize) {
    if pixels.len() < width * height || width == 0 || height == 0 {
        return;
    }
    let Ok(mut buffer) = window.lock(None) else {
        return;
    };
    let (dw, dh, stride) = (
        buffer.width() as usize,
        buffer.height() as usize,
        buffer.stride() as usize,
    );
    let Some(bytes) = buffer.bytes() else {
        return;
    };
    if bytes.len() < stride * dh * 4 || dw == 0 || dh == 0 {
        return;
    }
    // SAFETY: the buffer is 4-byte aligned RGBA of `stride * dh` pixels.
    let dst =
        unsafe { std::slice::from_raw_parts_mut(bytes.as_mut_ptr().cast::<u32>(), stride * dh) };
    let (tw, th) = if dw * 3 >= dh * 4 {
        (dh * 4 / 3, dh)
    } else {
        (dw, dw * 3 / 4)
    };
    let (ox, oy) = ((dw - tw) / 2, (dh - th) / 2);
    let black = 0xFF00_0000u32;
    let columns: Vec<usize> = (0..tw).map(|x| x * width / tw).collect();
    for y in 0..dh {
        let row = &mut dst[y * stride..y * stride + dw];
        if y < oy || y >= oy + th {
            row.fill(black);
            continue;
        }
        row[..ox].fill(black);
        row[ox + tw..].fill(black);
        let source = &pixels[((y - oy) * height / th) * width..][..width];
        for (out, &x) in row[ox..ox + tw].iter_mut().zip(&columns) {
            let p = source[x];
            *out = black | (p & 0xFF) << 16 | (p & 0xFF00) | (p >> 16 & 0xFF);
        }
    }
}

/// Draw one frame (`width` x `height`, 0x00RRGGBB).
pub fn present(pixels: &[u32], width: usize, height: usize) {
    if pixels.len() < width * height || width == 0 || height == 0 {
        return;
    }
    let mut p = PRESENTER.lock().unwrap();
    let Some(window) = p.window.clone() else {
        return;
    };
    if p.renderer.is_none() && !p.software {
        let spec = SCENE.lock().unwrap().clone();
        match Renderer::new(window.clone(), spec.as_ref()) {
            Ok(r) => p.renderer = Some(r),
            Err(e) => {
                log::error!("GPU picture unavailable, drawing in software: {e:#}");
                p.software = true;
                let _ =
                    window.set_buffers_geometry(0, 0, Some(HardwareBufferFormat::R8G8B8A8_UNORM));
            }
        }
    }
    let strength = CRT.load(Ordering::Relaxed) as f32 / 100.0;
    if let Some(r) = p.renderer.as_mut() {
        let picture = *PICTURE.lock().unwrap();
        r.draw(pixels, width, height, strength, picture);
    } else {
        blit(&window, pixels, width, height);
    }
}
