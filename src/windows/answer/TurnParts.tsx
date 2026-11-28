/**
 * What the Answer overlay adds to a block from the interview record (spec §5):
 * the turn and who answered, the notes first, the live part under its own
 * label, code cards, and what was shown on screen.
 *
 * Every basis is said in words — `grounded · 2 notes`, `live · not from your
 * notes` — never only as a colour.
 */

import { useState, type JSX } from 'react';

import { ExplainCodeButton } from '../../components/ExplainCodeButton';

import {
  answerExcerpts,
  authorLabel,
  basisLabel,
  obsidianLink,
  type InterviewState,
  type Turn,
  type TurnAnswer,
} from '@mirror/protocol';

/** The turn and answer a block's version belongs to, if the record has it. */
export function turnFor(
  interview: InterviewState,
  version: number,
): { turn: Turn; answer: TurnAnswer } | null {
  for (const turn of interview.turns) {
    const answer = turn.answers.find((candidate) => candidate.version === version);
    if (answer) return { turn, answer };
  }
  return null;
}

export function TurnHeader({
  turn,
  answer,
  selected,
  onSelect,
}: {
  turn: Turn;
  answer: TurnAnswer;
  selected: boolean;
  onSelect: () => void;
}): JSX.Element {
  return (
    <p className={`answer__turn${selected ? ' answer__turn--selected' : ''}`}>
      <button type="button" className="workspace__chip answer__turn-chip" onClick={onSelect} title="Select this turn in both overlays">
        Q{turn.turnId}
      </button>
      <span>{turn.kind}</span>
      <span>· {authorLabel(answer.author)}</span>
      <span className={`answer__basis answer__basis--${answer.basis}`}>· {basisLabel(answer)}</span>
      {answer.fromCache ? <span>· {answer.model || 'answered earlier'}</span> : null}
      {answer.basisChanges.length > 0 ? (
        <span className="answer__basis-change" title={answer.basisChanges.map((change) => change.reason).join('\n')}>
          · checked: {answer.basisChanges[answer.basisChanges.length - 1]!.reason}
        </span>
      ) : null}
    </p>
  );
}

/** The cited note, shown before the answer built from it. */
export function FromYourNotes({
  interview,
  answer,
}: {
  interview: InterviewState;
  answer: TurnAnswer;
}): JSX.Element | null {
  const excerpts = answerExcerpts(interview, answer);
  const [open, setOpen] = useState(answer.strength === 'strong');
  if (excerpts.length === 0 || !interview.switches.notesFirst) return null;
  const first = excerpts[0]!;
  return (
    <section className={`answer__notes answer__notes--${answer.strength ?? 'partial'}`} aria-label="From your notes">
      <button type="button" className="answer__notes-head" onClick={() => setOpen((value) => !value)} aria-expanded={open}>
        <span className="answer__notes-label">From your notes</span>
        <span className="answer__notes-strength">{answer.strength ?? 'partial'}</span>
        {!open ? <span className="answer__notes-fold">{first.text.replace(/\s+/g, ' ').slice(0, 120)}</span> : null}
      </button>
      {open
        ? excerpts.map((excerpt) => (
            <blockquote key={excerpt.id} className="answer__note">
              <a className="answer__note-source" href={obsidianLink(excerpt)} title="Open in Obsidian">
                {excerpt.path.replace(/\.md$/, '')}
                {excerpt.heading.length > 0 ? ` › ${excerpt.heading.join(' › ')}` : ''}
              </a>
              <p className="answer__note-text">{excerpt.text}</p>
            </blockquote>
          ))
        : null}
    </section>
  );
}

/** The model's own part beneath a grounded answer. */
export function LivePart({ answer }: { answer: TurnAnswer }): JSX.Element | null {
  if (answer.basis !== 'grounded' || answer.liveText.trim() === '') return null;
  return (
    <section className="answer__live" aria-label="Live">
      <p className="answer__part-label">live · not from your notes</p>
      <div className="answer__text">
        {answer.liveText.split(/\n{2,}/).map((paragraph, index) => (
          <p key={index}>{paragraph}</p>
        ))}
      </div>
    </section>
  );
}

export function CodeCards({ answer }: { answer: TurnAnswer }): JSX.Element | null {
  if (answer.code.length === 0) return null;
  return (
    <div className="answer__code-cards">
      {answer.code.map((artifact) => (
        <section key={artifact.id} className="answer__code-card">
          <p className="workspace__meta">
            <span className="workspace__chip">{artifact.language}</span>
            {artifact.title ? <span>{artifact.title}</span> : null}
            <button
              type="button"
              className="live-switch workspace__copy"
              onClick={() => void navigator.clipboard.writeText(artifact.code)}
            >
              copy
            </button>
            <ExplainCodeButton language={artifact.language} code={artifact.code} />
          </p>
          <pre className="workspace__pre">
            <code>{artifact.code}</code>
          </pre>
        </section>
      ))}
    </div>
  );
}

export function Attachments({ turn }: { turn: Turn }): JSX.Element | null {
  if (turn.attachments.length === 0) return null;
  return (
    <div className="answer__attachments">
      {turn.attachments.map((attachment, index) => (
        <figure key={attachment.id} className="answer__attachment" title={attachment.summary}>
          {attachment.thumbnail ? <img src={attachment.thumbnail} alt="" /> : null}
          <figcaption>
            joined from {attachment.kind} {index + 1}
            {attachment.isNewTask ? ' · new task' : ''}
          </figcaption>
        </figure>
      ))}
    </div>
  );
}
