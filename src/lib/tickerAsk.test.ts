import { describe, expect, it } from 'vitest';

import {
  MAX_IMAGE_BYTES,
  MAX_PDF_BYTES,
  MAX_QUESTION_CHARS,
  MAX_TEXT_BYTES,
  PASTE_AS_ATTACHMENT_CHARS,
  askedNotice,
  attachmentFromBlob,
  attachmentFromPath,
  attachmentFromText,
  attachmentLabel,
  blobToBase64,
  buildAskRequest,
  checkFile,
  clipboardImageName,
  decidePaste,
  kindOf,
  type ClipboardItemLike,
  type PendingAttachment,
} from './tickerAsk';

function fileItem(type: string, bytes = [1, 2, 3]): ClipboardItemLike {
  const file = new Blob([new Uint8Array(bytes)], { type }) as File;
  return { kind: 'file', type, getAsFile: () => file };
}

function textItem(): ClipboardItemLike {
  return { kind: 'string', type: 'text/plain', getAsFile: () => null };
}

describe('file type detection', () => {
  it('reads the kind from the extension, case-insensitively, through paths', () => {
    expect(kindOf('Shot.PNG')).toBe('image');
    expect(kindOf('C:\\Users\\me\\task.pdf')).toBe('pdf');
    expect(kindOf('/home/me/solution.py')).toBe('text');
    expect(kindOf('notes.md')).toBe('text');
  });

  it('falls back to the MIME type for clipboard blobs without a name', () => {
    expect(kindOf('blob', 'image/png')).toBe('image');
    expect(kindOf('blob', 'application/pdf')).toBe('pdf');
    expect(kindOf('blob', 'text/plain')).toBe('text');
  });

  it('refuses what the backend cannot read, including SVG', () => {
    expect(kindOf('cv.docx')).toBeNull();
    expect(kindOf('logo', 'image/svg+xml')).toBeNull();
    const check = checkFile('archive.zip', 'application/zip');
    expect(check.ok).toBe(false);
    if (!check.ok) expect(check.error).toContain('.zip');
  });

  it('applies the per-kind size limits', () => {
    expect(checkFile('a.png', null, MAX_IMAGE_BYTES).ok).toBe(true);
    expect(checkFile('a.png', null, MAX_IMAGE_BYTES + 1).ok).toBe(false);
    expect(checkFile('a.pdf', null, MAX_PDF_BYTES + 1).ok).toBe(false);
    const text = checkFile('a.txt', null, MAX_TEXT_BYTES + 1);
    expect(text.ok).toBe(false);
    if (!text.ok) expect(text.error).toContain('limit is 512 KB');
    expect(checkFile('a.txt', null, 0).ok).toBe(false);
  });

  it('turns a dropped path into a path attachment, or a reason', () => {
    expect(attachmentFromPath('D:\\work\\task.pdf')).toEqual({
      source: 'path',
      kind: 'pdf',
      name: 'task.pdf',
      path: 'D:\\work\\task.pdf',
    });
    expect(attachmentFromPath('D:\\work\\movie.mp4')).toHaveProperty('error');
  });
});

describe('paste', () => {
  it('attaches an image even when text came with it', () => {
    const decision = decidePaste([textItem(), fileItem('image/png')], 'https://example.com/a.png');
    expect(decision.type).toBe('image');
  });

  it('lets a short text paste go into the field', () => {
    expect(decidePaste([textItem()], 'What is a mutex?')).toEqual({ type: 'text' });
  });

  it('attaches long pasted text instead of filling the one-line field', () => {
    const long = 'x'.repeat(PASTE_AS_ATTACHMENT_CHARS + 1);
    expect(decidePaste([textItem()], long)).toEqual({ type: 'longText', text: long });
    const attached = attachmentFromText(long);
    expect(attached).toMatchObject({ source: 'text', kind: 'text', name: 'pasted text' });
  });

  it('ignores a non-image file and an empty clipboard', () => {
    expect(decidePaste([fileItem('application/zip')], '')).toEqual({ type: 'none' });
    expect(decidePaste([fileItem('image/svg+xml')], '')).toEqual({ type: 'none' });
  });

  it('names a clipboard image by its type', () => {
    expect(clipboardImageName('image/png')).toBe('pasted-image.png');
    expect(clipboardImageName('image/jpeg')).toBe('pasted-image.jpg');
  });

  it('reads clipboard bytes as plain base64', async () => {
    expect(await blobToBase64(new Blob(['hello']))).toBe('aGVsbG8=');
    const attached = await attachmentFromBlob(new Blob([new Uint8Array([1, 2, 3])], { type: 'image/png' }), 'pasted-image.png');
    expect(attached).toEqual({
      source: 'bytes',
      kind: 'image',
      name: 'pasted-image.png',
      mime: 'image/png',
      base64: 'AQID',
      size: 3,
    });
  });

  it('refuses an oversized clipboard image before reading it', async () => {
    const huge = { type: 'image/png', size: MAX_IMAGE_BYTES + 1 } as Blob;
    const attached = await attachmentFromBlob(huge, 'pasted-image.png');
    expect(attached).toHaveProperty('error');
  });
});

describe('submit payload', () => {
  const pdf: PendingAttachment = { source: 'path', kind: 'pdf', name: 'task.pdf', path: 'C:\\task.pdf' };

  it('sends a typed question alone, trimmed', () => {
    expect(buildAskRequest('  How do I scale it?  ', null)).toEqual({
      ok: true,
      request: { question: 'How do I scale it?' },
    });
  });

  it('sends an attachment without a question', () => {
    expect(buildAskRequest('   ', pdf)).toEqual({
      ok: true,
      request: { attachment: { source: 'path', path: 'C:\\task.pdf' } },
    });
  });

  it('sends both, carrying pasted bytes without the local size field', () => {
    const image: PendingAttachment = {
      source: 'bytes',
      kind: 'image',
      name: 'pasted-image.png',
      mime: 'image/png',
      base64: 'AQID',
      size: 3,
    };
    expect(buildAskRequest('What is wrong here?', image)).toEqual({
      ok: true,
      request: {
        question: 'What is wrong here?',
        attachment: { source: 'bytes', name: 'pasted-image.png', mime: 'image/png', base64: 'AQID' },
      },
    });
  });

  it('refuses to send nothing, and a question that is too long', () => {
    expect(buildAskRequest('', null).ok).toBe(false);
    expect(buildAskRequest('q'.repeat(MAX_QUESTION_CHARS + 1), null).ok).toBe(false);
  });

  it('says what was read and what it was asked as', () => {
    const screen = {
      label: 'screen 01',
      display: 'D1',
      x: 0,
      y: 0,
      width: 1920,
      height: 1080,
      primary: true,
      position: 'left',
    };
    expect(
      askedNotice({
        version: 1,
        question: 'Solve the task on screens 01–02: two-sum',
        origin: 'screens',
        label: 'screens 01–02',
        screens: [screen, { ...screen, label: 'screen 02' }],
        truncated: false,
      }),
    ).toBe('Read 2 screens → Solve the task on screens 01–02: two-sum');
    expect(
      askedNotice({
        version: 2,
        question: 'Answer the attached PDF `task.pdf`: Build it',
        origin: 'pdf',
        label: 'PDF `task.pdf`',
        screens: [],
        truncated: true,
      }),
    ).toBe('Read PDF `task.pdf` (long text was cut to fit) → Answer the attached PDF `task.pdf`: Build it');
  });

  it('labels the chip by kind and keeps long names short', () => {
    expect(attachmentLabel(pdf)).toBe('▤ task.pdf');
    expect(
      attachmentLabel({ source: 'text', kind: 'text', name: 'a-very-long-file-name-indeed.txt', text: 'x' }),
    ).toBe('≡ a-very-long-file-name…');
  });
});
