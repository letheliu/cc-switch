/**
 * SSH SOCKS 隧道设置
 *
 * 由 CC Switch 自己拉起 `ssh -N -D` 隧道，并且只让 `matchHosts` 命中的
 * 上游域名走这条通道。用于绕开 OpenRouter 等上游厂商的区域限制，
 * 同时不影响其它 provider 的连接方式。
 */

import { useEffect, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { Loader2, Play, Square } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Switch } from "@/components/ui/switch";
import {
  useSaveSshTunnelConfig,
  useSshTunnelConfig,
  useSshTunnelStatus,
  useStartSshTunnel,
  useStopSshTunnel,
  type SshTunnelConfig,
} from "@/hooks/useSshTunnel";

const DEFAULTS: SshTunnelConfig = {
  enabled: true,
  host: "",
  sshPort: 22,
  user: "root",
  identityFile: "",
  localPort: 17890,
  matchHosts: ["openrouter.ai"],
  codexDirectViaTunnel: false,
  extraArgs: [],
};

const STATE_STYLES: Record<string, string> = {
  running: "bg-emerald-500/15 text-emerald-600",
  starting: "bg-amber-500/15 text-amber-600",
  error: "bg-red-500/15 text-red-600",
  stopped: "bg-fg-3/15 text-fg-2",
  disabled: "bg-fg-3/15 text-fg-2",
};

export function SshTunnelSettings() {
  const { t } = useTranslation();
  const { data: savedConfig, isLoading } = useSshTunnelConfig();
  const { data: status } = useSshTunnelStatus();
  const saveMutation = useSaveSshTunnelConfig();
  const startMutation = useStartSshTunnel();
  const stopMutation = useStopSshTunnel();

  const [form, setForm] = useState<SshTunnelConfig>(DEFAULTS);
  const [matchHostsText, setMatchHostsText] = useState("openrouter.ai");

  useEffect(() => {
    if (savedConfig) {
      setForm({ ...DEFAULTS, ...savedConfig });
      setMatchHostsText((savedConfig.matchHosts ?? []).join(", "));
    }
  }, [savedConfig]);

  const patch = (next: Partial<SshTunnelConfig>) =>
    setForm((prev) => ({ ...prev, ...next }));

  /** 提交前把逗号分隔文本转成数组 */
  const collect = (): SshTunnelConfig => ({
    ...form,
    host: form.host.trim(),
    user: form.user.trim(),
    identityFile: (form.identityFile ?? "").trim() || null,
    matchHosts: matchHostsText
      .split(/[,，\s]+/)
      .map((item) => item.trim())
      .filter(Boolean),
  });

  const state = status?.state ?? "disabled";
  const isBusy = startMutation.isPending || stopMutation.isPending;
  const canStart = useMemo(() => {
    const cfg = collect();
    return cfg.host.length > 0 && cfg.user.length > 0 && cfg.localPort > 0;
  }, [form, matchHostsText]);

  const handleSave = () => {
    void saveMutation.mutateAsync(collect());
  };

  const handleToggle = (enabled: boolean) => {
    patch({ enabled });
  };

  if (isLoading) {
    return (
      <div className="flex items-center justify-center p-4">
        <Loader2 className="h-5 w-5 animate-spin text-fg-2" />
      </div>
    );
  }

  return (
    <div className="space-y-4">
      <p className="text-sm text-fg-2">{t("settings.sshTunnel.hint")}</p>

      {/* 状态行 */}
      <div className="flex flex-wrap items-center gap-3">
        <span
          className={`rounded-full px-2 py-0.5 text-xs font-medium ${
            STATE_STYLES[state] ?? STATE_STYLES.stopped
          }`}
        >
          {t(`settings.sshTunnel.state.${state}`, state)}
        </span>
        {status?.socksUrl ? (
          <span className="font-mono text-xs text-fg-2">
            {status.socksUrl}
          </span>
        ) : null}
        {status?.pid ? (
          <span className="text-xs text-fg-3">pid {status.pid}</span>
        ) : null}
        <div className="ml-auto flex gap-2">
          <Button
            size="sm"
            variant="outline"
            disabled={isBusy || !canStart || state === "running"}
            onClick={() => void startMutation.mutateAsync(collect())}
          >
            {startMutation.isPending ? (
              <Loader2 className="mr-1 h-4 w-4 animate-spin" />
            ) : (
              <Play className="mr-1 h-4 w-4" />
            )}
            {t("settings.sshTunnel.start")}
          </Button>
          <Button
            size="sm"
            variant="outline"
            disabled={isBusy || state !== "running"}
            onClick={() => void stopMutation.mutateAsync()}
          >
            {stopMutation.isPending ? (
              <Loader2 className="mr-1 h-4 w-4 animate-spin" />
            ) : (
              <Square className="mr-1 h-4 w-4" />
            )}
            {t("settings.sshTunnel.stop")}
          </Button>
        </div>
      </div>

      {status?.lastError ? (
        <p className="rounded-panel border border-border bg-surface px-3 py-2 font-mono text-xs text-red-600">
          {status.lastError}
        </p>
      ) : null}

      {/* 表单 */}
      <div className="grid grid-cols-1 gap-3 md:grid-cols-2">
        <div className="space-y-1.5">
          <Label className="text-xs text-fg-2">
            {t("settings.sshTunnel.host")}
          </Label>
          <Input
            value={form.host}
            placeholder="207.148.78.235"
            className="font-mono text-sm"
            onChange={(e) => patch({ host: e.target.value })}
          />
        </div>
        <div className="space-y-1.5">
          <Label className="text-xs text-fg-2">
            {t("settings.sshTunnel.user")}
          </Label>
          <Input
            value={form.user}
            placeholder="root"
            className="font-mono text-sm"
            onChange={(e) => patch({ user: e.target.value })}
          />
        </div>
        <div className="space-y-1.5">
          <Label className="text-xs text-fg-2">
            {t("settings.sshTunnel.sshPort")}
          </Label>
          <Input
            value={String(form.sshPort)}
            inputMode="numeric"
            className="font-mono text-sm"
            onChange={(e) =>
              patch({ sshPort: Number(e.target.value || 0) || 22 })
            }
          />
        </div>
        <div className="space-y-1.5">
          <Label className="text-xs text-fg-2">
            {t("settings.sshTunnel.localPort")}
          </Label>
          <Input
            value={String(form.localPort)}
            inputMode="numeric"
            className="font-mono text-sm"
            onChange={(e) =>
              patch({ localPort: Number(e.target.value || 0) || 0 })
            }
          />
        </div>
        <div className="space-y-1.5 md:col-span-2">
          <Label className="text-xs text-fg-2">
            {t("settings.sshTunnel.identityFile")}
          </Label>
          <Input
            value={form.identityFile ?? ""}
            placeholder="~/.ssh/id_ed25519"
            className="font-mono text-sm"
            onChange={(e) => patch({ identityFile: e.target.value })}
          />
        </div>
        <div className="space-y-1.5 md:col-span-2">
          <Label className="text-xs text-fg-2">
            {t("settings.sshTunnel.matchHosts")}
          </Label>
          <Input
            value={matchHostsText}
            placeholder="openrouter.ai, api.example.com"
            className="font-mono text-sm"
            onChange={(e) => setMatchHostsText(e.target.value)}
          />
          <p className="text-xs text-fg-3">
            {t("settings.sshTunnel.matchHostsHint")}
          </p>
        </div>
      </div>

      {/* Codex 官方直连走 SSH 隧道 */}
      <div className="flex items-center justify-between rounded-panel border border-border bg-surface px-3 py-2">
        <div className="space-y-0.5 pr-3">
          <p className="text-sm text-fg-1">
            {t("settings.sshTunnel.codexDirectViaTunnel")}
          </p>
          <p className="text-xs text-fg-3">
            {t("settings.sshTunnel.codexDirectViaTunnelHint")}
          </p>
        </div>
        <Switch
          checked={form.codexDirectViaTunnel}
          onCheckedChange={(checked) =>
            patch({ codexDirectViaTunnel: checked })
          }
        />
      </div>

      {/* 自动启动 */}
      <div className="flex items-center justify-between rounded-panel border border-border bg-surface px-3 py-2">
        <div className="space-y-0.5">
          <p className="text-sm text-fg-1">
            {t("settings.sshTunnel.autoStart")}
          </p>
          <p className="text-xs text-fg-3">
            {t("settings.sshTunnel.autoStartHint")}
          </p>
        </div>
        <Switch checked={form.enabled} onCheckedChange={handleToggle} />
      </div>

      <div className="flex justify-end gap-2">
        <Button
          size="sm"
          variant="outline"
          disabled={saveMutation.isPending}
          onClick={handleSave}
        >
          {saveMutation.isPending ? (
            <Loader2 className="mr-1 h-4 w-4 animate-spin" />
          ) : null}
          {t("settings.sshTunnel.save")}
        </Button>
      </div>
    </div>
  );
}
