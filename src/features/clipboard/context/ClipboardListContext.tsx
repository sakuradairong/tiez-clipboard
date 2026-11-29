import { createContext, useContext, useMemo, type Dispatch, type ReactNode, type SetStateAction } from "react";
import type { ClipboardEntry } from "../../../shared/types";

export interface ClipboardListContextValue {
  history: ClipboardEntry[];
  setHistory: Dispatch<SetStateAction<ClipboardEntry[]>>;
  filteredHistory: ClipboardEntry[];
  selectedIndex: number;
  setSelectedIndex: Dispatch<SetStateAction<number>>;
  revealedIds: Set<number>;
  setRevealedIds: Dispatch<SetStateAction<Set<number>>>;
  editingTagsId: number | null;
  setEditingTagsId: Dispatch<SetStateAction<number | null>>;
  tagInput: string;
  setTagInput: Dispatch<SetStateAction<string>>;
}

const ClipboardListContext = createContext<ClipboardListContextValue | null>(null);

interface ClipboardListProviderProps {
  value: ClipboardListContextValue;
  children: ReactNode;
}

export const ClipboardListProvider = ({ value, children }: ClipboardListProviderProps) => {
  const memoValue = useMemo(
    () => value,
    [
      value.history,
      value.filteredHistory,
      value.selectedIndex,
      value.revealedIds,
      value.editingTagsId,
      value.tagInput,
      value.setHistory,
      value.setSelectedIndex,
      value.setRevealedIds,
      value.setEditingTagsId,
      value.setTagInput
    ]
  );

  return (
    <ClipboardListContext.Provider value={memoValue}>
      {children}
    </ClipboardListContext.Provider>
  );
};

export const useClipboardListContext = () => {
  const context = useContext(ClipboardListContext);
  if (!context) {
    throw new Error("useClipboardListContext must be used within ClipboardListProvider");
  }
  return context;
};
