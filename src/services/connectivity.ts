import { invoke } from "@tauri-apps/api/core";

/** Online/offline status — the switch between free online models and the
 *  local setup (Rust `connectivity::get_connectivity`). */
export interface ConnectivityStatus {
  online: boolean;
  checkedAtMs: number;
}

/** Probe the internet (cached ~60s on the Rust side). */
export const getConnectivity = (): Promise<ConnectivityStatus> =>
  invoke<ConnectivityStatus>("get_connectivity");
