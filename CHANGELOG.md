# Changelog

## 0.3.0

### Added

- **Conversion wheel.** Over a file in Explorer or on the desktop, press the **middle mouse button**, or press **Space** while dragging files, or press **Alt+Q**: a wheel of formats opens at the pointer. Hold the mouse button, move towards a format and let go to convert in one motion; a dragged file is dropped on a format. Each way can be turned off or moved to another button or key. Click a format, or drag towards it and let go. Pause on a format for its quality choices and pull back to return. If the file is part of a selection, the whole selection is converted. Originals always stay and nothing is overwritten. The wheel is kept ready in the background, so it appears almost at once. Pictures, sound and video each get their own wheel; MP3 offers bitrate choices, and a video format leads to Settings › Video when FFmpeg is not installed yet.
- **Convert from the clipboard.** Copy an image or take a screenshot, open a folder in Explorer or click the desktop, press **Alt+V** and choose a format. The picture is saved in that folder. In other programs Alt+V stays theirs. The clipboard is not changed.
- Settings › Conversion wheel turns the shortcuts on or off and changes the keys, the five fixed directions, the size of the wheel, the pause before a submenu opens (from 0 ms) and the animation. The wheel follows the app's appearance. Away from Explorer and the desktop, the keys still reach the program in front.
- **PDF tools**, in their own workspace under the queue and in the wheel: PDF pages to PNG, JPG or WebP, several images to one PDF in the order you choose, merge PDFs, extract pages, extract text, and reduce the file size without turning pages into pictures. Click page numbers, or press and sweep across them, to choose pages. Everything runs on your PC. The installer now carries the PDFium library for reading.
- Each file in the queue can have its own target format. Tick several files to change them together.
- Click the preview to open a viewer with zoom and arrow keys.
- **What's New** opens once after the update, with a short trailer clip. The full trailer on YouTube and the Discord invite open only when you click them. Settings › About shows it again.
- Closing ZeroConverter or installing an update while files are converting now asks first, then stops the work cleanly.
- ICO output has size, fit and crop choices. Pictures larger than 256 px are fitted instead of refused, and the icon size no longer affects other pictures in the same batch.

### Changed

- The maker of ZeroConverter is now called **ZeroSmith** (it was ZeroFoundry). It is the same person and the same app: your settings stay, and it updates in the folder where it is installed.

### Fixed

- Transparent PNG, WebP, AVIF and PSD pictures get a white background in JPG instead of a black one.
- TIFF files with several pages and animated WebP files are refused with a clear message. Before, only the first page or frame was kept and the conversion was reported as complete.
- Radiance HDR pictures no longer come out much too dark in PNG, JPG and other formats, and pictures saved as HDR no longer come out too bright.
- Color profiles (Display P3, Adobe RGB) are kept in PNG, JPG, WebP and TIFF, so photos no longer look dull after conversion.
- HDR AVIF photos are refused, like HDR HEIC photos, instead of being converted with wrong colors.
- A recording too long for WAV (over 4 GiB) is refused instead of producing a file that stops early.
- Images to PDF: rotated JPG photos keep their original quality, and HEIC and AVIF pages take far less space, so many more phone photos fit in one PDF.
- Settings that another program holds for a moment at start are read again, and folders that could not be read are never replaced by an empty list.
- A damaged file that crashes a format check now fails on its own instead of leaving the queue running for ever.
- A file or PDF that converts in an instant no longer shows as waiting for up to 15 seconds, with Convert blocked.
- Very large MP4 and MOV files (over 8 GB) can no longer be stopped as "stuck" while they are being finished.
- The FFmpeg download points to a build that is still available.

## 0.2.5

### Added

- For files up to 100 MB, the `+` window remembers your last choices for each output format separately for images, audio and video. Choose **Original** to clear the size limit. (#6)

### Fixed

- In a batch, a later file can no longer replace the original of an earlier file, for example `photo.svg` overwriting `photo.png` after `photo.png` was converted.
- The original is no longer sent to the Recycle Bin when it was saved again during conversion, or was open in another program when the job started; it stays, and the result says why.
- Very short sounds (a few milliseconds) no longer turn into silent MP3 files.
- Changing the sample rate to a close value (44,100 to 44,101 Hz) no longer drops up to half of the recording or produces an empty file.
- A cut-off WAV, FLAC or AIFF file is now refused even when it has the wrong extension, and a picture named like an audio or video file is refused instead of being passed on.
- A video conversion that ends with an empty or unreadable file now fails instead of replacing an existing output.
- Animated PNG files are refused for still-image targets instead of silently keeping only the first frame.
- A damaged JPEG is no longer copied into a PDF that cannot show it; the conversion now fails with the decoder's error.
- A watched folder no longer picks up a file from the folder above it when a new file's name starts with the Turkish letter İ, and such names no longer stop the folder's watch.
- A file that cannot be read after a rename now keeps its new name instead of being renamed back, so another program's file is never given the old name.
- If a renamed folder is replaced by another one while the app waits for Explorer, the app now leaves both alone instead of renaming or converting the wrong folder.
- Moving or renaming a folder above a watched folder now only updates the watch; it no longer starts a rename conversion that the rename settings did not allow.
- When the auto-convert history is locked or damaged at start, the app no longer saves an empty history over it, and the files already in watched folders are treated as handled instead of new. The same applies when the history file is missing.
- Removing a watched folder or changing its settings when the settings file cannot be saved now keeps the folder and its history as they were and shows the error, instead of half applying the change.
- A slow settings save can no longer bring back a watched folder you just removed, and adding a folder that is already in the list keeps its current choices instead of resetting them.
- Changing a watched folder's quality or size options no longer makes it retry files it had skipped or could not convert; **Convert existing files now** still does.
- A freshly converted file is now remembered right away, so quitting soon after a conversion no longer lets it be converted again on the next start.
- Turning off or removing a folder badge no longer deletes a `desktop.ini` you edited after the badge was added.
- Pressing Download and restart again while an update is already installing no longer lets a second install start.
- Files with long names now save correctly in deep Windows folders.
- MP3 results show the bitrate actually written when the encoder lowers it for low sample rates.
- Previews refresh after an image changes, even when its size and modified date stay the same.
- SVG drawings open even when they start with a UTF-8 byte order mark or a character crosses the end of the header sample.
- Converting an AVIF photo now keeps its camera details, date and location in formats that support EXIF.
- KTX2 textures made from sRGB-tagged PNGs keep the right brightness and transparency.
- Large HEIC photos now wait for available memory, and cached previews open without reloading the whole photo.
- Files that fail the first read now show an error and are skipped when you convert the batch.
- Selecting another photo no longer leaves the previous preview on screen if the new one is slow to load or unavailable.
- Desktop notifications now count only the current batch and no longer report cancelled batches as successful.
- Opening ZeroConverter no longer resets conversion preferences or watched folders when settings cannot be read.
- Watched folders now pick up edits made just after ZeroConverter saved a file or restored its original name.
- Watched folders now notice replacement files with the same size and date when the drive supplies a different file ID.
- Watched folders now save their history in batches to reduce disk activity during large imports.
- Bulk renames now show one options window at a time and restore excess renames when the waiting list fills up.
- Watched folders now retry waiting files automatically after you install FFmpeg in ZeroConverter.
- Folder conversions now count time already spent waiting for Explorer and can start before every file has been inspected. (#3)

## 0.2.4

### Added

- **HEIC/HEIF photos (iPhone, Android):** `.heic`, `.heif` and `.hif` files convert to any image format, by rename, right-click, watched folder or the command line. Decoding is pure Rust and offline. Rotated, cropped and mirrored photos come out the way the phone shows them, Display P3 colors are converted to sRGB, and grid photos and transparency are supported.
- HDR photos (PQ or HLG) and broken or crafted HEIC files are refused with a clear message instead of converting with wrong colors, using up memory or freezing the app.

### Fixed

- **Converted photos keep their date, place and camera:** the EXIF data (date taken, GPS, camera model) now goes into JPG, PNG, WebP and AVIF outputs, with the rotation flag reset because the pixels are already upright, and every converted file keeps the original file's modified date. Before, both were lost and the original went to the Recycle Bin.
- AVIF images that ask to be mirrored were mirrored the wrong way (upside down instead of left-right, and the other way round).
- AVIF files that start with the general `mif1` brand now convert instead of being refused.
- Files a watched folder cannot convert are now remembered, so a later update that learns their format does not suddenly convert old files. HEIC files already in watched folders are left alone after this update; **Convert existing files now** still reaches them.
- Changing only a watched folder's target format no longer makes the app convert, on the next start, files it had already handled, including its own earlier outputs and files that were already in the old target format.

### Changed

- The notification card is a little larger (390 × 158) with more room around the text.

## 0.2.3

### Added

- **Activity log (12 languages):** keeps the last 200 background conversions, watched-folder notices, and errors in full (even when desktop popups are muted or rate-limited) in a new **Activity** dialog in the top bar, with an unread issue dot, All / Issues filter tabs, selectable text, and one-click Copy / Copy all.

### Fixed

- **WhatsApp `.ogg` (Ogg/Opus) voice notes now convert offline everywhere:** audio probing and decoding now detect Ogg/Opus streams (`OggS` + `OpusHead`) by content rather than `.opus` extension alone, and rename-to-convert accepts `.ogg`/`.oga` carrying Opus (including Windows hidden-extension renames like `voice.mp3.ogg`) while preserving deliberate `.opus` → `.ogg` (Vorbis) conversions.
- **No more `.mp3 ↔ .ogg` rename ping-pong loops:** `rename_convert` now tracks and suppresses its own short-lived restore and swap renames before invoking the OS rename, preventing rejected (`Mismatch`, `Unknown`, `Unreadable`) or failed renames from echoing back through the drive watcher in an infinite loop.
- **Readable, interactive desktop notification cards:** desktop cards now expand dynamically to fit long filenames and error messages without 3-line truncation, stay visible longer for warnings and errors (`8s` vs `4s`), pause auto-hide while hovered, include a `×` dismiss button, and open the **Activity** log directly when clicked.

## 0.2.2

### Fixed

- **Parent folders of an auto-convert folder can be renamed, moved and deleted again:** watching a folder no longer locks the folders above it ("access denied" in Explorer). Renaming or moving the folder or one of its parents, even while ZeroConverter is closed, moves the folder's rule with it. Folders on USB drives no longer stop Windows from ejecting the drive safely.
- **Files that were already in a folder stay untouched:** adding a folder now remembers every file in it, including hidden files, OneDrive files that are only online, and folders with more than 2,000 files. Renaming an old file, un-hiding it or downloading it from OneDrive no longer converts it (or sends it to the Recycle Bin).
- **No file is skipped any more:** files that arrive while ZeroConverter is closed, while a USB drive is out or a network share is down, while a folder is paused, or during a burst of changes are converted when the folder is watched again. Large drops and **Convert existing files now** reach every file instead of stopping after the first 2,000, and nothing is dropped when many files arrive at once.
- **No freezes from offline drives:** the tray's Auto-convert switch and the check of saved folders at start no longer hold up the window when a folder is on an offline network drive.
- A settings file that is briefly locked (for example by an antivirus scan) is no longer replaced by default settings, which used to remove every auto-convert folder.
- Creating a new `Name.webp!` folder while Auto-convert is switched off starts only that folder; folders you had paused stay paused.
- Without FFmpeg, the video settings page opens once per folder instead of after every batch with a video, and those videos are converted once FFmpeg is installed.
- Switching a folder on or off right after moving a slider no longer brings back the old slider value.
- Removing a folder's badge keeps the folder read-only if it was read-only before, and badges left on a folder that was offline when it was removed are cleaned up when the folder is back.
- A damaged or crafted AVIF file whose boxes claim more data than the file holds is refused with a clear error instead of reserving gigabytes of memory.
- Gray AVIF images with transparency (as libavif writes them) now convert instead of failing with "alpha channel carries incompatible color matrix".
- AVIF images that ask to be cropped, rotated or mirrored (`clap`, `irot`, `imir`) now convert the way they are shown in other viewers, instead of uncropped or sideways; a file that needs a property ZeroConverter cannot apply is refused with a clear message.
- Converting audio with invalid (NaN or infinite) samples to Ogg Vorbis no longer produces loud noise; those samples become silence.
- Very narrow or very short GIFs (such as 4×600) convert to video again: small frames are enlarged only up to 4096 pixels on the long side and padded the rest of the way.
- When **Move to Recycle Bin** cannot move an original, the result now says "original kept" and why, instead of staying silent. An original is never deleted permanently when no Recycle Bin is available.
- The `vorbis_rs` license notice is now included in the third-party licenses shipped with the app.

## 0.2.1

### Fixed

- **Settings dialog layout & header:** clamped the right settings pane (`minmax(0, 1fr)`) so wide descriptions and controls in **Auto-convert** and localized tabs never overflow or clip at the right edge of the dialog.
- **Settings close button overlap:** moved the section title and close (`×`) button into a dedicated non-scrolling header bar above the settings scroll viewport, removing the floating backdrop box that could overlap switches and controls while scrolling.

## 0.2.0

### Added

- **Auto-convert folders ("Watch Folders", #17):** configure any folder so compatible images, textures, HDR, audio, or video copied, moved, or saved into it convert automatically to that folder's target format.
- **Quick setup from File Explorer (`!`):** rename any folder to `Inbox.webp!` (or create a new folder ending in `!`, such as `Drops.png&@1080!`). ZeroConverter restores the clean folder name (`Inbox`, `Drops`), registers continuous auto-conversion, and converts compatible files placed inside.
- **Folder format badge in File Explorer:** active auto-convert folders display a format badge on their folder icon (`WEBP`, `PNG`, `MP3`…) and localized hover tooltip via a ZeroConverter-managed `desktop.ini` (never overwriting custom user `desktop.ini` files, toggleable in Settings, and cleaned up automatically on removal or uninstall).
- **Settings › Auto-convert (12 languages, including RTL):** manage watched folders individually — pause/resume per folder or globally (also from the system tray), change target format anytime (`WEBP` → `PNG`), choose per-folder original handling (*Keep originals* or *Move to Recycle Bin*), configure format-specific encoder options (quality, resize, Fit to 256×256 for ICO, DDS compression, audio bitrate/sample rate, video height), toggle overwrite and `> 100 MB` files, open folders in Explorer, and trigger **Convert existing files now**.
- **Safe file-settle & loop protection:** waits for slow copies, downloads (`.part`, `.crdownload`), and editor saves (`Ctrl+S`) to finish without waking dehydrated OneDrive/iCloud placeholders (`FILE_FLAG_OPEN_NO_RECALL`), tracks content stamps across restarts so kept originals never duplicate unless modified, reserves unique output names across concurrent same-stem drops (`ab.png` + `ab.jpg` → `ab.webp` + `ab (2).webp`), follows folder and parent-folder renames in Explorer, and pauses automatically if a watched folder is deleted.

### Fixed

- Explorer `@N` resize mark now works with write-only image targets such as `PDF` (`Scans.pdf@1080!`), and adding `!` to a single file restores its original name with a clear notice that `!` is for folders.
- Cached FFmpeg version lookups so status refreshes do not spawn repeated background `ffmpeg -version` processes.

## 0.1.4

### Added

- Built-in AVIF input support (#16): AVIF images (8-, 10- and 12-bit YUV, RGB/GBR, YCgCo and monochrome, with auxiliary or premultiplied alpha) convert to PNG, WebP, JPG and every other image target offline without FFmpeg, and show previews in the queue and inspector.
- Built-in Ogg Vorbis audio output and video-to-OGG audio extraction: audio files convert both ways with `.ogg` (quality VBR by default, or a chosen bitrate, sample rate and mono), and renaming or converting a video to `.ogg` extracts its audio track.
- Animated GIF to MP4, WebM, MKV and MOV conversion through FFmpeg, completing the `Video ↔ GIF` round trip. Small sprite or emoji GIFs below 64×64 are scaled proportionally with nearest-neighbor on H.264 containers so hardware and Media Foundation encoders accept them.
- **Move original to Recycle Bin** option in the conversion panel: sends each source file to the Recycle Bin once its converted output is verified on disk and no other active job shares that source.

### Fixed

- Leaving a conditional number field blank (such as target width or height when Resize is enabled) now disables Convert beforehand, highlights the field and shows the required range in your language instead of failing job validation after clicking Convert.
- Clarified the **Overwrite existing outputs** label across all 12 languages so it is clear that it replaces existing target outputs rather than source files.

### Command line

- `capabilities`: `avif` is now readable in `image`, `ogg` is writable in `audio` and `video`, `gif` routes to `mp4`, `mkv`, `mov` and `webm`, and `effects.child_processes[*].also_for` includes those `image` video targets alongside `audio` (`aac`, `m4a`).

## 0.1.3

### Fixed

- Downloading FFmpeg failed with "This FFmpeg build is no longer offered for download" (#13). When the pinned build has been removed upstream, the app now downloads the current LGPL 8.1 build from FFmpeg-Builds and checks it against the SHA-256 published with it.
- With Overwrite on, converting two files with the same name into one folder no longer replaces the first result; the second is saved as `name (1)`.
- Convert no longer converts a batch twice when clicked twice quickly, and files added while the app asks to download FFmpeg (or while a batch is being sent) stay in the list instead of disappearing.
- Files that were still being read when Convert was pressed are no longer removed from the list without being converted; they stay for the next Convert.
- A damaged or cut-off video no longer converts "successfully" into a shorter file; the job fails, nothing is saved, and rename-to-convert leaves the original alone.
- Converting a video with two video tracks to GIF no longer gives wrong colours.
- MP3 at 32–96 kbps is now written at the rate asked for (it was always 96 kbps or more).
- AIFF files with 24-bit audio and an odd sample count now have the pad byte strict players expect.
- A CMYK JPEG converted to PDF gave a broken page while reporting success; it is now converted properly.
- A PSD with a saved selection came out partly transparent; it is now opaque unless the file says the image has transparency.
- A PNG (or other image) named `.svg` failed to convert; SVG files with another extension now convert too. BigTIFF files are recognised by their content.
- Previews of portrait phone photos showed sideways, and PSD, JPEG XL, KTX2 and other formats had no preview.
- A damaged PSD of a few kilobytes could make the app reserve hundreds of megabytes before failing.
- After a failed check of the FFmpeg encoder list (for example right after the download), the app asks again instead of reporting "no usable H.264 encoder" until restart.
- A cancelled video conversion is stopped even in the last moment after FFmpeg has finished writing its progress.
- Dropping thousands of files no longer freezes the window for seconds.
- A file added again after it changed shows its new preview.
- The ICO size warning is translated and no longer appears for another format.
- Grey helper text is easier to read in every theme.
- Previews no longer leave small leftover bookkeeping entries after failed or oversized images.
- A withdrawn update is no longer offered or installed, and only one update install can run at a time.

### Rename to convert

- Renaming a folder with `+` (`Album.webp+`) no longer converts every file without asking; the folder gets its name back and a notice explains why.
- Folder conversions leave hidden and system files alone (such as `Folder.jpg` from Windows Media Player).
- Rename-to-convert works in added folders on network shares, and a folder that comes back (a USB stick plugged in again, a share that reconnects) is watched again without a restart. Settings shows when a folder is not being watched.
- `photo.webp@64+` opens the options window with 64 as the longest side, and the size you set there is the one used.
- Renaming hundreds of files at once converts them a few at a time on a fixed number of threads; quitting during a burst gives the waiting files their names back.
- If the options window cannot open, or the app quits while it is waiting, the file gets its old name back instead of staying named `….webp+`.
- Renames outside the Desktop no longer ask Explorer for icon positions (may help #5).
- Renaming many files at once (Explorer, PowerRename) no longer shows "cannot be read" warnings for files that converted fine, and no longer holds up later renames for a minute or more.
- A burst of renames shows the first card and then one card with how many more were converted, instead of one card per file.
- Renames made with PowerToys PowerRename are recognised in added folders.
- `photo.webp@20000+` opens the options window and explains the allowed range, instead of leaving the name as typed.

### Changed

- Converting audio to M4A or AAC asks to download FFmpeg first when it is missing, instead of failing; the question names the format.
- M4A and AAC offer only the sample rates the AAC encoder supports.
- WAV, FLAC and AIFF results say when a 32-bit or float source was rounded to 24-bit and how many samples were clipped, instead of "lossless".
- Opus results name the bitrate written; video results name subtitle tracks that were converted.
- ICO is no longer offered as a target for an `.ico` file (it always failed).
- The `+` window waits for your saved options before showing them, and shows an `@N` size typed in the name.
- Sizes and other typed numbers that cannot be used (0, negative, too large, not a number) are flagged under the field and Convert waits, instead of converting at full size or failing later.
- Queue rows show the current step of long conversions, and failed conversions say what to do in your language.
- Settings shows when a watched folder cannot be watched right now.
- The installer now includes libwebp's licence and patent grant.

### Command line

- Option keys a format does not declare are now ignored, as documented (before, for example, PNG refused `quality: 0` and GIF from video refused `max_height`).
- `overwrite: true` with inputs of the same name now succeeds (`rock.webp`, `rock (1).webp`) instead of failing the second item.
- `capabilities`: each format says whether writing it starts FFmpeg (`needs_ffmpeg`), and `effects.child_processes[*].also_for` lists the audio outputs (M4A, AAC) that also start `ffmpeg` and `ffprobe`.
- `capabilities`: M4A and AAC `sample_rate` is a choice of the 12 rates AAC supports, so the family-level `sample_rate` summary no longer prints `min`/`max`; MP3 and Opus `bitrate_kbps` carry a note on what is written.
- `capabilities`: `ico` no longer lists `ico` as an output (it was always refused).
- A sample rate AAC cannot write (such as 50000) is `invalid_request` at `validate` instead of a `conversion_failed` from FFmpeg during `run`.
- `bitrate_kbps` 32–95 for MP3 is applied as asked; the item `message` names the rate written for MP3 and Opus.
- A video item whose output is clearly shorter than its source fails with `conversion_failed`.
- Image identity is by content for SVG: SVG text named `.png` converts as SVG, and a raster file named `.svg` converts as its real format.

## 0.1.2

- M4A and AAC output for audio files (#9): rename `song.mp3` to `song.m4a`. Encoded with FFmpeg's AAC encoder at 192 kbps, or stream-copied when the source is already AAC; needs FFmpeg like video does.
- Frontend dependencies updated past all reported npm advisories (#8): Vite 7.3.8, PostCSS 8.5.33 and their build tooling; i18next 27 with react-i18next 18. `npm audit` reports none.
- The options panel shows what each output format can actually be set to, as the engine declares it: video quality for MP4, MKV, MOV and WebM; bitrate, sample rate and mono when a video's audio is saved as MP3, Opus, FLAC or AIFF; and per-family sections in a mixed batch. The `+` window and the details pane use the same list, and only the options a format honours are sent with a conversion.
- WebP can be written lossy: Compression › Lossy with a quality slider (lossless stays the default). Encoded with libwebp.
- M4A and AAC take a bitrate, sample rate and mono, in the app, the `+` window and the command line; with none set, AAC audio is still copied as it is.
- Video: Resolution scales a taller video down to 2160p, 1440p, 1080p, 720p or 480p (MP4, MKV, MOV, WebM); a smaller video is never scaled up. Audio saved from a video as WAV takes a sample rate and mono.
- The same defaults everywhere: image quality starts at 90 in the app as it does for rename and the command line (it was 80 in the app). Settings from 0.1.x carry over.
- Opus no longer offers a sample rate it would not use (Opus always runs at 48 kHz), and its bitrate defaults to "Automatic" (64 kbps mono, 128 kbps stereo), which is what it did.
- A DDS compression the engine does not know is refused before converting, not during.
- `zeroconverter capabilities`: each format lists its `options`; family summaries add `min`/`max` and name the `formats` a key applies to.

## 0.1.1

- Settings › Convert on rename › Keep the original file (#7): option to keep originals on disk without typing `&` (`&` then sends that one original to the Recycle Bin instead).
- Explorer refreshes the file list after `@N`, `&`, and `+` renames instead of keeping the typed name on screen (#4), and shows the restored original when keeping originals.
- Waits for Explorer to finish a file rename before swapping or restoring the file, preventing transient "file not found" errors.
- Works when Explorer hides file extensions, and extracts audio when renaming `.mp4` / `.m4v` to `.m4a`.
- Explains when a renamed file can't be read or isn't the format its name says, instead of doing nothing.

## 0.1.0

First public release.

- Interface in 12 languages (English, Türkçe, Deutsch, Español, Français, Português, 日本語, 한국어, 简体中文, Русский, हिन्दी, العربية), chosen from Windows and changeable in Settings.
- Converts 26 image, texture, HDR and audio formats offline, plus video through FFmpeg (downloaded on first use).
- Batch queue with per-file progress and cancel.
- Rename to convert: change a file's extension in Explorer and it is converted. `&` keeps the original, `@N` resizes, `+` opens options; renaming a folder converts its files.
- Right-click **ZeroConverter** menu on supported files.
- Video container changes copy streams instead of re-encoding.
- Tells you when a new version is on GitHub Releases and installs it when you say so (signed; the check can be turned off).
- Files over 100 MB convert only after you confirm; a folder convert skips them.
- `zeroconverter` command line: `version`, `capabilities`, `validate`, `run` with a JSON job file, JSON-lines output, stable exit and error codes (interface v0, experimental).
