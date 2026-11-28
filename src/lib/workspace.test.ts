import { describe, expect, it } from 'vitest';

import {
  EMPTY_INTERVIEW,
  onAttachment,
  onCode,
  onTurnCommitted,
  onTurnDiagram,
  onTurnDone,
  onTurnStarted,
  type InterviewState,
} from '@mirror/protocol';

import {
  FOLLOW_GUARD_MS,
  clampIndex,
  firstSentence,
  itemForTurn,
  matchesSearch,
  onAgentTalk,
  recordConversation,
  type AgentLine,
  agentLabel,
  turnForLine,
  keyAction,
  neighbourTurn,
  shouldFollow,
  slideCounts,
  slideItems,
} from './workspace';

function interview(): InterviewState {
  let state = EMPTY_INTERVIEW;
  for (const turnId of [1, 2]) {
    state = onTurnCommitted(state, { turnId, question: `Q${turnId}?`, kind: 'architecture', origin: 'spoken' });
    state = onTurnStarted(state, { turnId, version: turnId * 10, question: `Q${turnId}?` });
    state = onTurnDone(state, { version: turnId * 10, text: `Answer ${turnId}. More.` });
  }
  state = onTurnDiagram(state, { version: 20, kind: 'data_flow', grammar: 'flowchart', mermaid: 'flowchart LR' });
  state = onCode(state, {
    version: 10,
    artifacts: [
      { id: 'a', language: 'rust', title: 'Code', code: 'fn a(){}', notes: '' },
      { id: 'b', language: 'rust', title: 'Tests', code: '#[test] fn t(){}', notes: '' },
    ],
  });
  state = onAttachment(state, { turnId: 2, id: 's', kind: 'screen' });
  return state;
}

describe('workspace slides', () => {
  it('lists every item with the turn it belongs to', () => {
    const state = interview();
    expect(slideItems(state, 'qa').map((item) => item.turnId)).toEqual([1, 2]);
    expect(slideItems(state, 'diagrams').map((item) => item.turnId)).toEqual([2]);
    expect(slideItems(state, 'code').map((item) => item.turnId)).toEqual([1, 1]);
    expect(slideCounts(state)).toEqual({ conversation: 0, qa: 2, notes: 0, diagrams: 1, code: 2, screens: 1 });
  });

  it('finds the item for a turn selected in the other window', () => {
    const items = slideItems(interview(), 'code');
    expect(itemForTurn(items, 1)).toBe(0);
    expect(itemForTurn(items, 2)).toBe(-1);
  });

  it('never moves under somebody who touched it in the last eight seconds', () => {
    expect(shouldFollow(null, 1_000)).toBe(true);
    expect(shouldFollow(10_000, 10_000 + FOLLOW_GUARD_MS - 1)).toBe(false);
    expect(shouldFollow(10_000, 10_000 + FOLLOW_GUARD_MS)).toBe(true);
  });

  it('steps between turns and keeps indexes in range', () => {
    const state = interview();
    expect(neighbourTurn(state, 1, 1)).toBe(2);
    expect(neighbourTurn(state, 2, 1)).toBe(2);
    expect(neighbourTurn(state, null, -1)).toBe(2);
    expect(neighbourTurn(EMPTY_INTERVIEW, null, 1)).toBeNull();
    expect(clampIndex(5, 2)).toBe(1);
    expect(clampIndex(-1, 2)).toBe(0);
    expect(clampIndex(3, 0)).toBe(0);
  });

  it('maps the keyboard as the spec says', () => {
    expect(keyAction({ key: '3', altKey: true })).toEqual({ type: 'slide', slide: 'notes' });
    expect(keyAction({ key: '3', altKey: false })).toBeNull();
    expect(keyAction({ key: 'ArrowRight', altKey: true })).toEqual({ type: 'item', step: 1 });
    expect(keyAction({ key: 'ArrowUp', altKey: true })).toEqual({ type: 'turn', step: -1 });
    expect(keyAction({ key: 'w', altKey: true })).toEqual({ type: 'toggle' });
    expect(keyAction({ key: 's', altKey: true })).toEqual({ type: 'switches' });
    expect(keyAction({ key: 'Escape', altKey: false })).toEqual({ type: 'collapse' });
    expect(keyAction({ key: '9', altKey: true })).toBeNull();
  });

  it('puts the turn chip on the line that asked it', () => {
    let state = EMPTY_INTERVIEW;
    state = onTurnCommitted(state, {
      turnId: 7,
      question: 'How would you shard that orders table?',
      kind: 'architecture',
      origin: 'spoken',
    });
    expect(turnForLine(state, 'So, how would you shard that orders table?')).toBe(7);
    expect(turnForLine(state, 'Okay, great, thanks.')).toBeNull();
    expect(turnForLine(state, 'Tell me about your weekend plans please')).toBeNull();
  });

  it('joins agent fragments into lines per speaker', () => {
    let lines = onAgentTalk([], { speaker: 'interviewer', text: 'Implement an LRU' });
    lines = onAgentTalk(lines, { speaker: 'interviewer', text: ' cache.' });
    lines = onAgentTalk(lines, { speaker: 'candidate', text: ' Sure, I would' });
    lines = onAgentTalk(lines, { speaker: 'candidate', text: ' use a map.' });
    expect(lines).toEqual([
      { speaker: 'interviewer', text: 'Implement an LRU cache.', mode: 'duplex' },
      { speaker: 'candidate', text: 'Sure, I would use a map.', mode: 'duplex' },
    ]);
    expect(agentLabel(lines[0]!)).toBe('Agent 01');
    expect(
      agentLabel(onAgentTalk([], { speaker: 'interviewer', text: 'Hi', mode: 'interview' })[0]!),
    ).toBe('Interviewer');
  });

  it('shows the ticker exactly what the record and the answer field hold', () => {
    let state = EMPTY_INTERVIEW;
    state = onTurnCommitted(state, { turnId: 1, question: 'How would you design a rate limiter?', kind: 'architecture', origin: 'spoken' });
    state = onTurnStarted(state, { turnId: 1, version: 1, question: 'q', author: 'agent02' });
    state = onTurnDone(state, { version: 1, text: 'A token bucket per client.' });
    // The raw stream said more, and differently; the ticker shows the record.
    const talk: AgentLine[] = [
      { speaker: 'interviewer', text: 'So um how would you design a rate limiter?', mode: 'interview' },
      { speaker: 'candidate', text: 'Sure. A token bucket per client, basically.', mode: 'interview' },
      { speaker: 'interviewer', text: 'And how do you keep it', mode: 'interview' },
    ];
    const lines = recordConversation(state, talk);
    expect(lines.map((line) => [line.who, line.text, line.pending])).toEqual([
      ['Interviewer', 'How would you design a rate limiter?', false],
      ['Agent 02', 'A token bucket per client.', false],
      ['Interviewer · asking…', 'And how do you keep it', true],
    ]);
    // Once that question is complete and on the record, the pending line goes.
    state = onTurnCommitted(state, { turnId: 2, question: 'And how do you keep it consistent?', kind: 'architecture', origin: 'spoken' });
    expect(recordConversation(state, talk).filter((line) => line.pending)).toEqual([]);
  });

  it('calls the asker the interviewer on a call, where no agent speaks', () => {
    // A system-audio interview has no Agent 01 lines at all.
    let state = EMPTY_INTERVIEW;
    state = onTurnCommitted(state, { turnId: 1, question: 'Walk me through the orchestration layer?', kind: 'architecture', origin: 'spoken' });
    expect(recordConversation(state, [])[0]?.who).toBe('Interviewer');
    const training: AgentLine[] = [{ speaker: 'interviewer', text: 'Hi.', mode: 'duplex' }];
    expect(recordConversation(state, training)[0]?.who).toBe('Agent 01');
  });

  it('searches the conversation by plain text', () => {
    expect(matchesSearch('We sharded by tenant', 'SHARD')).toBe(true);
    expect(matchesSearch('We sharded by tenant', '')).toBe(true);
    expect(matchesSearch('We sharded by tenant', 'kafka')).toBe(false);
  });

  it('shortens an answer to its first sentence', () => {
    expect(firstSentence('We sharded by tenant. Then we paged.')).toBe('We sharded by tenant.');
    expect(firstSentence('No full stop here')).toBe('No full stop here');
    expect(firstSentence('x'.repeat(300)).length).toBe(160);
  });
});
