import { describe, expect, it } from 'vitest';

import { IpcError, describeError } from './ipc';
import { providerLabel, roleLabel, MODEL_ROLES } from './types';

describe('IpcError', () => {
  it('carries the backend error kind so callers can branch without string matching', () => {
    const error = new IpcError({ kind: 'missing_credential', message: 'set OPENAI_API_KEY' });

    expect(error.kind).toBe('missing_credential');
    expect(error.message).toBe('set OPENAI_API_KEY');
    expect(error).toBeInstanceOf(Error);
  });
});

describe('describeError', () => {
  it('unwraps backend errors', () => {
    expect(describeError(new IpcError({ kind: 'io', message: 'disk full' }))).toBe('disk full');
  });

  it('handles plain errors and anything else that gets thrown', () => {
    expect(describeError(new Error('boom'))).toBe('boom');
    expect(describeError('boom')).toBe('boom');
    expect(describeError(undefined)).toBe('undefined');
  });
});

describe('labels', () => {
  it('names every model role', () => {
    for (const role of MODEL_ROLES) {
      expect(roleLabel(role)).toBeTruthy();
    }
  });

  it('names both providers', () => {
    expect(providerLabel('openai')).toBe('OpenAI');
    expect(providerLabel('openrouter')).toBe('OpenRouter');
  });
});
