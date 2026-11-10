//! Bigscreen Beyond panel brightness over USB HID.
//!
//! The Beyond's SteamVR driver reports no analog-gain support, so Monado disables brightness for it
//! (`supported.brightness_control = false`). Instead we send the headset's own HID feature report,
//! like the Bigscreen Beyond Utility / OyasumiVR / NemuriXR do: `[0x49, hi, lo]`, a big-endian
//! 0..=1023 value, mapped from a percent with OyasumiVR's Beyond curve.
//!
//! Needs write access to the Beyond's hidraw node (udev rule with `TAG+="uaccess"` for
//! 35bd:0101, e.g. NemuriXR's `/etc/udev/rules.d/70-nemurixr-beyond.rules`).
//!
//! The headset cannot report its brightness, so [`brightness`] returns the last value set here.
//! That value is kept in `beyond_brightness` in WayVR's config directory and read back when WayVR
//! starts ([`restore_brightness`]), so the slider shows it after a restart instead of 100 %. It is
//! not written to the headset then: the panel keeps its brightness while it has power, and NemuriXR
//! sets it as well, with which a write at every start would fight.
//! Only the official range (10–100 %) is allowed: above 100 % the Beyond runs in overdrive, which
//! OyasumiVR/NemuriXR only permit together with forcing the fan to 100 %, and WayVR does not touch
//! the fan.

use std::{
    fs::OpenOptions,
    os::unix::io::AsRawFd,
    path::PathBuf,
    sync::atomic::{AtomicU32, Ordering},
};

use anyhow::Context;

/// As it appears in the hidraw uevent's HID_ID (8 hex digits).
const VID: &str = "000035BD";
const PID: &str = "00000101";
const CMD_BRIGHTNESS: u8 = 0x49;
const REPORT_LEN: usize = 65;

/// Darkest setting (OyasumiVR `softwareStops[0]`).
pub const MIN_PERCENT: f32 = 10.0;
/// Official maximum; above this is overdrive.
pub const MAX_PERCENT: f32 = 100.0;

/// Last percent written by WayVR (the headset has no readback).
static LAST_PERCENT: AtomicU32 = AtomicU32::new(100.0f32.to_bits());

/// File in WayVR's config directory with the last percent written, as text.
const KEPT_FILE: &str = "beyond_brightness";

fn kept_path() -> PathBuf {
    wlx_common::config_io::get_config_root().join(KEPT_FILE)
}

/// The percent kept from an earlier run, if there is one and it makes sense.
fn kept_percent() -> Option<f32> {
    let text = std::fs::read_to_string(kept_path()).ok()?;
    let percent: f32 = text.trim().parse().ok()?;
    (MIN_PERCENT..=MAX_PERCENT).contains(&percent).then_some(percent)
}

/// Take the brightness kept from an earlier run as the last one set, once at startup, for the
/// slider to show. The headset is not written to.
pub fn restore_brightness() {
    if let Some(percent) = kept_percent() {
        LAST_PERCENT.store(percent.to_bits(), Ordering::Relaxed);
    }
}

/// hidraw node of a connected Beyond, if any.
pub fn find_device() -> Option<PathBuf> {
    for entry in std::fs::read_dir("/sys/class/hidraw").ok()?.flatten() {
        let Ok(uevent) = std::fs::read_to_string(entry.path().join("device/uevent")) else {
            continue;
        };
        if uevent
            .lines()
            .any(|l| l.starts_with("HID_ID=") && l.contains(VID) && l.contains(PID))
        {
            return Some(PathBuf::from("/dev").join(entry.file_name()));
        }
    }
    None
}

/// Current brightness in percent (last value set by WayVR), if a Beyond is connected.
pub fn brightness() -> Option<f32> {
    find_device()?;
    Some(f32::from_bits(LAST_PERCENT.load(Ordering::Relaxed)))
}

/// Set the brightness in percent, clamped to 10–100. Returns the percent written.
pub fn set_brightness(percent: f32) -> anyhow::Result<f32> {
    let path = find_device().context("no Bigscreen Beyond connected")?;
    let percent = percent.clamp(MIN_PERCENT, MAX_PERCENT);
    let raw = percent_to_raw(percent);

    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .with_context(|| {
            format!(
                "cannot open {} for writing (needs a udev rule granting access to 35bd:0101)",
                path.display()
            )
        })?;

    let mut buf = [0u8; REPORT_LEN];
    buf[1] = CMD_BRIGHTNESS;
    buf[2] = (raw >> 8) as u8;
    buf[3] = (raw & 0xFF) as u8;
    // SAFETY: HIDIOCSFEATURE reads REPORT_LEN bytes from buf, which is that long.
    let ret = unsafe { libc::ioctl(file.as_raw_fd(), hidiocsfeature(REPORT_LEN), buf.as_ptr()) };
    if ret < 0 {
        anyhow::bail!(
            "Beyond brightness HID write failed: {}",
            std::io::Error::last_os_error()
        );
    }

    LAST_PERCENT.store(percent.to_bits(), Ordering::Relaxed);
    if kept_percent() != Some(percent)
        && let Err(e) = std::fs::write(kept_path(), format!("{percent}\n"))
    {
        log::warn!("Could not keep the Beyond brightness in {}: {e}", kept_path().display());
    }
    log::info!("Bigscreen Beyond brightness set to {percent:.0} % (raw {raw})");
    Ok(percent)
}

/// HIDIOCSFEATURE(len) = _IOC(_IOC_WRITE|_IOC_READ, 'H', 0x06, len)
const fn hidiocsfeature(len: usize) -> libc::c_ulong {
    ((3u64 << 30) | ((len as u64) << 16) | (0x48u64 << 8) | 0x06) as libc::c_ulong
}

/// OyasumiVR's Beyond curve: shown percent → hardware percent through the stops
/// 10 → -23, 100 → 100, 237 → 237, then hardware percent → raw 0..=1023
/// (one line up to 100 %, a steeper one in overdrive).
pub fn percent_to_raw(percent: f32) -> u16 {
    const SW: [f64; 3] = [10.0, 100.0, 237.0];
    const HW: [f64; 3] = [-23.0, 100.0, 237.0];
    let p = f64::from(percent).clamp(SW[0], SW[2]);
    let i = usize::from(p > SW[1]);
    let hw = (HW[i] + (HW[i + 1] - HW[i]) * (p - SW[i]) / (SW[i + 1] - SW[i])).clamp(-23.0, 237.0);
    let raw = if hw <= 100.0 {
        2.1621f64.mul_add(hw, 49.845)
    } else {
        5.5259f64.mul_add(hw, -286.7)
    };
    raw.round().clamp(0.0, 1023.0) as u16
}

#[cfg(test)]
mod tests {
    use super::percent_to_raw;

    #[test]
    fn curve_matches_oyasumivr() {
        assert_eq!(percent_to_raw(10.0), 0);
        assert_eq!(percent_to_raw(100.0), 266);
        assert_eq!(percent_to_raw(150.0), 542);
        assert_eq!(percent_to_raw(237.0), 1023);
        let raws: Vec<u16> = (10..=237).map(|p| percent_to_raw(p as f32)).collect();
        assert!(raws.windows(2).all(|w| w[0] < w[1]));
    }
}
