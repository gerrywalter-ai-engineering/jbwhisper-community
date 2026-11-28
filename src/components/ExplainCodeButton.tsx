/**
 * The speaker button on a code card: Agent 02 explains this code step by
 * step, after it finishes what it is saying. Only on click — code is never
 * read aloud otherwise.
 */

import { useState, type JSX } from 'react';

import { api, describeError } from '../lib/ipc';

export function ExplainCodeButton({ language, code }: { language: string; code: string }): JSX.Element {
  const [state, setState] = useState<'idle' | 'asked' | 'busy'>('idle');
  const [error, setError] = useState<string | null>(null);

  return (
    <>
      <button
        type="button"
        className="live-switch workspace__copy"
        title="Agent 02 explains this code step by step, after what it is saying now"
        aria-label="Explain this code aloud"
        disabled={state === 'busy'}
        onClick={(event) => {
          event.stopPropagation();
          setState('busy');
          setError(null);
          api
            .explainCode(language, code)
            .then(() => setState('asked'))
            .catch((raw: unknown) => {
              setError(describeError(raw));
              setState('idle');
            });
        }}
      >
        {state === 'asked' ? '🔊 asked' : '🔊 explain'}
      </button>
      {error ? <span className="live-switches__error">{error}</span> : null}
    </>
  );
}
