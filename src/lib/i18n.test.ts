import { describe, expect, it } from 'vitest';

import { STRINGS, UI_LANGUAGES, t } from './i18n';

describe('GPT-Live 1.2 strings', () => {
  it('has every string in English, German and Thai', () => {
    for (const [key, entry] of Object.entries(STRINGS)) {
      for (const language of UI_LANGUAGES) {
        expect(entry[language].trim(), `${key}.${language}`).not.toBe('');
      }
    }
  });

  it('keeps the same placeholders in every language', () => {
    const names = (text: string) => [...text.matchAll(/\{(\w+)\}/g)].map((m) => m[1]).sort();
    for (const [key, entry] of Object.entries(STRINGS)) {
      expect(names(entry.de), key).toEqual(names(entry.en));
      expect(names(entry.th), key).toEqual(names(entry.en));
    }
  });

  it('fills placeholders', () => {
    expect(t('video.sees', { what: 'the whiteboard' }, 'en')).toBe('GPT-Live sees: the whiteboard');
    expect(t('video.sees', { what: 'das Whiteboard' }, 'de')).toBe('GPT-Live sieht: das Whiteboard');
  });

  it('defaults to English without a stored language', () => {
    expect(t('video.stop')).toBe('Stop video');
  });

  it('names the own-key rule and the OpenAI prices for video (Community Edition)', () => {
    expect(t('video.needsKey', undefined, 'en')).toBe('Add your own OpenAI key to use video');
    for (const language of UI_LANGUAGES) {
      const cost = t('video.cost', undefined, language);
      expect(cost).toContain('$0.07');
      expect(cost).toContain('$0.05');
    }
  });
});
