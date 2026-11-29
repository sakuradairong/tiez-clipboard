import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { getRichTextSnapshotDataUrl } from "../lib/richTextSnapshot";

interface SnapshotOptions {
  width: number;
  maxHeight: number;
}

export const useDeferredRichTextSnapshot = (
  enabled: boolean,
  html: string | null,
  options: SnapshotOptions
) => {
  const rootRef = useRef<HTMLDivElement | null>(null);
  const [isVisible, setIsVisible] = useState(false);
  const [snapshotSrc, setSnapshotSrc] = useState<string | null>(null);

  useLayoutEffect(() => {
    setIsVisible(false);
    setSnapshotSrc(null);

    if (!enabled || !html) {
      return;
    }

    const node = rootRef.current;
    if (!node) return;

    const observer = new IntersectionObserver(
      ([entry]) => {
        if (entry?.isIntersecting) {
          setIsVisible(true);
          observer.disconnect();
        }
      },
      { rootMargin: "200px 0px" }
    );

    observer.observe(node);
    return () => observer.disconnect();
  }, [enabled, html]);

  useEffect(() => {
    if (!enabled || !html || !isVisible) {
      setSnapshotSrc(null);
      return;
    }

    setSnapshotSrc(
      getRichTextSnapshotDataUrl(html, {
        width: options.width,
        maxHeight: options.maxHeight
      })
    );
  }, [enabled, html, isVisible, options.width, options.maxHeight]);

  return { rootRef, snapshotSrc };
};
