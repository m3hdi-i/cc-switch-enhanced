import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { useMutation, useQueryClient } from "@tanstack/react-query";
import { open } from "@tauri-apps/plugin-dialog";
import { Check, Copy, ExternalLink, Minimize2, RefreshCw } from "lucide-react";
import {
  HEADROOM_APPS,
  headroomApi,
  type HeadroomConfig,
  type HeadroomStatus,
} from "@/lib/api/headroom";
import {
  HEADROOM_INFO_KEY,
  useHeadroomInfo,
  useHeadroomStats,
} from "@/hooks/useHeadroom";
import { useModeActions } from "@/hooks/useModeActions";
import { useAppMode } from "@/lib/query/proxy";
import { useProvidersQuery } from "@/lib/query";
import { blockedFromRouting } from "@/components/providers/presentation";
import { settingsApi } from "@/lib/api/settings";
import type { AppId } from "@/lib/api";
import { copyText } from "@/lib/clipboard";
import { toast } from "@/lib/toast";
import { cn } from "@/lib/utils";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Switch } from "@/components/ui/switch";
import { HoverTip } from "@/components/ui/hover-tip";
import { AppPageHeader } from "@/components/shell/AppPageHeader";
import { APP_DISPLAY_NAME } from "@/components/shell/AppGlyph";

const INSTALL_COMMAND = 'uv tool install "headroom-ai[proxy]"';
const DOCS_URL = "https://github.com/headroomlabs-ai/headroom";
/** Fail-open reasons that mean "nothing worth shrinking", not an error. */
const NOTHING_TO_COMPRESS_REASONS = new Set(["no_gain", "skipped"]);

const errorText = (e: unknown) => (e instanceof Error ? e.message : String(e));

function statusDot(status: HeadroomStatus): string {
  switch (status.state) {
    case "running":
      return "bg-success";
    case "starting":
      return "bg-fg-3";
    case "error":
      return "bg-danger";
    default:
      return status.state === "stopped" && status.crashed
        ? "bg-danger"
        : "bg-fg-3";
  }
}

/** One tool's mode: compressed in Routing/Aggregation, with a one-click switch out of Direct. */
function AppModeRow({ app }: { app: AppId }) {
  const { t } = useTranslation();
  const { data: modeView, isError } = useAppMode(app);
  const { data: providersData } = useProvidersQuery(app);
  const { enter, pending } = useModeActions(app);
  const mode = modeView?.mode;
  const direct = mode === "direct";
  const directProvider = modeView?.directProviderId
    ? providersData?.providers[modeView.directProviderId]
    : undefined;
  const blocked = directProvider
    ? blockedFromRouting(app, directProvider)
    : false;

  const switchToRouting = async () => {
    try {
      await enter(
        "route",
        modeView?.directProviderId ?? null,
        directProvider?.name,
      );
    } catch (e) {
      toast.error(errorText(e));
    }
  };

  return (
    <li className="flex flex-wrap items-center gap-x-2 gap-y-1">
      <span className="w-32">{APP_DISPLAY_NAME[app]}</span>
      {mode ? (
        <span className={direct ? "text-fg-3" : "text-success"}>
          {direct
            ? `– ${t("headroom.directNotCompressed")}`
            : `✓ ${t("headroom.compressedMode", {
                mode: t(mode === "route" ? "nav.mode.route" : "nav.mode.stack"),
              })}`}
        </span>
      ) : (
        <span className="text-fg-3">
          {isError ? t("headroom.modeUnavailable") : "…"}
        </span>
      )}
      {direct && providersData && !blocked && (
        <Button
          variant="outline"
          size="sm"
          disabled={pending}
          onClick={() => void switchToRouting()}
        >
          {t("headroom.switchToRouting")}
        </Button>
      )}
      {direct && blocked && (
        <span className="basis-full text-caption text-fg-3">
          {t("headroom.cannotRoute")}
        </span>
      )}
    </li>
  );
}

export function HeadroomPage() {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const { data: info, refetch, isFetching } = useHeadroomInfo();
  const status = info?.status;
  const running = status?.state === "running";
  const { data: stats } = useHeadroomStats(running);

  const [portText, setPortText] = useState("8787");
  const [copied, setCopied] = useState(false);
  useEffect(() => {
    if (info) setPortText(String(info.config.port));
  }, [info?.config.port]); // eslint-disable-line react-hooks/exhaustive-deps

  const starting = status?.state === "starting";

  const refresh = () =>
    queryClient.invalidateQueries({ queryKey: HEADROOM_INFO_KEY });

  const startMutation = useMutation({
    mutationFn: headroomApi.start,
    onSuccess: refresh,
    onError: (e) => toast.error(errorText(e)),
  });
  const stopMutation = useMutation({
    mutationFn: headroomApi.stop,
    onSuccess: refresh,
    onError: (e) => toast.error(errorText(e)),
  });
  const configMutation = useMutation({
    mutationFn: headroomApi.setConfig,
    onSuccess: refresh,
    onError: (e) => {
      toast.error(errorText(e));
      void refresh();
    },
  });

  const saveConfig = (patch: Partial<HeadroomConfig>) => {
    if (!info) return;
    configMutation.mutate({ ...info.config, ...patch });
  };

  const choosePath = async () => {
    try {
      const picked = await open({ multiple: false, directory: false });
      if (typeof picked === "string") saveConfig({ binaryPath: picked });
    } catch (e) {
      toast.error(errorText(e));
    }
  };

  const commitPort = () => {
    if (!info) return;
    const port = Number(portText);
    if (!Number.isInteger(port) || port < 1 || port > 65535) {
      setPortText(String(info.config.port));
      return;
    }
    if (port !== info.config.port) saveConfig({ port });
  };

  const copyInstall = async () => {
    try {
      await copyText(INSTALL_COMMAND);
      setCopied(true);
      setTimeout(() => setCopied(false), 1500);
    } catch (e) {
      toast.error(errorText(e));
    }
  };

  const external = status?.state === "running" && status.external;
  const settingsLocked =
    !info ||
    running ||
    status?.state === "starting" ||
    configMutation.isPending;
  const dashboardUrl =
    status?.state === "running"
      ? `http://127.0.0.1:${status.port}/dashboard`
      : null;

  const openDashboard = async () => {
    if (!dashboardUrl) return;
    try {
      await settingsApi.openExternal(dashboardUrl);
    } catch (e) {
      toast.error(errorText(e));
    }
  };
  const canStart = status?.state === "stopped" || status?.state === "error";
  // External instances can be disconnected (nothing is killed); a hung start can be cancelled.
  const canStop = status?.state === "running" || status?.state === "starting";
  const stderr =
    status?.state === "stopped" || status?.state === "error"
      ? status.lastStderr
      : [];

  const statusLabel = (() => {
    if (!status) return "";
    switch (status.state) {
      case "notInstalled":
        return t("headroom.status.notInstalled");
      case "stopped":
        return status.crashed
          ? t("headroom.status.crashed")
          : t("headroom.status.stopped");
      case "starting":
        return t("headroom.status.starting");
      case "running": {
        const base = status.external
          ? t("headroom.status.runningExternal")
          : t("headroom.status.running");
        const detail = [
          status.pid != null ? t("headroom.pid", { pid: status.pid }) : null,
          t("headroom.portValue", { port: status.port }),
        ]
          .filter(Boolean)
          .join(", ");
        return `${base} (${detail})`;
      }
      case "error":
        return t("headroom.status.error", { message: status.message });
    }
  })();

  const stopButton = (
    <Button
      variant="outline"
      size="sm"
      disabled={!canStop || stopMutation.isPending}
      onClick={() => stopMutation.mutate()}
    >
      {t("headroom.stop")}
    </Button>
  );

  const saved =
    stats && stats.tokensBefore > 0
      ? stats.tokensBefore - stats.tokensAfter
      : 0;
  const percent =
    stats && stats.tokensBefore > 0
      ? Math.round((saved / stats.tokensBefore) * 100)
      : 0;
  // Fail-open reasons where Headroom simply found nothing worth shrinking;
  // every other reason is a real error (timeout, unreachable, bad reply…).
  let nothingToCompress = 0;
  let errors = 0;
  for (const [reason, count] of Object.entries(stats?.failOpens ?? {})) {
    if (NOTHING_TO_COMPRESS_REASONS.has(reason)) nothingToCompress += count;
    else errors += count;
  }

  return (
    <>
      <AppPageHeader
        icon={<Minimize2 className="h-5 w-5" strokeWidth={1.5} />}
        title={t("nav.headroom")}
        actions={
          <Button
            variant="outline"
            size="sm"
            onClick={() => void refetch()}
            disabled={isFetching}
          >
            <RefreshCw className="h-3.5 w-3.5" />
            {t("headroom.refresh")}
          </Button>
        }
      />
      <div
        id="main-content"
        className="min-h-0 flex-1 overflow-y-auto px-6 pb-6 pt-2"
      >
        <div className="flex max-w-2xl flex-col gap-4 text-body text-fg-1">
          <p className="text-fg-2">{t("headroom.description")}</p>

          {starting && (
            <p className="text-caption text-fg-3">
              {t("headroom.startingHint")}
            </p>
          )}

          <div className="flex items-center gap-3">
            <span className="w-20 text-fg-2">{t("headroom.statusLabel")}</span>
            <span
              aria-hidden="true"
              className={cn(
                "h-2 w-2 shrink-0 rounded-full",
                status ? statusDot(status) : "bg-fg-3",
              )}
            />
            <span className="min-w-0 flex-1">{statusLabel}</span>
            <Button
              size="sm"
              disabled={!canStart || startMutation.isPending}
              onClick={() => startMutation.mutate()}
            >
              {t("headroom.start")}
            </Button>
            {dashboardUrl && (
              <Button
                variant="outline"
                size="sm"
                onClick={() => void openDashboard()}
              >
                <ExternalLink className="h-3.5 w-3.5" />
                {t("headroom.openDashboard")}
              </Button>
            )}
            {external ? (
              <HoverTip content={t("headroom.externalHint")}>
                <span tabIndex={0}>{stopButton}</span>
              </HoverTip>
            ) : (
              stopButton
            )}
          </div>

          {stderr.length > 0 && (
            <details className="rounded-control border border-border p-2">
              <summary className="cursor-pointer text-fg-2">
                {t("headroom.stderr")}
              </summary>
              <pre className="mt-2 max-h-48 overflow-auto whitespace-pre-wrap text-caption">
                {stderr.join("\n")}
              </pre>
            </details>
          )}

          {status?.state === "notInstalled" && (
            <div className="rounded-control border border-border p-3">
              <p className="mb-2">{t("headroom.installHint")}</p>
              <div className="flex items-center gap-2">
                <code className="flex-1 rounded-control bg-subtle px-2 py-1">
                  {INSTALL_COMMAND}
                </code>
                <Button
                  variant="outline"
                  size="sm"
                  aria-label={t("headroom.copy")}
                  onClick={() => void copyInstall()}
                >
                  {copied ? (
                    <Check className="h-3.5 w-3.5" />
                  ) : (
                    <Copy className="h-3.5 w-3.5" />
                  )}
                </Button>
              </div>
              <a
                href={DOCS_URL}
                target="_blank"
                rel="noreferrer"
                className="mt-2 inline-block text-primary underline"
              >
                {t("headroom.docs")}
              </a>
            </div>
          )}

          {info?.binary && (
            <div className="flex items-center gap-3">
              <span className="w-20 text-fg-2">{t("headroom.version")}</span>
              <span className="min-w-0 flex-1 truncate">
                {info.binary.version}{" "}
                <span className="text-fg-3">({info.binary.path})</span>
              </span>
            </div>
          )}

          <div className="flex items-center gap-3">
            <span className="w-20 text-fg-2">{t("headroom.binary")}</span>
            <span className="min-w-0 flex-1 truncate">
              {info?.config.binaryPath ?? t("headroom.autoDetect")}
            </span>
            <Button
              variant="outline"
              size="sm"
              disabled={settingsLocked}
              onClick={() => void choosePath()}
            >
              {t("headroom.choose")}
            </Button>
            {info?.config.binaryPath && (
              <Button
                variant="outline"
                size="sm"
                disabled={settingsLocked}
                onClick={() => saveConfig({ binaryPath: null })}
              >
                {t("headroom.autoDetect")}
              </Button>
            )}
          </div>

          <div className="flex items-center gap-3">
            <label htmlFor="headroom-port" className="w-20 text-fg-2">
              {t("headroom.port")}
            </label>
            <Input
              id="headroom-port"
              type="number"
              min={1}
              max={65535}
              className="w-28"
              value={portText}
              disabled={settingsLocked}
              onChange={(e) => setPortText(e.target.value)}
              onBlur={commitPort}
            />
          </div>

          <div className="flex items-start gap-3">
            <Switch
              id="headroom-block-telemetry"
              className="mt-0.5"
              checked={info?.config.blockTelemetry ?? true}
              disabled={settingsLocked}
              onCheckedChange={(blockTelemetry) =>
                saveConfig({ blockTelemetry })
              }
            />
            <div className="flex min-w-0 flex-1 flex-col gap-0.5">
              <label htmlFor="headroom-block-telemetry">
                {t("headroom.blockTelemetry")}
              </label>
              <span className="text-caption text-fg-3">
                {t("headroom.blockTelemetryHint")}
              </span>
            </div>
          </div>

          <div className="flex items-start gap-3">
            <Switch
              id="headroom-fresh-session"
              className="mt-0.5"
              checked={info?.config.freshDashboardSession ?? true}
              disabled={settingsLocked}
              onCheckedChange={(freshDashboardSession) =>
                saveConfig({ freshDashboardSession })
              }
            />
            <div className="flex min-w-0 flex-1 flex-col gap-0.5">
              <label htmlFor="headroom-fresh-session">
                {t("headroom.freshDashboardSession")}
              </label>
              <span className="text-caption text-fg-3">
                {t("headroom.freshDashboardSessionHint")}
              </span>
            </div>
          </div>

          <div className="flex items-start gap-3">
            <Switch
              id="headroom-subscription-tracking"
              className="mt-0.5"
              checked={info?.config.anthropicSubscriptionTracking ?? false}
              disabled={settingsLocked}
              onCheckedChange={(anthropicSubscriptionTracking) =>
                saveConfig({ anthropicSubscriptionTracking })
              }
            />
            <div className="flex min-w-0 flex-1 flex-col gap-0.5">
              <label htmlFor="headroom-subscription-tracking">
                {t("headroom.subscriptionTracking")}
              </label>
              <span className="text-caption text-fg-3">
                {t("headroom.subscriptionTrackingHint")}
              </span>
            </div>
          </div>

          {external && (
            <p className="text-caption text-fg-3">
              {t("headroom.externalSettingsNote")}
            </p>
          )}

          <div className="flex flex-col gap-1.5">
            <span className="text-fg-2">{t("headroom.appliesTo")}</span>
            <ul className="grid grid-cols-2 gap-x-6 gap-y-1">
              {HEADROOM_APPS.map((app) => (
                <AppModeRow key={app} app={app} />
              ))}
            </ul>
            <p className="text-caption text-fg-3">
              {t("headroom.unsupportedNote")}
            </p>
          </div>

          {running && stats && (
            <p className="text-fg-2">
              {t("headroom.stats", {
                requests: stats.requestsCompressed,
                saved: saved.toLocaleString(),
                percent,
                nothingToCompress,
                errors,
              })}
            </p>
          )}
        </div>
      </div>
    </>
  );
}
