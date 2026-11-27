import { describe, expect, it } from "vitest";
import {
  changelogUrl,
  entriesSince,
  entriesUpTo,
  isNewerThanSeen,
  markSeen,
  resolveWhatsNewLanguage,
  type WhatsNewEntry,
} from "@/lib/whatsNew";

const item = (text: string) => ({
  type: "fix" as const,
  zh: text,
  "zh-TW": text,
  en: text,
  ja: text,
});

// 新到旧，和 WHATS_NEW_ENTRIES 的顺序一致
const ENTRIES: WhatsNewEntry[] = [
  { version: "4.1.0", items: [item("future")] },
  { version: "4.0.4", items: [item("four")] },
  { version: "4.0.3", items: [] },
  { version: "4.0.2", items: [item("two")] },
  { version: "4.0.1", items: [item("one")] },
];

const versions = (entries: WhatsNewEntry[]) => entries.map((e) => e.version);

describe("entriesSince", () => {
  it("returns versions after the seen one up to the current one, skipping empty ones", () => {
    expect(versions(entriesSince(ENTRIES, "4.0.1", "4.0.4"))).toEqual([
      "4.0.4",
      "4.0.2",
    ]);
  });

  it("shows only the current version when nothing was recorded", () => {
    expect(versions(entriesSince(ENTRIES, undefined, "4.0.2"))).toEqual([
      "4.0.2",
    ]);
    expect(entriesSince(ENTRIES, undefined, "4.0.3")).toEqual([]);
  });

  it("returns nothing on a downgrade", () => {
    expect(entriesSince(ENTRIES, "4.0.4", "4.0.2")).toEqual([]);
  });

  it("treats a prerelease as older than its release", () => {
    expect(versions(entriesSince(ENTRIES, "4.0.2-beta.1", "4.0.2"))).toEqual([
      "4.0.2",
    ]);
  });
});

describe("entriesUpTo", () => {
  it("lists non-empty versions up to the current one", () => {
    expect(versions(entriesUpTo(ENTRIES, "4.0.4"))).toEqual([
      "4.0.4",
      "4.0.2",
      "4.0.1",
    ]);
  });
});

describe("seen version", () => {
  it("only moves forward", () => {
    expect(markSeen(undefined, "4.0.2")).toBe("4.0.2");
    expect(markSeen("4.0.1", "4.0.2")).toBe("4.0.2");
    expect(markSeen("4.0.4", "4.0.2")).toBe("4.0.4");
    expect(markSeen("4.0.1", undefined)).toBe("4.0.1");
  });

  it("is due only when the current version is newer", () => {
    expect(isNewerThanSeen("4.0.2", undefined)).toBe(true);
    expect(isNewerThanSeen("4.0.2", "4.0.1")).toBe(true);
    expect(isNewerThanSeen("4.0.2", "4.0.2")).toBe(false);
    expect(isNewerThanSeen("4.0.2", "4.0.4")).toBe(false);
  });
});

describe("language and links", () => {
  it("falls back to English for unknown languages", () => {
    expect(resolveWhatsNewLanguage("zh-TW")).toBe("zh-TW");
    expect(resolveWhatsNewLanguage("ja")).toBe("ja");
    expect(resolveWhatsNewLanguage("fr")).toBe("en");
  });

  it("links to the website changelog, Traditional Chinese uses the zh pages", () => {
    expect(changelogUrl("en", "4.0.2")).toBe(
      "https://ccswitch.io/en/changelog/4.0.2",
    );
    expect(changelogUrl("zh-TW")).toBe("https://ccswitch.io/zh/changelog");
  });

  it("orders fork -N versions after their upstream base", () => {
    const e = (version: string): WhatsNewEntry => ({
      version,
      items: [item(version)],
    });
    const all = [e("4.0.43"), e("4.0.44"), e("4.0.44-1"), e("4.0.44-2")];
    const versions = (xs: WhatsNewEntry[]) => xs.map((x) => x.version);
    expect(versions(entriesSince(all, "4.0.43", "4.0.44-1"))).toEqual([
      "4.0.44",
      "4.0.44-1",
    ]);
    expect(versions(entriesSince(all, "4.0.44-1", "4.0.44-2"))).toEqual([
      "4.0.44-2",
    ]);
    expect(versions(entriesUpTo(all, "4.0.44-1"))).toEqual([
      "4.0.43",
      "4.0.44",
      "4.0.44-1",
    ]);
    expect(isNewerThanSeen("4.0.44-1", "4.0.44")).toBe(true);
    expect(isNewerThanSeen("4.0.44", "4.0.44-1")).toBe(false);
    expect(markSeen("4.0.44-1", "4.0.44")).toBe("4.0.44-1");
    expect(markSeen("4.0.44", "4.0.44-1")).toBe("4.0.44-1");
    expect(entriesSince(all, "4.0.44-2", "4.0.45-1")).toEqual([]);
  });

  it("links fork versions (-N suffix) to the fork's GitHub release", () => {
    expect(changelogUrl("ja", "4.0.44-1")).toBe(
      "https://github.com/m3hdi-i/cc-switch-enhanced/releases/tag/v4.0.44-1",
    );
    expect(changelogUrl("en", "4.0.44")).toBe(
      "https://ccswitch.io/en/changelog/4.0.44",
    );
  });
});
