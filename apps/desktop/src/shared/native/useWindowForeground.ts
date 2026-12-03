import { isTauri } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { useSyncExternalStore } from "react";

const subscribers = new Set<() => void>();
let focused: boolean | null = null;
let stopObserving: (() => void) | undefined;

export function isWindowForeground(): boolean
{
  return typeof document === "undefined" || ((focused ?? document.hasFocus()) && document.visibilityState === "visible");
}

function observeWindow()
{
  let disposed = false;
  let stopNative: (() => void) | undefined;
  const notify = () => subscribers.forEach((listener) => listener());
  const setFocused = (value: boolean) =>
  {
    if (focused === value) return;
    focused = value;
    notify();
  };
  const onFocus = () => setFocused(true);
  const onBlur = () => setFocused(false);

  window.addEventListener("focus", onFocus);
  window.addEventListener("blur", onBlur);
  document.addEventListener("visibilitychange", notify);
  if (isTauri())
  {
    void getCurrentWindow().onFocusChanged(({ payload }) =>
    {
      if (!disposed) setFocused(payload);
    }).then((unlisten) =>
    {
      if (disposed) unlisten();
      else stopNative = unlisten;
    }).catch(() => {});
  }

  return () =>
  {
    disposed = true;
    stopNative?.();
    window.removeEventListener("focus", onFocus);
    window.removeEventListener("blur", onBlur);
    document.removeEventListener("visibilitychange", notify);
    focused = null;
  };
}

function subscribe(listener: () => void)
{
  subscribers.add(listener);
  stopObserving ??= observeWindow();
  return () =>
  {
    subscribers.delete(listener);
    if (subscribers.size !== 0) return;
    stopObserving?.();
    stopObserving = undefined;
  };
}

export function useWindowForeground(): boolean
{
  return useSyncExternalStore(subscribe, isWindowForeground, () => true);
}
