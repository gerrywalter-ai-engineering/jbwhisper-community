/**
 * Where Agent 02 is in the answer on screen: the words already spoken, the
 * sentence it is speaking now, and the rest.
 *
 * Display only. Agent 02 speaks the drafted answer, so its spoken word count
 * maps onto the answer's prose word by word; code blocks are not read aloud
 * and are skipped. Paraphrase makes this approximate, which is fine for a
 * marker that says "about here".
 */

/** GPT-Live's transcript arrives this many words before the voice says them. */
export const SPOKEN_LAG_WORDS = 3;

/** Speaking pace: about 150 words a minute. */
export const WORDS_PER_SECOND = 2.5;

/**
 * The words the voice has most likely said by now: the transcript arrives in
 * bursts well ahead of the audio, so the marker moves at speaking pace from
 * when the answer began, never past what the transcript has confirmed.
 */
export function pacedWords(received: number, startedAtMs: number, nowMs: number): number {
  const said = Math.floor(((nowMs - startedAtMs) / 1000) * WORDS_PER_SECOND);
  return Math.max(0, Math.min(received, said));
}

export interface SpokenSplit {
  spoken: string;
  now: string;
  rest: string;
}

/** Split one prose string by a word budget. Returns the split and the budget left over. */
export function splitSpoken(text: string, words: number): { split: SpokenSplit; left: number } {
  if (words <= 0) return { split: { spoken: '', now: '', rest: text }, left: 0 };
  const tokens = text.match(/\S+\s*/g) ?? [];
  const leading = text.match(/^\s*/)?.[0] ?? '';
  if (tokens.length <= words) {
    return { split: { spoken: text, now: '', rest: '' }, left: words - tokens.length };
  }
  const spoken = leading + tokens.slice(0, words).join('');
  let end = words;
  // The current sentence runs to the next word that ends one.
  while (end < tokens.length && !/[.!?]["')\]]*\s*$/.test(tokens[end]!)) end += 1;
  const now = tokens.slice(words, Math.min(end + 1, tokens.length)).join('');
  const rest = tokens.slice(Math.min(end + 1, tokens.length)).join('');
  return { split: { spoken, now, rest }, left: 0 };
}

export interface Part {
  text: string;
  fenced: boolean;
}

/** Words as the marking counts them, lower-cased and without punctuation. */
function plainWords(text: string): string[] {
  return (text.match(/\S+\s*/g) ?? []).map((token) =>
    token.toLowerCase().replace(/[^\p{L}\p{N}]+/gu, ''),
  );
}

/** The last few words of what was said, for `alignTail`. */
export function tailOf(said: string, count = 6): string {
  const words = said.split(/\s+/).filter((word) => word !== '');
  return words.slice(-count).join(' ');
}

/**
 * Where the candidate is in the prepared answer while answering it on the
 * microphone: what they have said since the answer appeared, placed by the
 * same `alignTail` as Agent 02's voice. `null` when it is not found — they are
 * saying something else, or the microphone is asking rather than answering —
 * so the marker never moves on words that are not the answer.
 */
export function microphoneProgress(parts: Part[], said: string): number | null {
  const count = said.split(/\s+/).filter((word) => word !== '').length;
  return alignTail(parts, tailOf(said), count);
}

/** How many of a tail's last words must match for a place to count. */
export const ALIGN_MIN_WORDS = 3;

/**
 * Where in the answer Agent 02 is, found by what it said rather than by how
 * many words: the word count after the latest place in the prose where the
 * spoken tail's last words appear in order. Agent 02 adds and changes words,
 * so a count alone drifts ahead or behind; its words do not. `null` when the
 * tail is not found (a paraphrase), and the count is used instead.
 */
export function alignTail(
  parts: Part[],
  tail: string | undefined,
  around: number,
): number | null {
  if (!tail) return null;
  const said = plainWords(tail).filter((word) => word !== '');
  if (said.length < ALIGN_MIN_WORDS) return null;
  const prose = parts.filter((part) => !part.fenced).flatMap((part) => plainWords(part.text));
  // Longest run of the tail's last words first, down to the minimum. A phrase
  // that occurs twice is placed at the occurrence nearest the word count, so a
  // repeat later in the answer never pulls the marker ahead.
  for (let length = Math.min(said.length, 6); length >= ALIGN_MIN_WORDS; length -= 1) {
    const want = said.slice(said.length - length);
    let best: number | null = null;
    for (let end = length; end <= prose.length; end += 1) {
      let matches = true;
      for (let offset = 0; offset < length; offset += 1) {
        if (prose[end - length + offset] !== want[offset]) {
          matches = false;
          break;
        }
      }
      if (matches && (best === null || Math.abs(end - around) < Math.abs(best - around))) {
        best = end;
      }
    }
    if (best !== null) return best;
  }
  return null;
}

/** The marking for every part of an answer, in order. Fenced parts are never marked. */
export function markParts(parts: Part[], words: number | undefined): (SpokenSplit | null)[] {
  if (words === undefined || words <= 0) return parts.map(() => null);
  let left = words;
  let reached = false;
  return parts.map((part) => {
    if (part.fenced) return null;
    if (reached) return { spoken: '', now: '', rest: part.text };
    const { split, left: after } = splitSpoken(part.text, left);
    left = after;
    if (split.now !== '' || split.rest !== '') reached = true;
    return split;
  });
}
