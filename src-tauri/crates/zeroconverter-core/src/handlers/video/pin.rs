//! The FFmpeg build the app downloads on first video use: one exact file,
//! checked against its SHA-256. No network code here (see `install.rs`).
//!
//! The builds come from <https://github.com/FFmpeg-Builds/FFmpeg-Builds> (the
//! project formerly at BtbN/FFmpeg-Builds). Refreshing the pin: pick an
//! `autobuild-*` release, take the `win64-lgpl` zip (NOT `-gpl` or `-shared`),
//! `sha256sum` it and update the constants below. Daily autobuilds are pruned
//! after about two weeks, the last one of each month is kept: pin a month-end
//! build, and refresh the pin for every ZeroConverter release. An
//! install whose pin has gone away falls back to the rolling `latest` build
//! (see `install.rs`).

pub struct Pin {
    /// Folder name under `<app data>/ffmpeg/`.
    pub id: &'static str,
    pub url: &'static str,
    pub sha256: &'static str,
    pub size_bytes: u64,
    pub label: &'static str,
    pub license: &'static str,
}

pub const PIN: Pin = Pin {
    id: "n8.1.3-1018-g945159fc5b-lgpl",
    url: "https://github.com/FFmpeg-Builds/FFmpeg-Builds/releases/download/autobuild-2026-11-30-12-45/ffmpeg-n8.1.3-1018-g945159fc5b-win64-lgpl-8.1.zip",
    sha256: "a38f0e8a61686838186ac51e7b81afe3e23a5950b5e9346b38114689da8e02bc",
    size_bytes: 171_076_505,
    label: "FFmpeg 8.1.3 (FFmpeg-Builds LGPL build, Windows x64)",
    license: "LGPL-2.1-or-later",
};
