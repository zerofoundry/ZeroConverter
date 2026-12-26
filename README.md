<p align="center"><img src="docs/media/zeroconverter-lockup-dark.png" alt="ZeroConverter by ZeroSmith" width="560"></p>

<p align="center"><b>Rename a file in Explorer, and it converts.</b><br>
A free, open-source file converter for Windows. Everything runs on your own PC.</p>

<p align="center"><a href="https://github.com/ZeroFoundry/ZeroConverter/releases/latest"><b>Download for Windows</b></a> &middot; <a href="https://zeroconverter.zerofoundry.dev"><b>Website</b></a> &middot; <a href="https://discord.gg/TuhHrvcufe"><b>Join the Discord</b></a></p>

<p align="center"><img src="docs/media/folder.gif" alt="Renaming a folder to Apollo.jpg converts every picture inside it" width="720"></p>

As a kid I renamed a video to `.mp3` and waited for it to become a song. ZeroConverter is the version where that works: while it runs, change `clip.mp4` to `clip.mp3` in File Explorer and the file is converted for real. The original goes to the Recycle Bin, so nothing is lost by accident.

- **Rename to convert:** `photo.png` → `photo.webp`, `texture.png` → `texture.dds`, `song.wav` → `song.mp3`.
- **Whole folders:** rename a folder to `Album.jpg` and every file inside is converted. The folder keeps its name.
- **Auto-convert folders:** rename a folder to `Inbox.webp!` (or add one in Settings › Auto-convert) and every compatible file copied, moved or saved into it converts automatically.
- **Conversion wheel:** over a file in Explorer or on the desktop, click the middle mouse button (or press `Alt+Q`, or press Space while dragging) and pick a format. `Alt+V` in a folder or on the desktop does the same for an image on the clipboard.
- **PDF tools:** pages to images, images to one PDF, merge, extract pages or text, reduce the size.
- **Little extras in the name:** `photo.jpg@1080` resizes, `photo.webp&` keeps the original (or sends it to the Recycle Bin when **Keep the original file** is on in Settings), `photo.webp+` asks for quality first.
- **An app window too:** drop in a pile of files, pick a format, watch the queue.
- **Private:** no account, no uploads, no telemetry.

<table><tr>
<td><img src="docs/media/mp3.gif" alt="video.mp4 renamed to video.mp3, then played"></td>
<td><img src="docs/media/dds.gif" alt="A folder of textures renamed to .dds"></td>
</tr></table>

<p align="center"><img src="docs/media/app.jpg" alt="The ZeroConverter app window after a batch" width="720"></p>

## Download

Get the Windows installer from [Releases](https://github.com/ZeroFoundry/ZeroConverter/releases). It installs for the current user, no admin rights needed. Windows 10 or 11 (x64) with WebView2, which Windows 11 already has.

The conversion wheel, `Alt+V` and the PDF tools come with 0.3.0, which is not released yet. The current download is 0.2.5.

Once a day it looks on GitHub for a new version and tells you if there is one. Nothing is downloaded until you choose **Download and restart** in Settings › About, where you can also turn the check off.

The installer is not code-signed yet, so Windows SmartScreen may warn on first run ("More info" → "Run anyway"). Code signing through SignPath Foundation is being set up (see the [code signing policy](#code-signing-policy)). Each release lists the installer's SHA-256 so you can check it.

## Languages

The interface comes in 12 languages: English, Türkçe, Deutsch, Español, Français, Português (Brasil), 日本語, 한국어, 简体中文, Русский, हिन्दी and العربية (right to left). It follows the display language of Windows; change it any time in Settings › General. File formats and extensions are never translated. The tray menu, the right-click entry and the desktop notices follow it too; only error details from the engine are still English (see [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md#languages)).

## In more detail

- **Local processing:** conversion jobs run on the local Rust backend; no asset-upload service is part of the conversion pipeline.
- **Batch jobs:** submit multiple files, monitor per-item progress, and cancel queued/running jobs. Files over 100 MB are converted only after you confirm.
- **Image, audio and video:** raster and texture conversion, constrained SVG rasterization, image resize, audio transcodes, and video container changes without re-encoding.
- **Command line:** `zeroconverter run --job job.json` uses the same engine from scripts and pipelines, with JSON in and JSON lines out ([docs/CLI.md](docs/CLI.md)).
- **Rename to convert:** rename `photo.png` to `photo.webp` in Explorer and it is converted (see [below](#rename-to-convert)). There is also a right-click **ZeroConverter** menu on supported files.

## Formats

27 image, texture, HDR and audio formats, converted locally and offline. Everything is pure Rust except MP3 encoding (LAME, LGPL), Ogg Vorbis encoding (libvorbis/libogg, BSD-3-Clause) and lossy WebP encoding (libwebp, BSD-3-Clause, C code built from source). Video, animated GIF to video, and writing M4A or AAC run through FFmpeg: one already on the PC is used, otherwise it is downloaded once from Settings → Video or on first use (see [Video](#video)).

| | Read and write | Read only | Write only |
|---|---|---|---|
| **Images** | PNG, JPG, WebP, BMP, TIFF, ICO, QOI, TGA, AVIF | HEIC/HEIF (iPhone and Android photos), SVG, GIF (static to images; animated to MP4/MKV/MOV/WebM), PSD (composite), JPEG XL | PDF |
| **Game textures** | DDS (reads BC1–BC7; writes BC1–BC5, BC7), KTX2 (uncompressed RGBA8) | | |
| **HDR** | OpenEXR, Radiance HDR | | |
| **Audio** | WAV, MP3, FLAC, OGG Vorbis, AIFF, Opus; M4A and AAC (written with FFmpeg) | | |
| **Video** (FFmpeg) | MP4, MKV, MOV, WebM | AVI | GIF; audio out as WAV, MP3, FLAC, OGG, AIFF, Opus, M4A, AAC |

Known limits: Windows only; animated GIF converts to video containers (still-image targets take static GIFs); animated WebP and TIFF files with several pages are refused, since only the first would be kept; EXR/HDR written to 8/16-bit formats is clamped to 0–1 (no tone mapping), and EXR values are copied as they are, without the sRGB curve, so data such as normal maps stays exact; embedded color profiles are kept in PNG, JPG, WebP and TIFF, not in AVIF; audio conversion does not carry tags (title, artist, album) or cover art yet; WAV holds at most 4 GiB; multi-layer PSD is read as its flattened composite (transparent only when the file marks its extra channel as the composite's transparency; a saved selection is ignored); DDS reads the top level of a 2D texture (smaller mip levels are not kept; no arrays, volumes or cube maps) and can write a full mip chain; KTX2 reads only a single-level 2D RGBA8 file; HEIC/HEIF reads the main still image (no bursts, Live Photo video or depth maps), and HDR photos (PQ/HLG, also in AVIF) are refused rather than converted with wrong colors.

### PDF

Open **PDF tools** under the queue, drop a PDF on the window, or open the conversion wheel over a PDF.

| Tool | Result |
|---|---|
| PDF to images | One PNG, JPG or WebP per page, in a new folder, at 1 to 600 DPI |
| Images to PDF | Up to 200 images as one PDF, one page each, in your order |
| Merge PDFs, extract pages | A new PDF. Text stays text. Bookmarks, links, forms and signatures may be lost |
| Extract text | A TXT file from the text layer. Scanned pages need OCR, which is not included |
| Reduce file size | A rewritten copy, kept only when it is smaller |

PDFs up to 256 MiB are read with [PDFium](https://pdfium.googlesource.com/pdfium/), which the installer carries. Password-protected files are refused. The command line and rename-to-convert do not read PDFs yet.

### Video

Video is about **not re-encoding**. Changing the container (MP4 ↔ MKV ↔ MOV, and WebM when the streams allow) copies the streams (`-c copy`), so it takes seconds, not minutes, and loses nothing; only streams the target container cannot hold are re-encoded. Re-encodes: MP4/MOV/MKV with H.264 + AAC, WebM with VP9 + Opus, GIF (two-pass palette), and audio extraction. Video makes no speed claim; FFmpeg does the work.

FFmpeg is **not in the installer**. The first time you convert a video, ZeroConverter asks, then downloads one pinned **LGPL** Windows build from GitHub (FFmpeg-Builds, formerly BtbN/FFmpeg-Builds), checks it against a pinned SHA-256 and keeps it in the app data folder. FFmpeg-Builds removes old builds after a while; when the pinned one is gone, the app downloads the project's current LGPL 8.1 build instead and checks it against the SHA-256 published with it. An `ffmpeg` and `ffprobe` already on `PATH` are used instead if no downloaded copy exists. Apart from that and the update check, nothing in the app touches the network. Renaming a video's extension in Explorer converts it too (rename-to-convert); if FFmpeg has not been downloaded yet, the rename is reverted with a notice.

**H.264 without x264.** The build is LGPL, so it has no x264/x265. H.264 is encoded with whichever of NVENC, Intel QSV, AMD AMF, Windows Media Foundation (`h264_mf`) or OpenH264 the machine has, tried in that order. WebM uses libvpx-vp9. HEVC/H.264/AAC copied between containers are never re-encoded at all. Licensing details and the route table: [docs/VIDEO.md](docs/VIDEO.md).

## Conversion wheel

While ZeroConverter runs, also in the tray, open it over a file in Explorer or on the desktop:

- **Middle mouse button:** click it on a file, then click a format. Or hold it, move towards a format and let go. Once you know the direction you no longer need to look.
- **While dragging:** drag files, press Space, and drop them on a format.
- **Keyboard:** point at a file and press `Alt+Q`.

Each of these can be turned off or changed (the back or forward side button, another key) in Settings › Conversion wheel. A middle click that is not on a file reaches Explorer as before.

- **Choose:** click a format, or drag towards it and let go.
- **More options:** pause on a format, hold it or right-click it. The submenu opens at the pointer. Pull back the way you came to return, or click the middle for the default.
- **Several files:** point at one of the selected files and the whole selection is converted. Any other file is converted on its own.
- **Clipboard:** `Alt+V` in an Explorer folder or on the desktop converts a copied image or a screenshot and saves it there. Other programs keep their own `Alt+V`.

Originals stay and existing files are never replaced. Files on network drives are not supported by the wheel.

## Rename to convert

Rename a file's extension in Explorer to a format ZeroConverter can write, and it converts the file and puts the original name back. The app has to be running (it can sit in the tray).

- **Anywhere:** all fixed drives are watched. Outside the folders you mark as always-on in Settings, a rename only counts when a file manager is the window in front, so programs renaming their own files are left alone.
- **Marks** you can add to the new name, in any order:
  - `&` keeps the original file, or sends it to the Recycle Bin when **Keep the original file** is on in Settings: `photo.webp&`
  - `@N` limits the longer side to N pixels (images): `photo.webp@512`
  - `+` opens a small window for quality and size first: `photo.webp+`
  - `!` on a folder (`Inbox.webp!`, or `New folder` → `Inbox.png&@1080!`) restores the clean folder name `Inbox`, adds a format badge to its Explorer icon, and continuously converts compatible files placed inside it (configurable per folder in Settings › Auto-convert).
- **Folders:** rename a folder to `Album.webp` and the files inside it are converted (up to 2,000); the folder keeps its name. Hidden and system files are skipped. Adding `+` to a folder name does not open the options window: the folder gets its name back and nothing is converted.
- **Hidden extensions:** works when Explorer hides file extensions.
- **Right-click menu:** a per-user **ZeroConverter** submenu on supported files, no admin rights needed. It can be turned off in Settings and is removed on uninstall.

3D format conversion is out of scope for now. Images over 100 megapixels are not previewed in the queue.

## Build from source

**Prerequisites** (Windows is the primary target):

- Git.
- Node.js 20.19, or 22.12 and later, with npm.
- A stable Rust toolchain (`rustup`, the MSVC target).
- Visual Studio Build Tools with "Desktop development with C++" (the MSVC compiler and a Windows SDK).
- WebView2. Windows 11 has it; on Windows 10 install the Evergreen runtime.
- For the full check script only: [Gitleaks](https://github.com/gitleaks/gitleaks) on `PATH`.

The [Tauri 2 prerequisites](https://v2.tauri.app/start/prerequisites/) page has the details. `git`, `node`, `npm` and `cargo` should all answer `--version` in a new terminal.

```sh
git clone https://github.com/ZeroFoundry/ZeroConverter.git
cd ZeroConverter
npm ci
npm run tauri -- dev
```

`npm run build` builds the frontend only. `npm run tauri -- build` builds the app alone; the installer that ships also carries the command line and the full license list, and is made by `scripts/release.mjs` (see the comment at its top).

The command line runs straight from source, no frontend needed:

```sh
cd src-tauri
cargo run -p zeroconverter-cli -- capabilities --json
```

The installed app puts `zeroconverter.exe` in its `cli` folder (`%LOCALAPPDATA%\ZeroConverter\cli`); add that folder to `PATH` to use it anywhere.

### Tests

On Windows, once dependencies and toolchains are installed:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File .\docs\scripts\verify-local.ps1
```

This checks the lockfile, the frontend build and layering, Rust formatting, Clippy, the Rust tests and runs a secret scan (Gitleaks).

## Code signing policy

Free code signing provided by [SignPath.io](https://about.signpath.io/), certificate by [SignPath Foundation](https://signpath.org/).

- Committers and reviewers: [Batuhan Malkoç](https://github.com/BatuhanMalkoc)
- Approvers: [Batuhan Malkoç](https://github.com/BatuhanMalkoc)

Only installers that this repository's GitHub Actions workflow builds from the public source code are signed, and each signed release is approved by hand.

**Privacy policy.** ZeroConverter does not collect your files or any personal data and does not send them anywhere. It connects to the network only in these cases:

- Once a day it asks GitHub whether a new version exists. You can turn this off in Settings › About. An update is downloaded only when you choose **Download and restart**.
- The first time you convert a video, and only after you agree, it downloads FFmpeg from GitHub.

## Security and privacy

- File content is intended to stay local; no cloud upload or telemetry is added by the conversion backend.
- Untrusted inputs can contain malicious or malformed media data. Do not process untrusted assets with elevated privileges.
- The `open_completed_output` command accepts an existing completed job, canonicalizes its output path, verifies a regular file and checks a format allowlist. It does **not** establish trust in third-party OS file viewers.
- SVG restrictions reject unsupported elements and external-resource features; this is not a general-purpose SVG sanitizer.
- Generated outputs should be reviewed before replacing source assets. Keep backups for valuable originals.

See [Security Policy](SECURITY.md) for reporting guidance.

## Contributing

Read [CONTRIBUTING.md](CONTRIBUTING.md) and the [architecture notes](docs/ARCHITECTURE.md). File bugs and requests in [GitHub Issues](https://github.com/ZeroFoundry/ZeroConverter/issues), without attaching private files.

## Licensing and dependencies

**License.** ZeroConverter's source code is released under the [MIT License](LICENSE). Source-code licensing does not override third-party obligations.

MP3 output uses the **LAME** encoder, which is LGPL and built into the app. How the LGPL terms are met (notice, library source, relinking) is in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md), which also ships with the installer.
