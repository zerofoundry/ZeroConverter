// ==============================================================================
// OWNERSHIP:
//   Owns frontend conversion state, queue state, batch configuration, and submission intent.
//
// DO NOT ADD:
//   - Authoritative output path construction
//   - Backend business logic
//   - Direct Tauri invoke calls
//   - Format-specific conversion algorithms
//
// NOTES:
//   The frontend sends user intent; the backend generates final output paths.
// ==============================================================================
import { assignTarget, planTargets, conversionOptions } from "./batchTargets.mjs";
import { useState, useCallback, useEffect, useRef, useMemo } from "react";
import { draftKey, liveDrafts, missingRequiredSpecs, optionLabel, optionSpecsFor, withValue, type DraftError, type OptionValues } from './outputOptions.mjs';
import i18n from "../i18n";
import { confirmAction, pickInputFiles, pickOutputDirectory } from "../platform/tauri/dialogGateway";
import { toAssetUrl } from "../platform/tauri/assetGateway";
import { converterClient, VideoEngineDeclined } from "./converterClient";
import { JobStatusDto, QueueSummaryDto, BatchItemRequest, JobEventDto, OptionSpecDto, OptionValue, PreflightResultDto, VideoEngineState } from "./converterTypes";
import { useAppCapabilities } from "./capabilitiesStore";
import { SettingsManager } from "./settingsStore";
import { availableOutputFormats, findFormatByExtension, pickSupportedFormat } from "./formatCatalog.mjs";
import { applyMetadata, markProbeFailed } from "./intake.mjs";
import { createLatestOnly, createSnapshotReplay } from "./latestOnly.mjs";
import { forgetThumbnails } from "./thumbnailService";
import { createSubmitGuard, ffmpegNeed, submittedIds, submittedRemainder } from "./submission.mjs";

export interface AppStatus {
  engine: string;
  version: string;
}

/** Same limit as the backend's `LARGE_INPUT_BYTES`. */
export const LARGE_INPUT_BYTES = 100 * 1024 * 1024;

export function formatSize(bytes: number): string {
  const gb = bytes / 1024 ** 3;
  return gb >= 1 ? `${gb.toFixed(1)} GB` : `${Math.round(bytes / 1024 ** 2)} MB`;
}

export interface PendingFile {
  id: string;
  path: string;
  name: string;
  extension: string;
  sizeBytes: number;
  kind: 'image' | 'audio' | 'video' | 'unknown';
  probeStatus: 'Provisional' | 'Recognized' | 'Failed';
  status: 'Idle' | 'Ready' | 'Unsupported' | 'Error';
  thumbnailSrc?: string;
  targetOverride?: string;
  // Audio Metadata (Optional)
  durationSeconds?: number;
  sampleRate?: number;
  channels?: number;
}

export function useConverterStatus() {
  const [status, setStatus] = useState<AppStatus | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);

  const refreshStatus = useCallback(async () => {
    setLoading(true);
    try {
      const res = await converterClient.getStatus();
      setStatus(res);
      setError(null);
    } catch (e: any) {
      setError(e.toString());
    } finally {
      setLoading(false);
    }
  }, []);

  return { status, error, loading, refreshStatus };
}

export function useBatchConverter() {
  // 1. Batch / Pending State
  const [pendingFiles, setPendingFiles] = useState<PendingFile[]>([]);
  const [selectedPendingId, setSelectedPendingId] = useState<string | null>(null);

  // What the engine can read, write and set (formats, routes, options).
  const { capabilities, getReadableExtensions } = useAppCapabilities();

  // 2. Global Batch Config
  const [format, setFormat] = useState("");
  const [overwrite, setOverwrite] = useState(false);
  const [recycleOriginal, setRecycleOriginal] = useState(false);
  const [outputDirectory, setOutputDirectory] = useState<string | null>(null);
  // Format options (quality, resize, bitrate, ...): whatever the engine
  // declares for the chosen target, remembered per scope.
  const [optionValues, setOptionValues] = useState<OptionValues>({});
  // Typed numbers that cannot be sent yet ("family:target:key"); not saved.
  const [optionDrafts, setOptionDrafts] = useState<ReadonlyMap<string, DraftError>>(new Map());

  // Per-family targets (for mixed batches)
  const [familyFormats, setFamilyFormats] = useState<Record<string, string>>({});
  const inFlightProbes = useRef<Set<string>>(new Set());

  // 3. Queue & Jobs State (Sync from Backend)
  const [jobs, setJobs] = useState<JobStatusDto[]>([]);
  const [queueSummary, setQueueSummary] = useState<QueueSummaryDto | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [isSubmitting, setIsSubmitting] = useState(false);
  const submitGuardRef = useRef(createSubmitGuard());
  // First video job: the FFmpeg consent card, then its download progress.
  const [videoEngine, setVideoEngine] = useState<VideoEngineState | null>(null);
  // The audio format that needs FFmpeg when no video file does (the card then
  // names it instead of saying "video"); null for a video batch.
  const [videoEngineFormat, setVideoEngineFormat] = useState<string | null>(null);
  const engineAnswerRef = useRef<((agreed: boolean) => void) | null>(null);
  const answerVideoEngine = useCallback((agreed: boolean) => {
    engineAnswerRef.current?.(agreed);
    engineAnswerRef.current = null;
  }, []);
  const cancelVideoEngine = useCallback(() => {
    converterClient.cancelVideoEngine().catch(() => {});
  }, []);
  const [settingsStatus, setSettingsStatus] = useState<"loading" | "loaded" | "failed">("loading");
  const settingsEdited = useRef(false);

  // 🔴 Preflight State
  const [preflightResult, setPreflightResult] = useState<PreflightResultDto | null>(null);
  // Only the answer for the current file and target is shown: every run of the
  // effect (including the ones that need no preflight) makes older answers stale.
  const preflightLatestRef = useRef(createLatestOnly());

  const streamCleanupRef = useRef<(() => void) | null>(null);
  const reconcileIntervalRef = useRef<number | null>(null);

  // Several syncs can overlap (submit, cancel, the 15 s poll); only the newest
  // snapshot is applied, so an older one cannot put finished jobs back to Running.
  const syncLatestRef = useRef(createLatestOnly());
  // A quick job can finish while the snapshot that lists it is on its way.
  // Its events find no row yet, so they are applied again after the snapshot.
  const replayRef = useRef(createSnapshotReplay<JobEventDto>());
  const applyJobEvent = useCallback((event: JobEventDto) => {
    switch (event.type) {
      case "JobStatusChanged":
        setJobs(prev => prev.map(j =>
          j.id === event.payload.id ? { ...j, status: event.payload.status } : j
        ));
        break;
      case "JobProgressUpdated":
        setJobs(prev => prev.map(j =>
          j.id === event.payload.id ? { ...j, progress: event.payload.progress } : j
        ));
        break;
      case "JobCompleted":
        setJobs(prev => prev.map(j =>
          j.id === event.payload.id ? { ...j, status: "Completed", result: event.payload.result } : j
        ));
        break;
      case "JobFailed":
        setJobs(prev => prev.map(j =>
          j.id === event.payload.id ? { ...j, status: "Failed", failure: event.payload.failure, result: { success: false, output_path: null, message: event.payload.failure.message } } : j
        ));
        break;
      case "QueueSummaryChanged":
        setQueueSummary(event.payload.summary);
        break;
      default:
        break;
    }
  }, []);
  const handleJobEvent = useCallback((event: JobEventDto) => {
    replayRef.current.note(event);
    applyJobEvent(event);
  }, [applyJobEvent]);

  const syncQueue = useCallback(async () => {
    const token = syncLatestRef.current.begin();
    replayRef.current.begin();
    try {
      const [jobsList, summary] = await Promise.all([
        converterClient.listJobs(),
        converterClient.getQueueStatus()
      ]);
      if (!syncLatestRef.current.isCurrent(token)) return;
      setJobs(jobsList);
      setQueueSummary(summary);
      replayRef.current.end().forEach(applyJobEvent);
    } catch (e: any) {
      if (!syncLatestRef.current.isCurrent(token)) return;
      replayRef.current.end();
      setError(i18n.t("error.sync", { detail: String(e) }));
    }
  }, [applyJobEvent]);

  // 🔴 Settings Lifecycle: Load on Mount
  useEffect(() => {
    let disposed = false;
    SettingsManager.load().then(settings => {
      if (disposed) return;
      setFormat(settings.format);
      setOverwrite(settings.overwrite);
      setRecycleOriginal(settings.recycleOriginal);
      setOutputDirectory(settings.outputDirectory);
      setFamilyFormats(settings.familyFormats);
      setOptionValues(settings.optionValues);
      settingsEdited.current = false;
      setSettingsStatus("loaded");
    }).catch(e => {
      if (disposed) return;
      setSettingsStatus("failed");
      setError(i18n.t("error.settingsSave", { detail: String(e) }));
    });
    return () => { disposed = true; };
  }, []);

  // Neither loading preferences nor choosing a supported fallback is a user edit.
  useEffect(() => {
    if (settingsStatus !== "loaded" || !settingsEdited.current) return;
    settingsEdited.current = false;
    SettingsManager.save({
      format,
      overwrite,
      recycleOriginal,
      outputDirectory,
      familyFormats,
      optionValues,
    }).catch((e) => setError(i18n.t("error.settingsSave", { detail: String(e) })));
  }, [format, overwrite, recycleOriginal, outputDirectory, familyFormats, optionValues, settingsStatus]);

  // Detected families in current batch (excluding unknown)
  const detectedFamilies = useMemo(() => {
    const kinds = new Set(pendingFiles.filter(f => f.kind !== 'unknown').map(f => f.kind));
    return Array.from(kinds) as Array<'image' | 'audio' | 'video'>;
  }, [pendingFiles]);

  const isMixedBatch = useMemo(() => {
    return detectedFamilies.length > 1;
  }, [detectedFamilies]);

  const [iconSize, setIconSize] = useState(256);
  const targets = useMemo(() => planTargets(capabilities, pendingFiles, format, familyFormats, isMixedBatch),
    [capabilities, pendingFiles, format, familyFormats, isMixedBatch]);
  const setFileTarget = useCallback((ids: ReadonlySet<string>, target: string) => {
    if (!isSubmitting) setPendingFiles(files => assignTarget(files, targets.rows, ids, target));
  }, [targets, isSubmitting]);

  // 🔴 Preflight Effect
  useEffect(() => {
    const latest = preflightLatestRef.current;
    const token = latest.begin();
    // Use explicitly selected file, or fall back to the first Ready image file.
    // This ensures the warning appears even when no file is clicked in the queue,
    // which is the common flow: drop files → pick format → convert.
    const activeFile = selectedPendingId
      ? pendingFiles.find(f => f.id === selectedPendingId)
      : pendingFiles.find(f => f.status === 'Ready' && f.kind === 'image');
    if (!activeFile || activeFile.status !== 'Ready' || activeFile.kind !== 'image') {
      setPreflightResult(null);
      return;
    }

    const fileFormat = targets.rows.get(activeFile.id)?.target;
    if (fileFormat !== 'ico') {
      setPreflightResult(null);
      return;
    }

    setPreflightResult(null);
    const req: BatchItemRequest = {
      ...conversionOptions(capabilities, activeFile.kind, fileFormat, optionValues, iconSize),
      input_path: activeFile.path,
      output_folder: outputDirectory || null,
      output_format: fileFormat,
      overwrite,
    };

    const timeout = setTimeout(() => {
      converterClient.preflightConversion({ token, conversion: req })
        .then(res => {
          if (latest.isCurrent(token) && res.token === token) {
            setPreflightResult(res);
          }
        })
        .catch(err => {
          console.error("Preflight failed", err);
          // Do not spam UI with generic errors during live editing
        });
    }, 300);

    return () => {
      clearTimeout(timeout);
      latest.cancel();
    };
  }, [pendingFiles, selectedPendingId, targets, iconSize, overwrite, outputDirectory, optionValues, optionDrafts, capabilities]);

  // Sync Logic
  useEffect(() => {
    let mounted = true;
    // Events first, then the snapshot: an event sent in between is not lost.
    const initialize = async () => {
      try {
        const resetStream = await converterClient.attachJobEvents(handleJobEvent);
        if (!mounted) {
          resetStream();
          return;
        }
        streamCleanupRef.current = resetStream;
      } catch (e) {
        console.error("Failed to attach job events:", e);
      }
      if (!mounted) return;
      await syncQueue();
    };
    initialize();
    const wheelSync = new BroadcastChannel("zc-wheel-submitted");
    wheelSync.onmessage = () => void syncQueue();
    reconcileIntervalRef.current = window.setInterval(syncQueue, 15000);
    return () => {
      mounted = false;
      wheelSync.close();
      if (streamCleanupRef.current) streamCleanupRef.current();
      if (reconcileIntervalRef.current) window.clearInterval(reconcileIntervalRef.current);
    };
  }, [syncQueue, handleJobEvent]);

  // Stable trigger: only re-run enrichment when the set of idle paths changes,
  // not on every pendingFiles reference change (which setPendingFiles causes).
  const idlePathsKey = useMemo(() => {
    return pendingFiles
      .filter(f => f.status === 'Idle' && !inFlightProbes.current.has(f.path))
      .map(f => f.path)
      .sort()
      .join('|');
  }, [pendingFiles]);

  // 🔴 Reactive Enrichment Loop (Workstation Grade)
  useEffect(() => {
    if (!idlePathsKey) return;

    const pathsToProbe = idlePathsKey.split('|');
    pathsToProbe.forEach(p => inFlightProbes.current.add(p));

    (async () => {
      try {
        const metadataResults = await converterClient.getFilesMetadata(pathsToProbe);

        setPendingFiles(prev => applyMetadata(prev, metadataResults, pathsToProbe, toAssetUrl));
      } catch (e) {
        console.error("Reactive enrichment failed:", e);
        setPendingFiles(prev => markProbeFailed(prev, pathsToProbe));
      } finally {
        pathsToProbe.forEach(p => inFlightProbes.current.delete(p));
      }
    })();
  }, [idlePathsKey]);


  // Intake Actions
  const addFiles = useCallback(async (paths: string[]) => {
    setPendingFiles(prev => {
      const existing = new Set(prev.map(f => f.path));
      const filtered = paths.filter(p => !existing.has(p));

      if (filtered.length === 0) return prev;
      // A file added again may have new content under the same name.
      forgetThumbnails(filtered);

      const skeletons: PendingFile[] = filtered.map(path => {
        const name = path.split(/[\\/]/).pop() || "unknown";
        const extension = name.split('.').pop() || "";

        const family = findFormatByExtension(capabilities, extension)?.family ?? null;

        return {
          id: crypto.randomUUID(),
          path,
          name,
          extension,
          sizeBytes: 0,
          kind: (family as 'image' | 'audio' | 'video') || 'unknown',
          probeStatus: 'Provisional',
          status: 'Idle'
        };
      });

      return [...prev, ...skeletons];
    });
  }, [capabilities]);

  const selectFiles = useCallback(async () => {
    if (!capabilities) return;

    // Group extensions by family, and one for all
    const allExts = getReadableExtensions();
    const filters = [{ name: i18n.t("dialog.allSupported"), extensions: allExts }];

    capabilities.families.forEach(f => {
      const exts = new Set<string>();
      f.descriptors.forEach(d => {
        if (d.can_read) {
          exts.add(d.canonical_extension.toLowerCase());
          d.aliases.forEach(a => exts.add(a.toLowerCase()));
        }
      });
      filters.push({
        name: i18n.t(`dialog.familyFiles_${f.family}`, { defaultValue: f.family }),
        extensions: Array.from(exts)
      });
    });

    const selected = await pickInputFiles(filters);
    if (selected.length > 0) {
      addFiles(selected);
    }
  }, [addFiles, capabilities, getReadableExtensions]);

  const removeFile = useCallback((id: string) => {
    setPendingFiles(prev => prev.filter(f => f.id !== id));
    if (selectedPendingId === id) setSelectedPendingId(null);
  }, [selectedPendingId]);

  const clearAll = useCallback(() => {
    setPendingFiles([]);
    setSelectedPendingId(null);
  }, []);

  // 🔴 Dev-only mock loader
  const devLoadMockPendingFiles = useCallback((mockFiles: PendingFile[]) => {
    if (!import.meta.env.DEV) {
      console.warn("devLoadMockPendingFiles is a development-only action.");
      return;
    }
    setPendingFiles(mockFiles);
  }, []);

  const devClearMockPendingFiles = useCallback(() => {
    if (!import.meta.env.DEV) {
      return;
    }
    clearAll();
  }, [clearAll]);

  const selectOutputDirectory = useCallback(async () => {
    const selected = await pickOutputDirectory(i18n.t("dialog.selectOutput"));
    if (selected) {
      settingsEdited.current = true;
      setOutputDirectory(selected);
    }
  }, []);

  const clearOutputDirectory = useCallback(() => {
    settingsEdited.current = true;
    setOutputDirectory(null);
  }, []);

  // Per-file route intersection is crucial when several input formats share one batch.
  const availableFormats = useMemo(() => {
    if (!capabilities) return [];
    const family = detectedFamilies[0] ?? capabilities.families[0]?.family;
    if (!family) return [];
    const inputs = pendingFiles
      .filter(f => f.kind === family && f.status !== "Unsupported" && f.status !== "Error")
      .map(f => f.extension);
    return availableOutputFormats(capabilities, family, inputs);
  }, [capabilities, detectedFamilies, pendingFiles]);

  const familyFormatOptions = useMemo(() => {
    const options: Record<string, string[]> = {};
    for (const family of capabilities?.families ?? []) {
      const inputs = pendingFiles
        .filter(f => f.kind === family.family && f.status !== "Unsupported" && f.status !== "Error")
        .map(f => f.extension);
      options[family.family] = availableOutputFormats(capabilities, family.family, inputs);
    }
    return options;
  }, [capabilities, pendingFiles]);

  /** What the options panel shows: per family in the batch, its target and
   *  the options the engine declares for it. With no files yet, the first
   *  family and the chosen format, so the panel is not empty. */
  const optionSections = useMemo(() => {
    if (!capabilities) return [];
    const sections = targets.groups.length ? targets.groups : isMixedBatch
      ? detectedFamilies.map(family => ({family, target: familyFormats[family] ?? ""}))
      : [{family: detectedFamilies[0] ?? capabilities.families[0]?.family ?? "", target: format}];
    return sections.filter(s => s.family && s.target).map(({family, target}) => {
      const specs = optionSpecsFor(capabilities, family, target);
      return { family, target, specs: target === "ico" ? specs.filter(s => !s.key.startsWith("resize_")) : specs };
    });
  }, [capabilities, isMixedBatch, detectedFamilies, familyFormats, format, targets]);

  // Persisted settings may name formats that no longer exist or have no route.
  // Reconcile after BOTH the backend capability load and persisted setting load.
  useEffect(() => {
    if (!capabilities || settingsStatus === "loading") return;
    const safeFormat = pickSupportedFormat(format, availableFormats);
    if (safeFormat !== format) setFormat(safeFormat);
    setFamilyFormats(previous => {
      const next = { ...previous };
      let changed = false;
      for (const [family, options] of Object.entries(familyFormatOptions)) {
        const safe = pickSupportedFormat(previous[family] ?? "", options);
        if (previous[family] !== safe) {
          next[family] = safe;
          changed = true;
        }
      }
      return changed ? next : previous;
    });
  }, [capabilities, settingsStatus, availableFormats, familyFormatOptions, format]);

  // Typed numbers that cannot be sent (or conditional numbers left blank) block
  // Convert while their option is in the panel, folded rail or not.
  const liveOptionDrafts = useMemo(
    () => liveDrafts(optionDrafts, optionSections, optionValues),
    [optionDrafts, optionSections, optionValues],
  );
  const missingOptions = useMemo(
    () => missingRequiredSpecs(optionSections, optionValues),
    [optionSections, optionValues],
  );
  useEffect(() => {
    setOptionDrafts(prev => liveDrafts(prev, optionSections, optionValues));
  }, [optionSections, optionValues]);

  const canSubmit = useMemo(() => {
    if (liveOptionDrafts.size > 0 || missingOptions.length > 0) return false;
    return targets.rows.size > 0 && [...targets.rows.values()].every(row => row.valid);
  }, [targets, liveOptionDrafts, missingOptions]);

  /** Why Convert is unavailable, or what will be skipped, in plain words. */
  const submitHint = useMemo(() => {
    if (liveOptionDrafts.size > 0) return i18n.t("hint.fixOption");
    if (missingOptions.length > 0) {
      const { spec } = missingOptions[0];
      return i18n.t("hint.missingOption", {
        label: optionLabel(i18n.t, spec),
        min: spec.min,
        max: spec.max,
      });
    }
    if (pendingFiles.length === 0) return null;
    const ready = pendingFiles.filter(f => f.status === "Ready" && f.kind !== "unknown");
    const skipped = pendingFiles.length - ready.length;
    const blocked = ready.find(file => !targets.rows.get(file.id)?.valid);
    if (blocked) {
      const selected = targets.rows.get(blocked.id)?.target;
      return selected
        ? i18n.t("hint.cannotConvert", { name: blocked.name, format: selected.toUpperCase() })
        : i18n.t("hint.pickFormat");
    }
    if (ready.length === 0) return i18n.t("hint.nothingReadable");
    if (skipped > 0) return i18n.t("hint.skipped", { count: skipped });
    return null;
  }, [pendingFiles, targets, liveOptionDrafts, missingOptions]);

  const submitBatch = useCallback(async () => {
    const validFiles = pendingFiles.filter(f => f.status === 'Ready' && f.kind !== 'unknown');
    if (validFiles.length === 0 || !canSubmit) return;
    // One submission at a time: taken before the first await, so a second click
    // while the first waits (large-file question, FFmpeg card, IPC) does nothing.
    if (!submitGuardRef.current.enter()) return;
    setIsSubmitting(true);
    // On success the converted files and the unreadable ones leave; files
    // still being read, or added while it waits, stay for the next Convert.
    const submitted = submittedIds(pendingFiles, validFiles);

    try {
      // Files over 100 MB convert only after a yes (the backend checks too).
      const large = validFiles.filter(f => f.sizeBytes > LARGE_INPUT_BYTES);
      if (large.length > 0) {
        const what = large.length === 1
          ? i18n.t("dialog.largeOne", { name: large[0].name, size: formatSize(large[0].sizeBytes) })
          : i18n.t("dialog.largeMany", { count: large.length, size: formatSize(large.reduce((n, f) => n + f.sizeBytes, 0)) });
        const ok = await confirmAction(
          i18n.t("dialog.largeWarning", { what }),
          i18n.t("dialog.largeTitle"),
          i18n.t("rail.convert"),
          i18n.t("common.cancel"),
        );
        if (!ok) return;
      }

      setError(null);

      const conversions: BatchItemRequest[] = validFiles.map(file => {
        const fileFormat = targets.rows.get(file.id)?.target ?? "";

        // Check this exact route even if the UI changed during a pending async update.
        if (!availableOutputFormats(capabilities, file.kind, [file.extension]).includes(fileFormat)) {
          throw new Error(i18n.t("error.noRoute", { from: file.extension, to: fileFormat }));
        }

        // Only the options this target honours, as the engine declares them.
        return {
          ...conversionOptions(capabilities, file.kind, fileFormat, optionValues, iconSize),
          input_path: file.path,
          output_folder: outputDirectory || null,
          output_format: fileFormat,
          overwrite,
          recycle_original: recycleOriginal,
          confirm_large: file.sizeBytes > LARGE_INPUT_BYTES,
        };
      });

      // Every video target and some audio ones (M4A, AAC) run FFmpeg, as the
      // engine says per format: ask once, download it, then carry on.
      const need = ffmpegNeed(capabilities, validFiles.map((file, i) => ({ family: file.kind, target: conversions[i].output_format })));
      if (need) {
        setVideoEngineFormat(need.video ? null : need.format);
        await converterClient.ensureVideoEngine((state) => {
          setVideoEngine(state);
          if (state.stage === "ask") {
            return new Promise<boolean>((resolve) => {
              // One question at a time: an earlier one still open counts as "Not now".
              engineAnswerRef.current?.(false);
              engineAnswerRef.current = resolve;
            });
          }
        });
        setVideoEngine(null);
      }

      await converterClient.submitBatch(conversions);
      setPendingFiles(prev => submittedRemainder(prev, submitted));
      setSelectedPendingId(prev => (prev !== null && submitted.has(prev) ? null : prev));
      await syncQueue();
    } catch (e: any) {
      // "Not now" or Cancel keeps the files queued; nothing to report.
      if (!(e instanceof VideoEngineDeclined)) setError(e.toString());
    } finally {
      setVideoEngine(null);
      engineAnswerRef.current = null;
      setIsSubmitting(false);
      submitGuardRef.current.leave();
    }
  }, [pendingFiles, targets, iconSize, overwrite, recycleOriginal, outputDirectory, optionValues, syncQueue, canSubmit, capabilities]);

  const cancelJob = useCallback(async (jobId: string) => {
    try {
      await converterClient.cancelJob(jobId);
      await syncQueue();
    } catch (e: any) {
      setError(i18n.t("error.cancel", { detail: String(e) }));
    }
  }, [syncQueue]);

  const resetBatch = useCallback(async () => {
    try {
      // 1. Purge terminal jobs on backend (Source of Truth)
      await converterClient.purgeJobs();

      // 2. Sync with backend truth
      await syncQueue();

      // 3. Clear local UI state
      clearAll();
      setError(null);
    } catch (e: any) {
      setError(i18n.t("error.reset", { detail: String(e) }));
    }
  }, [syncQueue, clearAll]);

  const setFamilyFormat = useCallback((family: string, fmt: string) => {
    settingsEdited.current = true;
    setFamilyFormats(prev => ({ ...prev, [family]: fmt }));
  }, []);

  /** Sets one option for converting `family` files to `target`. */
  const setOptionValue = useCallback((family: string, target: string, spec: OptionSpecDto, value: OptionValue) => {
    settingsEdited.current = true;
    setOptionValues(prev => withValue(prev, spec, family, target, value));
  }, []);

  /** A typed option for `family` → `target` cannot be sent yet (or can again). */
  const setOptionDraftError = useCallback((family: string, target: string, spec: OptionSpecDto, draft: DraftError | null) => {
    const key = draftKey(family, target, spec);
    setOptionDrafts(prev => {
      if (!draft && !prev.has(key)) return prev;
      const next = new Map(prev);
      if (draft) next.set(key, draft);
      else next.delete(key);
      return next;
    });
  }, []);

  /** The engine's own fix for a preflight warning, applied to the options. */
  const applySuggestion = useCallback((action: string, family: string, target: string) => {
    if (action !== "FIT_BOX_256") return;
    settingsEdited.current = true;
    const specs = optionSpecsFor(capabilities, family, target);
    const set: Record<string, OptionValue> = { resize_mode: "fit_box", resize_width: 256, resize_height: 256 };
    setOptionValues(prev => specs
      .filter(spec => spec.key in set)
      .reduce((acc, spec) => withValue(acc, spec, family, target, set[spec.key]), prev));
  }, [capabilities]);

  return {
    pendingFiles,
    targets, setFileTarget, iconSize, setIconSize,
    selectedPendingId,
    availableFormats,
    canSubmit,
    submitHint,
    isMixedBatch,
    detectedFamilies,
    familyFormats,
    familyFormatOptions,
    format,
    overwrite,
    recycleOriginal,
    outputDirectory,
    optionValues,
    optionSections,
    setOptionValue,
    setOptionDraftError,
    optionDrafts: liveOptionDrafts,
    applySuggestion,
    jobs,
    queueSummary,
    error,
    dismissError: () => setError(null),
    isSubmitting,
    videoEngine,
    videoEngineFormat,
    answerVideoEngine,
    cancelVideoEngine,
    preflightResult,
    setSelectedPendingId,
    setFormat: (value: string) => { settingsEdited.current = true; setFormat(value); },
    setFamilyFormat,
    setOverwrite: (value: boolean) => { settingsEdited.current = true; setOverwrite(value); },
    setRecycleOriginal: (value: boolean) => { settingsEdited.current = true; setRecycleOriginal(value); },
    selectOutputDirectory,
    clearOutputDirectory,
    addFiles,
    selectFiles,
    removeFile,
    clearAll,
    submitBatch,
    cancelJob,
    resetBatch,
    refreshQueue: syncQueue,
    isProcessing: queueSummary?.status === "Active" || queueSummary?.status === "Draining",
    devLoadMockPendingFiles,
    devClearMockPendingFiles,
  };
}
