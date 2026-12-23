# Desktop smoke test

A short check by hand on Windows, for changes the automated tests cannot reach: Explorer, the tray, the right-click menu. It takes about ten minutes. Use files you make for it, never your own.

**Setup.** Run the app from source (`npm run tauri -- dev`) or install a build. Make a folder such as `C:\zc-smoke`, add it as an always-on folder in Settings, and put in it a few small files: two PNG pictures, one WAV, and a folder `pics` with three PNGs. A few steps also use an ICO file, a short MP4 and, for the burst step, 300 small PNGs in one folder.

Each step says what you should see. If something else happens, stop and note the step, what you did and what you saw.

## Mixed output formats and image preview

1. Drop ten disposable PNGs. Set WebP as the default, assign ICO to one row and JPG to three marked rows. Changing the default must preserve four overrides. Reset an override to rejoin the default. Search and mark all visible rows, then verify hidden files kept their targets.
2. Switch to the PDF workspace and back. Check that the pending targets are intact. Change icon framing and size. Submit once. Check the codecs, icon bounds and original dimensions of the other nine images. Verify that originals are intact with recycling disabled.
3. Click the image in Details. Navigate rapidly with the arrow keys. Zoom with the wheel, drag, double-click to fit and press Escape. Confirm focus returns to the preview. Try a missing image and a folder output. Neither may display a stale image from another row.

## PDF tools and shell targets

Use disposable files and check source hashes afterwards. Keep the main window hidden for the shell checks.

1. On the desktop and in Explorer, point at an unselected file and press Alt+Q. Check the wheel's filename and destination. Repeat with a different file selected, a selected group member, an unselected third file, and empty list space with focus. Ambiguous hidden-extension names, shortcuts, folders and other apps must never convert a stale selection.
2. From several images choose PDF directly for separate files. Pause on PDF and choose **1 PDF** for one document. Sort 10.png and 2.png by name, move one manually, and check page order and transparency. Repeat in the main PDF dialog. Try cancellation, duplicate output names and a large selection with consent declined.
3. With the verified reader, drop a PDF onto the app or invoke the wheel over it. Export pages 1,3-5 to a new folder. Verify the four original numbers and open the result. Try all three formats. Correct a malformed range without reopening the wheel.
4. Merge two documents, extract a range as one PDF, export searchable text, try an image-only scan and compact a document. Check that a non-smaller rewrite leaves no output. Reject incomplete and password-protected files. Without the reader, confirm that creating a PDF from images still works.

## Conversion wheel (Windows)

Use disposable local test files. Record the OS build, monitor scales and actual output paths.

1. In Settings › Conversion wheel record a new key for each row, restart and check that both were kept. Occupy one key with another program: only that row reports a conflict and the other key still works. Turn the switch off here and in the tray and check that neither shortcut fires. In a text editor with the pointer over its own window, Alt+Q and Alt+V must still reach the editor.
2. Open two Explorer tabs, each with a different image named `same.png`. Select one in each, activate the first tab and press Alt+Q. Convert to WebP. Repeat on the other tab. Compare the pixels and destination with that tab's source. Try switching tabs during capture, an empty selection and an unrelated window. A rejected capture must produce no job and must not read the clipboard.
3. Repeat with a desktop selection, multiple images and a mixed unsupported selection. Move across WebP without stopping and check that no submenu opens. Pause over it without pressing, watch the progress line and verify the new center stays at the pointer. Move back toward the previous center and wait. The same menu should not immediately reopen. Hold on WebP and drag back, then release. Expect no job. Repeat and continue to JPG before releasing. Expect exactly one job per selected input. Try keyboard navigation, Escape, focus loss, reduced motion, a second monitor, a screen corner and normal Ctrl-drag copy.
4. Copy a synthetic transparent image, open a folder in Explorer and press Alt+V. The output lands in that folder. Press Alt+V in Notepad or a browser with the image still copied: the program gets its own Alt+V and no wheel opens. Try PNG, JPG and WebP. Change the clipboard after capture and verify the first image is used. Cancel the directory picker, test an occupied destination and inspect temporary input cleanup after success, failure and cancellation. Test text, empty and locked clipboard cases. Check that the app never writes the clipboard.
5. Check the main queue, result opening, and no replacement or recycling even with both main-window options on. Confirm that quitting and relaunching keeps the tray switch as it was.

For Explorer issues, enable `ZC_DEBUG_RENAME=1` in a test session. Record the actual rename events and the decisions around Ctrl+Z with Keep original enabled, followed by an intentional conversion. For PNG to DDS measure Explorer responsiveness separately from encoding and the final swap wait. Use only synthetic paths in any shared logs.

## Queue

1. Drop a PNG into the window, choose WebP, convert. The WebP appears next to the PNG, which stays.
2. Convert the same PNG again. The new file is named `name (1).webp`; the first one is untouched.
3. Add 3 PNGs and double-click Convert quickly. There are 3 outputs and no `name (1).png`; Convert stays disabled until the jobs start.
4. On a machine without FFmpeg, add a WAV, pick M4A and press Convert. The card says "M4A needs FFmpeg" (not video). While it asks, add another file: after the download the WAV converts and the new file stays in the list, Ready. Clear all and the x on a card are disabled while the card is open. (To get this state, rename `%APPDATA%\com.zerofoundry.zeroconverter\ffmpeg` away first.)
5. Same with a video file: the card says "Video needs FFmpeg".
6. In the options panel with an image target, set Resize "Max width" and type `0`, then `20000`, then `abc`. A message appears under the field each time, Convert is off and the rail says an option must be fixed. Type `800`: the message goes and Convert is on. Restart: 800 is kept, never an invalid value.
7. Convert a video. The row's text follows "Checking input…", "Preparing…", "Performing conversion…" while the percent is unknown. Make a conversion fail (for example a damaged file): the row says what to do in the UI language, and the tooltip and the inspector show the engine's message; the inspector's Step and Kind are translated.
8. Add `a.png`, convert, overwrite `a.png` with a different picture under the same name and add it again. The new picture shows.
9. Pick ICO with a large image (the warning shows), then quickly switch to JPG. No ICO warning and no "Fit to 256" for JPG.
10. In the dark, light, twilight, desert dusk and matcha themes, the helper text (12 px grey lines in the rail and in Settings) is readable.

## Rename to convert

11. In Explorer, rename `a.png` to `a.webp`. A notice says it was converted; `a.webp` is a real WebP and `a.png` is in the Recycle Bin.
12. Rename `b.png` to `b.png@64`. The result is `b.png`, at most 64 pixels on its longer side; the original is in the Recycle Bin.
13. Rename `c.png` to `c.jpg&`. `c.jpg` appears and `c.png` stays.
14. Rename `d.png` to `d.webp+`. A small window shows the WebP options (Compression, and Quality once Lossy is chosen) and the longest side, with Cancel and Convert in view. It is in the taskbar and in Alt+Tab, titled `d.webp · ZeroConverter`. Close it with its X. The file is named `d.png` again.
15. With JPG quality 20 saved in the main window and no prior JPG `+` choices, rename a 1000×600 `x.png` to `x.jpg+`. The window shows "Loading the options…" briefly, then 20. Choose 70 and a longest side of 500. Convert and check for a 500×300 JPG. Restart the app and use fresh copies of the same PNG. Check that `.jpg+` shows 70 and 500, and `.jpg@256+` shows 70 and 256. Cancel both. Open `.jpg+` again, check for 500, choose **Original** and convert. That JPG and a plain `.jpg` rename should both be 1000×600. Check that the next `.jpg+` shows 70 and no size limit, and main-window quality is still 20.
16. Rename `e.png` to `e.webp@64+`. The window shows 64 in "Longest side"; change it to 32 and press Convert. The result's longer side is 32.
17. Rename `e.png` to `e.webp@20000+`. The field shows 20000 with "Enter a whole number from 1 to 16384.", Convert is disabled and Enter does nothing; clear the field and Convert works at the original size. Typing `-1` or `0` also shows a message and disables Convert.
18. Rename `icon.ico` to `icon@64.ico`. Nothing happens (ICO to ICO is not a conversion); the file keeps its name.
19. Rename the folder `pics` to `pics.webp`. Its three files become WebP; the folder keeps its name. Mark one PNG in `pics` hidden first (`attrib +h`): it is not converted and stays in the folder.
20. Rename the folder `pics` to `pics.webp+`. The name comes back, a card says the options window is for single files, and nothing is converted.
21. On the Desktop, convert a file by renaming it. The new file's icon stays where the old one was.
22. Turn on **Keep the original file** in Settings; the `&` line under **Add to the new name** now says it sends the original to the Recycle Bin. Rename a PNG to `.webp`: both files stay, and the notice says Original kept. Rename another PNG to `.webp&`: only the `.webp` stays, the original is in the Recycle Bin, and the notice says Original is in the Recycle Bin. Turn **Keep the original file** back off.
23. Copy a 20 s MP4 as `cut.mp4`, cut it to about 60 % of its bytes (for example `fsutil file seteof cut.mp4 <bytes>`) and rename `cut.mp4` to `cut.mkv` on the Desktop with **Keep the original file** off. A failure card says the source looks damaged or cut short; `cut.mp4` stays where it was (not in the Recycle Bin), and there is no `cut.mkv` and no `zero_tmp_*` folder.
24. Select 300 PNGs in one folder and rename them to `.webp` with PowerRename. All convert (or, beyond the queue, get their names back with one card). In Task Manager (Details, Threads column) or Process Explorer, ZeroConverter's thread count stays bounded (about the CPU count plus a fixed number), not hundreds.

## Watched folders

25. Add a folder on a network share (or `\\localhost\<share>`) in Settings and rename `a.png` to `a.webp` there. It converts.
26. Add a folder on a USB stick and unplug it. Settings shows "Not watched right now" next to it. Plug it back: within about a minute the badge goes and renames convert again.

## Right-click menu

27. Right-click a PNG: **Convert with ZeroConverter → To WEBP**. A copy appears next to it; the original stays.
28. Turn rename-to-convert off in Settings, then use the menu again. It still works. Rename a file to `.webp`: nothing happens.
29. Turn the right-click menu off in Settings. The menu disappears from Explorer (it may take a moment).

## Stopping and closing

30. Turn rename-to-convert on, rename a large file, and quit from the tray at once. The app closes within a few seconds; the file is either converted or back under its old name, never missing. Also rename `d.png` to `d.webp+` and quit from the tray at once: the window does not stay open, and the file is `d.png` or `d.webp+`, never missing.
    Then convert a long video from the queue and choose Quit. A question appears; **Keep converting** changes nothing, **Stop and close** closes the app, and no `ffmpeg.exe` is left in Task Manager.
31. Start the app again. No `.zc-*` or `zero_tmp_*` folders are left next to the files you converted.

## Uninstall (installed builds only)

32. Uninstall. The right-click menu is gone from Explorer, and the files you converted are still there.

## What's New in 0.3.0

On a fresh test profile, start in the tray. Open a wheel and convert a file without bringing up the main window. Open the idle main window. Check the single welcome dialog, play the local preview offline, and dismiss with Escape. Restart and check it stays closed. Open Settings → About, reopen What's New, and close it with Get started. Settings should stay open. The YouTube link should open only the ZeroFoundry channel, and the Discord button only the ZeroFoundry invite, in the default browser. Do not join as part of testing.
