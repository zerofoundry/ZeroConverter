import { transportInvoke } from "./ipc";
import type { PdfCapabilities, PdfInspection, PdfRequest } from "../../application/pdfTypes";

export const pdfGateway = {
  capabilities: () => transportInvoke<PdfCapabilities>("pdf_capabilities"),
  inspect: (inputs: string[], pdf: boolean) => transportInvoke<PdfInspection>("pdf_inspect", { inputs, pdf }),
  submit: (request: PdfRequest) => transportInvoke<string>("pdf_submit", { request }),
};
