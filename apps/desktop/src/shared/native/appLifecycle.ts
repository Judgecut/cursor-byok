import { getVersion } from "@tauri-apps/api/app";
import { invoke, isTauri } from "@tauri-apps/api/core";
import { disable, enable, isEnabled } from "@tauri-apps/plugin-autostart";
import { relaunch } from "@tauri-apps/plugin-process";
import { check, type Update } from "@tauri-apps/plugin-updater";
import { api, type DesktopSettings } from "../api";
import { desktopPlatform } from "./platform";

export function hasNativeAppLifecycle(): boolean {
  return isTauri();
}

export function canRestartCursor(): boolean
{
  return hasNativeAppLifecycle() && desktopPlatform() === "windows";
}

export async function restartCursor(): Promise<void>
{
  try
  {
    await invoke("restart_cursor");
  }
  catch (cause)
  {
    switch (cause)
    {
      case "not_found": throw new Error(t("未找到 Cursor，请确认已安装或已将安装目录加入 PATH。"));
      case "still_running": throw new Error(t("Cursor 进程仍在运行，重启未完成。"));
      case "busy": throw new Error(t("Cursor 正在重启。"));
      default: throw new Error(t("启动或重启 Cursor 失败。"));
    }
  }
}

export function hasDockVisibilitySetting(): boolean {
  return hasNativeAppLifecycle() && desktopPlatform() === "macos";
}

export async function currentAppVersion(): Promise<string> {
  return hasNativeAppLifecycle() ? getVersion() : "dev";
}

export async function readAutostart(): Promise<boolean> {
  return isEnabled();
}

export async function writeAutostart(enabled: boolean): Promise<void> {
  await (enabled ? enable() : disable());
}

export async function readDesktopSettings(): Promise<DesktopSettings> {
  return api.desktopSettings();
}

export async function writeSilentStart(silentStart: boolean): Promise<void> {
  const settings = await readDesktopSettings();
  await api.setDesktopSettings({ ...settings, silent_start: silentStart });
}

export async function writeCursorBetaProxy(enabled: boolean): Promise<void>
{
  const settings = await readDesktopSettings();
  await api.setDesktopSettings({ ...settings, cursor_beta_proxy_enabled: enabled });
}

export async function writeDockIconVisibility(visible: boolean): Promise<void> {
  const settings = await readDesktopSettings();
  await invoke("set_dock_icon_visible", { visible });
  try {
    await api.setDesktopSettings({ ...settings, show_dock_icon: visible });
  } catch (cause) {
    await invoke("set_dock_icon_visible", { visible: settings.show_dock_icon }).catch(() => {});
    throw cause;
  }
}

export type AppUpdate = {
  version: string;
  install(): Promise<void>;
  close(): Promise<void>;
};

type PortableUpdateInfo = {
  version: string;
};

export async function checkForUpdate(): Promise<AppUpdate | null> {
  if (desktopPlatform() === "windows") {
    const update = await invoke<PortableUpdateInfo | null>("check_portable_update");
    if (!update) return null;
    return {
      version: update.version,
      install: () => invoke("install_portable_update", { expectedVersion: update.version }),
      close: async () => {},
    };
  }

  const update: Update | null = await check();
  if (!update) return null;
  return {
    version: update.version,
    install: async () => {
      await update.downloadAndInstall();
      await relaunch();
    },
    close: () => update.close(),
  };
}

export async function installUpdate(update: AppUpdate): Promise<void> {
  await update.install();
}
