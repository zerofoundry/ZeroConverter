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

/** The 0.3 trailer. capabilities/community.json must allow the same address. */
export const trailerUrl = "https://youtu.be/PZq7PHGsgYQ";
export const openTrailer = () => openUrl(trailerUrl);
