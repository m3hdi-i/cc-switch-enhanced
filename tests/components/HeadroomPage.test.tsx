import { QueryClientProvider } from "@tanstack/react-query";
import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import i18n from "i18next";
import { beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import en from "@/i18n/locales/en.json";
import { HeadroomPage } from "@/components/headroom/HeadroomPage";
import { createTestQueryClient } from "../utils/testQueryClient";

const mocks = vi.hoisted(() => ({
  invoke: vi.fn(),
  info: null as unknown,
  stats: null as unknown,
  openExternal: vi.fn(),
  modes: {} as Record<string, unknown>,
  providers: {} as Record<string, unknown>,
  toastSuccess: vi.fn(),
}));

vi.mock("@/lib/toast", () => ({
  toast: {
    success: mocks.toastSuccess,
    error: vi.fn(),
    info: vi.fn(),
    warning: vi.fn(),
  },
}));

vi.mock("@tauri-apps/api/core", () => ({
  isTauri: () => false,
  invoke: mocks.invoke,
}));

vi.mock("@/lib/api/settings", () => ({
  settingsApi: { openExternal: mocks.openExternal },
}));

const STATS = {
  requestsCompressed: 412,
  tokensBefore: 1000,
  tokensAfter: 690,
  replays: 0,
  failOpens: {},
};

const config = {
  binaryPath: null,
  port: 8787,
  blockTelemetry: true,
  freshDashboardSession: true,
  anthropicSubscriptionTracking: false,
};
const binary = { path: "/h/.local/bin/headroom", version: "0.45.0" };

const setInfo = (status: unknown, bin: unknown = binary) => {
  mocks.info = { status, binary: bin, config };
};

const renderPage = () =>
  render(
    <QueryClientProvider client={createTestQueryClient()}>
      <HeadroomPage />
    </QueryClientProvider>,
  );

describe("HeadroomPage", () => {
  beforeAll(() => {
    i18n.addResourceBundle("zh", "translation", en, true, true);
  });

  beforeEach(() => {
    mocks.stats = null;
    mocks.invoke.mockReset();
    mocks.openExternal.mockReset();
    mocks.toastSuccess.mockReset();
    mocks.providers = {
      "p-grok": { id: "p-grok", name: "Grok Prov", category: "custom" },
      "p-desktop": {
        id: "p-desktop",
        name: "Desktop Official",
        category: "official",
      },
    };
    mocks.modes = {
      claude: { mode: "route", directProviderId: "p-claude" },
      codex: { mode: "stack", directProviderId: "p-codex" },
      "claude-desktop": { mode: "direct", directProviderId: "p-desktop" },
      grokbuild: { mode: "direct", directProviderId: "p-grok" },
    };
    mocks.invoke.mockImplementation(async (command: string, args?: unknown) => {
      if (command === "headroom_info") return mocks.info;
      if (command === "headroom_stats") return mocks.stats ?? STATS;
      if (command === "headroom_start") return { state: "starting" };
      if (command === "get_providers") return mocks.providers;
      if (command === "get_current_provider") return "";
      if (command === "get_app_mode") {
        const { appType } = args as { appType: string };
        return {
          attached: false,
          routeProviderId: null,
          ...(mocks.modes[appType] as object),
        };
      }
      return undefined;
    });
  });

  it("shows install hint when not installed", async () => {
    setInfo({ state: "notInstalled" }, null);
    renderPage();
    expect(
      await screen.findByText('uv tool install "headroom-ai[proxy]"'),
    ).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Start" })).toBeDisabled();
  });

  it("shows version and starts on click", async () => {
    setInfo({ state: "stopped", crashed: false, lastStderr: [] });
    renderPage();
    expect(await screen.findByText(/0\.45\.0/)).toBeInTheDocument();
    const start = screen.getByRole("button", { name: "Start" });
    await waitFor(() => expect(start).toBeEnabled());
    await userEvent.click(start);
    expect(mocks.invoke).toHaveBeenCalledWith("headroom_start");
  });

  it("stop is enabled while starting so a hung start can be cancelled", async () => {
    setInfo({ state: "starting" });
    renderPage();
    const stop = await screen.findByRole("button", { name: "Stop" });
    await waitFor(() => expect(stop).toBeEnabled());
  });

  it("external instance can be disconnected with stop", async () => {
    setInfo({ state: "running", pid: null, port: 8787, external: true });
    renderPage();
    expect(await screen.findByText(/Running \(external\)/)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Stop" })).toBeEnabled();
  });

  it("lists only the four supported tools and the Gemini note", async () => {
    setInfo({ state: "stopped", crashed: false, lastStderr: [] });
    renderPage();
    for (const name of [
      "Claude Code",
      "Claude Desktop",
      "Codex",
      "Grok Build",
    ]) {
      expect(await screen.findByText(name)).toBeInTheDocument();
    }
    expect(
      await screen.findByText(
        "Gemini CLI and other tools are not supported by Headroom.",
      ),
    ).toBeInTheDocument();
    expect(screen.queryByText("Gemini CLI")).not.toBeInTheDocument();
  });

  it("port input disabled while running", async () => {
    setInfo({ state: "running", pid: 41823, port: 8787, external: false });
    renderPage();
    const input = await screen.findByLabelText("Port");
    expect(input).toBeDisabled();
  });

  it("opens the dashboard on the running port", async () => {
    setInfo({ state: "running", pid: 1, port: 9001, external: false });
    renderPage();
    await userEvent.click(
      await screen.findByRole("button", { name: "Open dashboard" }),
    );
    expect(mocks.openExternal).toHaveBeenCalledWith(
      "http://127.0.0.1:9001/dashboard",
    );
  });

  it("splits fail-opens into nothing-to-compress and errors", async () => {
    setInfo({ state: "running", pid: 1, port: 8787, external: false });
    mocks.stats = {
      ...STATS,
      requestsCompressed: 7,
      failOpens: { no_gain: 9, skipped: 1, timeout: 1, http: 1 },
    };
    renderPage();
    expect(
      await screen.findByText(
        "This run: 7 compressed, saving 310 tokens (−31%) · 10 had nothing to compress · 2 errors",
      ),
    ).toBeInTheDocument();
  });

  it("hides the dashboard button when not running", async () => {
    setInfo({ state: "stopped", crashed: false, lastStderr: [] });
    renderPage();
    await screen.findByText(/0\.45\.0/);
    expect(
      screen.queryByRole("button", { name: "Open dashboard" }),
    ).not.toBeInTheDocument();
  });

  it("saves the telemetry switch while stopped", async () => {
    setInfo({ state: "stopped", crashed: false, lastStderr: [] });
    renderPage();
    const toggle = await screen.findByRole("switch", {
      name: "Block Headroom telemetry",
    });
    await waitFor(() => expect(toggle).toBeEnabled());
    expect(toggle).toBeChecked();
    await userEvent.click(toggle);
    expect(mocks.invoke).toHaveBeenCalledWith("set_headroom_config", {
      config: { ...config, blockTelemetry: false },
    });
  });

  it("saves the fresh-session switch while stopped", async () => {
    setInfo({ state: "stopped", crashed: false, lastStderr: [] });
    renderPage();
    const toggle = await screen.findByRole("switch", {
      name: "Start a new dashboard session each time Headroom starts",
    });
    await waitFor(() => expect(toggle).toBeEnabled());
    expect(toggle).toBeChecked();
    await userEvent.click(toggle);
    expect(mocks.invoke).toHaveBeenCalledWith("set_headroom_config", {
      config: { ...config, freshDashboardSession: false },
    });
  });

  it("saves the subscription-window switch while stopped", async () => {
    setInfo({ state: "stopped", crashed: false, lastStderr: [] });
    renderPage();
    const toggle = await screen.findByRole("switch", {
      name: "Anthropic subscription window on the dashboard",
    });
    await waitFor(() => expect(toggle).toBeEnabled());
    expect(toggle).not.toBeChecked();
    await userEvent.click(toggle);
    expect(mocks.invoke).toHaveBeenCalledWith("set_headroom_config", {
      config: { ...config, anthropicSubscriptionTracking: true },
    });
  });

  it("shows a load-time hint while starting", async () => {
    setInfo({ state: "starting" });
    renderPage();
    expect(await screen.findByText("Starting…")).toBeInTheDocument();
    expect(screen.getByText(/usually takes a few seconds/)).toBeInTheDocument();
  });

  it("locks the telemetry switch while running and notes external instances", async () => {
    setInfo({ state: "running", pid: null, port: 8787, external: true });
    renderPage();
    expect(
      await screen.findByText(
        /only apply to a Headroom that CC Switch Enhanced starts/,
      ),
    ).toBeInTheDocument();
    expect(
      screen.getByRole("switch", { name: "Block Headroom telemetry" }),
    ).toBeDisabled();
  });

  it("offers a Routing switch only for routable tools in direct mode", async () => {
    setInfo({ state: "stopped", crashed: false, lastStderr: [] });
    renderPage();
    const button = await screen.findByRole("button", {
      name: "Switch to Routing",
    });
    // claude-desktop's direct provider is an official account: no button, a note instead.
    expect(
      screen.getAllByRole("button", { name: "Switch to Routing" }),
    ).toHaveLength(1);
    expect(await screen.findByText(/can't be routed/)).toBeInTheDocument();
    expect(screen.getAllByText(/compressed while Headroom runs/)).toHaveLength(
      2,
    );
    await userEvent.click(button);
    await waitFor(() =>
      expect(mocks.invoke).toHaveBeenCalledWith("set_proxy_takeover_for_app", {
        appType: "grokbuild",
        enabled: true,
        stack: false,
        route: "p-grok",
      }),
    );
    await waitFor(() =>
      expect(mocks.toastSuccess).toHaveBeenCalledWith(
        expect.stringContaining("Grok Prov"),
        expect.anything(),
      ),
    );
  });
});
