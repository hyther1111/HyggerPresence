import type { VndbVote } from "../types";

export function formatVote(vote: VndbVote): string {
  return vote === null ? "" : String(vote / 10);
}

/** Invalid edits (undefined) must never be mistaken for a clear (null). */
export function parseVote(input: string): VndbVote | undefined {
  const value = input.trim();
  if (!value) return null;
  if (!/^\d{1,2}(?:\.\d)?$/.test(value)) return undefined;
  const score = Number(value);
  return score >= 1 && score <= 10 ? Math.round(score * 10) : undefined;
}
