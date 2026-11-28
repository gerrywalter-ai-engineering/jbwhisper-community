/**
 * "Continue your last training, or start blank?"
 *
 * Shown when a training starts and an earlier one asked at least one
 * question. Continuing brings back every earlier turn — in the ticker, the
 * answer field and the record — and Agent 01 picks up where it ended instead
 * of asking the same questions again. Starting blank leaves the earlier
 * training on disk, untouched.
 *
 * The choice is never remembered and there is no default: which one is right
 * depends on the day, so it is asked every time.
 */

import type { JSX } from 'react';

import type { PreviousTraining } from '../lib/ipc';

interface ContinueTrainingDialogProps {
  previous: PreviousTraining;
  onChoose: (resume: boolean) => void;
  onCancel: () => void;
}

/** "training-2026-11-15-093012" → "15.11.2026 09:30" (the log's own UTC time). */
export function trainingWhen(name: string): string {
  const match = /(\d{4})-(\d{2})-(\d{2})-(\d{2})(\d{2})/.exec(name);
  if (!match) return name;
  const [, year, month, day, hour, minute] = match;
  return `${day}.${month}.${year} ${hour}:${minute} UTC`;
}

export function ContinueTrainingDialog({
  previous,
  onChoose,
  onCancel,
}: ContinueTrainingDialogProps): JSX.Element {
  const shown = previous.questions.slice(-4);
  const hidden = previous.questions.length - shown.length;

  return (
    <div className="modal" role="dialog" aria-modal="true" aria-label="Continue the last training">
      <div className="modal__panel">
        <div className="modal__body">
          <h2>Continue your last training?</h2>

          <p className="note">
            Your last training ({trainingWhen(previous.name)}) asked {previous.questions.length}{' '}
            {previous.questions.length === 1 ? 'question' : 'questions'}, {previous.answered}{' '}
            answered. Continue it, and Agent 01 picks up where it ended — no repeated questions —
            with every earlier turn back on screen. Or start a blank one.
          </p>

          <ul className="note">
            {hidden > 0 ? <li>… {hidden} earlier</li> : null}
            {shown.map((question, index) => (
              <li key={`${index}-${question}`}>{question}</li>
            ))}
          </ul>

          <div className="modal__actions">
            <button type="button" className="ghost" onClick={onCancel}>
              Cancel
            </button>
            <button type="button" className="ghost" onClick={() => onChoose(false)}>
              Start blank
            </button>
            <button type="button" className="ghost" onClick={() => onChoose(true)}>
              Continue
            </button>
          </div>

          <p className="note modal__later">
            Starting blank keeps the earlier training on disk. Nothing here is remembered: you are
            asked each time.
          </p>
        </div>
      </div>
    </div>
  );
}
