/**
 * The filter both vault dialogs share, and the date they both print.
 *
 * These are the two pieces of the dialogs that are wrong quietly. A filter that
 * drops a note shows a shorter list, not an error; a date the indexer stored as
 * epoch seconds and the panel parsed as a string prints "Invalid Date" beside
 * every note in the vault. Neither fails loudly enough to notice by hand.
 */

import { describe, expect, it } from 'vitest';

import { countByCategory, formatWhen, matches } from './VaultDialogs';

function note(path: string, category: string, title: string) {
  return { path, category, title };
}

describe('the filter row', () => {
  const reference = note('Reference/Guardrails.md', 'Reference', 'Guardrails');
  const genai = note('GenAI/Prompting.md', 'GenAI', 'Prompting');

  it('shows everything when nothing is chosen', () => {
    expect(matches(reference, '', null)).toBe(true);
    expect(matches(genai, '   ', null)).toBe(true);
  });

  it('keeps only the chosen category', () => {
    expect(matches(reference, '', 'Reference')).toBe(true);
    expect(matches(genai, '', 'Reference')).toBe(false);
  });

  it('matches the path as well as the title', () => {
    // Somebody who filed a note under a folder looks for it by that folder at
    // least as often as by what they called it.
    expect(matches(reference, 'guardrails', null)).toBe(true);
    expect(matches(reference, 'reference/', null)).toBe(true);
    expect(matches(reference, 'prompting', null)).toBe(false);
  });

  it('ignores case and surrounding space, which is how people type', () => {
    expect(matches(genai, '  PROMPT  ', null)).toBe(true);
  });

  it('applies the category and the query together rather than either alone', () => {
    expect(matches(genai, 'prompting', 'Reference')).toBe(false);
    expect(matches(genai, 'prompting', 'GenAI')).toBe(true);
  });
});

describe('the category chips', () => {
  it('counts the notes in each category, in name order', () => {
    const counted = countByCategory([
      note('Reference/A.md', 'Reference', 'A'),
      note('GenAI/B.md', 'GenAI', 'B'),
      note('Reference/C.md', 'Reference', 'C'),
      note('Loose.md', 'Unfiled', 'Loose'),
    ]);

    expect(counted).toEqual([
      ['GenAI', 1],
      ['Reference', 2],
      ['Unfiled', 1],
    ]);
  });

  it('has nothing to offer for an empty vault', () => {
    expect(countByCategory([])).toEqual([]);
  });
});

describe('the modification date', () => {
  it('reads what the indexer actually stores, which is epoch seconds', () => {
    // `indexer::modified_at` writes `as_secs().to_string()`. Parsing that as a
    // date string yields "Invalid Date" beside every note in the vault.
    const stored = String(Math.floor(Date.UTC(2026, 0, 15, 12) / 1000));
    expect(formatWhen(stored)).not.toMatch(/invalid/i);
    expect(formatWhen(stored)).toContain('2026');
  });

  it('still reads an ISO timestamp', () => {
    expect(formatWhen('2026-01-15T12:00:00Z')).toContain('2026');
  });

  it('shows anything else as stored rather than as a broken date', () => {
    expect(formatWhen('not a date')).toBe('not a date');
    expect(formatWhen('   ')).toBe('unknown');
  });
});
