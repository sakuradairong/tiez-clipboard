import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import type { ClipboardEntry } from "../../../shared/types";
import { buildCompactPreviewPayload, resolveCompactPreviewEntry } from "./compactPreviewPayload";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

const entry = (contentType: string, id = 1): ClipboardEntry => ({
  id, content_type: contentType, content: "summary", preview: "summary",
  source_app: "Test", timestamp: 1, is_pinned: false, tags: []
});

beforeEach(() => vi.resetAllMocks());

describe("compact preview payload", () => {
  it.each(["text", "code", "url", "rich_text"])("hydrates %s summaries before preview", async (type) => {
    const summary = { ...entry(type), html_content: type === "rich_text" ? "<p>summary</p>" : undefined };
    const full = { ...summary, content: "complete preview" };
    vi.mocked(invoke).mockResolvedValue(full);
    expect(await resolveCompactPreviewEntry(summary)).toEqual(full);
    expect(invoke).toHaveBeenCalledWith("get_clipboard_entry_preview", { id: 1 });
  });

  it("hydrates session entries by their negative ID", async () => {
    const summary = entry("rich_text", -7);
    vi.mocked(invoke).mockResolvedValue({ ...summary, html_content: "<p>session</p>" });
    await resolveCompactPreviewEntry(summary);
    expect(invoke).toHaveBeenCalledWith("get_clipboard_entry_preview", { id: -7 });
  });

  it.each(["image", "video", "file"])("keeps complete %s payloads without a redundant fetch", async (type) => {
    const media = { ...entry(type), content: "C:\\clips\\animated.gif" };
    expect(await resolveCompactPreviewEntry(media)).toBe(media);
    expect(invoke).not.toHaveBeenCalled();
  });

  it("keeps transient content without fetching ID zero", async () => {
    const transient = entry("text", 0);
    expect(await resolveCompactPreviewEntry(transient)).toBe(transient);
    expect(invoke).not.toHaveBeenCalled();
  });

  it("preserves the source visibility setting and GIF payload across windows", () => {
    const gif = { ...entry("image"), content: "data:image/gif;base64,R0lGODlh" };
    expect(buildCompactPreviewPayload(gif, {
      language: "zh", theme: "default", colorMode: "dark", richTextSnapshotPreview: true,
      showSourceAppIcon: false, clipboardItemFontSize: 16, clipboardTagFontSize: 12
    })).toMatchObject({
      contentType: "image", content: gif.content, showSourceAppIcon: false,
      sourceApp: "Test", clipboardItemFontSize: 16, clipboardTagFontSize: 12
    });
  });
});
