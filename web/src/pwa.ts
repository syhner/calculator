/// <reference types="vite/client" />

interface BeforeInstallPromptEvent extends Event {
  prompt(): Promise<void>;
  readonly userChoice: Promise<{ outcome: "accepted" | "dismissed"; platform: string }>;
}

export type InstallMode = "prompt" | "ios-safari" | "ios-other" | "none";

export interface InstallEnv {
  hasPrompt: boolean;
  standalone: boolean;
  userAgent: string;
  platform: string;
  maxTouchPoints: number;
}

const IOS_NON_SAFARI_RE =
  /CriOS|FxiOS|EdgiOS|OPiOS|YaBrowser|DuckDuckGo|GSA|FBAN|FBAV|Instagram|Line|MicroMessenger/i;

export function detectInstallMode(env: InstallEnv): InstallMode {
  if (env.standalone) return "none";
  if (env.hasPrompt) return "prompt";

  const isIos =
    /iPad|iPhone|iPod/i.test(env.userAgent) ||
    (env.platform === "MacIntel" && env.maxTouchPoints > 1);
  if (!isIos) return "none";

  const isSafari = /Safari\//i.test(env.userAgent) && !IOS_NON_SAFARI_RE.test(env.userAgent);
  return isSafari ? "ios-safari" : "ios-other";
}

function isStandaloneDisplay(): boolean {
  const nav = navigator as Navigator & { standalone?: boolean };
  return (
    nav.standalone === true ||
    Boolean(window.matchMedia?.("(display-mode: standalone)").matches)
  );
}

let deferredPrompt: BeforeInstallPromptEvent | null = null;
const installListeners = new Set<(mode: InstallMode) => void>();
let installEventsBound = false;

export function getInstallMode(): InstallMode {
  return detectInstallMode({
    hasPrompt: deferredPrompt !== null,
    standalone: isStandaloneDisplay(),
    userAgent: navigator.userAgent ?? "",
    platform: navigator.platform ?? "",
    maxTouchPoints: navigator.maxTouchPoints ?? 0,
  });
}

function notifyInstallListeners(): void {
  const mode = getInstallMode();
  for (const cb of installListeners) {
    cb(mode);
  }
}

function bindInstallEvents(): void {
  if (installEventsBound) return;
  installEventsBound = true;

  window.addEventListener("beforeinstallprompt", (e) => {
    e.preventDefault();
    deferredPrompt = e as BeforeInstallPromptEvent;
    notifyInstallListeners();
  });

  window.addEventListener("appinstalled", () => {
    deferredPrompt = null;
    notifyInstallListeners();
  });

  window.matchMedia?.("(display-mode: standalone)").addEventListener?.("change", () => {
    notifyInstallListeners();
  });
}

/**
 * Registers the offline service worker in production builds and listens for
 * PWA install prompts. Safe no-op in dev mode or unsupported browsers.
 */
export function registerPwa(): void {
  bindInstallEvents();
  if (!import.meta.env.PROD || !("serviceWorker" in navigator)) return;

  const register = () => {
    navigator.serviceWorker.register("./sw.js", { scope: "./" }).catch((err) => {
      console.warn("Service worker registration failed:", err);
    });
  };

  if (document.readyState === "complete") {
    register();
  } else {
    window.addEventListener("load", register, { once: true });
  }
}

export function onInstallModeChange(
  cb: (mode: InstallMode) => void,
  signal?: AbortSignal,
): void {
  bindInstallEvents();
  installListeners.add(cb);
  cb(getInstallMode());
  signal?.addEventListener("abort", () => installListeners.delete(cb), { once: true });
}

export function onAppInstalled(cb: () => void, signal?: AbortSignal): void {
  window.addEventListener("appinstalled", cb, { signal });
}

export async function promptInstall(): Promise<"accepted" | "dismissed" | "unavailable"> {
  if (!deferredPrompt) return "unavailable";
  const promptEvent = deferredPrompt;
  deferredPrompt = null;
  notifyInstallListeners();
  await promptEvent.prompt();
  const choice = await promptEvent.userChoice;
  return choice.outcome;
}
