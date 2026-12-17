import { transportInvoke } from "./ipc";

export interface WheelShortcuts {
  enabled: boolean;
  /** Shown and stored as written, for example "Alt+Q". */
  files: string;
  clipboard: string;
}
export interface WheelStatus extends WheelShortcuts {
  /** False while another program holds the same keys. */
  files_ok: boolean;
  clipboard_ok: boolean;
}

export const wheelGateway = {
  status: () => transportInvoke<WheelStatus>("wheel_status"),
  configure: (shortcuts: WheelShortcuts) => transportInvoke<WheelStatus>("wheel_configure", { shortcuts }),
  /** Releases both keys while new ones are being recorded. */
  suspend: (suspended: boolean) => transportInvoke<void>("wheel_suspend", { suspended }),
};
