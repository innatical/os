import type { ReactNode } from "react";
import { TriangleAlertIcon } from "lucide-react";

export function Problem({ children }: { children: ReactNode }) {
  if (!children) return null;
  return (
    <p
      role="alert"
      className="text-destructive bg-destructive/10 flex items-start gap-2.5 rounded-2xl px-4 py-3 text-sm"
    >
      <TriangleAlertIcon className="mt-0.5 size-4 shrink-0" />
      <span className="min-w-0 break-words whitespace-pre-wrap">{children}</span>
    </p>
  );
}
