import { invoke } from "@tauri-apps/api/core";

export type HeadroomStatus =
  | { state: "notInstalled" }
  | { state: "stopped"; crashed: boolean; lastStderr: string[] }
  | { state: "starting" }
  | { state: "running"; pid: number | null; port: number; external: boolean }
  | { state: "error"; message: string; lastStderr: string[] };

export interface HeadroomConfig {
  binaryPath: string | null;
  port: number;
  /** Launch Headroom with telemetry env vars switched off. */
  blockTelemetry: boolean;
  /** Reset Headroom's dashboard session whenever CC Switch starts it. */
  freshDashboardSession: boolean;
  /** Let Headroom poll Anthropic's usage API with Claude Code's login. */
  anthropicSubscriptionTracking: boolean;
}

export interface HeadroomInfo {
  status: HeadroomStatus;
  binary: { path: string; version: string } | null;
  config: HeadroomConfig;
}

export interface HeadroomStats {
  requestsCompressed: number;
  tokensBefore: number;
  tokensAfter: number;
  replays: number;
  failOpens: Record<string, number>;
}

/** The only tools whose traffic Headroom compresses. */
export const HEADROOM_APPS = [
  "claude",
  "claude-desktop",
  "codex",
  "grokbuild",
] as const;

export const HEADROOM_STATUS_EVENT = "headroom-status-changed";

export const headroomApi = {
  info: (): Promise<HeadroomInfo> => invoke("headroom_info"),
  start: (): Promise<HeadroomStatus> => invoke("headroom_start"),
  stop: (): Promise<HeadroomStatus> => invoke("headroom_stop"),
  setConfig: (config: HeadroomConfig): Promise<HeadroomInfo> =>
    invoke("set_headroom_config", { config }),
  stats: (): Promise<HeadroomStats> => invoke("headroom_stats"),
};
