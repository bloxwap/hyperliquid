"use client";

import { IconButton } from "@bloxwap/hig/react/button";
import { Check, Copy } from "lucide-react";
import { useEffect, useRef, useState } from "react";

/** HIG icon button. Clipboard failure is visible; timers cannot update an unmounted control. */
export function CopyButton({ text, label, className }: { text: string; label: string; className?: string }) {
  const [status, setStatus] = useState<"idle" | "copied" | "error">("idle");
  const resetTimer = useRef<ReturnType<typeof setTimeout>>(null);
  // Reset confirmation when the command changes.
  // biome-ignore lint/correctness/useExhaustiveDependencies: text intentionally resets the confirmation
  useEffect(() => {
    setStatus("idle");
    return () => {
      if (resetTimer.current) clearTimeout(resetTimer.current);
    };
  }, [text]);

  const copy = async () => {
    try {
      await navigator.clipboard.writeText(text);
      setStatus("copied");
    } catch {
      setStatus("error");
    }
    if (resetTimer.current) clearTimeout(resetTimer.current);
    resetTimer.current = setTimeout(() => setStatus("idle"), 2000);
  };

  const title = status === "copied" ? "Copied!" : status === "error" ? "Copy failed. Select and copy manually." : label;

  return (
    <>
      <IconButton
        intent="ghost"
        className={className ? `copy-button ${className}` : "copy-button"}
        data-state={status}
        label={status === "copied" ? "Copied to clipboard" : label}
        title={title}
        onClick={copy}
      >
        {status === "copied" ? <Check size={16} aria-hidden="true" /> : <Copy size={16} aria-hidden="true" />}
      </IconButton>
      <span className="hig-sr-only" role="status" data-error={status === "error"}>
        {status === "copied" ? "Copied" : status === "error" ? "Copy failed. Select and copy manually." : ""}
      </span>
    </>
  );
}
