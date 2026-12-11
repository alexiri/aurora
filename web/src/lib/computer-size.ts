import { formatBytes } from "@/lib/api/attachments";

/**
 * (FIX-376, D-597) What a computer's saved files take, in words, as its supervisor measured them (display only):
 * "About 2.3 GiB of 10 GiB", "At least 2.3 GiB" when the measurement stopped early, "Not measured yet" when there is none.
 */
export function sizeWords(used: number | null | undefined, capacity: number | null | undefined, complete: boolean | undefined): string {
  if (used == null) return "Not measured yet";
  if (complete === false) return `At least ${formatBytes(used)}`;
  return capacity != null ? `About ${formatBytes(used)} of ${formatBytes(capacity)}` : `About ${formatBytes(used)}`;
}

/** The same for a table cell: no "about", the capacity left out. */
export function sizeCell(used: number | null | undefined, complete: boolean | undefined): string {
  if (used == null) return "Not measured";
  return complete === false ? `At least ${formatBytes(used)}` : formatBytes(used);
}
