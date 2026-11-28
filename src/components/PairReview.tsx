/**
 * One captured pair, and everything a trainer can do about it — spec §7 step 6.
 *
 * This was six lines at the bottom of `TrainingPanel`: a Save button, a
 * free-text category box and a `window.prompt`. It is its own file now because
 * the review is the larger half of that panel, and because the thing it has to
 * get right is not the layout.
 *
 * What it has to get right is that a pair saved here becomes evidence the
 * candidate will be told they gave, in a later interview, with a `grounded`
 * badge on it. A wrong pairing filed quietly is the failure that matters. So
 * the row shows the decision *and its material*: the six lines of the
 * specification's readout, the four terms the confidence is made of, the
 * model's own reason for what it concluded, and — where the reading is unsure
 * about who was speaking — the sentence saying so with the correction directly
 * beneath it.
 *
 * The other rule this file keeps is spec §15. Every action is named for what it
 * does to the candidate. Nothing here says embedding, admission or diarization,
 * and "Learn from this answer" is the button that creates one and rebuilds the
 * other.
 */

import { useCallback, useState, type JSX } from 'react';
import { createPortal } from 'react-dom';

import { useDialog } from '../lib/useDialog';
import type {
  PairEdit,
  ReviewedPair,
  SaveDestination,
  Speaker,
  VoiceCategory,
} from '../lib/types';
import {
  CONFIDENCE_TERMS,
  NO_BREAKDOWN_NOTE,
  OFFERED_DESTINATIONS,
  REASSIGN_NOTE,
  REASSIGN_TITLE,
  SPEAKERS,
  SPEAKER_UNSURE,
  VOICE_CATEGORIES,
  WHY_THIS_NOTE,
  captureKindLabel,
  closeReasonLabel,
  confidencePercent,
  confidenceTermLabel,
  describeAnalysis,
  describeConfidence,
  destinationRefusal,
  pairFacts,
  saveDestinationHint,
  saveDestinationLabel,
  saveRefusals,
  speakerLabel,
  speakerUnsure,
  termShare,
  trainingTimestamp,
  voiceApproval,
  voiceCategoryLabel,
  voiceRefusal,
  voiceWeightMeaning,
} from '../lib/types';

export interface PairReviewProps {
  pair: ReviewedPair;
  /** The other pairs still on the panel, for merging an answer that arrived in halves. */
  others: readonly ReviewedPair[];
  busy: boolean;
  onSave: (id: string, destination?: SaveDestination) => void;
  onUpdate: (id: string, edit: PairEdit) => void;
  onReject: (id: string) => void;
  onMerge: (into: string, from: string) => void;
  onReassign: (id: string, question: string) => void;
  onSpeaker: (id: string, speaker: Speaker) => void;
  onCategory: (id: string, category: VoiceCategory) => void;
  onVoiceApproved: (id: string, approved: boolean) => void;
  /** Ask again for the reading of a pair that arrived without one. */
  onAnalysis: (id: string) => void;
}

export function PairReview({
  pair,
  others,
  busy,
  onSave,
  onUpdate,
  onReject,
  onMerge,
  onReassign,
  onSpeaker,
  onCategory,
  onVoiceApproved,
  onAnalysis,
}: PairReviewProps): JSX.Element {
  const [editing, setEditing] = useState(false);
  const [reassigning, setReassigning] = useState(false);
  // Local until applied, so a re-render arriving mid-edit — and one arrives
  // every second while training runs — cannot discard what somebody has typed.
  const [question, setQuestion] = useState(pair.question);
  const [answer, setAnswer] = useState(pair.answer);

  const saved = pair.status === 'saved';
  const confidence = confidencePercent(pair.confidence);
  const unsure = speakerUnsure(pair);
  const breakdown = pair.confidenceBreakdown;
  const approval = voiceApproval(pair);
  const voiceProblem = voiceRefusal(pair);

  const beginEditing = useCallback(() => {
    setQuestion(pair.question);
    setAnswer(pair.answer);
    setEditing(true);
  }, [pair.question, pair.answer]);

  const apply = useCallback(() => {
    onUpdate(pair.id, { question, answer });
    setEditing(false);
  }, [onUpdate, pair.id, question, answer]);

  return (
    <li className="training__pair">
      <div className="training__meta">
        <span
          className={`pill ${confidence >= 75 ? '' : 'pill--muted'}`}
          title="How sure the pairing is. Below the threshold it waits for you."
        >
          {confidence}% sure
        </span>
        <span
          className={`pill ${pair.speaker === 'candidate' && !unsure ? '' : 'pill--muted'}`}
          title={`${confidencePercent(pair.speakerConfidence)}% sure who was speaking.`}
        >
          {speakerLabel(pair.speaker)}
        </span>
        {/* An ordinary interview answer is the usual case and says nothing by
            being named. The other four change what the pair may become, so
            those are worth a pill of their own. */}
        {pair.captureKind === 'interview' ? null : (
          <span className="pill pill--muted">{captureKindLabel(pair.captureKind)}</span>
        )}
        <span className="note mono">
          {trainingTimestamp(pair.startedAtMs)}–{trainingTimestamp(pair.endedAtMs)}
        </span>
        <span className="note">
          {pair.wordCount} {pair.wordCount === 1 ? 'word' : 'words'} in{' '}
          {trainingTimestamp(pair.durationMs)}
        </span>
        <span className="note">ended because {closeReasonLabel(pair.closeReason)}</span>
        {pair.interrupted ? (
          <span className="pill pill--muted" title="You were cut off before you finished.">
            cut off
          </span>
        ) : null}
        {saved ? (
          <span className="pill" title={pair.vaultPath ?? undefined}>
            {pair.indexed ? 'saved · indexed' : 'saved'}
          </span>
        ) : null}
        {pair.edited ? <span className="pill pill--muted">edited</span> : null}
      </div>

      {/* Spec §15's third sentence, and the whole reason speaker correction
          exists. It sits above the readout rather than inside it because it is
          the one thing on the row that asks for something to be done. */}
      {unsure && !saved ? (
        <div className="review__alert">
          <p className="source__problem">{SPEAKER_UNSURE}</p>
          <SpeakerChoice pair={pair} busy={busy} onSpeaker={onSpeaker} />
        </div>
      ) : null}

      {/* The readout of spec §7 step 6, in the order the specification prints it. */}
      <dl className="review__facts">
        {pairFacts(pair).map((fact) => (
          <div key={fact.label} className="review__fact">
            <dt>{fact.label}</dt>
            <dd>{fact.value}</dd>
          </div>
        ))}
      </dl>

      {/* "A trainer should be able to understand why the system made a
          decision." Folded away by default: the six lines above are the
          decision, and this is the working behind it. */}
      <details className="review__why">
        <summary className="note">{WHY_THIS_NOTE}</summary>

        {/* Only a live pairing measured these four things, so only a live
            pairing has them. Inventing a breakdown for a harvested exchange
            would be four numbers that never measured anything. */}
        {breakdown === null ? (
          <p className="note">{NO_BREAKDOWN_NOTE}</p>
        ) : (
          <>
            <p className="note">{describeConfidence(breakdown)}</p>

            <ul className="review__terms">
              {CONFIDENCE_TERMS.map((term) => {
                // Each against its own ceiling. The terms are contributions to
                // the total and not scores out of one, so the raw 0.10 that a
                // perfectly uninterrupted answer earns would read as 10%.
                const percent = confidencePercent(termShare(breakdown, term));
                return (
                  <li key={term} className="review__term">
                    <span className="review__term-name">{confidenceTermLabel(term)}</span>
                    <span
                      className="meter__track review__term-track"
                      role="meter"
                      aria-valuenow={percent}
                      aria-valuemin={0}
                      aria-valuemax={100}
                      aria-label={confidenceTermLabel(term)}
                    >
                      <span className="meter__fill" style={{ width: `${percent}%` }} />
                    </span>
                    <span className="meter__value mono">{percent}%</span>
                  </li>
                );
              })}
            </ul>
          </>
        )}

        <p className="note">{voiceWeightMeaning(pair.voiceWeight)}</p>

        {pair.analysis === null ? (
          <p className="note">
            Nothing has read this one yet. That happens after the answer closes and it does
            not hold anything up, so it may simply not have arrived.{' '}
            <button
              type="button"
              className="ghost"
              disabled={busy}
              onClick={() => onAnalysis(pair.id)}
            >
              check again
            </button>
          </p>
        ) : (
          <>
            {/* The one sentence on this surface that is not written here. It is
                the model's own reason and cannot be rebuilt from a code. */}
            <p className="review__rationale">{pair.analysis.rationale}</p>
            <ul className="review__findings">
              {describeAnalysis(pair.analysis).map((line) => (
                <li key={line} className="note">
                  {line}
                </li>
              ))}
            </ul>
          </>
        )}

      </details>

      {editing ? (
        <div className="training__edit">
          <label className="select">
            <span>Question</span>
            <textarea
              className="text-input"
              rows={2}
              value={question}
              onChange={(event) => setQuestion(event.target.value)}
            />
          </label>
          <label className="select">
            <span>Answer</span>
            <textarea
              className="text-input"
              rows={5}
              value={answer}
              onChange={(event) => setAnswer(event.target.value)}
            />
          </label>
          <div className="audio__bar">
            <button type="button" className="primary" onClick={apply} disabled={busy}>
              Apply
            </button>
            <button type="button" className="toggle" onClick={() => setEditing(false)}>
              Cancel
            </button>
          </div>
        </div>
      ) : (
        <>
          <p className="training__question">{pair.question}</p>
          <p className="training__answer">{pair.answer}</p>
          {pair.askedBy ? <p className="note">Asked by {pair.askedBy}.</p> : null}
        </>
      )}

      {saved ? null : (
        <>
          {/* Keeping it. One obvious action, and the two narrower ones beside
              it — a reviewer saving an ordinary answer should not be asked to
              make a decision they do not have. */}
          <div className="audio__bar">
            {OFFERED_DESTINATIONS.map((destination, index) => (
              <SaveButton
                key={destination}
                pair={pair}
                destination={destination}
                className={index === 0 ? 'primary' : 'toggle'}
                busy={busy}
                onSave={onSave}
              />
            ))}
            <button type="button" className="toggle" onClick={beginEditing} disabled={busy}>
              Edit
            </button>
            <button
              type="button"
              className="toggle"
              onClick={() => onReject(pair.id)}
              disabled={busy}
            >
              Reject
            </button>
          </div>

          {/* Why a destination on that bar is refused. Once per sentence, not
              once per button: a calibration refuses Save and Save only what I
              know for the same reason, and saying it twice reads as two
              problems. */}
          {saveRefusals(pair).map((sentence) => (
            <p key={sentence} className="source__problem">
              {sentence}
            </p>
          ))}

          {/* Correcting it, before any of that happens. */}
          <div className="audio__bar review__corrections">
            {/* Only where the alert above is not already carrying it. Two
                controls with the same label, one of them the answer to a
                question the row has just asked, is one control too many. */}
            {unsure ? null : <SpeakerChoice pair={pair} busy={busy} onSpeaker={onSpeaker} />}

            {/* The nine the application counts in, not the vault folder name.
                A correction typed into a box would have to be guessed back
                into this list, and a guess is how a pair ends up filed under a
                subject nobody chose. */}
            <label className="select">
              <span className="note">Subject</span>
              <select
                className="text-input text-input--narrow"
                value={pair.voiceCategory}
                disabled={busy}
                onChange={(event) => onCategory(pair.id, event.target.value as VoiceCategory)}
              >
                {VOICE_CATEGORIES.map((option) => (
                  <option key={option} value={option}>
                    {voiceCategoryLabel(option)}
                  </option>
                ))}
              </select>
            </label>

            {/* Spec §15's first sentence, and both directions of spec §7 step
                6's approve and exclude. A yes can never widen what the rules
                allow, so on a pair somebody else spoke it carries the reason
                it would change nothing rather than quietly changing nothing. */}
            <button
              type="button"
              className="toggle"
              title={approval.refusal ?? undefined}
              disabled={busy || approval.refusal !== null}
              onClick={() => onVoiceApproved(pair.id, approval.approved)}
            >
              {approval.label}
            </button>

            <button
              type="button"
              className="toggle"
              disabled={busy}
              onClick={() => setReassigning(true)}
            >
              Reassign question
            </button>

            {others.length > 0 ? (
              <select
                className="text-input text-input--narrow"
                value=""
                disabled={busy}
                aria-label="Merge this answer into another question"
                onChange={(event) => {
                  if (event.target.value) onMerge(event.target.value, pair.id);
                }}
              >
                <option value="">Merge into…</option>
                {others.map((other) => (
                  <option key={other.id} value={other.id}>
                    {other.question.slice(0, 60)}
                  </option>
                ))}
              </select>
            ) : null}
          </div>

          {/* What learning from this one would actually do — spec §15's second
              sentence, where it can be read before the button is pressed. The
              backend is deliberately silent when the voice half teaches
              nothing, because a short answer is still a good vault entry; silent
              there has to mean said out loud here. */}
          {voiceProblem === null ? null : <p className="source__problem">{voiceProblem}</p>}
        </>
      )}

      {pair.transcript.length > 0 ? (
        <details className="training__transcript">
          <summary className="note">Transcript ({pair.transcript.length} lines)</summary>
          <ol className="hits">
            {pair.transcript.map((line, index) => (
              <li key={`${line.atMs}-${index}`}>
                <span className="mono muted">
                  {trainingTimestamp(line.atMs)} ·{' '}
                  {line.source === 'system' ? 'interviewer' : 'you'}
                </span>
                <p>{line.text}</p>
              </li>
            ))}
          </ol>
        </details>
      ) : null}

      {reassigning ? (
        <ReassignDialog
          pair={pair}
          busy={busy}
          onClose={() => setReassigning(false)}
          onReassign={onReassign}
        />
      ) : null}
    </li>
  );
}

/**
 * One save, and what it would do — disabled with the reason underneath when it
 * cannot be honoured rather than left to fail on the way to the vault.
 */
function SaveButton({
  pair,
  destination,
  className,
  busy,
  onSave,
}: {
  pair: ReviewedPair;
  destination: SaveDestination;
  className: string;
  busy: boolean;
  onSave: (id: string, destination?: SaveDestination) => void;
}): JSX.Element {
  const refused = destinationRefusal(pair, destination);

  return (
    <button
      type="button"
      className={className}
      title={refused ?? saveDestinationHint(destination)}
      disabled={busy || refused !== null}
      // `auto` is what an omitted destination has always meant, and it is sent
      // as nothing so that the command behaves the way it did before there was
      // a choice.
      onClick={() => onSave(pair.id, destination === 'auto' ? undefined : destination)}
    >
      {saveDestinationLabel(destination)}
    </button>
  );
}

/** Who spoke, as the thing to correct rather than as a reading to accept. */
function SpeakerChoice({
  pair,
  busy,
  onSpeaker,
}: {
  pair: ReviewedPair;
  busy: boolean;
  onSpeaker: (id: string, speaker: Speaker) => void;
}): JSX.Element {
  return (
    <label className="select">
      <span className="note">Who said this</span>
      <select
        className="text-input text-input--narrow"
        value={pair.speaker}
        disabled={busy}
        onChange={(event) => onSpeaker(pair.id, event.target.value as Speaker)}
      >
        {SPEAKERS.map((option) => (
          <option key={option} value={option}>
            {speakerLabel(option)}
          </option>
        ))}
      </select>
    </label>
  );
}

/**
 * Move an answer onto the question it actually answers.
 *
 * A dialog rather than `window.prompt`, which this was: a prompt is a modal the
 * application does not own, it cannot show the question being replaced, and on
 * some platforms it is suppressed outright — leaving a Reassign button that
 * does nothing at all.
 *
 * Portalled to the body for the reason every other dialog here is: the card has
 * a backdrop filter, and a fixed child of a filtered element is positioned
 * against that element rather than against the window.
 */
function ReassignDialog({
  pair,
  busy,
  onClose,
  onReassign,
}: {
  pair: ReviewedPair;
  busy: boolean;
  onClose: () => void;
  onReassign: (id: string, question: string) => void;
}): JSX.Element {
  const ref = useDialog(onClose);
  const [question, setQuestion] = useState(pair.question);
  const wanted = question.trim();

  const apply = useCallback(() => {
    if (wanted === '') return;
    onReassign(pair.id, wanted);
    onClose();
  }, [onReassign, onClose, pair.id, wanted]);

  return createPortal(
    <div className="modal" onMouseDown={onClose}>
      <div
        className="modal__panel"
        role="dialog"
        aria-modal="true"
        aria-labelledby="reassign-title"
        ref={ref}
        onMouseDown={(event) => event.stopPropagation()}
      >
        <h4 id="reassign-title">{REASSIGN_TITLE}</h4>
        <p className="note">{REASSIGN_NOTE}</p>

        <label className="select">
          <span>Question</span>
          <textarea
            className="text-input"
            rows={3}
            value={question}
            onChange={(event) => setQuestion(event.target.value)}
          />
        </label>

        <p className="training__answer">{pair.answer}</p>

        <div className="modal__actions">
          <button
            type="button"
            className="primary"
            onClick={apply}
            disabled={busy || wanted === ''}
          >
            Use this question
          </button>
          <button type="button" className="toggle" onClick={onClose}>
            Cancel
          </button>
        </div>
      </div>
    </div>,
    document.body,
  );
}
