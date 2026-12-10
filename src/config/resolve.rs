//! Environment-variable overrides applied on top of a loaded config.
use super::*;
use anyhow::Result;
use std::path::PathBuf;
/// Resolve the phosphor persistence fraction: the `COPPERLINE_PHOSPHOR`
/// env var (0.0..=0.95) overrides the `[display] phosphor` config for one
/// run.
pub fn resolve_phosphor(from_config: f32) -> f32 {
    match crate::envcfg::var("COPPERLINE_PHOSPHOR") {
        Some(v) => match v.trim().parse::<f32>() {
            Ok(p) if (0.0..=0.95).contains(&p) => p,
            _ => {
                log::warn!(
                    "COPPERLINE_PHOSPHOR must be between 0.0 and 0.95, got {v:?}; using config value"
                );
                from_config
            }
        },
        None => from_config,
    }
}

/// Resolve deinterlacing: the `COPPERLINE_DEINTERLACE` env var overrides
/// the `[display] deinterlace` config for one run (any value other than
/// 0/false/off/no enables it).
pub fn resolve_deinterlace(from_config: bool) -> bool {
    match crate::envcfg::var("COPPERLINE_DEINTERLACE") {
        Some(v) => !matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "off" | "no"
        ),
        None => from_config,
    }
}

/// Resolve the presented overscan mode: the `COPPERLINE_OVERSCAN` env var
/// (full/tv/smart) overrides the `[display] overscan` config for one run. The
/// image-regression harness pins "full" so its baselines always carry the
/// whole overscan field regardless of the config default.
pub fn resolve_overscan(from_config: Overscan) -> Overscan {
    match crate::envcfg::var("COPPERLINE_OVERSCAN") {
        Some(v) => match parse_overscan(&v) {
            Ok(o) => o,
            Err(e) => {
                log::warn!("ignoring COPPERLINE_OVERSCAN: {e}");
                from_config
            }
        },
        None => from_config,
    }
}

/// Resolve the presentation pixel aspect: the `COPPERLINE_PIXEL_ASPECT`
/// env var (tv/square) overrides the `[display] pixel_aspect` config for
/// one run, so headless A/B captures can pin a mode without editing the
/// config.
pub fn resolve_pixel_aspect(from_config: PixelAspect) -> PixelAspect {
    match crate::envcfg::var("COPPERLINE_PIXEL_ASPECT") {
        Some(v) => match parse_pixel_aspect(&v) {
            Ok(a) => a,
            Err(e) => {
                log::warn!("ignoring COPPERLINE_PIXEL_ASPECT: {e}");
                from_config
            }
        },
        None => from_config,
    }
}

/// Resolve the window shader pass: the `COPPERLINE_SHADER` env var (a
/// preset name or a `.wgsl` path) overrides the `[display] shader` config
/// for one run.
pub fn resolve_shader(from_config: ShaderMode) -> ShaderMode {
    match crate::envcfg::var("COPPERLINE_SHADER") {
        Some(v) => match parse_shader(&v) {
            Ok(m) => m,
            Err(e) => {
                log::warn!("ignoring COPPERLINE_SHADER: {e}");
                from_config
            }
        },
        None => from_config,
    }
}

/// Resolve the shader mix: the `COPPERLINE_SHADER_STRENGTH` env var
/// (0.0..=1.0) overrides the `[display] shader_strength` config for one
/// run.
pub fn resolve_shader_strength(from_config: f32) -> f32 {
    match crate::envcfg::var("COPPERLINE_SHADER_STRENGTH") {
        Some(v) => match v.trim().parse::<f32>() {
            Ok(p) if (0.0..=1.0).contains(&p) => p,
            _ => {
                log::warn!(
                    "COPPERLINE_SHADER_STRENGTH must be between 0.0 and 1.0, got {v:?}; using config value"
                );
                from_config
            }
        },
        None => from_config,
    }
}

/// Resolve the monitor bezel: the `COPPERLINE_BEZEL` env var (a style name,
/// or the 0/1-style on-off spellings it took when there was only one frame)
/// overrides the `[display] bezel` config for one run. An unreadable value
/// leaves the config's choice alone.
pub fn resolve_bezel(from_config: BezelStyle) -> BezelStyle {
    let Some(v) = crate::envcfg::var("COPPERLINE_BEZEL") else {
        return from_config;
    };
    match v.trim().to_ascii_lowercase().as_str() {
        "0" | "false" | "off" | "no" | "none" => BezelStyle::None,
        "1" | "true" | "on" | "yes" => BezelStyle::Model1084,
        other => parse_bezel(other).unwrap_or(from_config),
    }
}

/// Resolve the bezel sticker folder: the `COPPERLINE_BEZEL_STICKERS` env
/// var overrides the `[display] bezel_stickers` config for one run; an
/// empty value disables stickers the config turned on.
pub fn resolve_bezel_stickers(from_config: Option<PathBuf>) -> Option<PathBuf> {
    match crate::envcfg::var("COPPERLINE_BEZEL_STICKERS") {
        Some(v) if v.trim().is_empty() => None,
        Some(v) => Some(PathBuf::from(v.trim())),
        None => from_config,
    }
}

/// Resolve the scene image for `bezel = "scene"`: the `COPPERLINE_SCENE`
/// env var overrides the `[display] scene` config for one run; an empty
/// value clears a scene the config named.
pub fn resolve_scene(from_config: Option<PathBuf>) -> Option<PathBuf> {
    match crate::envcfg::var("COPPERLINE_SCENE") {
        Some(v) if v.trim().is_empty() => None,
        Some(v) => Some(PathBuf::from(v.trim())),
        None => from_config,
    }
}

/// The scene image in force for this run. Set from the configuration
/// before the window exists, and again when the launcher switches
/// machine; read by the window when it loads the scene. A process-wide
/// setting like the other `[display]` knobs the window reads once, so the
/// window's constructor takes no extra argument for it.
static SCENE_PATH: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

pub fn set_scene_path(path: Option<PathBuf>) {
    *SCENE_PATH
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = path;
}

/// Resolve the scene backdrop: the `COPPERLINE_SCENE_BACKDROP` env var
/// overrides `[display] scene_backdrop` for one run; empty clears it.
pub fn resolve_scene_backdrop(from_config: Option<String>) -> Option<String> {
    match crate::envcfg::var("COPPERLINE_SCENE_BACKDROP") {
        Some(v) if v.trim().is_empty() => None,
        Some(v) => Some(v.trim().to_string()),
        None => from_config,
    }
}

static SCENE_BACKDROP: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// The last backdrop that was set: what the menus offer to switch back on
/// after it has been turned off.
static SCENE_BACKDROP_OFFER: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

pub fn scene_backdrop_offer() -> Option<String> {
    SCENE_BACKDROP_OFFER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// A short name for a backdrop spec: the file name of a shader without its
/// extension and a leading `backdrop-`/`backdrop_`, in words with capitals
/// (`backdrop-cabin-bright.wgsl` is "Cabin Bright").
pub fn scene_backdrop_label(spec: &str) -> String {
    let stem = std::path::Path::new(spec)
        .file_stem()
        .map_or_else(|| spec.to_string(), |s| s.to_string_lossy().into_owned());
    let lower = stem.to_lowercase();
    let short = lower
        .strip_prefix("backdrop-")
        .or_else(|| lower.strip_prefix("backdrop_"))
        .unwrap_or(&lower);
    short
        .split(['-', '_', ' '])
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut chars = w.chars();
            chars
                .next()
                .map(|c| c.to_uppercase().collect::<String>() + chars.as_str())
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The backdrop shaders to choose from: every `backdrop-*.wgsl` (or
/// `backdrop_*.wgsl`) in the scene library folder, by name, plus `current`
/// when it names a shader that lives elsewhere. Each is the path as a
/// `scene_backdrop` value.
pub fn scene_backdrop_choices(
    library: Option<&std::path::Path>,
    current: Option<&str>,
) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    if let Some(dir) = library {
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                let Some(name) = path.file_name().map(|n| n.to_string_lossy().to_lowercase())
                else {
                    continue;
                };
                let shader = name.ends_with(".wgsl")
                    && (name.starts_with("backdrop-") || name.starts_with("backdrop_"));
                if shader && path.is_file() {
                    found.push(path.to_string_lossy().into_owned());
                }
            }
        }
    }
    found.sort_by_key(|p| p.to_lowercase());
    if let Some(cur) = current {
        if !found.iter().any(|p| p.eq_ignore_ascii_case(cur)) {
            found.push(cur.to_string());
        }
    }
    found
}

pub fn set_scene_backdrop(spec: Option<String>) {
    if spec.is_none() {
        // Switched off on purpose: nothing is waiting to come back.
        *SCENE_BACKDROP_PARKED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }
    if spec.is_some() {
        *SCENE_BACKDROP_OFFER
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = spec.clone();
    }
    *SCENE_BACKDROP
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = spec;
}

/// A backdrop put aside because a whole-window bezel is showing (a theme
/// fills the window, so a backdrop and a theme never run together). It
/// comes back when a monitor is chosen again.
static SCENE_BACKDROP_PARKED: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// Put the current backdrop aside and switch it off. No-op without one.
pub fn park_scene_backdrop() {
    if let Some(spec) = scene_backdrop() {
        *SCENE_BACKDROP_PARKED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(spec);
        *SCENE_BACKDROP
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }
}

/// Bring a parked backdrop back, unless one is already set.
pub fn unpark_scene_backdrop() {
    let parked = SCENE_BACKDROP_PARKED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    if let Some(spec) = parked {
        if scene_backdrop().is_none() {
            set_scene_backdrop(Some(spec));
        }
    }
}

pub fn scene_backdrop() -> Option<String> {
    SCENE_BACKDROP
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// Resolve the scene library folder: `COPPERLINE_SCENE_LIBRARY` overrides
/// `[display] scene_library` for one run; empty clears it.
pub fn resolve_scene_library(from_config: Option<PathBuf>) -> Option<PathBuf> {
    match crate::envcfg::var("COPPERLINE_SCENE_LIBRARY") {
        Some(v) if v.trim().is_empty() => None,
        Some(v) => Some(PathBuf::from(v.trim())),
        None => from_config,
    }
}

static SCENE_LIBRARY: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

pub fn set_scene_library(path: Option<PathBuf>) {
    *SCENE_LIBRARY
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = path;
}

pub fn scene_library() -> Option<PathBuf> {
    SCENE_LIBRARY
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

pub fn scene_path() -> Option<PathBuf> {
    SCENE_PATH
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// Resolve the performance overlay: the `COPPERLINE_PERF_OVERLAY` env var
/// (0/false/off/no disables, anything else enables) overrides the
/// `[display] perf_overlay` config for one run.
pub fn resolve_perf_overlay(from_config: bool) -> bool {
    match crate::envcfg::var("COPPERLINE_PERF_OVERLAY") {
        Some(v) => !matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "off" | "no"
        ),
        None => from_config,
    }
}

/// Resolve the screen tint: the `COPPERLINE_TINT` env var (a tint name)
/// overrides the `[display] tint` config for one run.
pub fn resolve_tint(from_config: Tint) -> Tint {
    match crate::envcfg::var("COPPERLINE_TINT") {
        Some(v) => match parse_tint(&v) {
            Ok(t) => t,
            Err(e) => {
                log::warn!("ignoring COPPERLINE_TINT: {e}");
                from_config
            }
        },
        None => from_config,
    }
}

/// Substitute the bundled AROS ROM when the user named no ROM. The default
/// `rom_path` is a sentinel ([`BUNDLED_AROS_ROM`]); any real path from
/// `rom = "..."` or the CLI argument replaces it before this runs and is left
/// untouched. When the sentinel survives, locate the bundled AROS main +
/// extended ROM pair and rewrite the config to point at them, so every
/// downstream consumer (start-up banner, window title, save states) sees the
/// real paths. An explicit `extended_rom` still wins over the AROS one.
pub fn resolve_bundled_rom(cfg: &mut Config) -> Result<()> {
    // An A4091 may want its bundled ROM regardless of what Kickstart is in use.
    resolve_bundled_a2091_rom(cfg)?;
    resolve_bundled_a4091_rom(cfg)?;
    resolve_bundled_lide_rom(cfg)?;
    resolve_bundled_fmv_rom(cfg)?;
    resolve_bundled_hrtmon_rom(cfg)?;
    if cfg.rom_path != Path::new(BUNDLED_AROS_ROM) {
        return Ok(());
    }
    let aros = crate::romsearch::find_bundled_aros().ok_or_else(|| {
        anyhow!(
            "no ROM specified and the bundled AROS ROM was not found. Pass a \
             Kickstart ROM (as the first argument or rom = \"...\" in a config), \
             or install the AROS files ({} and {}) next to the binary or under \
             share/copperline/aros/.",
            crate::romsearch::AROS_MAIN_FILE,
            crate::romsearch::AROS_EXT_FILE
        )
    })?;
    log::info!(
        "no ROM specified; booting bundled AROS ({})",
        aros.main.display()
    );
    cfg.rom_path = aros.main;
    cfg.extended_rom_path.get_or_insert(aros.extended);
    Ok(())
}

/// Resolve a [`BUNDLED_A2091_ROM`] sentinel to Copperline's bundled open
/// A2091/A590 autoboot ROM.
fn resolve_bundled_a2091_rom(cfg: &mut Config) -> Result<()> {
    if cfg.scsi.rom.as_deref() != Some(Path::new(BUNDLED_A2091_ROM)) {
        return Ok(());
    }
    let rom = crate::romsearch::find_bundled_a2091().ok_or_else(|| {
        anyhow!(
            "[scsi] controller = \"a2091\" but the bundled open ROM was not \
             found. Set [scsi] rom = \"...\" (and rom_odd for split EPROMs), \
             or install {} next to the binary or under \
             share/copperline/a2091/.",
            crate::romsearch::A2091_ROM_FILE
        )
    })?;
    log::info!(
        "no A2091 ROM specified; using bundled open ROM ({})",
        rom.display()
    );
    cfg.scsi.rom = Some(rom);
    Ok(())
}

/// Resolve the CD32 profile's bundled open FMV cartridge ROM. Keeping this
/// beside the other bundled-ROM resolution makes save states, About text, and
/// the machine builder all see the concrete installed path.
fn resolve_bundled_fmv_rom(cfg: &mut Config) -> Result<()> {
    if cfg.fmv_rom_path.as_deref() != Some(Path::new(BUNDLED_FMV_ROM)) {
        return Ok(());
    }
    let rom = crate::romsearch::find_bundled_fmv().ok_or_else(|| {
        anyhow!(
            "fmv = true but the bundled FMV ROM was not found. Drop fmv = true to \
             leave the module unfitted, name another 256 KiB FMV ROM with fmv_rom, \
             or install {} next to the binary or under share/copperline/fmv/.",
            crate::romsearch::FMV_ROM_FILE
        )
    })?;
    log::info!("using bundled open CD32 FMV ROM ({})", rom.display());
    cfg.fmv_rom_path = Some(rom);
    Ok(())
}

/// Resolve a [`BUNDLED_HRTMON_ROM`] sentinel in `[cartridge] rom` to the
/// located bundled image, or fail telling the user where to install one.
fn resolve_bundled_hrtmon_rom(cfg: &mut Config) -> Result<()> {
    if cfg.cartridge.model != Some(crate::cartridge::CartridgeModel::Hrtmon)
        || cfg.cartridge.rom.as_deref() != Some(Path::new(BUNDLED_HRTMON_ROM))
    {
        return Ok(());
    }
    let rom = crate::romsearch::find_bundled_hrtmon().ok_or_else(|| {
        anyhow!(
            "[cartridge] model = \"hrtmon\" but no image was named and the bundled \
             HRTMon image was not found. Set [cartridge] rom = \"...\" (an HRTMon \
             cartridge image), or install {} next to the binary or under \
             share/copperline/hrtmon/.",
            crate::romsearch::HRTMON_ROM_FILE
        )
    })?;
    log::info!(
        "no cartridge image specified; using bundled HRTMon ({})",
        rom.display()
    );
    cfg.cartridge.rom = Some(rom);
    Ok(())
}

/// Resolve a [`BUNDLED_A4091_ROM`] sentinel in `[scsi] rom` to the located
/// bundled ROM, or fail telling the user where to install one.
fn resolve_bundled_a4091_rom(cfg: &mut Config) -> Result<()> {
    if cfg.scsi.rom.as_deref() != Some(Path::new(BUNDLED_A4091_ROM)) {
        return Ok(());
    }
    let rom = crate::romsearch::find_bundled_a4091().ok_or_else(|| {
        anyhow!(
            "[scsi] controller = \"a4091\" but no ROM was named and the bundled \
             A4091 ROM was not found. Set [scsi] rom = \"...\" (a raw A4091 EPROM \
             image), or install {} next to the binary or under \
             share/copperline/a4091/.",
            crate::romsearch::A4091_ROM_FILE
        )
    })?;
    log::info!(
        "no A4091 ROM specified; using bundled ROM ({})",
        rom.display()
    );
    cfg.scsi.rom = Some(rom);
    Ok(())
}

/// Resolve [`BUNDLED_LIDE_ROM`]/[`BUNDLED_LIDE_CDFS_ROM`] sentinels in
/// `[lide] rom`/`rom_bank2` to the located bundled ROMs, or fail telling the
/// user where to install them. RIPPLE/RIDE resolve to `lide.rom`; AT-Bus
/// 2008 resolves to the separate `lide-atbus.rom` it actually needs (see
/// [`crate::romsearch::LIDE_ATBUS_ROM_FILE`]). A `rom_bank2` sentinel with
/// no bundled `cdfs.rom` installed is simply left unset -- the primary ROM
/// still resolves and the board still autoboots, just without a CD
/// filesystem baked in.
fn resolve_bundled_lide_rom(cfg: &mut Config) -> Result<()> {
    let wants_rom = cfg.lide.rom.as_deref() == Some(Path::new(BUNDLED_LIDE_ROM));
    let wants_cdfs = cfg.lide.rom_bank2.as_deref() == Some(Path::new(BUNDLED_LIDE_CDFS_ROM));
    if !wants_rom && !wants_cdfs {
        return Ok(());
    }
    let lide = crate::romsearch::find_bundled_lide().ok_or_else(|| {
        anyhow!(
            "a [lide] board is fitted but no ROM was named and the bundled lide ROM was not \
             found. Set [lide] rom = \"...\" (a lide.device release's lide.rom), or install \
             {} next to the binary or under share/copperline/lide/ -- or set rom = \"\" to \
             keep the board in hardware-only mode.",
            crate::romsearch::LIDE_ROM_FILE
        )
    })?;
    if wants_rom {
        // AT-Bus 2008 needs its own build (bootloader at offset 0, no
        // header) -- lide.rom's layout does not boot it. Falling back to
        // lide.rom when lide-atbus.rom is not installed would produce a
        // board that fails to autoboot instead of clearly saying why.
        let rom = if cfg.lide.board == crate::ide_zorro::LidePersonality::AtBus2008 {
            lide.atbus.ok_or_else(|| {
                anyhow!(
                    "board = \"atbus2008\" but no ROM was named and the bundled {} was not \
                     found (only {} is installed). Set [lide] rom = \"...\", or install {} \
                     alongside it, or set rom = \"\" for hardware-only mode.",
                    crate::romsearch::LIDE_ATBUS_ROM_FILE,
                    crate::romsearch::LIDE_ROM_FILE,
                    crate::romsearch::LIDE_ATBUS_ROM_FILE
                )
            })?
        } else {
            lide.rom
        };
        log::info!(
            "no lide ROM specified; using bundled ROM ({})",
            rom.display()
        );
        cfg.lide.rom = Some(rom);
    }
    if wants_cdfs {
        match lide.cdfs {
            Some(cdfs) => {
                log::info!(
                    "no lide CD filesystem ROM specified; using bundled ({})",
                    cdfs.display()
                );
                cfg.lide.rom_bank2 = Some(cdfs);
            }
            None => cfg.lide.rom_bank2 = None,
        }
    }
    Ok(())
}
