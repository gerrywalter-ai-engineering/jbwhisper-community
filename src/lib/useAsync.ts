import { useCallback, useEffect, useState } from 'react';

import { describeError } from './ipc';

export interface AsyncState<T> {
  data: T | null;
  error: string | null;
  loading: boolean;
  reload: () => void;
}

/**
 * Runs an async loader on mount and on demand.
 *
 * Results from a superseded run are discarded, so a slow first request can
 * never overwrite a newer one — the same staleness rule the answer pipeline
 * follows, applied to the humble settings screen.
 */
export function useAsync<T>(loader: () => Promise<T>, deps: readonly unknown[] = []): AsyncState<T> {
  const [data, setData] = useState<T | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [nonce, setNonce] = useState(0);

  const reload = useCallback(() => {
    setNonce((value) => value + 1);
  }, []);

  useEffect(() => {
    let current = true;
    setLoading(true);

    loader()
      .then((result) => {
        if (!current) return;
        setData(result);
        setError(null);
      })
      .catch((raw: unknown) => {
        if (!current) return;
        setError(describeError(raw));
      })
      .finally(() => {
        if (current) setLoading(false);
      });

    return () => {
      current = false;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [nonce, ...deps]);

  return { data, error, loading, reload };
}
