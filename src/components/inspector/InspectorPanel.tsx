import React from "react";
import { JobStatusDto, AppCapabilitiesDto } from "../../application/converterTypes";
import { PendingFile } from "../../application/converterStore";
import { PreviewPanel } from "./PreviewPanel";
import type { ViewerImage } from "./ImageViewer";
import type { Facts } from "./panelModel";
import { useTranslation } from "react-i18next";

import { findFormatByExtension } from "../../application/formatCatalog.mjs";
import { optionSpecsFor } from "../../application/outputOptions.mjs";
import { failureKeys } from "../../application/failureText.mjs";
import { optionLabel, valueLabel } from "../options/OptionFields";

interface InspectorPanelProps {
  images: ViewerImage[];
  icon?: { size: number; crop: boolean };
  selectedJob?: JobStatusDto;
  selectedPendingFile?: PendingFile;
  isProcessing: boolean;
  pendingCount: number;
  format: string;
  /** "jpg → PNG, mp3 → WAV" style summary of where the waiting files go. */
  targetSummary?: string;
  outputDirectory: string | null;
  selectOutputDirectory: () => void;
  clearOutputDirectory: () => void;
  onRevealOutput?: (jobId: string) => void | Promise<void>;
  capabilities: AppCapabilitiesDto;
  onOpenFile?: (jobId: string) => void | Promise<void>;
}

/** Shared size formatter */
const formatBytes = (bytes: number): string => {
  if (bytes >= 1048576) return `${(bytes / 1048576).toFixed(1)} MB`;
  if (bytes >= 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${bytes} B`;
};

export const InspectorPanel: React.FC<InspectorPanelProps> = ({
  images,
  icon,
  selectedJob,
  selectedPendingFile,
  isProcessing,
  pendingCount,
  format,
  targetSummary,
  outputDirectory,
  selectOutputDirectory,
  clearOutputDirectory,
  onRevealOutput,
  capabilities,
  onOpenFile,
}) => {
  const { t } = useTranslation();
  const failureLabels = failureKeys(selectedJob?.failure);
  const isSelected = !!selectedJob || !!selectedPendingFile;

  // Local error state for Open File failures
  const [openFileError, setOpenFileError] = React.useState<string | null>(null);

  // Clear error when selected job changes
  React.useEffect(() => {
    setOpenFileError(null);
  }, [selectedJob?.id]);

  const previewPath =
    selectedPendingFile?.kind === "image"
      ? selectedPendingFile.path
      : (images.find((item) => item.path === selectedJob?.result?.output_path)?.path ??
        images.find((item) => item.path === selectedJob?.request.input_path)?.path);

  // Derive input extension from job request path
  const jobInputExtension = React.useMemo(() => {
    if (!selectedJob) return null;
    const name = selectedJob.request.input_path.split(/[\\/]/).pop() || "";
    const dotIdx = name.lastIndexOf(".");
    return dotIdx >= 0 ? name.substring(dotIdx + 1).toUpperCase() : null;
  }, [selectedJob]);

  // The options the job ran with, labelled the way the panel labels them.
  // Only options the engine declares for that target, and only those in play
  // (no width for "Original size").
  const usedOptions = React.useMemo(() => {
    if (!selectedJob) return [];
    const request = selectedJob.request;
    const family = jobInputExtension ? findFormatByExtension(capabilities, jobInputExtension)?.family : undefined;
    if (!family) return [];
    const specs = optionSpecsFor(capabilities, family, request.output_format);
    return specs
      .filter((spec) => request[spec.key] !== undefined)
      .filter((spec) => !spec.show_when || spec.show_when.values.includes(String(request[spec.show_when.key])))
      .map((spec) => ({
        key: spec.key,
        label: optionLabel(t, spec),
        value: valueLabel(t, spec, request[spec.key] ?? null),
      }));
  }, [selectedJob, jobInputExtension, capabilities, t]);

  const fileName = selectedJob?.request.input_path.split(/[\\/]/).pop() || selectedPendingFile?.name;
  const inputSize = selectedPendingFile?.sizeBytes || selectedJob?.result?.input_integrity?.byte_size || 0;
  const outputSize = selectedJob?.result?.output_integrity?.byte_size ?? 0;
  const outputPath = selectedJob?.status === "Completed" ? selectedJob.result?.output_path : null;
  const jobTone =
    selectedJob?.status === "Completed"
      ? "!text-success"
      : selectedJob?.status === "Failed"
        ? "!text-danger"
        : selectedJob?.status === "Cancelled"
          ? "!text-text-tertiary"
          : undefined;
  const probeTone =
    selectedPendingFile?.probeStatus === "Recognized"
      ? "!text-success"
      : selectedPendingFile?.probeStatus === "Failed"
        ? "!text-danger"
        : "!text-text-tertiary";

  const openFile = () => {
    if (!selectedJob || !onOpenFile) return;
    setOpenFileError(null);
    try {
      const result = onOpenFile(selectedJob.id);
      if (result instanceof Promise) {
        result.catch((err) => {
          console.error("Open file failed:", err);
          setOpenFileError(t("error.openFailed"));
        });
      }
    } catch (err) {
      console.error("Open file failed:", err);
      setOpenFileError(t("error.openFailed"));
    }
  };

  const reveal = () => {
    if (!selectedJob || !onRevealOutput) return;
    const result = onRevealOutput(selectedJob.id);
    if (result instanceof Promise) result.catch(console.error);
  };

  const f = selectedPendingFile;
  const j = selectedJob;
  const fail = j?.failure;
  const source: Facts = {
    id: "facts",
    title: t("inspector.source"),
    rows: [{ label: t("inspector.format"), value: (jobInputExtension || f?.extension || "—").toUpperCase() }],
  };
  if (inputSize) source.rows.push({ label: t("inspector.size"), value: formatBytes(inputSize) });
  if (f)
    source.rows.push({
      label: t("inspector.status"),
      tone: probeTone,
      value: t(
        f.probeStatus === "Recognized"
          ? "status.Recognized"
          : f.probeStatus === "Provisional"
            ? "status.Provisional"
            : "status.cantBeRead",
      ),
    });
  if (f?.kind === "audio")
    source.rows.push(
      {
        label: t("inspector.duration"),
        value: f.durationSeconds
          ? Math.floor(f.durationSeconds / 60) +
            ":" +
            Math.floor(f.durationSeconds % 60)
              .toString()
              .padStart(2, "0")
          : t("common.unknown"),
      },
      {
        label: t("inspector.sampleRate"),
        value: f.sampleRate ? f.sampleRate / 1000 + " kHz" : t("common.unknown"),
      },
      {
        label: t("inspector.channels"),
        value:
          f.channels === 1
            ? t("inspector.mono")
            : f.channels === 2
              ? t("inspector.stereo")
              : f.channels
                ? t("inspector.channelsCount", { count: f.channels })
                : t("common.unknown"),
      },
    );
  return (
    <PreviewPanel
      images={images}
      name={fileName}
      path={previewPath}
      kind={f?.kind ?? "unknown"}
      icon={f && format === "ico" ? icon : undefined}
      model={{
        identity: j?.id ?? f?.id ?? "empty",
        source: isSelected ? source : undefined,
        empty: !isSelected
          ? {
              id: "message",
              title: t(pendingCount ? "inspector.selectToSee" : "inspector.none"),
              hint: pendingCount
                ? t("inspector.summary", {
                    files: t("common.fileCount", { count: pendingCount }),
                    target: targetSummary || format.toUpperCase(),
                  })
                : undefined,
            }
          : undefined,
        settings: j
          ? {
              id: "facts",
              title: t("inspector.settingsUsed"),
              rows: [
                { label: t("inspector.format"), value: j.request.output_format.toUpperCase() },
                ...usedOptions,
                { label: t("inspector.overwrite"), value: t(j.request.overwrite ? "common.yes" : "common.no") },
                {
                  label: t("inspector.recycleOriginal"),
                  value: t(j.request.recycle_original ? "common.yes" : "common.no"),
                },
              ],
            }
          : undefined,
        outcome: j
          ? {
              id: "facts",
              title: t("inspector.result"),
              rows: [
                {
                  label: t("inspector.status"),
                  tone: jobTone,
                  value: t(`status.${j.status}`, { defaultValue: j.status }),
                },
                ...(outputSize ? [{ label: t("inspector.size"), value: formatBytes(outputSize) }] : []),
              ],
              message: fail && !outputPath ? t("inspector.noFileWritten") : undefined,
            }
          : f && format
            ? {
                id: "facts",
                title: t("inspector.result"),
                rows: [{ label: t("inspector.format"), value: format.toUpperCase() }],
              }
            : undefined,
        actions: outputPath
          ? {
              id: "result",
              path: outputPath,
              open: onOpenFile ? t("inspector.open") : undefined,
              reveal: t("inspector.showInFolder"),
              error: openFileError,
            }
          : undefined,
        warning: fail
          ? {
              id: "facts",
              title: t("inspector.wentWrong"),
              danger: true,
              rows: [
                { label: t("inspector.step"), value: failureLabels.stage ? t(failureLabels.stage) : fail.stage },
                { label: t("inspector.kind"), value: failureLabels.kind ? t(failureLabels.kind) : fail.kind },
              ],
              message: failureLabels.advice ? t(failureLabels.advice) : undefined,
              detail: fail.message,
            }
          : undefined,
        folder: {
          id: "folder",
          title: t("inspector.saveTo"),
          path: outputDirectory ? outputDirectory.split(/[\\/]/).slice(-2).join("/") : t("inspector.nextToSource"),
          full: outputDirectory ?? t("inspector.nextToSourceTitle"),
          change: t("inspector.change"),
          reset: outputDirectory ? t("inspector.reset") : undefined,
          disabled: isProcessing,
        },
      }}
      onIntent={(intent) => {
        if (intent === "open") openFile();
        if (intent === "reveal") reveal();
        if (intent === "chooseFolder") selectOutputDirectory();
        if (intent === "resetFolder") clearOutputDirectory();
      }}
    />
  );
};
