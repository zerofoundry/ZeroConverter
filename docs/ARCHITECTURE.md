# Architecture

A short map of the source tree as it is now. If this file and the code disagree, the code wins; please fix this file.

## Layers

```
src/components/        React UI. No Tauri imports (checked by npm run check:frontend-boundaries).
src/application/       Stores and use cases. Talks to the backend only through src/platform/tauri/.
src/platform/tauri/    The one place that calls invoke() and Tauri plugins.
───────────────────── IPC ─────────────────────
src-tauri/src/api/     Tauri commands and DTOs. Thin: parse, call core, map the result.
src-tauri/crates/zeroconverter-core/  The engine: conversion rules, jobs, probing. Its own crate, no Tauri
                       (checked by architecture_tests.rs). The app and the CLI both use it.
src-tauri/crates/zeroconverter-cli/   The `zeroconverter` command line (docs/CLI.md).
src-tauri/crates/zero_fs/  How a finished output reaches the disk.
src-tauri/src/rename_convert/, watch_folders/, context_menu.rs, tray.rs, settings.rs, updater.rs   Desktop integration.
```

The backend is authoritative. The UI asks `get_app_capabilities` what can be read, written and converted, and shows only that. It never decides a route, an output path or whether an option is valid.

## What other programs can rely on

In v0.1 the supported way for another program to use ZeroConverter is the command line and its JSON contract ([docs/CLI.md](CLI.md), schemas in `docs/schema/`). The Rust crates (`zeroconverter-core`, `zero_fs`) are internal to this workspace and not published: you may reuse their source under the MIT license, but their `pub` items carry no compatibility promise yet.

## One conversion, one lifecycle

Every conversion, whether it comes from the queue, the command line, a rename in Explorer or the right-click menu, ends in `core::conversion::pipeline::convert`:

1. The caller checks the request first: `ConverterRegistry::validate` asks the family's handler (image, audio, video) whether the route and the options are valid. The queue does this in `src-tauri/src/api/bridge.rs` and the job pipeline, the command line in `zeroconverter-cli/src/main.rs`, rename-to-convert in `rename_convert/apply.rs`. `probe` is separate: it reads an input's metadata for the UI and the command line (`core/probe/`) and is not a step of every conversion.
2. `convert` gives the handler a `zero_tmp_*` scratch folder next to the destination (`zero_fs::TempWorkspace`, same volume) and the handler's `execute` writes there. Only when it finished and the job was not cancelled is the result moved to its final name with `zero_fs::commit`. A cancel or a failure leaves the destination as it was; nothing is ever deleted by name afterwards. If a file took the destination name meanwhile, it is kept and the job says so.
3. `AppError::Cancelled` is the one way to say "cancelled"; the frontend checks for the word `CANCELLED`.

The job manager (`core/jobs/`) owns queueing, a concurrency ceiling and progress events. From the moment a job is created until it ends, it holds its input with `zero_fs::InputGuard` when the file can be opened that way. It is best effort: if the file is already open for writing elsewhere, the job runs without it. On Windows others may still read a guarded file, but nothing can delete, rename or replace it; on other systems the guard is a plain open file and blocks nothing. Output names are reserved per job, and another job's input is never given out as an output name (the job takes a free name or is refused), so one job never writes over a file another job is still reading. With Overwrite on, an output written by an earlier job of the same batch (`submit_batch` gives the jobs of one submission a `batch_id`) is never replaced by a later job of that batch: the later one gets `name (1).ext`, whether the earlier job is still running or already done. A name reserved by a running job of another batch is refused. Files that existed before the batch are replaced as chosen. Admission weighs each job against a memory budget (`jobs/admission.rs`, 1 GB by default). Audio that FFmpeg writes (M4A, AAC) costs at least a quarter of it, so at most four such jobs run at once; which targets run FFmpeg comes from `ConverterHandler::needs_ffmpeg`, the same answer the capabilities give (`needs_ffmpeg` on each format). Events go out through listeners registered by the API layer, so core does not know about Tauri channels.

## Writing outputs

Handlers never write to the destination directly. They call `zero_fs::write_output(path, bytes, clobber)`, or encode to a temp file and call `zero_fs::commit(temp, dest, clobber)`:

- `Clobber::Never` moves the finished file with `zero_fs::rename_no_replace`, which succeeds only if the name is free at that moment: `MoveFileExW` without the replace flag on Windows; elsewhere a hard link and then removing the temporary name. Where hard links are not possible it fails rather than check first and rename after, which could replace a file that appeared in between.
- `Clobber::Replace` replaces atomically.

`ConversionRequest::clobber()` is the only place that reads the user's overwrite flag. A crash or a cancel never leaves a half-written file at the destination.

## Formats

Each format is one module, registered with one line in a table:

- **Images:** `core/handlers/image/formats/`. An `ImageFormatModule` has a descriptor, a strict `sniff` on the header bytes, a header-only `dimensions` (checked against the pixel budget before decoding), and optional `decode` / `encode`. Every raster decode goes through `formats::decode_file`, which uses the module the file's signature names (never the extension); probing and the dimension check (`image_limits::read_image_dimensions`) go by the same signatures, so a file no module claims fails validation, not the conversion. Conversion and thumbnails share it, so previews show EXIF orientation as outputs do. `image/mod.rs` `route_allowed` is the one rule for which pairs are refused (SVG to PDF, ICO to ICO, and video containers from anything other than GIF); `capabilities` and `validate` both use it. `raster.rs` holds the everyday formats (PNG, JPG, WebP, BMP, TIFF, GIF, ICO); the others have a file each. Signatures are tried in `MODULES` order, so the weakest (ICO) is last. SVG, PDF and animated GIF-to-video containers (`mp4`, `mkv`, `mov`, `webm`) are routes (`SPECIAL_FORMATS` in `image/mod.rs`): SVG is rendered at a target size, PDF is written from the input file, and GIF-to-video delegates to the video pipeline. A JPEG goes into a PDF as is (`/DCTDecode`) only when its frame header (`raster::read_jpeg_header`) says 8-bit gray or RGB; CMYK, 12-bit and anything the header reader does not follow are decoded and written as Flate.
- **Audio:** `core/handlers/audio/formats/`. Decoding goes through Symphonia into PCM (`pcm.rs`), and each writable format has an `encode`.
- **Video:** `core/handlers/video/`. FFmpeg, run as a separate program: an FFmpeg already installed (PATH, winget, scoop, chocolatey) is used when it runs and has every encoder and muxer the routes need (`ffmpeg.rs`); otherwise a pinned LGPL build is downloaded on first use (`install.rs`, the only module allowed to use the network). `plan.rs` decides between stream copy and re-encode. A run whose output stops clearly short of the source (the longest mapped video or audio stream) is a failure even when FFmpeg exits 0 (`run::check_complete`).

A test in `registry.rs` checks that every readable extension belongs to exactly one family.

## Options

The engine declares what can be set for each target format, and every caller shows that list:

- **Declared:** an `OptionSpec` (`core/conversion/options.rs`) names the request key, the control (slider, number with presets, choice, toggle), its bounds and the engine's own default, whether a chosen value is shared by the family (resize, sample rate) or kept per format (quality, bitrate), whether the `+` window offers it, and when it is in play (`show_when`: resize width only for "max width" and "fit inside box"). A format module lists the specs its encoder honours (`ImageFormatModule::options`, `AudioFormatModule::options`; video in `VideoHandler::output_options`), and `ConverterHandler::output_options(target)` returns them in display order. A key that is not listed is ignored for that target: the registry drops it.
- **Shown:** `get_app_capabilities` carries the specs on each writable descriptor (`options`), the `+` window gets them in `QuickJobInfo`, and `zeroconverter capabilities` reports them per format and summarised per family. In the app, `src/application/outputOptions.mjs` keeps the user's values (saved per scope in the settings) and builds each request from the specs; `components/options/OptionFields.tsx` draws any spec, labelled from `option.<key>` in the catalogs. The panel, the `+` window and the inspector have no list of formats or options of their own. Typed numbers are drafts: `parseNumberDraft` (`outputOptions.mjs`) keeps the text until it is a whole number within the spec's bounds; until then the field says why and Convert waits. Nothing invalid is stored or sent; the engine still validates every request.
- **Checked:** options are not typed out in the API layer. `ConversionSubmitDto` flattens every field it does not know into one JSON map, and the request carries it as-is. Before a family sees a request, the registry keeps only the keys the target declares (`ConverterHandler::output_options`) plus the job's own `overwrite`, `recycle_original` and `confirm_large` (`conversion::options::declared_only`), so a key a format ignores is never checked or read. Each family reads and checks its own options (`ImageOptions`, `AudioOptions::parse_for`, which checks each key against the target's own spec, video quality), and a bad value is a `Validate` error. A test next to each family (`specs_agree_with_validation`) keeps the two in step: every default, preset and choice a spec offers validates, and every value past its bounds is refused.

Adding an option: read and check it in the family, add an `OptionSpec` to the formats that honour it, and give it a label (`option.<key>.label`) in every catalog. The panel, the `+` window, the inspector and the command line pick it up from there.

## Rename-to-convert

`src-tauri/src/rename_convert/` watches the fixed drives. When a file's extension is renamed to another format the app can write (including `<stem>.<target>.<ext>` when Explorer hides file extensions), the file is converted and the original name comes back.

- **Watching:** each watched root has one thread. A network folder gets a 64 KB buffer (Windows refuses more there), a local drive 256 KB. A watch that ends on an error, or a trusted folder that is not there (a USB stick out, a share down), is tried again after 1 s, 2 s, 4 s and so on, at most a minute, still one thread per folder. A buffer overflow drops the renames of that burst (counted in the debug log, never rescanned). Settings shows whether each folder is being watched right now (`WatchedFolder.watching`).
- **Who renamed it:** outside the folders the user trusts, a rename only counts when a file manager is in the foreground, so a program renaming its own files is not mistaken for the user.
- **Marks in the new name:** `&` reverses whether the original stays (keeps it by default, or sends it to the Recycle Bin when **Keep the original file** is on in Settings), `@N` limits the longer side to N pixels (images), `+` opens the options window. They can come in any order. With `@N` and `+` together the window opens with its longest side set to N, and what the window sends is what runs; without the window `@N` applies as before.
- **Folders:** renaming a folder to `Name.webp` converts the files inside it, up to 2,000. Hidden and system files and folders are left out. `Album.png@512` skips files that are already PNG, unlike a single `photo.png@512`. `Album.webp+` is refused: the folder gets its name back, nothing is converted, and a card explains that the options window is for single files. The folder gets its name back first, but only after Explorer has announced its own rename to the shell (or 1.5 s without a notice), and the shell is told about the rename back (`shell_notice.rs`). A folder renamed again sooner makes Explorer show "The file or folder does not exist" or keep the old label.
- **Right-click menu:** `context_menu.rs` writes a per-user "ZeroConverter" submenu (HKCU, no admin) that runs `--convert <format> "<file>"`. A running instance takes the request over. It converts a copy next to the file and works whether rename-to-convert is on or off. The uninstaller removes the menu.

How a renamed file is swapped (`rename_convert/apply.rs`), so that the user's file is never lost:

1. When the file can be read, its identity is taken: volume and file index, size, last write, and a fingerprint of its first and last 4 KB (on FAT drives the index can repeat and the time is coarse). Every later step checks it. A file that was replaced or written to meanwhile is left alone, and so is a file whose identity cannot be read.
2. A hidden `.zc-*` folder next to the file holds a hard link to it (a copy where the volume has no hard links), named with the source extension, and the converted output.
3. The swap is two moves that never replace a name: the renamed file to a free name (its original one when possible), then the output to the final name. If the second move fails, the first is undone, and only while the backup is still the original (identity check); otherwise nothing is renamed. Before moving a file from an Explorer rename event away (for the swap or to restore its old name on failure), `apply.rs` waits in parallel with conversion for Explorer's shell rename notice (`SHCNE_RENAMEITEM` via `shell_notice.rs`, bounded by the same 1.5 s / 0.3 s window as folders) so Explorer does not report a missing file.
4. Unless the job keeps the original (from the **Keep the original file** setting XOR `&`), the original goes to the Recycle Bin only if it is still the file that was converted.
5. The hard link in the scratch folder is a second name for the original. It is removed with the folder only when the original is confirmed in place or in the bin. If it has become the last name, it is moved back into the folder under a visible free name. If even that fails, the folder is kept.
6. Single renames and menu copies go to a bounded queue (2,000) served by at most N worker threads (N = CPU count), started when needed and ended after 30 s idle. Folder workers and pool workers take the same N slots, so the app converts at most N files at once. A full queue gives the file its name back and shows one card per burst. A job that panics fails like any other (its file gets its name back when it is still the admitted file, and its claim is released); its worker goes on with the next item. Desktop icon placing is capped at 8 threads.
7. Turning rename-to-convert off, quitting, or an update stops every job that has not swapped yet (menu copies stop only on quitting); the file gets its old name back. Quitting waits up to five seconds for a swap under way. Every job holds a claim on its file from admission to its end; dropping the claim frees the file on every path, and `in_flight` and `waiting` are never locked together. On Quit, `quitting` is set under `in_flight`, then the `+` waiting list and the queue are drained and their files get their names back; a rename that arrives while quitting is left as it is. A `+` window that cannot open cancels its job (name back, failure card), and the swap re-checks stop right before its first move. On the Desktop the new file is put back where the old icon was (`desktop.rs`, best effort); Explorer is asked for an icon position only when the file is directly on the user's Desktop or the Public Desktop.
8. When a finished rename conversion lands at a different name from the one typed (`@N`, `+`, `&`), restores a kept original next to a plain rename, or reverts a file back to its old name, `shell_notice.rs` notifies the shell (`SHCNE_RENAMEITEM`, `SHCNE_CREATE` for newly created or restored files, and `SHCNE_UPDATEDIR`) right away and once more after 1.5 s off the rename thread so Explorer updates immediately and drops any stale typed label.

## Auto-convert folders (Watch Folders)

`src-tauri/src/watch_folders/` watches user-configured drop folders (`Settings::watch_folders`) and converts compatible files placed or saved inside them:

- **Dedicated watchers & settle guard (`settle.rs`):** no handle is ever held on a watched folder or a folder above it (Windows would refuse to rename, move or delete them). On a local fixed drive each active rule runs one recursive `ReadDirectoryChangesW` on the volume root, filtered to its folder, paired with a sticky manual-reset stop event (`CreateEventW` + `FILE_FLAG_OVERLAPPED`) and generation-versioned messages; on removable drives and network shares the folder is listed every 2–30 s instead (`GetFileInformationByHandleEx(FileIdBothDirectoryInfo)`, handle closed between listings), so a USB stick can be ejected safely. A folder that disappears is followed by its file id (`OpenFileById`), so renaming or moving it or a parent folder — even while the app is closed — moves the rule with it. Every watch start (app start, drive back, share reconnected, resume), every buffer overflow and **Convert existing files now** rescans the folder from directory metadata only; files already handled are skipped without being opened, the rest feed the settle list in batches of 256, and nothing is dropped while the conversion queue is full (files wait in the settle list). Arrivals pass through a non-blocking two-stage settle check (`QUIET_DEBOUNCE` + `CONFIRM_GAP`), refusing 0-byte placeholders, active browser `.part`/`.crdownload` companions, cloud-dehydrated files (`FILE_FLAG_OPEN_NO_RECALL`), and files still open for writing (`share_mode(FILE_SHARE_READ)`).
- **Idempotency & anti-loop (`state.rs`):** `safe_source_stamp` computes a cloud-safe Win32 `FILETIME` + 4 KB head/tail fingerprint (`watch-state.json`) so kept originals do not re-convert across restarts unless edited (`Ctrl+S`). Records are looked up by name and by file identity (volume serial + file index), so a handled file that is renamed, un-hidden or downloaded from the cloud is still recognised; adding a folder records every entry already in it from the directory listing (hidden files and cloud placeholders included, nothing opened). Records of files still in the folder are never dropped. A file the app sees but cannot convert (unknown content, or no route to the folder's format) is recorded too, so a format a later version learns to read never converts old files on that version's first start; "Convert existing files" clears those records. Files of 0.2.3 and earlier, which recorded nothing for them, get the same treatment once for HEIC, per rule when its watch first starts (`baseline_if_pending`). Changing only a folder's target format keeps its records. `SelfProducedLedger` prevents ZeroConverter's own outputs from re-triggering watchers.
- **Explorer badge (`badge.rs`):** generates multi-size format-badged folder `.ico` files (`zc-watch-v1-<fmt>.ico`) in the app data folder and writes a managed `desktop.ini` (never overwriting user-authored `desktop.ini` files). Uninstall (`--unregister-menu`) removes all managed badges.
- **Shared budget & safety (`mod.rs`):** shares `RenameConvert::in_flight` claims and worker slots (acquiring `ffmpeg_slots(1)` before general slots so video encodes never starve image/audio jobs), reserves conflict-free output names across concurrent same-stem inputs, verifies file identity before sending originals to the Recycle Bin, and cancels in-flight FFmpeg jobs cleanly via hierarchical `CancellationToken`s on pause, removal or quit.

## Updates

`updater.rs` uses the Tauri updater. Release builds read `latest.json` from the newest GitHub Release once a day (setting on by default) and say when a newer version exists. The installer is downloaded and run only when the user chooses Download and restart; one install runs at a time, and a download that has not finished after 20 minutes is given up so a later try can start. The installer must carry a signature from the project's private key; the public half is in `tauri.conf.json`. `scripts/release.mjs` builds, signs and writes `latest.json`.

## Languages

Text lives in `src/i18n/locales/<code>.json`, one file per language (English is the reference). Components call `t("section.key")` from `react-i18next`; code outside components uses `i18n.t`. The language is chosen once at start: the saved choice (`localStorage`, key `zeroconverter-language`, shared by the main, `+` and notification windows), else the Windows display language, else English. A key a language lacks falls back to English. `src/i18n/locales.ts` lists the languages; Arabic sets `dir="rtl"` on `<html>`.

- Format names and extensions (PNG, DDS, `.webp`…) are never in a catalog; they are passed in as `{{format}}` values.
- Plurals use i18next suffixes (`_one`, `_few`, `_many`, `_other`, and `_zero`, `_two` for Arabic); each language needs the forms its CLDR rules use.
- `npm run test:i18n` (also part of `npm run test:ui`) checks that every catalog has the same keys, the same `{{placeholders}}`, the right plural forms and the product names that must stay, and that every `t("…")` in `src/` exists.
- Under right to left the shell regions keep their places (window buttons stay top right) and the text inside them flows right to left (`index.css`, "Languages").
- The Rust side (tray menu, Explorer right-click entry, Windows notices, notification cards) reads the same catalogs: the `native` section, embedded with `include_str!` in `src-tauri/src/i18n.rs`. The window reports its language with `set_ui_language`; a change rebuilds the tray and re-writes the right-click entries. Open windows follow a change through the `storage` event. The installer offers 11 languages (NSIS has no Hindi).
- Not translated: the text the engine returns in errors and progress (`AppError` messages are English). For a failed job the window adds a translated line per failure kind and translated step and kind labels (`failure.*`, `src/application/failureText.mjs`) and keeps the engine's message as the detail. The ICO size warning is worded from the catalog with the sizes the engine sends.

## Tests

- `cargo test --workspace` runs the Rust tests, including the format round trips, the architecture guards and hostile-input cases.
- `npm run test:ui` runs the frontend's `node --test` suites (`src/application/*.test.mjs`, `scripts/*.test.mjs`) and the catalog check. `capabilitiesContract.test.mjs` runs on `src/application/fixtures/capabilities.json`, the engine's real `get_app_capabilities` output, kept in step by the Rust test `capabilities_fixture_matches_the_engine` (`api/bridge.rs`): after changing formats, routes or options, regenerate it with `ZC_UPDATE_FIXTURES=1 cargo test -p zero-converter capabilities_fixture` and commit it. `scripts/check-contrast.mjs` checks that text tokens reach 4.5:1 on every background in every theme. Frontend logic with decisions in it (submission, intake, drafts, thumbnail cache) lives in `.mjs` modules so these tests reach it; there is no React test harness. `npm run check:frontend-boundaries` covers the layering rules above.
- `docs/scripts/verify-local.ps1` runs everything. CI (`.github/workflows/ci.yml`) runs the same checks on Windows.

## Known debt

- File identity is still decided partly by extension (`core/sniff.rs`) instead of each family's own `identify`.
- `converterStore.ts` is large and could be split.
- `ConversionResult.success` is redundant with `Result`.
- `api/bridge.rs`, `rename_convert/mod.rs` and `rename_convert/apply.rs` are large and could be split, each as a move behind the existing tests.
- A result does not say whether its output name was deduplicated (`name (1).png`) or replaced an existing file; the inspector cannot show it yet.
- The React wiring (event order, memo comparators, which button is disabled when) has no automated test; it is covered by `docs/SMOKE_TEST.md`.
