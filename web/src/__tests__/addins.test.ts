import { describe, expect, it } from "vitest";
import { addinAssetUrl, BUNDLED_ADDINS, filterAddins } from "../addins";

describe("Bundled .g1a add-ins catalog (addins.ts)", () => {
  it("lists unique ids, files, 8.3 fls0 filenames, and 30x18 icon rows", () => {
    expect(BUNDLED_ADDINS.length).toBeGreaterThanOrEqual(2);
    const ids = new Set<string>();
    const files = new Set<string>();
    const fls0Names = new Set<string>();

    for (const item of BUNDLED_ADDINS) {
      expect(ids.has(item.id)).toBe(false);
      expect(files.has(item.file)).toBe(false);
      expect(fls0Names.has(item.fls0Name)).toBe(false);
      ids.add(item.id);
      files.add(item.file);
      fls0Names.add(item.fls0Name);

      expect(item.fls0Name).toMatch(/^[A-Z0-9_-]{1,8}\.G1A$/);
      expect(item.file).toMatch(/^[a-z0-9_-]+\.g1a$/);
      expect(item.size).toBeGreaterThan(0x200);
      expect(addinAssetUrl(item.file)).toBe(`./addins/${item.file}`);
      expect(item.icon).toHaveLength(18);
      expect(item.icon.some((row) => row !== 0)).toBe(true);
      expect(item.repoUrl).toMatch(/^https:\/\/github\.com\//);
    }
  });

  it("filters by category cleanly", () => {
    const all = filterAddins(BUNDLED_ADDINS, "all");
    const games = filterAddins(BUNDLED_ADDINS, "games");
    const utils = filterAddins(BUNDLED_ADDINS, "utilities");

    expect(all).toHaveLength(BUNDLED_ADDINS.length);
    expect(games.length).toBeGreaterThan(0);
    expect(utils.length).toBeGreaterThan(0);
    expect(games.every((a) => a.category === "games")).toBe(true);
    expect(utils.every((a) => a.category === "utilities")).toBe(true);
    expect(games.length + utils.length).toBe(all.length);
  });
});
