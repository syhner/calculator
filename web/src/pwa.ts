/// <reference types="vite/client" />

interface BeforeInstallPromptEvent extends Event {
  prompt(): Promise<void>;
  readonly userChoice: Promise<{ outcome: "accepted" | "dismissed"; platform: string }>;
}

let deferredPrompt: BeforeInstallPromptEvent | null = null;
const installListeners = new Set<(available: boolean) => void>();
let installEventsBound = false;

function notifyInstallListeners(): void {
  const available = deferredPrompt !== null;
  for (const cb of installListeners) {
    cb(available);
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

export function onInstallAvailable(
  cb: (available: boolean) => void,
  signal?: AbortSignal,
): void {
  bindInstallEvents();
  installListeners.add(cb);
  cb(deferredPrompt !== null);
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
