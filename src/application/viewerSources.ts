import type { PendingFile } from "./converterStore";
import type { JobStatusDto, AppCapabilitiesDto } from "./converterTypes";

export function viewerSources(caps: AppCapabilitiesDto | null, files: PendingFile[], jobs: JobStatusDto[]) {
  const descriptors = caps?.families.find((f) => f.family === "image")?.descriptors ?? [];
  const inputs = new Set(
    descriptors.filter((d) => d.can_read).flatMap((d) => [d.canonical_extension, ...d.aliases]),
  );
  const outputs = new Set(descriptors.filter((d) => d.can_read && d.can_write).map((d) => d.id));
  const seen = new Set<string>();
  const items: { name: string; path: string }[] = [];
  function add(path: string) {
    if (!seen.has(path)) {
      items.push({ path, name: path.split(/[\\/]/).pop() || path });
      seen.add(path);
    }
  }
  for (const file of files) if (file.kind === "image" && file.status === "Ready") add(file.path);
  for (const j of jobs) {
    const input = j.request.input_path;
    if (
      j.status === "Completed" &&
      !j.output_is_folder &&
      j.result?.output_path &&
      outputs.has(j.request.output_format)
    )
      add(j.result.output_path);
    else if (
      inputs.has(input.split(".").pop()?.toLowerCase() ?? "") &&
      !(j.status === "Completed" && j.request.recycle_original)
    )
      add(input);
  }
  return items;
}
