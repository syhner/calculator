import { describe, expect, it } from "vitest";
import { detectInstallMode } from "../pwa";

const IPHONE_SAFARI_UA =
  "Mozilla/5.0 (iPhone; CPU iPhone OS 18_2 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.2 Mobile/15E148 Safari/604.1";
const IPHONE_CHROME_UA =
  "Mozilla/5.0 (iPhone; CPU iPhone OS 18_2 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) CriOS/131.0.6778.73 Mobile/15E148 Safari/604.1";
const IPHONE_WEBVIEW_UA =
  "Mozilla/5.0 (iPhone; CPU iPhone OS 18_2 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Mobile/15E148";
const IPAD_DESKTOP_SAFARI_UA =
  "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.2 Safari/605.1.15";
const DESKTOP_CHROME_UA =
  "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

describe("PWA install mode detection (pwa.ts)", () => {
  it("hides install when already running in standalone mode", () => {
    expect(
      detectInstallMode({
        hasPrompt: true,
        standalone: true,
        userAgent: IPHONE_SAFARI_UA,
        platform: "iPhone",
        maxTouchPoints: 5,
      }),
    ).toBe("none");
  });

  it("uses native beforeinstallprompt when available", () => {
    expect(
      detectInstallMode({
        hasPrompt: true,
        standalone: false,
        userAgent: DESKTOP_CHROME_UA,
        platform: "MacIntel",
        maxTouchPoints: 0,
      }),
    ).toBe("prompt");
  });

  it("returns ios-safari on iPhone Safari", () => {
    expect(
      detectInstallMode({
        hasPrompt: false,
        standalone: false,
        userAgent: IPHONE_SAFARI_UA,
        platform: "iPhone",
        maxTouchPoints: 5,
      }),
    ).toBe("ios-safari");
  });

  it("returns ios-safari on iPadOS desktop-mode Safari", () => {
    expect(
      detectInstallMode({
        hasPrompt: false,
        standalone: false,
        userAgent: IPAD_DESKTOP_SAFARI_UA,
        platform: "MacIntel",
        maxTouchPoints: 5,
      }),
    ).toBe("ios-safari");
  });

  it("returns ios-other on iPhone Chrome and in-app webviews", () => {
    expect(
      detectInstallMode({
        hasPrompt: false,
        standalone: false,
        userAgent: IPHONE_CHROME_UA,
        platform: "iPhone",
        maxTouchPoints: 5,
      }),
    ).toBe("ios-other");

    expect(
      detectInstallMode({
        hasPrompt: false,
        standalone: false,
        userAgent: IPHONE_WEBVIEW_UA,
        platform: "iPhone",
        maxTouchPoints: 5,
      }),
    ).toBe("ios-other");
  });

  it("returns none on desktop browsers without beforeinstallprompt", () => {
    expect(
      detectInstallMode({
        hasPrompt: false,
        standalone: false,
        userAgent: IPAD_DESKTOP_SAFARI_UA,
        platform: "MacIntel",
        maxTouchPoints: 0,
      }),
    ).toBe("none");
  });
});
