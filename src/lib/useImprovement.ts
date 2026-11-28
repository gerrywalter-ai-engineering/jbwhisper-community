/**
 * The answer-improvement loop as one thing — spec §4.7 and §8.
 *
 * The opposite motion to "sounds like me". That control agrees that a piece of
 * wording sounded like the candidate; this one asks how they would actually
 * have put it, and hands the difference between the two to the profile. Spec §8
 * is why: a loop closed with untouched wording this application produced trains
 * it to sound more like itself, so only what somebody writes or says themselves
 * may teach it anything.
 *
 * Their version can be spoken as well as typed, which is why this hook listens
 * to the microphone. What it hears goes into the box and nowhere else — the
 * text that is compared is the text on the screen, which somebody can correct
 * before pressing anything. A rewrite that was sent off the moment a
 * transcription landed would be a rewrite nobody had read.
 *
 * The decisions are exported as plain functions above the hook.
 */

import { useCallback, useEffect, useState } from 'react';
import { listen } from '@tauri-apps/api/event';

import { STT_FINAL_EVENT, api, describeError } from './ipc';
import { wordingOnFile } from './types';
import type { ReviewedPair, StyleDelta, TranscriptSegment } from './types';

/**
 * The answers there is any point rewriting, newest first.
 *
 * Newest first because the answer somebody wants to put differently is nearly
 * always the one they have just heard back. A rejected pair is left out: it has
 * been thrown away, and offering to improve it would be offering to bring it
 * back through a side door. An empty answer is left out because there is
 * nothing to compare a rewrite against.
 */
export function improvablePairs(pairs: readonly ReviewedPair[]): ReviewedPair[] {
  return pairs
    .filter((pair) => pair.status !== 'rejected' && wordingOnFile(pair).trim().length > 0)
    .reverse();
}

/**
 * Whether the box holds the wording it started with — spec §8's trap.
 *
 * Compared with punctuation, casing and spacing set aside, because none of
 * those is somebody rewriting an answer. The backend asks the same question
 * through its own normaliser before it lets anything reach the voice profile;
 * this is the same rule on the screen, so that somebody is told what will
 * happen before they press the button rather than left to wonder afterwards
 * why their voice never moved.
 */
export function unchangedWording(onFile: string, spoken: string): boolean {
  const flatten = (text: string) =>
    text
      .toLowerCase()
      .replace(/[^\p{L}\p{N}\s]/gu, '')
      .replace(/\s+/g, ' ')
      .trim();

  const written = flatten(spoken);
  return written.length > 0 && written === flatten(onFile);
}

/**
 * Which answer the screen should be showing.
 *
 * Keeps the chosen one while it is still on the list, and otherwise falls to
 * the newest. A chosen answer can leave — it is rejected, or the session it
 * belonged to is cleared — and a screen pointing at one that is gone offers a
 * rewrite of nothing.
 */
export function chosenPair(pairs: readonly ReviewedPair[], chosen: string | null): string | null {
  if (chosen !== null && pairs.some((pair) => pair.id === chosen)) return chosen;
  return pairs[0]?.id ?? null;
}

/**
 * What the microphone heard, joined to what is already in the box.
 *
 * Added rather than substituted: somebody who says their version in two goes,
 * or who types half of it and speaks the rest, should end up with all of it.
 * Silence adds nothing at all — a committed line with no words in it would
 * otherwise leave a growing run of spaces behind it.
 */
export function appendHeard(current: string, heard: string): string {
  const said = heard.trim();
  if (said.length === 0) return current;
  if (current.trim().length === 0) return said;
  return `${current.replace(/\s+$/, '')} ${said}`;
}

/**
 * Whether Compare should do anything.
 *
 * An answer to compare against, something to compare with it, and nothing else
 * in flight. An empty box is the ordinary state of this screen rather than a
 * mistake, so it disables the button and says nothing.
 */
export function canCompare(pairId: string | null, text: string, busy: boolean): boolean {
  return pairId !== null && text.trim().length > 0 && !busy;
}

export interface Improvement {
  /** The answer being rewritten, or `null` when there is none to rewrite. */
  pairId: string | null;
  /** Their version, as it stands in the box. */
  text: string;
  /** Whether the microphone is being read into the box right now. */
  listening: boolean;
  /** The difference between the two, once there has been a comparison. */
  delta: StyleDelta | null;
  busy: boolean;
  choose: (id: string) => void;
  setText: (text: string) => void;
  toggleListening: () => void;
  compare: () => void;
  /** Put the box back to empty, for a second go at the same answer. */
  clear: () => void;
}

/**
 * @param onError  where a failure is shown.
 * @param pairs  the answers there are to rewrite, newest first. Passed in
 *   rather than read here: the review queue is already held by `useTraining`,
 *   kept current by the backend's own events, and a second reader of it would
 *   be a second answer to the question of which answers exist.
 */
export function useImprovement(
  onError: (message: string | null) => void,
  pairs: readonly ReviewedPair[],
): Improvement {
  const [pairId, setPairId] = useState<string | null>(null);
  const [text, setText] = useState('');
  const [listening, setListening] = useState(false);
  const [delta, setDelta] = useState<StyleDelta | null>(null);
  const [busy, setBusy] = useState(false);

  // Point at something that exists. It settles on the newest answer the first
  // time round, and moves off one that has been rejected or cleared away while
  // this screen was open — taking the half-written rewrite of it with it,
  // because a rewrite belongs to the answer it was written against.
  useEffect(() => {
    const next = chosenPair(pairs, pairId);
    if (next === pairId) return;
    setPairId(next);
    setText('');
    setDelta(null);
    setListening(false);
  }, [pairs, pairId]);

  // Only while it is switched on, and only the microphone: everything played
  // through the machine arrives on another channel, and the version being
  // learned from here has to be the candidate's own.
  useEffect(() => {
    if (!listening) return;

    const subscription = listen<TranscriptSegment>(STT_FINAL_EVENT, (event) => {
      if (event.payload.source !== 'microphone') return;
      setText((previous) => appendHeard(previous, event.payload.text));
      setDelta(null);
    });

    return () => {
      void subscription.then((unlisten) => {
        unlisten();
      });
    };
  }, [listening]);

  // A rewrite belongs to the answer it was written against, so choosing another
  // one starts again rather than carrying it across. The picker only calls this
  // when the choice actually changed.
  const choose = useCallback((id: string) => {
    setPairId(id);
    setText('');
    setDelta(null);
    setListening(false);
  }, []);

  return {
    pairId,
    text,
    listening,
    delta,
    busy,
    choose,
    // A difference describes two pieces of wording. The moment one of them
    // changes under it, what is on the screen describes something that is no
    // longer there — so the comparison goes when the rewrite moves on, and
    // pressing Compare again is how it comes back.
    setText: useCallback((next: string) => {
      setText(next);
      setDelta(null);
    }, []),
    toggleListening: useCallback(() => {
      setListening((previous) => !previous);
    }, []),
    compare: useCallback(() => {
      if (!canCompare(pairId, text, busy) || pairId === null) return;
      setBusy(true);
      onError(null);
      // Stop reading the microphone at the moment the comparison is made: what
      // is said next is a reaction to the result, not part of the version being
      // compared.
      setListening(false);
      void api
        .answerImprovement(pairId, text.trim())
        .then(setDelta)
        .catch((raw: unknown) => onError(describeError(raw)))
        .finally(() => setBusy(false));
    }, [pairId, text, busy, onError]),
    clear: useCallback(() => {
      setText('');
      setDelta(null);
      setListening(false);
    }, []),
  };
}
