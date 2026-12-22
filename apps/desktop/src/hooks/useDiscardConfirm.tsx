import { useState } from "react";
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog";

/**
 * Guards actions that would throw away unsaved edits. `confirmDiscard` runs the
 * action right away when nothing is unsaved, otherwise it asks first.
 * Render `discardDialog` somewhere in the component.
 */
export function useDiscardConfirm(
  hasUnsavedChanges: () => boolean,
  description = "Your edits have not been saved and will be lost.",
) {
  const [pending, setPending] = useState<(() => void) | null>(null);

  const confirmDiscard = (action: () => void) => {
    if (hasUnsavedChanges()) {
      setPending(() => action);
    } else {
      action();
    }
  };

  const discardDialog = (
    <AlertDialog open={pending !== null} onOpenChange={(open) => !open && setPending(null)}>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>Discard unsaved changes?</AlertDialogTitle>
          <AlertDialogDescription>{description}</AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel>Keep Editing</AlertDialogCancel>
          <AlertDialogAction
            onClick={() => pending?.()}
            className="bg-destructive text-destructive-foreground hover:bg-destructive/90"
          >
            Discard
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );

  return { confirmDiscard, discardDialog };
}
