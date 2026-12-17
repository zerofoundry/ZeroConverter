export type PdfAction = "images" | "render" | "merge" | "extract" | "text" | "compact";

export interface PdfCapabilities {
  actions: PdfAction[];
  image_extensions: string[];
  render_formats: string[];
  max_files: number;
  confirm_bytes: number;
}

export interface PdfInspection {
  bytes: number;
  page_count: number | null;
}

export interface PdfRequest {
  action: PdfAction;
  inputs: string[];
  folder: string | null;
  pages: string;
  format?: string;
  dpi?: number;
  confirm_large: boolean;
}
