import { expect, test, type Page } from "@playwright/test";
import { buildSyntheticG1a } from "./g1a";

const LCD_SCALE = 5; // 128×64 LCD rendered onto 640×320 canvas

interface LcdStats {
  darkCount: number;
  lightCount: number;
}

/**
 * Counts dark (foreground) and light (background) pixels in a rectangle of the 128×64 LCD
 * by sampling the center of each 5×5 canvas cell on `#lcd-canvas`.
 */
async function readLcdRegionStats(
  page: Page,
  x0 = 0,
  y0 = 0,
  width = 128,
  height = 64,
): Promise<LcdStats> {
  return page.evaluate(
    ({ x0, y0, width, height, scale }) => {
      const canvas = document.getElementById("lcd-canvas") as HTMLCanvasElement | null;
      if (!canvas) throw new Error("#lcd-canvas not found");
      const ctx = canvas.getContext("2d");
      if (!ctx) throw new Error("2D context unavailable");

      const data = ctx.getImageData(
        x0 * scale,
        y0 * scale,
        width * scale,
        height * scale,
      ).data;
      const stride = width * scale * 4;
      let darkCount = 0;
      let lightCount = 0;

      for (let y = 0; y < height; y++) {
        const cy = y * scale + 2;
        for (let x = 0; x < width; x++) {
          const cx = x * scale + 2;
          const off = cy * stride + cx * 4;
          const r = data[off]!;
          const g = data[off + 1]!;
          const b = data[off + 2]!;
          const a = data[off + 3]!;
          if (a === 0) continue;
          const luma = (r + g + b) / 3;
          if (luma < 100) {
            darkCount++;
          } else {
            lightCount++;
          }
        }
      }
      return { darkCount, lightCount };
    },
    { x0, y0, width, height, scale: LCD_SCALE },
  );
}

/** Tracks uncaught page errors and console.error calls for the lifetime of a test. */
function attachErrorGuard(page: Page): () => void {
  const errors: string[] = [];
  page.on("pageerror", (err) => {
    errors.push(`pageerror: ${err.message}`);
  });
  page.on("console", (msg) => {
    if (msg.type() === "error") {
      errors.push(`console.error: ${msg.text()}`);
    }
  });
  return () => {
    expect(errors, `Unexpected browser errors:\n${errors.join("\n")}`).toEqual([]);
  };
}

/** Navigates to the app and waits until the Web Worker + WASM test ROM has rendered the LCD. */
async function bootTestRom(page: Page): Promise<void> {
  await page.goto("/");
  await expect(page.locator("#rom-badge")).toHaveText("Test ROM");

  // Wait until the SH-4A test ROM draws its inverted title bar and splash screen onto #lcd-canvas
  await expect
    .poll(async () => (await readLcdRegionStats(page)).darkCount, {
      message: "Expected Test ROM to render dark foreground pixels on #lcd-canvas",
    })
    .toBeGreaterThan(500);
}

test.describe("SH7305 Calculator Web App E2E", () => {
  test("boots Web Worker + WASM and renders non-blank Test ROM LCD", async ({ page }) => {
    const assertNoErrors = attachErrorGuard(page);

    await bootTestRom(page);

    const full = await readLcdRegionStats(page);
    expect(full.darkCount).toBeGreaterThan(500);
    expect(full.lightCount).toBeGreaterThan(1000);

    // Top banner (rows 0..10) is inverted dark with white text in the built-in SH-4A test ROM
    const banner = await readLcdRegionStats(page, 0, 0, 128, 11);
    expect(banner.darkCount).toBeGreaterThan(800);

    assertNoErrors();
  });

  test("roundtrips keypad pointer and keyboard input through Worker to LCD", async ({ page }) => {
    const assertNoErrors = attachErrorGuard(page);

    await bootTestRom(page);

    // Test ROM key-matrix interior is rows 36..45, cols 16..79 (all clear when no keys held)
    const beforeMatrix = await readLcdRegionStats(page, 16, 36, 64, 10);
    expect(beforeMatrix.darkCount).toBe(0);

    // Hold F1 (row 9, col 6) on #keypad-upper via real pointerdown -> lights up LCD row 45, x=64..71
    const f1Btn = page.locator('#keypad-upper [data-key-id="f1"]');
    await expect(f1Btn).toBeVisible();
    const f1Box = await f1Btn.boundingBox();
    expect(f1Box).not.toBeNull();

    await page.mouse.move(f1Box!.x + f1Box!.width / 2, f1Box!.y + f1Box!.height / 2);
    await page.mouse.down();

    await expect
      .poll(async () => (await readLcdRegionStats(page, 64, 45, 8, 1)).darkCount, {
        message: "Expected F1 pointer press to light up row 45 in Test ROM key matrix",
      })
      .toBeGreaterThanOrEqual(6);

    await page.mouse.up();

    await expect
      .poll(async () => (await readLcdRegionStats(page, 64, 45, 8, 1)).darkCount, {
        message: "Expected F1 pointer release to clear row 45 in Test ROM key matrix",
      })
      .toBe(0);

    // Also verify a physical keyboard shortcut mapped to #keypad-lower ("7" -> row 4, col 6 -> LCD row 40)
    await page.keyboard.down("7");
    await expect
      .poll(async () => (await readLcdRegionStats(page, 64, 40, 8, 1)).darkCount, {
        message: "Expected keyboard '7' to light up row 40 in Test ROM key matrix",
      })
      .toBeGreaterThanOrEqual(6);

    await page.keyboard.up("7");
    await expect
      .poll(async () => (await readLcdRegionStats(page, 64, 40, 8, 1)).darkCount, {
        message: "Expected releasing '7' to clear row 40 in Test ROM key matrix",
      })
      .toBe(0);

    assertNoErrors();
  });

  test("captures display-change and key checkpoints and rewinds cleanly via button and timeline", async ({
    page,
  }) => {
    const assertNoErrors = attachErrorGuard(page);

    await bootTestRom(page);

    const btnRewind = page.locator("#btn-rewind");
    const rewindBadge = page.locator("#rewind-badge");

    await expect(btnRewind).toBeEnabled();
    // Animated Test ROM (moving TMU0 bar) captures a throttled ~1s "display" checkpoint
    await expect
      .poll(async () => Number((await rewindBadge.textContent()) ?? "0"), {
        message: "Expected animated Test ROM to capture display-change rewind checkpoints",
      })
      .toBeGreaterThanOrEqual(2);

    // Quick rewind button
    await btnRewind.click();
    await expect(page.locator("#toast")).toContainText("Rewound to");

    // Pressing a key captures a pre-action "key" checkpoint immediately
    const countBeforeKey = Number((await rewindBadge.textContent()) ?? "0");
    await page.keyboard.press("7");
    await expect
      .poll(async () => Number((await rewindBadge.textContent()) ?? "0"), {
        message: "Expected keypress to capture a key checkpoint",
      })
      .toBeGreaterThan(countBeforeKey);

    await page.locator("#btn-more").click();
    await page.locator("#btn-rewind-timeline").click();

    const rewindModal = page.locator("#rewind-modal");
    await expect(rewindModal).toHaveAttribute("open", "");
    await expect(page.locator("#rewind-slider")).toBeEnabled();
    await expect(page.locator("#rewind-count-label")).toContainText("checkpoint");
    await expect(page.locator("#rewind-meta")).toContainText(/key press|display change/);

    await page.locator("#rewind-jump").click();
    await expect(rewindModal).not.toHaveAttribute("open", "");
    await expect(page.locator("#toast")).toContainText("Jumped to checkpoint");

    assertNoErrors();
  });

  test("loads synthetic clean-room .g1a via HLE, avoids idle checkpoint spam, undoes keypress, and saves/restores Save Slots", async ({
    page,
  }) => {
    const assertNoErrors = attachErrorGuard(page);

    await bootTestRom(page);

    const g1aBytes = buildSyntheticG1a("@E2ETEST");
    await page.locator("#g1a-input").setInputFiles({
      name: "e2e-test.g1a",
      mimeType: "application/octet-stream",
      buffer: Buffer.from(g1aBytes),
    });

    await expect(page.locator("#rom-badge")).toHaveText("HLE · @E2ETEST");
    await expect(page.locator("#toast")).toContainText("Running e2e-test.g1a via HLE");

    // Wait until HLE Print("OK") at (col=1,row=1 => y=8..15) + Bdisp_PutDisp_DD draws on row 1,
    // with Test ROM banner (y=0..7) and row 2 (y=16..23) cleared.
    await expect
      .poll(async () => {
        const row0 = await readLcdRegionStats(page, 0, 0, 128, 8);
        const row1 = await readLcdRegionStats(page, 0, 8, 128, 8);
        const row2 = await readLcdRegionStats(page, 0, 16, 128, 8);
        return row0.darkCount === 0 && row1.darkCount > 15 && row2.darkCount === 0;
      }, {
        message: 'Expected HLE .g1a to render "OK" on row 1 (y=8..15) with blank row 0 & row 2',
      })
      .toBe(true);

    // Sitting idle on a static screen for >1s must NOT flood rewind checkpoints (stays at 1 = init)
    await page.waitForTimeout(1300);
    await expect(page.locator("#rewind-badge")).toHaveText("1");

    // Pressing Enter records a pre-keypress "key" checkpoint (count -> 2) before printing "KEY"
    await page.keyboard.press("Enter");
    await expect
      .poll(async () => (await readLcdRegionStats(page, 0, 16, 128, 8)).darkCount, {
        message: 'Expected Enter keypress to wake GetKey and print "KEY" on row 2',
      })
      .toBeGreaterThan(20);
    await expect(page.locator("#rewind-badge")).toHaveText("2");

    // Single Undo click immediately restores the pre-keypress "OK"-only state
    await page.locator("#btn-rewind").click();
    await expect(page.locator("#toast")).toContainText("Rewound to key press");
    await expect
      .poll(async () => {
        const row1 = await readLcdRegionStats(page, 0, 8, 128, 8);
        const row2 = await readLcdRegionStats(page, 0, 16, 128, 8);
        return row1.darkCount > 15 && row2.darkCount === 0;
      }, {
        message: 'Expected Undo to restore pre-keypress "OK" screen with blank row 2',
      })
      .toBe(true);
    await expect(page.locator("#rewind-badge")).toHaveText("1");

    // Open Save Slots modal and create a named slot capturing the "OK"-only state
    await page.locator("#btn-load-rom").click();
    await page.locator("#btn-save-slots").click();

    const slotsModal = page.locator("#slots-modal");
    await expect(slotsModal).toHaveAttribute("open", "");

    await page.locator("#slot-name-input").fill("HLE OK State");
    await page.locator("#slot-save-btn").click();

    const slotRow = page.locator("#slots-list .slot-row", { hasText: "HLE OK State" });
    await expect(slotRow).toBeVisible();
    await expect(slotRow.locator("img.slot-thumb")).toBeVisible();
    await page.locator("#slots-done").click();
    await expect(slotsModal).not.toHaveAttribute("open", "");

    // Press a key so GetKey returns and the .g1a prints "KEY" on row 2 (y=16..23)
    await page.keyboard.press("Enter");
    await expect
      .poll(async () => (await readLcdRegionStats(page, 0, 16, 128, 8)).darkCount, {
        message: 'Expected GetKey wake to print "KEY" on row 2 (y=16..23)',
      })
      .toBeGreaterThan(20);

    // Reopen Save Slots modal and restore "HLE OK State"
    await page.locator("#btn-load-rom").click();
    await page.locator("#btn-save-slots").click();
    await expect(slotsModal).toHaveAttribute("open", "");

    await page
      .locator("#slots-list .slot-row", { hasText: "HLE OK State" })
      .getByRole("button", { name: "Load" })
      .click();

    await expect(slotsModal).not.toHaveAttribute("open", "");
    await expect(page.locator("#toast")).toContainText('Loaded slot "HLE OK State"');

    // Verify row 2 (y=16..23) is blank again while "OK" remains on row 1 (y=8..15)
    await expect
      .poll(async () => {
        const row1 = await readLcdRegionStats(page, 0, 8, 128, 8);
        const row2 = await readLcdRegionStats(page, 0, 16, 128, 8);
        return row1.darkCount > 15 && row2.darkCount === 0;
      }, {
        message: 'Expected restored Save Slot to revert LCD back to "OK" without "KEY"',
      })
      .toBe(true);

    // Save State Now + full page reload: verify Savestate v7 + IndexedDB resumes HLE mid-GetKey
    await page.locator("#btn-load-rom").click();
    await page.locator("#btn-save-state").click();
    await expect(page.locator("#toast")).toContainText("Saved current state");

    await page.reload();
    await expect(page.locator("#rom-badge")).toHaveText("HLE · @E2ETEST");
    await expect
      .poll(async () => {
        const row1 = await readLcdRegionStats(page, 0, 8, 128, 8);
        const row2 = await readLcdRegionStats(page, 0, 16, 128, 8);
        return row1.darkCount > 15 && row2.darkCount === 0;
      }, {
        message: 'Expected reloaded HLE session to resume "OK" while still waiting in GetKey',
      })
      .toBe(true);

    // Pressing Enter after reload MUST still wake the restored HleWait::GetKey and print "KEY"!
    await page.keyboard.press("Enter");
    await expect
      .poll(async () => (await readLcdRegionStats(page, 0, 16, 128, 8)).darkCount, {
        message: 'Expected restored HleWait::GetKey after reload to wake on Enter and print "KEY"',
      })
      .toBeGreaterThan(20);

    assertNoErrors();
  });

  test("opens Debugger (registers, disasm, pause/step/resume) and Files modal cleanly", async ({
    page,
  }) => {
    const assertNoErrors = attachErrorGuard(page);

    await bootTestRom(page);

    // Open Debugger panel
    await page.locator("#btn-debug-toggle").click();
    const dbgPanel = page.locator("#debugger-panel");
    await expect(dbgPanel).toBeVisible();

    const coreRegs = page.locator("#dbg-core-regs");
    const disasmBody = page.locator("#dbg-disasm-body");
    await expect(coreRegs).toContainText("PC");
    await expect(coreRegs.locator('[data-reg-edit="pc"]')).toHaveText(/^[0-9A-F]{8}$/);
    await expect
      .poll(async () => disasmBody.locator(".dbg-dline").count())
      .toBeGreaterThan(5);

    // Pause -> Step -> Resume
    const pauseBtn = page.locator("#dbg-pause");
    const statusPill = page.locator("#dbg-status-pill");
    await expect(statusPill).toHaveText("RUNNING");

    await pauseBtn.click();
    await expect(pauseBtn).toHaveText("Resume");
    await expect(statusPill).not.toHaveText("RUNNING");

    const metaBefore = (await page.locator("#dbg-status-meta").textContent()) ?? "";
    await page.locator("#dbg-step").click();
    await expect
      .poll(async () => (await page.locator("#dbg-status-meta").textContent()) ?? "")
      .not.toBe(metaBefore);

    await pauseBtn.click();
    await expect(statusPill).toHaveText("RUNNING");

    // Close Debugger
    await page.locator("#btn-debug-toggle").click();
    await expect(dbgPanel).toBeHidden();

    // Open Files (Storage Memory) modal
    await page.locator("#btn-files").click();
    const filesModal = page.locator("#files-modal");
    await expect(filesModal).toHaveAttribute("open", "");
    await expect(page.locator("#files-modal-title")).toContainText("Storage Memory");
    await expect(page.locator("#fls-test-rom-warn")).toBeVisible();
    await expect(page.locator("#fls-storage-stats")).not.toBeEmpty();

    await page.locator("#fls-done").click();
    await expect(filesModal).not.toHaveAttribute("open", "");

    assertNoErrors();
  });

  test("serves valid PWA manifest and registers Service Worker cleanly", async ({ page }) => {
    const assertNoErrors = attachErrorGuard(page);

    const manifestRes = await page.request.get("/manifest.webmanifest");
    expect(manifestRes.status()).toBe(200);
    const manifest = (await manifestRes.json()) as {
      name?: string;
      short_name?: string;
      icons?: unknown[];
    };
    expect(manifest.name || manifest.short_name).toBeTruthy();
    expect(Array.isArray(manifest.icons) && manifest.icons.length > 0).toBe(true);

    await bootTestRom(page);

    const swState = await page.evaluate(async () => {
      if (!("serviceWorker" in navigator)) {
        return { supported: false, active: false, scriptURL: "" };
      }
      const reg = await navigator.serviceWorker.ready;
      return {
        supported: true,
        active: reg.active !== null,
        scriptURL: reg.active?.scriptURL ?? "",
      };
    });

    expect(swState.supported).toBe(true);
    expect(swState.active).toBe(true);
    expect(swState.scriptURL).toMatch(/\/sw\.js$/);

    assertNoErrors();
  });

  test("opens Built-in Add-ins catalog, filters categories, and runs ChessOS via HLE", async ({
    page,
  }) => {
    const assertNoErrors = attachErrorGuard(page);

    await bootTestRom(page);

    await page.locator("#btn-addins").click();
    const modal = page.locator("#addins-modal");
    await expect(modal).toHaveAttribute("open", "");
    await expect(page.locator("#addins-list .addin-card")).toHaveCount(10);

    // Category filters
    await modal.locator('[data-filter="games"]').click();
    await expect(page.locator("#addins-list .addin-card")).toHaveCount(3);
    await expect(modal.locator('.addin-card[data-addin-id="doom"]')).toBeVisible();
    await modal.locator('[data-filter="utilities"]').click();
    await expect(page.locator("#addins-list .addin-card")).toHaveCount(7);
    await modal.locator('[data-filter="all"]').click();

    // Launch ChessOS via HLE
    const chessCard = modal.locator('.addin-card[data-addin-id="chessos"]');
    await chessCard.getByRole("button", { name: "Run" }).click();
    await expect(modal).not.toHaveAttribute("open", "");
    await expect(page.locator("#rom-badge")).toHaveText("HLE · ChessOS");

    // Wait for ChessOS title screen to render non-blank pixels
    await expect
      .poll(async () => (await readLcdRegionStats(page)).darkCount, {
        message: "Expected ChessOS to render its title screen on #lcd-canvas",
      })
      .toBeGreaterThan(1000);

    const beforeStart = await readLcdRegionStats(page);

    // Press Enter (EXE) to enter the chessboard
    await page.keyboard.press("Enter");
    await expect
      .poll(async () => (await readLcdRegionStats(page)).darkCount, {
        message: "Expected ChessOS to respond to EXE and draw the board",
      })
      .not.toBe(beforeStart.darkCount);

    assertNoErrors();
  });

  test("launches DOOM directly when pressing EXE on the Test ROM screen", async ({ page }) => {
    const assertNoErrors = attachErrorGuard(page);

    await bootTestRom(page);

    // Inverted "EXE: PLAY DOOM" pill on rows 22..30, cols 39..123
    const pill = await readLcdRegionStats(page, 39, 22, 85, 9);
    expect(pill.darkCount).toBeGreaterThan(300);

    await page.keyboard.press("Enter");
    await expect(page.locator("#rom-badge")).toHaveText("HLE · DOOM (Freedoom E1M1)");
    await expect
      .poll(async () => (await readLcdRegionStats(page)).darkCount, {
        message: "Expected DOOM title screen to render on #lcd-canvas",
      })
      .toBeGreaterThan(1500);

    assertNoErrors();
  });

  test("uses edge-to-edge mobile layout, expanded key hitboxes, and slide-to-steer REPLAY D-pad", async ({
    page,
  }) => {
    const assertNoErrors = attachErrorGuard(page);

    await page.setViewportSize({ width: 390, height: 664 });
    await bootTestRom(page);

    // Edge-to-edge fluid layout fills the mobile viewport width and collapses speed into a cycle button
    const shell = page.locator("#calc-shell");
    await expect(shell).toHaveClass(/mobile-fluid/);
    const shellBox = await shell.boundingBox();
    expect(shellBox).not.toBeNull();
    expect(shellBox!.width).toBeGreaterThanOrEqual(385);

    await expect(page.locator("#speed-control")).toBeHidden();
    const speedBtn = page.locator("#btn-speed-mobile");
    await expect(speedBtn).toBeVisible();
    await expect(speedBtn).toHaveText("1×");
    await speedBtn.click();
    await expect(speedBtn).toHaveText("2×");
    await speedBtn.click();
    await expect(speedBtn).toHaveText("4×");

    // Expanded hitbox: pressing 6px above F1 (on its Trace legend) still activates F1 (row 9, col 6)
    const f1Box = await page.locator('#keypad-upper [data-key-id="f1"]').boundingBox();
    expect(f1Box).not.toBeNull();
    await page.mouse.move(f1Box!.x + f1Box!.width / 2, f1Box!.y - 6);
    await page.mouse.down();
    await expect
      .poll(async () => (await readLcdRegionStats(page, 64, 45, 8, 1)).darkCount, {
        message: "Expected pressing F1's expanded legend hitbox to light row 45",
      })
      .toBeGreaterThanOrEqual(6);
    await page.mouse.up();
    await expect
      .poll(async () => (await readLcdRegionStats(page, 64, 45, 8, 1)).darkCount)
      .toBe(0);

    // Unified REPLAY D-pad: press in upper wedge (row 8, col 1 -> y=44, x=24..31), then slide to right wedge (row 7, col 1 -> y=43, x=24..31)
    const dpadBox = await page.locator(".replay-dpad").boundingBox();
    expect(dpadBox).not.toBeNull();
    const cx = dpadBox!.x + dpadBox!.width / 2;
    const cy = dpadBox!.y + dpadBox!.height / 2;

    await page.mouse.move(cx + 8, cy - dpadBox!.height * 0.28);
    await page.mouse.down();
    await expect
      .poll(async () => (await readLcdRegionStats(page, 24, 44, 8, 1)).darkCount, {
        message: "Expected D-pad upper wedge to press UP (row 8, col 1)",
      })
      .toBeGreaterThanOrEqual(6);

    await page.mouse.move(cx + dpadBox!.width * 0.28, cy + 6);
    await expect
      .poll(async () => {
        const up = await readLcdRegionStats(page, 24, 44, 8, 1);
        const right = await readLcdRegionStats(page, 24, 43, 8, 1);
        return up.darkCount === 0 && right.darkCount >= 6;
      }, {
        message: "Expected sliding D-pad to right wedge to release UP and press RIGHT",
      })
      .toBe(true);

    await page.mouse.up();
    await expect
      .poll(async () => (await readLcdRegionStats(page, 24, 43, 8, 1)).darkCount)
      .toBe(0);

    assertNoErrors();
  });

  test("records and replays cycle-stamped keystroke macros inside the Web Worker", async ({
    page,
  }) => {
    const assertNoErrors = attachErrorGuard(page);

    await bootTestRom(page);

    // Open Macros modal and start cycle-stamped recording in the worker
    await page.locator("#btn-more").click();
    await page.locator("#btn-macros").click();
    const macrosModal = page.locator("#macros-modal");
    await expect(macrosModal).toHaveAttribute("open", "");

    await macrosModal.locator('[data-macro="record"]').click();
    await expect(macrosModal).not.toHaveAttribute("open", "");
    await expect(page.locator("#btn-macro-indicator")).toBeVisible();
    await expect(page.locator("#macro-ind-label")).toHaveText("REC");

    // Press and hold '7' briefly while worker records exact CPU cycle timestamps
    await page.keyboard.down("7");
    await expect
      .poll(async () => (await readLcdRegionStats(page, 64, 40, 8, 1)).darkCount)
      .toBeGreaterThanOrEqual(6);
    await page.keyboard.up("7");
    await expect
      .poll(async () => (await readLcdRegionStats(page, 64, 40, 8, 1)).darkCount)
      .toBe(0);

    // Stop recording -> modal reopens with captured script referencing key 7
    await page.locator("#btn-macro-indicator").click();
    await expect(macrosModal).toHaveAttribute("open", "");
    const editor = macrosModal.locator('[data-macro="editor"]');
    await expect(editor).toHaveValue(/\b(tap|hold)\s+7\b/i);

    // Replay an explicit cycle-stamped macro (F1 held for 15M CPU cycles ≈ 500ms at 29.5 MHz)
    await editor.fill("hold F1 15000000cyc");
    await macrosModal.locator('[data-macro="run"]').click();
    await expect(page.locator("#btn-macro-indicator")).toBeVisible();
    await expect(page.locator("#macro-ind-label")).toHaveText("PLAY");

    // F1 (row 9, col 6) must light up LCD row 45, x=64..71 while the worker holds it
    await expect
      .poll(async () => (await readLcdRegionStats(page, 64, 45, 8, 1)).darkCount, {
        message: "Expected worker-driven cycle-stamped macro to hold F1 on Test ROM LCD",
      })
      .toBeGreaterThanOrEqual(6);

    // Once the 15M cycles elapse, playback stops automatically, progress reports Done, and F1 releases
    await expect(macrosModal.locator('[data-macro="progress"]')).toHaveText("Done (1 / 1)");
    await expect(page.locator("#btn-macro-indicator")).toBeHidden();
    await expect
      .poll(async () => (await readLcdRegionStats(page, 64, 45, 8, 1)).darkCount, {
        message: "Expected F1 to release after cycle-stamped macro completes",
      })
      .toBe(0);

    await macrosModal.locator('[data-macro="done"]').click();
    await expect(macrosModal).not.toHaveAttribute("open", "");

    assertNoErrors();
  });
});
