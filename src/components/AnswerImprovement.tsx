/**
 * Answer improvement — spec §4.7, and the screen spec §8 exists to protect.
 *
 * The Answer overlay has a control called "sounds like me". It takes a piece of
 * wording this application produced and keeps it as an example of how somebody
 * speaks, on the strength of them saying it sounded right. It is the weakest
 * source the voice profile has, and deliberately so.
 *
 * This is the opposite motion, and the valuable one. Rather than agreeing with
 * wording that already exists, the candidate says how they would actually have
 * put it, and the difference between the two versions is what teaches. Spec §8
 * is the reason it has to work this way round: a loop closed with untouched
 * wording of the application's own trains it to sound more like itself with
 * every pass, until it is a model impersonating a model. That warning is
 * printed on this screen, not left in a specification nobody opens.
 *
 * Three things this screen keeps true.
 *
 * Both versions are on the screen at once. A rewrite done from memory is a
 * different exercise, and the interesting comparison is the one made with the
 * original in front of you.
 *
 * What the microphone hears goes into the box and nowhere else. Somebody can
 * correct it, finish it, or throw it away before anything is compared — the
 * text that goes off this screen is the text they were looking at.
 *
 * The difference is described and never scored. "Yours was about two thirds the
 * length and opened differently" is a fact about two pieces of writing.
 * "Yours was better" would be this application having an opinion about how
 * somebody speaks, which is the one thing the whole training surface refuses to
 * do.
 */

import type { JSX } from 'react';
import { About } from './About';

import type { ReviewedPair, StyleDelta } from '../lib/types';
import {
  COMPARE_LABEL,
  IMPROVEMENT_EMPTY,
  IMPROVEMENT_NOTE,
  IMPROVEMENT_OUTCOME,
  IMPROVEMENT_PROMPT,
  OWN_WORDS_NOTE,
  SPEAKING_NOTE,
  SPEAK_YOUR_VERSION,
  STOP_SPEAKING,
  UNCHANGED_NOTE,
  describeDroppedPhrases,
  describeImprovementChoice,
  describeKeptPhrases,
  describeStyleDelta,
  describeStyleSummary,
  wordingOnFile,
} from '../lib/types';
import { canCompare, unchangedWording } from '../lib/useImprovement';

interface AnswerImprovementProps {
  /** The answers there is any point rewriting, newest first. */
  pairs: readonly ReviewedPair[];
  /** The one being rewritten, or `null` when there is none to rewrite. */
  pairId: string | null;
  /** Their version, as it stands in the box. */
  text: string;
  /** Whether the microphone is being read into the box right now. */
  listening: boolean;
  /** The difference between the two, once there has been a comparison. */
  delta: StyleDelta | null;
  busy: boolean;
  onChoose: (id: string) => void;
  onText: (text: string) => void;
  onListen: () => void;
  onCompare: () => void;
  onClear: () => void;
}

export function AnswerImprovement({
  pairs,
  pairId,
  text,
  listening,
  delta,
  busy,
  onChoose,
  onText,
  onListen,
  onCompare,
  onClear,
}: AnswerImprovementProps): JSX.Element {
  const chosen = pairs.find((pair) => pair.id === pairId) ?? null;
  // What the backend will actually compare against, which is what was captured
  // before anybody edited it — so it is also what this screen shows.
  const onFile = chosen === null ? '' : wordingOnFile(chosen);
  const unchanged = unchangedWording(onFile, text);

  return (
    <div className="tool-console">
      <h3>Say it your way</h3>
      <About>
        <p className="note">{IMPROVEMENT_NOTE}</p>
      </About>

      {/* Spec §8, at the top of the screen it protects rather than in a
          footnote. Somebody being asked to rewrite an answer is owed the
          reason, and the reason is that nothing else may close this loop. */}
      <p className="note">{OWN_WORDS_NOTE}</p>

      {pairs.length === 0 ? (
        <p className="note">{IMPROVEMENT_EMPTY}</p>
      ) : (
        <>
          <label className="select">
            <span className="note">Which answer</span>
            <select
              className="text-input"
              value={pairId ?? ''}
              disabled={busy}
              onChange={(event) => onChoose(event.target.value)}
            >
              {pairs.map((pair) => (
                <option key={pair.id} value={pair.id}>
                  {describeImprovementChoice(pair)}
                </option>
              ))}
            </select>
          </label>

          {chosen === null ? null : (
            <div className="improve__versions">
              <div className="improve__version">
                <span className="note mono">The version on file</span>
                <p className="training__question">{chosen.question}</p>
                <p className="training__answer">{onFile}</p>
              </div>

              <div className="improve__version">
                <label className="select">
                  <span className="note">{IMPROVEMENT_PROMPT}</span>
                  <textarea
                    className="text-input"
                    rows={8}
                    value={text}
                    disabled={busy}
                    placeholder="In your own words, the way you would actually say it"
                    onChange={(event) => onText(event.target.value)}
                  />
                </label>

                <div className="audio__bar">
                  <button
                    type="button"
                    className="primary"
                    onClick={onCompare}
                    disabled={!canCompare(pairId, text, busy)}
                  >
                    {COMPARE_LABEL}
                  </button>
                  <button
                    type="button"
                    className={`toggle ${listening ? 'toggle--on' : ''}`}
                    onClick={onListen}
                    disabled={busy}
                    aria-pressed={listening}
                  >
                    {listening ? STOP_SPEAKING : SPEAK_YOUR_VERSION}
                  </button>
                  {text.length === 0 ? null : (
                    <button type="button" className="toggle" onClick={onClear} disabled={busy}>
                      Start again
                    </button>
                  )}
                </div>

                {listening ? (
                  <p className="note" role="status">
                    {SPEAKING_NOTE}
                  </p>
                ) : null}

                {/* Spec §8's trap, named at the moment somebody could walk
                    into it rather than afterwards. */}
                {unchanged ? (
                  <p className="note" role="status">
                    {UNCHANGED_NOTE}
                  </p>
                ) : null}
              </div>
            </div>
          )}

          {delta === null ? null : <Difference delta={delta} unchanged={unchanged} />}
        </>
      )}
    </div>
  );
}

/**
 * What the two versions did differently.
 *
 * The one-sentence version first, because it is the thing somebody will still
 * have in their head on the day. Then the lines it was made of, then the
 * wording that survived and the wording that did not — which is the part people
 * read twice, because seeing your own phrase kept and the application's dropped
 * is the moment this stops being a feature and starts being a mirror.
 */
function Difference({
  delta,
  unchanged,
}: {
  delta: StyleDelta;
  unchanged: boolean;
}): JSX.Element {
  const kept = describeKeptPhrases(delta);
  const dropped = describeDroppedPhrases(delta);

  return (
    <div className="tool-console">
      <h3>What the difference came to</h3>

      <p className="improve__summary">{describeStyleSummary(delta)}</p>

      <ul className="hits">
        {describeStyleDelta(delta).map((line) => (
          <li key={line}>
            <p>{line}</p>
          </li>
        ))}
      </ul>

      {kept === null && dropped === null ? null : (
        <ul className="hits">
          {kept === null ? null : (
            <li>
              <p>{kept}</p>
            </li>
          )}
          {dropped === null ? null : (
            <li>
              <p>{dropped}</p>
            </li>
          )}
        </ul>
      )}

      {/* Said here rather than only at the top: this is the moment somebody
          asks what just happened to the two versions, and the answer is the
          whole point of the exercise. An answer handed back unchanged gets the
          other sentence, because in that case nothing was learned at all and
          the screen has to say which of the two happened. */}
      <p className="note">{unchanged ? UNCHANGED_NOTE : IMPROVEMENT_OUTCOME}</p>
    </div>
  );
}
