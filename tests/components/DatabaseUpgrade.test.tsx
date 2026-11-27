import { render, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { DatabaseUpgrade } from "@/components/DatabaseUpgrade";

const invokeMock = vi.hoisted(() => vi.fn());

vi.mock("@tauri-apps/api/core", () => ({ invoke: invokeMock }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));
vi.mock("@tauri-apps/plugin-process", () => ({ exit: vi.fn() }));
vi.mock("react-i18next", () => ({
  useTranslation: () => ({
    t: (key: string, opts?: string | { defaultValue?: string }) =>
      typeof opts === "string" ? opts : (opts?.defaultValue ?? key),
  }),
}));

describe("DatabaseUpgrade with updates disabled", () => {
  beforeEach(() => {
    invokeMock.mockReset();
  });

  it("goes straight to incompatible without checking or offering an upgrade", async () => {
    render(
      <DatabaseUpgrade payload={{ db_version: 9, supported_version: 8 }} />,
    );

    await waitFor(() =>
      expect(screen.getByText("升级也无法解决")).toBeInTheDocument(),
    );
    expect(invokeMock).not.toHaveBeenCalledWith("check_app_update_available");
    expect(screen.queryByText("升级应用")).not.toBeInTheDocument();
  });
});
