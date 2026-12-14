/**
 * SSH SOCKS 隧道 React Hooks
 */

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useTranslation } from "react-i18next";
import { toast } from "@/lib/toast";
import {
  getSshTunnelConfig,
  getSshTunnelStatus,
  saveSshTunnelConfig,
  startSshTunnel,
  stopSshTunnel,
  type SshTunnelConfig,
} from "@/lib/api/sshTunnel";

const CONFIG_KEY = ["sshTunnelConfig"];
const STATUS_KEY = ["sshTunnelStatus"];

/** 读取隧道配置 */
export function useSshTunnelConfig() {
  return useQuery({
    queryKey: CONFIG_KEY,
    queryFn: getSshTunnelConfig,
    staleTime: 30 * 1000,
  });
}

/** 轮询隧道状态（启动中需要观察状态变化） */
export function useSshTunnelStatus() {
  return useQuery({
    queryKey: STATUS_KEY,
    queryFn: getSshTunnelStatus,
    refetchInterval: (query) => {
      const state = query.state.data?.state;
      // 只在过渡态高频轮询，稳定后降到低频
      return state === "starting" ? 800 : 5000;
    },
  });
}

/** 仅保存配置 */
export function useSaveSshTunnelConfig() {
  const queryClient = useQueryClient();
  const { t } = useTranslation();

  return useMutation({
    mutationFn: saveSshTunnelConfig,
    onSuccess: () => {
      toast.success(t("settings.sshTunnel.saved"));
      queryClient.invalidateQueries({ queryKey: CONFIG_KEY });
      queryClient.invalidateQueries({ queryKey: STATUS_KEY });
    },
    onError: (error: Error) => {
      toast.error(t("settings.sshTunnel.saveFailed", { error: error.message }));
    },
  });
}

/** 保存并启动 */
export function useStartSshTunnel() {
  const queryClient = useQueryClient();
  const { t } = useTranslation();

  return useMutation({
    mutationFn: startSshTunnel,
    onSuccess: () => {
      toast.success(t("settings.sshTunnel.started"));
      queryClient.invalidateQueries({ queryKey: CONFIG_KEY });
      queryClient.invalidateQueries({ queryKey: STATUS_KEY });
    },
    onError: (error: Error) => {
      toast.error(t("settings.sshTunnel.startFailed", { error: error.message }));
      queryClient.invalidateQueries({ queryKey: STATUS_KEY });
    },
  });
}

/** 停止 */
export function useStopSshTunnel() {
  const queryClient = useQueryClient();
  const { t } = useTranslation();

  return useMutation({
    mutationFn: stopSshTunnel,
    onSuccess: () => {
      toast.success(t("settings.sshTunnel.stopped"));
      queryClient.invalidateQueries({ queryKey: STATUS_KEY });
    },
    onError: (error: Error) => {
      toast.error(t("settings.sshTunnel.stopFailed", { error: error.message }));
    },
  });
}

export type { SshTunnelConfig };
