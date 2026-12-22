import { openUrl } from "@tauri-apps/plugin-opener";
import { transportInvoke } from "./ipc";

/** Renderer never passes an arbitrary local path to the OS opener. */
export async function revealCompletedOutput(jobId: string): Promise<void> {
  await transportInvoke<void>("open_completed_output", { jobId, reveal: true });
}

export async function openCompletedOutput(jobId: string): Promise<void> {
  await transportInvoke<void>("open_completed_output", { jobId, reveal: false });
}

export const communityUrl = "https://discord.gg/TuhHrvcufe";
export const openCommunity = () => openUrl(communityUrl);

/** The channel, not one video: the link is right before, during and after the premiere. */
export const trailerUrl = "https://www.youtube.com/@zerofoundryhq";
export const openTrailer = () => openUrl(trailerUrl);
