import { invoke } from "@tauri-apps/api/core";
import type { ClipboardEntry } from "../../../shared/types";
import type { ClipboardItemProps } from "../types";

type CompactPreviewPayload = {
    contentType: string;
    content: string;
    preview?: string;
    htmlContent?: string;
    sourceApp?: string;
    showSourceAppIcon?: boolean;
    timestamp?: number;
    language?: ClipboardItemProps["language"];
    theme?: string;
    colorMode?: "light" | "dark";
    richTextSnapshotPreview?: boolean;
    clipboardItemFontSize?: number;
    clipboardTagFontSize?: number;
};

const previewEntryNeedsHydration = (item: ClipboardItemProps["item"]) => {
    if (item.id === 0) return false;
    // List summaries can truncate both plain content and rich-text HTML.
    return ["text", "code", "url", "rich_text"].includes(item.content_type);
};

export const resolveCompactPreviewEntry = async (item: ClipboardItemProps["item"]) => {
    if (!previewEntryNeedsHydration(item)) {
        return item;
    }
    try {
        return await invoke<ClipboardEntry>("get_clipboard_entry_preview", { id: item.id });
    } catch (error) {
        console.error("Failed to hydrate compact preview entry:", error);
        return item;
    }
};

export const buildCompactPreviewPayload = (
    item: ClipboardItemProps["item"],
    options: {
        language: ClipboardItemProps["language"];
        theme: string;
        showSourceAppIcon: boolean;
        colorMode: "light" | "dark";
        richTextSnapshotPreview: boolean;
        clipboardItemFontSize?: number;
        clipboardTagFontSize?: number;
    }
): CompactPreviewPayload => ({
    contentType: item.content_type,
    content: item.content,
    preview: item.preview,
    htmlContent: item.html_content,
    sourceApp: item.source_app,
    showSourceAppIcon: options.showSourceAppIcon,
    timestamp: item.timestamp,
    language: options.language,
    theme: options.theme,
    colorMode: options.colorMode,
    richTextSnapshotPreview: options.richTextSnapshotPreview,
    clipboardItemFontSize: options.clipboardItemFontSize,
    clipboardTagFontSize: options.clipboardTagFontSize
});
