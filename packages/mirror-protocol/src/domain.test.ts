import { describe, expect, it } from 'vitest';

import {
  attributionConfidencePercent,
  transcriptAttributionDisplay,
  type SpeakerAttribution,
  type TranscriptSegment,
} from './domain.ts';

const attributed: TranscriptSegment = {
  id: 7,
  source: 'system',
  text: 'Could you explain the trade-off?',
  startedAtMs: 10,
  endedAtMs: 20,
  speaker: {
    speakerId: 'speaker_2',
    displayName: 'Tom',
    role: 'interviewer',
    source: 'system',
    acousticConfidence: 0.91,
    roleConfidence: 0.83,
    method: 'semantic_resolution',
    revision: 4,
  },
  attributionPending: false,
  attributionRevision: 4,
};

describe('transcript attribution display', () => {
  it('shows identity, role, confidence and source separately', () => {
    expect(transcriptAttributionDisplay(attributed)).toEqual({
      identity: 'Tom',
      source: 'System audio',
      role: 'Interviewer',
      confidence: '83%',
      status: 'Interviewer',
      tone: 'role',
    });
  });

  it('makes source-only degradation explicit', () => {
    expect(
      transcriptAttributionDisplay({
        source: 'microphone',
      }),
    ).toMatchObject({
      identity: 'Microphone',
      status: 'Source-only',
      tone: 'source_only',
    });
  });

  it('marks unresolved overlap for review', () => {
    expect(
      transcriptAttributionDisplay({
        ...attributed,
        attributionPending: true,
        overlapGroup: 3,
      }),
    ).toMatchObject({
      status: 'Overlap review',
      tone: 'pending',
    });
  });

  it('does not surface voiceprints or embeddings even if a bad payload has them', () => {
    const speaker = attributed.speaker as SpeakerAttribution;
    const display = transcriptAttributionDisplay({
      ...attributed,
      speaker: {
        ...speaker,
        embedding: [0.1, 0.2],
        voiceprint: 'secret',
        centroid: [0.3, 0.4],
      } as SpeakerAttribution,
    });

    expect(JSON.stringify(display)).not.toMatch(/embedding|voiceprint|centroid|secret|0\.1/);
  });

  it('clamps role confidence before rendering it', () => {
    const speaker = attributed.speaker as SpeakerAttribution;
    expect(attributionConfidencePercent({ ...speaker, roleConfidence: 2 })).toBe(100);
    expect(attributionConfidencePercent({ ...speaker, roleConfidence: -1 })).toBe(0);
  });
});
