/**
 * Candidate Voice — the section of the Training panel that shows what has been
 * learned about how you speak.
 *
 * Two things this layout exists to keep true.
 *
 * The first is that voice is style and nothing else. Everywhere somebody might
 * reasonably read "the application has learned things about me" as "the
 * application will say those things in an interview", it says otherwise —
 * because that assumption, left alone, is how somebody would come to trust an
 * answer that nothing actually grounds.
 *
 * The second is that the numbers are shown rather than summarised. A profile
 * built from six samples and one built from sixty produce the same tone label,
 * and the difference between them is the whole question of whether to switch
 * My Voice on. So the counts, the confidence and the per-category breakdown are
 * on screen, and the review list shows where every sample came from.
 */

import { useCallback, useState, type JSX } from 'react';
import { About } from './About';

import type {
  AnswerLength,
  AnswerVoice,
  ReadinessLevel,
  VoiceExample,
  VoiceProfileSummary,
} from '../lib/types';
import {
  ANSWER_LENGTHS,
  ANSWER_VOICES,
  MEASUREMENT_NOTE,
  answerLengthLabel,
  answerVoiceHint,
  answerVoiceLabel,
  KEEP_IT,
  confidencePercent,
  describeSpeechPace,
  destructiveActionConfirm,
  destructiveActionEffect,
  destructiveActionLabel,
  readinessLevelLabel,
  readinessLevelMeaning,
  isCandidateAuthored,
  voiceSourceLabel,
  voiceSourceNote,
} from '../lib/types';

/**
 * The pill each rung wears — the same table the subject rows use.
 *
 * Nothing here is red. A profile with little behind it is one nobody has
 * trained yet, which is a fact about the calendar rather than a failure, and
 * the name of the rung is inside the pill so the row reads the same to somebody
 * who cannot tell the green one from the grey.
 */
const LEVEL_PILLS: Record<ReadinessLevel, string> = {
  not_trained: 'pill--muted',
  starting: 'pill--muted',
  basic: 'pill--muted',
  usable: 'pill--ok',
  strong: 'pill--ok',
  well_calibrated: 'pill--ok',
};

export interface VoicePanelProps {
  profile: VoiceProfileSummary;
  examples: VoiceExample[] | null;
  busy: boolean;
  onEnabled: (enabled: boolean) => void;
  onAnswerVoice: (voice: AnswerVoice | null) => void;
  onAnswerLength: (length: AnswerLength) => void;
  onRebuild: () => void;
  onReset: () => void;
  onTrainFromSession: () => void;
  onLoadExamples: () => void;
  onApprove: (id: string, approved: boolean) => void;
  onRemove: (id: string) => void;
}

export function VoicePanel(props: VoicePanelProps): JSX.Element | null {
  const {
    profile,
    examples,
    busy,
    onEnabled,
    onAnswerVoice,
    onAnswerLength,
    onRebuild,
    onReset,
    onTrainFromSession,
    onLoadExamples,
  } = props;
  const [reviewing, setReviewing] = useState(false);
  const beginReview = useCallback(() => {
    setReviewing(true);
    onLoadExamples();
  }, [onLoadExamples]);

  // Switched off in configuration means the feature is not there at all, and a
  // panel of dead controls is worse than no panel. After the hooks, so the
  // early return does not change how many of them run.
  if (!profile.available) return null;

  const confidence = confidencePercent(profile.confidence);
  // How you speak, in sentences. Empty until a calibration or enough answers
  // have actually measured it — zeroes rendered as findings would read as
  // things this application had decided about somebody.
  const pace = profile.pace === null ? [] : describeSpeechPace(profile.pace);

  return (
    <div className="tool-console">
      <h3>Candidate voice</h3>
      <About>
        <p className="note">
          How you say things, learned from answers you have actually given. It changes the
          wording of a generated answer and nothing else — what an answer may claim about you
          still comes from your notes and from this interview, and from nothing here.
        </p>
      </About>

      <div className="audio__bar">
        <label className="choice">
          <input
            type="checkbox"
            checked={profile.enabled}
            disabled={busy}
            onChange={() => onEnabled(!profile.enabled)}
          />
          <span>Personal voice</span>
        </label>
        {/* The rung with the figure, never the figure on its own — spec §12
            asks for readiness somebody can read, and "62% confidence" answers a
            question nobody asked. The rung is sent by the backend rather than
            worked out here: the thresholds are configuration, and a second copy
            of the mapping would disagree with the subject rows the first time
            somebody retuned them. */}
        <span className={`pill ${LEVEL_PILLS[profile.confidenceLevel]}`}>
          {readinessLevelLabel(profile.confidenceLevel)}
        </span>
        <span className="note mono">
          {confidence}% confidence · {profile.approvedSampleCount} sample
          {profile.approvedSampleCount === 1 ? '' : 's'}
          {profile.pendingSamples > 0 ? ` · ${profile.pendingSamples} not yet learned from` : ''}
        </span>
      </div>

      <p className="note">{readinessLevelMeaning(profile.confidenceLevel)}</p>

      {profile.approvedSampleCount === 0 ? (
        <p className="note">
          Nothing learned yet. Save a captured answer above and this fills in — your voice is
          built from what you actually said, never from what this application wrote.
        </p>
      ) : (
        <>
          <div className="training__meta">
            <span className="pill" title={profile.toneDescription}>
              {profile.toneDescription}
            </span>
            <span className="pill pill--muted">
              usually {profile.preferredSentences} sentence
              {profile.preferredSentences === 1 ? '' : 's'}
            </span>
            <span className="pill pill--muted">
              about {profile.preferredSentenceWords} words a sentence
            </span>
            {profile.ready ? null : (
              <span
                className="pill pill--muted"
                title="My Voice becomes the default offer once there is enough behind it."
              >
                still learning
              </span>
            )}
          </div>

          {profile.categories.length > 0 ? (
            <ul className="hits">
              {profile.categories.map((entry) => (
                <li key={entry.category}>
                  <span className="mono muted">{entry.label}</span>
                  <p>
                    {entry.count} sample{entry.count === 1 ? '' : 's'}
                  </p>
                </li>
              ))}
            </ul>
          ) : null}

          {profile.explanationPatterns.length > 0 ? (
            <details className="training__transcript">
              <summary className="note">What was measured</summary>
              <ul className="hits">
                {profile.explanationPatterns.map((pattern) => (
                  <li key={pattern}>
                    <p>{pattern}</p>
                  </li>
                ))}
                {profile.preferredPhrases.length > 0 ? (
                  <li>
                    <span className="mono muted">phrases you use</span>
                    <p>{profile.preferredPhrases.join(', ')}</p>
                  </li>
                ) : null}
              </ul>
            </details>
          ) : null}
        </>
      )}

      {pace.length === 0 ? null : (
        <div className="tool-console">
          <h3>How you speak</h3>
          <ul className="hits">
            {pace.map((line) => (
              <li key={line}>
                <p>{line}</p>
              </li>
            ))}
          </ul>
          <p className="note">{MEASUREMENT_NOTE}</p>
        </div>
      )}

      <fieldset className="training__modes">
        <legend className="note">Answer voice</legend>
        {ANSWER_VOICES.map((option) => (
          <label
            key={option}
            className={`training__mode ${profile.answerVoice === option ? 'training__mode--on' : ''}`}
          >
            <input
              type="radio"
              name="answer-voice"
              value={option}
              checked={profile.answerVoice === option}
              // My Voice is offered before it is ready, and says so rather than
              // being hidden: somebody who has just trained six answers should
              // be able to hear what it sounds like.
              disabled={busy}
              onChange={() => onAnswerVoice(option)}
            />
            <span className="training__mode-name">
              {answerVoiceLabel(option)}
              {option === 'my_voice' && !profile.ready ? ' (still learning)' : ''}
            </span>
            <span className="note">{answerVoiceHint(option)}</span>
          </label>
        ))}
      </fieldset>

      <fieldset className="training__modes">
        <legend className="note">Answer length</legend>
        <p className="note">
          Left alone this is how long you actually speak for. Setting it overrules that —
          an explicit choice outranks what was measured.
        </p>
        <div className="audio__bar">
          {ANSWER_LENGTHS.map((option) => (
            <label
              key={option}
              className={`training__mode ${profile.answerLength === option ? 'training__mode--on' : ''}`}
            >
              <input
                type="radio"
                name="answer-length"
                value={option}
                checked={profile.answerLength === option}
                disabled={busy}
                onChange={() => onAnswerLength(option)}
              />
              <span className="training__mode-name">{answerLengthLabel(option)}</span>
            </label>
          ))}
        </div>
      </fieldset>

      <div className="audio__bar">
        <button type="button" className="toggle" onClick={onTrainFromSession} disabled={busy}>
          Train from session
        </button>
        <button type="button" className="toggle" onClick={beginReview} disabled={busy}>
          Review examples
        </button>
        <button type="button" className="toggle" onClick={onRebuild} disabled={busy}>
          Rebuild profile
        </button>
        <button
          type="button"
          className="toggle"
          disabled={busy}
          onClick={() => {
            // Asked rather than undone. Reset deletes the samples as well as
            // the profile, which is the point of it and is not recoverable.
            // The wording is the one every other destructive action in this
            // application uses, kept in one place so that what it says it
            // destroys and what it destroys cannot come apart.
            if (window.confirm(destructiveActionEffect('reset_voice_profile'))) {
              onReset();
            }
          }}
        >
          {destructiveActionLabel('reset_voice_profile')}
        </button>
      </div>

      {reviewing ? <ExampleList {...props} examples={examples} /> : null}
    </div>
  );
}

function ExampleList({
  examples,
  busy,
  onApprove,
  onRemove,
}: VoicePanelProps & { examples: VoiceExample[] | null }): JSX.Element {
  // Which row's Delete is armed, if any. One at a time and keyed by the sample,
  // so arming one does not arm them all.
  const [armed, setArmed] = useState<string | null>(null);

  if (examples === null) return <p className="note">Loading your samples…</p>;
  if (examples.length === 0) {
    return <p className="note">No samples stored yet.</p>;
  }

  return (
    <ol className="training__list">
      {examples.map((example) => (
        <li key={example.id} className="training__pair">
          <div className="training__meta">
            <span
              className={`pill ${isCandidateAuthored(example.source) ? '' : 'pill--muted'}`}
              // One sentence per source rather than two for "yours" and "not
              // yours": a passage we handed somebody to read is not their own
              // words either, and it is not generated text.
              title={voiceSourceNote(example.source)}
            >
              {voiceSourceLabel(example.source)}
            </span>
            <span className="pill pill--muted">{example.category.replace(/_/g, ' ')}</span>
            {example.approved ? null : <span className="pill pill--muted">rejected</span>}
          </div>
          <p className="training__question">{example.question}</p>
          <p className="training__answer">{example.answer}</p>
          <div className="audio__bar">
            <button
              type="button"
              className="toggle"
              disabled={busy}
              onClick={() => onApprove(example.id, !example.approved)}
            >
              {example.approved ? 'Do not use this' : 'Use this again'}
            </button>
            {/* Two clicks, and the sentence saying what goes appears between
                them. A row action in a list is the one place a modal is
                wrong: six of them and somebody learns to dismiss the box
                rather than read it. */}
            {armed === example.id ? (
              <>
                <button
                  type="button"
                  className="ghost"
                  disabled={busy}
                  onClick={() => setArmed(null)}
                >
                  {KEEP_IT}
                </button>
                <button
                  type="button"
                  className="primary primary--stop"
                  disabled={busy}
                  onClick={() => {
                    setArmed(null);
                    onRemove(example.id);
                  }}
                >
                  {destructiveActionConfirm('delete_voice_sample')}
                </button>
              </>
            ) : (
              <button
                type="button"
                className="toggle"
                disabled={busy}
                onClick={() => setArmed(example.id)}
              >
                {destructiveActionLabel('delete_voice_sample')}
              </button>
            )}
          </div>
          {armed === example.id ? (
            <p className="source__problem">{destructiveActionEffect('delete_voice_sample')}</p>
          ) : null}
        </li>
      ))}
    </ol>
  );
}
