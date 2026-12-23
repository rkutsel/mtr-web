import { useEffect, useRef, useState } from "react";
import { Button } from "./Button";
import { toast } from "../../lib/toastStore";

/** Copies `text` to the clipboard and confirms inline. Falls back to a selection-based copy. */
export function CopyButton({ text, label = "Copy", className, onCopy }: { text: string; label?: string; className?: string; onCopy?: () => void }) {
  const [copied, setCopied] = useState(false);
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);
  useEffect(() => () => {
    if (timer.current) clearTimeout(timer.current);
  }, []);

  async function copy() {
    try {
      await navigator.clipboard.writeText(text);
    } catch {
      if (!legacyCopy(text)) {
        toast.error("Could not copy", "Select the text and copy it manually.");
        return;
      }
    }
    onCopy?.();
    setCopied(true);
    if (timer.current) clearTimeout(timer.current);
    timer.current = setTimeout(() => setCopied(false), 2000);
  }

  return (
    <Button size="sm" icon={copied ? "check" : "copy"} onClick={() => void copy()} className={className} aria-live="polite">
      {copied ? "Copied" : label}
    </Button>
  );
}

function legacyCopy(text: string): boolean {
  const el = document.createElement("textarea");
  el.value = text;
  el.setAttribute("readonly", "");
  el.style.position = "fixed";
  el.style.opacity = "0";
  document.body.appendChild(el);
  el.select();
  try {
    return document.execCommand("copy");
  } catch {
    return false;
  } finally {
    el.remove();
  }
}
