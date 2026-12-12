// SPDX-License-Identifier: GPL-3.0-or-later

//! The picture: the machine's pixel buffer fitted to the surface at 4:3 and
//! written straight into the window's buffer.

use jni::objects::JObject;
use jni::JNIEnv;
use ndk::hardware_buffer_format::HardwareBufferFormat;
use ndk::native_window::NativeWindow;
use std::sync::Mutex;

static WINDOW: Mutex<Option<NativeWindow>> = Mutex::new(None);

pub fn set_surface(env: &JNIEnv, surface: &JObject) {
    let window = if surface.as_raw().is_null() {
        None
    } else {
        // SAFETY: both pointers come from the JNI call that is running.
        unsafe { NativeWindow::from_surface(env.get_raw().cast(), surface.as_raw().cast()) }
    };
    if let Some(window) = &window {
        // Keep the surface's own size; only fix the pixel format.
        let _ = window.set_buffers_geometry(0, 0, Some(HardwareBufferFormat::R8G8B8A8_UNORM));
    }
    *WINDOW.lock().unwrap() = window;
}

/// Draw one frame (`width` x `height`, 0x00RRGGBB) fitted to the window.
pub fn present(pixels: &[u32], width: usize, height: usize) {
    if pixels.len() < width * height || width == 0 || height == 0 {
        return;
    }
    let guard = WINDOW.lock().unwrap();
    let Some(window) = guard.as_ref() else {
        return;
    };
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
