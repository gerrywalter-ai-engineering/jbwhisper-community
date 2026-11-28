/**
 * The review queue — what a session captured, waiting to be looked at.
 *
 * This was the second half of `TrainingPanel` and has been lifted out of it,
 * because the two halves answer questions asked at opposite ends of a session.
 * The panel starts one; this is where somebody comes back afterwards, and spec
 * §13 phase F puts that last. Keeping them in one card forced the mode picker
 * and the Start button to sit below the guided runner they arm, which is the
 * wrong way round for anybody meeting the tab for the first time.
 *
 * Nothing else about the queue has changed. Review is not a formality: an entry
 * approved here becomes evidence the candidate will be told they gave, in a
 * later interview, with a `grounded` badge on it. A wrong pairing saved
 * silently is the failure that matters, which is why a low-confidence pair
 * waits here instead of being filed.
 */

import type { JSX } from 'react';

import { PairReview, type PairReviewProps } from './PairReview';
import type { ReviewedPair } from '../lib/types';
import { REVIEW_NOTE } from '../lib/types';

/** Everything a row does, taken from the review rather than restated here. */
type PairActions = Omit<PairReviewProps, 'pair' | 'others' | 'busy'>;

interface CapturedAnswersProps extends PairActions {
  pairs: readonly ReviewedPair[];
  busy: boolean;
}

export function CapturedAnswers(props: CapturedAnswersProps): JSX.Element {
  const { pairs, busy } = props;
  const visible = pairs.filter((pair) => pair.status !== 'rejected');

  return (
    <div className="tool-console">
      <h3>Captured answers</h3>
      {visible.length === 0 ? (
        <p className="note">
          Nothing captured yet. Start a session above, then have somebody ask you a question
          and answer it.
        </p>
      ) : (
        <>
          <p className="note">{REVIEW_NOTE}</p>
          <ol className="training__list">
            {visible.map((pair) => (
              <PairReview
                key={pair.id}
                pair={pair}
                others={visible.filter((other) => other.id !== pair.id)}
                busy={busy}
                onSave={props.onSave}
                onUpdate={props.onUpdate}
                onReject={props.onReject}
                onMerge={props.onMerge}
                onReassign={props.onReassign}
                onSpeaker={props.onSpeaker}
                onCategory={props.onCategory}
                onVoiceApproved={props.onVoiceApproved}
                onAnalysis={props.onAnalysis}
              />
            ))}
          </ol>
        </>
      )}
    </div>
  );
}
