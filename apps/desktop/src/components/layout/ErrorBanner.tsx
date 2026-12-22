import { AlertCircle, XCircle } from "lucide-react";
import { Button } from "@/components/ui/button";

interface ErrorBannerProps {
  message: string | null;
  onDismiss: () => void;
}

/** Dismissible one-line error shown at the top of a page. */
export function ErrorBanner({ message, onDismiss }: ErrorBannerProps) {
  if (!message) return null;
  return (
    <div className="flex items-center gap-2 px-3 py-2 bg-destructive/10 border-b border-destructive/20 text-destructive animate-in slide-in-from-top-1 duration-200">
      <AlertCircle className="h-3.5 w-3.5 shrink-0" />
      <span className="text-xs font-medium flex-1 truncate" title={message}>{message}</span>
      <Button
        variant="ghost"
        size="icon"
        className="h-5 w-5 shrink-0 text-destructive hover:text-destructive hover:bg-destructive/20"
        onClick={onDismiss}
        aria-label="Dismiss"
      >
        <XCircle className="h-3.5 w-3.5" />
      </Button>
    </div>
  );
}
