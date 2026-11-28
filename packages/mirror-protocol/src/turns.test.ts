import { describe, expect, it } from 'vitest';

import {
  EMPTY_INTERVIEW,
  answerExcerpts,
  basisLabel,
  fromSnapshot,
  obsidianLink,
  onAttachment,
  onBasisChanged,
  onCode,
  onEvidence,
  onTurnCommitted,
  onTurnDelta,
  onTurnDiagram,
  onTurnDone,
  onTurnError,
  onTurnStarted,
  shownAnswer,
  workspaceCounts,
  type InterviewState,
  type Turn,
  type TurnAnswer,
} from './turns.ts';

const excerpt = {
  id: 'c1',
  path: 'Work/Ingestion.md',
  heading: ['Scaling'],
  text: 'Sharded by tenant in 2023.',
  score: 0.8,
  retriever: 'fused' as const,
};

function first(state: InterviewState): Turn {
  const turn = state.turns[0];
  if (!turn) throw new Error('no turn');
  return turn;
}

function answerAt(state: InterviewState, index: number): TurnAnswer {
  const answer = first(state).answers[index];
  if (!answer) throw new Error('no answer');
  return answer;
}

function withTurn(): InterviewState {
  return onTurnCommitted(EMPTY_INTERVIEW, {
    turnId: 1,
    question: 'How did you scale it?',
    kind: 'experience',
    origin: 'spoken',
  });
}

describe('turns', () => {
  it('keeps every version of a turn, including the replaced ones', () => {
    let state = withTurn();
    state = onTurnStarted(state, { turnId: 1, version: 10, question: 'q' });
    state = onTurnDelta(state, { version: 10, text: 'Half an ans' });
    state = onTurnError(state, { version: 10, message: 'superseded by a newer question' });
    state = onTurnStarted(state, { turnId: 1, version: 11, question: 'q', basis: 'grounded' });
    state = onTurnDone(state, { version: 11, text: 'We sharded.' });

    expect(first(state).answers.map((answer) => answer.state)).toEqual(['superseded', 'done']);
    expect(answerAt(state, 0).text).toBe('Half an ans');
    expect(shownAnswer(first(state))?.version).toBe(11);
  });

  it('never upgrades a basis the backend did not send', () => {
    let state = withTurn();
    state = onTurnStarted(state, { turnId: 1, version: 1, question: 'q' });
    state = onEvidence(state, { turnId: 1, version: 1, strength: 'strong', excerpts: [excerpt] });
    expect(answerAt(state, 0).basis).toBe('live');

    state = onBasisChanged(state, {
      turnId: 1,
      version: 1,
      part: 'grounded',
      basis: 'grounded',
      reason: 'notes arrived',
    });
    expect(answerAt(state, 0).basis).toBe('grounded');
    expect(answerAt(state, 0).basisChanges).toHaveLength(1);
  });

  it('shows the notes before the answer that stands on them has started', () => {
    let state = withTurn();
    state = onEvidence(state, { turnId: 1, version: 5, strength: 'strong', excerpts: [excerpt] });
    const answer = answerAt(state, 0);
    expect(answerExcerpts(state, answer)).toEqual([excerpt]);

    state = onTurnStarted(state, {
      turnId: 1,
      version: 5,
      question: 'q',
      basis: 'grounded',
      author: 'agent02',
    });
    expect(answerAt(state, 0).evidence).toEqual(['c1']);
    expect(answerAt(state, 0).author).toBe('agent02');
  });

  it('splits a grounded answer into its two parts', () => {
    let state = withTurn();
    state = onTurnStarted(state, { turnId: 1, version: 1, question: 'q', basis: 'grounded' });
    state = onTurnDelta(state, { version: 1, text: 'From the notes.', part: 'grounded' });
    state = onTurnDelta(state, { version: 1, text: 'In general.', part: 'live' });
    const answer = answerAt(state, 0);
    expect(answer.text).toBe('From the notes.');
    expect(answer.liveText).toBe('In general.');
  });

  it('drops events for versions it has never seen', () => {
    const state = withTurn();
    expect(onTurnDelta(state, { version: 99, text: 'x' })).toBe(state);
    expect(onTurnDiagram(state, { version: 99, kind: 'k', grammar: 'flowchart', mermaid: 'a' })).toBe(
      state,
    );
  });

  it('lets a started event create a turn it arrived before', () => {
    const state = onTurnStarted(EMPTY_INTERVIEW, {
      turnId: 4,
      version: 1,
      question: 'Design a rate limiter.',
      kind: 'architecture',
    });
    expect(first(state).turnId).toBe(4);
    expect(first(state).kind).toBe('architecture');
  });

  it('follows a full-duplex question that was read again', () => {
    let state = withTurn();
    state = onTurnCommitted(state, {
      turnId: 1,
      question: 'How did you scale the ingestion pipeline?',
      kind: 'experience',
      origin: 'spoken',
    });
    expect(state.turns).toHaveLength(1);
    expect(first(state).question).toBe('How did you scale the ingestion pipeline?');
  });

  it('counts what the slide tabs show', () => {
    let state = withTurn();
    state = onTurnStarted(state, { turnId: 1, version: 1, question: 'q' });
    state = onTurnDone(state, { version: 1, text: 'done' });
    state = onTurnDiagram(state, { version: 1, kind: 'data_flow', grammar: 'flowchart', mermaid: 'flowchart LR' });
    state = onCode(state, {
      version: 1,
      artifacts: [{ id: 'a', language: 'rust', title: '', code: 'fn main(){}', notes: '' }],
    });
    state = onAttachment(state, { turnId: 1, id: 's1', kind: 'screen' });
    state = onAttachment(state, { turnId: 1, id: 's1', kind: 'screen' });
    expect(workspaceCounts(state)).toEqual({ qa: 1, diagrams: 1, code: 1, screens: 1 });
  });

  it('says the basis in words', () => {
    let state = withTurn();
    state = onEvidence(state, { turnId: 1, version: 1, strength: 'strong', excerpts: [excerpt] });
    state = onTurnStarted(state, { turnId: 1, version: 1, question: 'q', basis: 'grounded' });
    expect(basisLabel(answerAt(state, 0))).toBe('grounded · 1 note');
    state = onTurnStarted(state, { turnId: 1, version: 2, question: 'q' });
    expect(basisLabel(answerAt(state, 1))).toBe('live · not from your notes');
  });

  it('links a note to Obsidian locally, at its heading', () => {
    const link = obsidianLink(excerpt);
    expect(link.startsWith('obsidian://open?path=')).toBe(true);
    expect(decodeURIComponent(link)).toContain('Work/Ingestion.md#Scaling');
  });

  it('reads a snapshot from an older backend with defaults', () => {
    const state = fromSnapshot({ turns: [] });
    expect(state.switches.notesFirst).toBe(true);
    expect(state.answerer).toBe('classic');
    expect(fromSnapshot(null)).toEqual(EMPTY_INTERVIEW);
  });
});
