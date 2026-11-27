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
}));

vi.mock("@tauri-apps/api/core", () => ({
  isTauri: () => false,
  invoke: mocks.invoke,
}));

vi.mock("@/hooks/useSidebarStatus", () => ({
  useSidebarStatus: () => ({
    appStatus: (app: string) => ({
      mode: app === "claude" ? "route" : app === "codex" ? "stack" : "direct",
      alert: false,
    }),
  }),
}));

const STATS = {
  requestsCompressed: 412,
  tokensBefore: 1000,
  tokensAfter: 690,
  replays: 0,
  failOpens: {},
};

const config = { binaryPath: null, port: 8787 };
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
    mocks.invoke.mockReset();
    mocks.invoke.mockImplementation(async (command: string) => {
      if (command === "headroom_info") return mocks.info;
      if (command === "headroom_stats") return STATS;
      if (command === "headroom_start") return { state: "starting" };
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
      screen.getByText(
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
});
