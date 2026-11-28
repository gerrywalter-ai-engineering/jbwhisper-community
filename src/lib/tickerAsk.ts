/**
 * The ticker's question input, decided without React.
 *
 * The person can type a question, paste text or an image (Ctrl+V), or drop or
 * choose an image, a PDF or a text file. What each of those becomes — the
 * question, an attachment, or a refusal with a reason — is decided here so it
 * can be tested without a window. The backend checks every limit again; these
 * copies exist so a 40 MB file is refused before it is read, not after.
 */

import type { AskAttachmentInput, AskOutcome, AskRequest } from './types';

/** Mirrors `vision::attachment::MAX_IMAGE_BYTES`. */
export const MAX_IMAGE_BYTES = 10 * 1024 * 1024;
/** Mirrors `vision::attachment::MAX_PDF_BYTES`. */
export const MAX_PDF_BYTES = 20 * 1024 * 1024;
/** Mirrors `vision::attachment::MAX_TEXT_BYTES`. */
export const MAX_TEXT_BYTES = 512 * 1024;
/** Mirrors `vision::attachment::MAX_QUESTION_CHARS`. */
export const MAX_QUESTION_CHARS = 2_000;
/**
 * Pasted text longer than this is attached rather than poured into a one-line
 * field: a pasted task description is context, not a question.
 */
export const PASTE_AS_ATTACHMENT_CHARS = 280;

export type AttachmentKind = 'image' | 'pdf' | 'text';

const IMAGE_EXTENSIONS = ['png', 'jpg', 'jpeg', 'webp', 'bmp', 'gif'];
/** Mirrors the backend's text and source-code list. */
const TEXT_EXTENSIONS = [
  'txt', 'text', 'md', 'markdown', 'log', 'csv', 'tsv', 'json', 'yaml', 'yml', 'toml', 'xml',
  'html', 'htm', 'css', 'scss', 'sql', 'sh', 'ps1', 'bat', 'rs', 'py', 'js', 'jsx', 'ts', 'tsx',
  'java', 'kt', 'kts', 'go', 'c', 'h', 'cpp', 'hpp', 'cc', 'cs', 'rb', 'php', 'swift', 'scala',
  'dart', 'lua', 'r', 'ini', 'cfg', 'conf', 'env', 'graphql', 'proto', 'vue', 'svelte',
];

/** The extension of a file name or path, lower-cased, without the dot. */
export function extensionOf(name: string): string {
  const base = name.split(/[\\/]/).pop() ?? name;
  const dot = base.lastIndexOf('.');
  return dot > 0 ? base.slice(dot + 1).toLowerCase() : '';
}

/** The file name at the end of a path. */
export function baseName(path: string): string {
  return path.split(/[\\/]/).pop() || path;
}

/** What a file is, by extension first and MIME type second; `null` when unsupported. */
export function kindOf(name: string, mime?: string | null): AttachmentKind | null {
  const extension = extensionOf(name);
  if (IMAGE_EXTENSIONS.includes(extension)) return 'image';
  if (extension === 'pdf') return 'pdf';
  if (TEXT_EXTENSIONS.includes(extension)) return 'text';

  const type = (mime ?? '').toLowerCase();
  if (type.startsWith('image/') && !type.includes('svg')) return 'image';
  if (type === 'application/pdf') return 'pdf';
  if (type.startsWith('text/') || type === 'application/json') return 'text';
  return null;
}

export function limitFor(kind: AttachmentKind): number {
  return kind === 'image' ? MAX_IMAGE_BYTES : kind === 'pdf' ? MAX_PDF_BYTES : MAX_TEXT_BYTES;
}

function megabytes(bytes: number): string {
  return bytes >= 1024 * 1024 ? `${(bytes / (1024 * 1024)).toFixed(1)} MB` : `${Math.ceil(bytes / 1024)} KB`;
}

export type FileCheck = { ok: true; kind: AttachmentKind } | { ok: false; error: string };

/** Whether a file may be attached, and why not when it may not. */
export function checkFile(name: string, mime: string | null | undefined, size?: number): FileCheck {
  const kind = kindOf(name, mime);
  if (!kind) {
    const extension = extensionOf(name);
    return {
      ok: false,
      error: extension
        ? `.${extension} files are not supported — attach an image, a PDF or a text file.`
        : 'That is not a file this can read — attach an image, a PDF or a text file.',
    };
  }
  if (size !== undefined) {
    if (size === 0) return { ok: false, error: 'That file is empty.' };
    const limit = limitFor(kind);
    if (size > limit) {
      return {
        ok: false,
        error: `That ${kind} is ${megabytes(size)}; the limit is ${megabytes(limit)}.`,
      };
    }
  }
  return { ok: true, kind };
}

/** Something attached, waiting for the question to be sent. */
export type PendingAttachment =
  | { source: 'path'; kind: AttachmentKind; name: string; path: string }
  | { source: 'bytes'; kind: AttachmentKind; name: string; mime: string | null; base64: string; size: number }
  | { source: 'text'; kind: 'text'; name: string; text: string };

/** A dropped or picked file path, as an attachment or a refusal. */
export function attachmentFromPath(path: string): PendingAttachment | { error: string } {
  const name = baseName(path);
  const check = checkFile(name, null);
  if (!check.ok) return { error: check.error };
  return { source: 'path', kind: check.kind, name, path };
}

/** Long pasted text, carried as an attachment. */
export function attachmentFromText(text: string): PendingAttachment | { error: string } {
  const bytes = new TextEncoder().encode(text).length;
  if (bytes > MAX_TEXT_BYTES) {
    return { error: `That text is ${megabytes(bytes)}; the limit is ${megabytes(MAX_TEXT_BYTES)}.` };
  }
  return { source: 'text', kind: 'text', name: 'pasted text', text };
}

/** The minimum of a clipboard item this needs; DOM `DataTransferItem` satisfies it. */
export interface ClipboardItemLike {
  kind: string;
  type: string;
  getAsFile(): File | null;
}

export type PasteDecision =
  /** An image on the clipboard: attach it. */
  | { type: 'image'; file: File }
  /** Text too long for a question: attach it. */
  | { type: 'longText'; text: string }
  /** Ordinary text: let the field take it. */
  | { type: 'text' }
  /** Nothing usable. */
  | { type: 'none' };

/**
 * What a paste should do.
 *
 * An image wins over text: copying from a browser or a snipping tool often
 * puts both on the clipboard, and the picture is what was meant.
 */
export function decidePaste(items: ArrayLike<ClipboardItemLike>, text: string): PasteDecision {
  for (const item of Array.from(items)) {
    if (item.kind === 'file' && item.type.startsWith('image/') && !item.type.includes('svg')) {
      const file = item.getAsFile();
      if (file) return { type: 'image', file };
    }
  }
  if (text.trim().length > PASTE_AS_ATTACHMENT_CHARS) return { type: 'longText', text };
  if (text.length > 0) return { type: 'text' };
  return { type: 'none' };
}

/** A name for a clipboard image, which arrives without one. */
export function clipboardImageName(mime: string): string {
  const subtype = mime.split('/')[1]?.split('+')[0] || 'png';
  return `pasted-image.${subtype === 'jpeg' ? 'jpg' : subtype}`;
}

/** Base64 of a blob's bytes, without a data-URI prefix. */
export async function blobToBase64(blob: Blob): Promise<string> {
  const bytes = new Uint8Array(await blob.arrayBuffer());
  let binary = '';
  // Chunked: spreading a megabyte into one call overflows the argument limit.
  const chunk = 0x8000;
  for (let at = 0; at < bytes.length; at += chunk) {
    binary += String.fromCharCode(...bytes.subarray(at, at + chunk));
  }
  return btoa(binary);
}

/** A file or clipboard blob, read into an attachment or refused. */
export async function attachmentFromBlob(
  blob: Blob,
  name: string,
): Promise<PendingAttachment | { error: string }> {
  const check = checkFile(name, blob.type || null, blob.size);
  if (!check.ok) return { error: check.error };
  return {
    source: 'bytes',
    kind: check.kind,
    name,
    mime: blob.type || null,
    base64: await blobToBase64(blob),
    size: blob.size,
  };
}

/** How the attachment travels. */
export function toInput(attachment: PendingAttachment): AskAttachmentInput {
  switch (attachment.source) {
    case 'path':
      return { source: 'path', path: attachment.path };
    case 'bytes':
      return {
        source: 'bytes',
        name: attachment.name,
        mime: attachment.mime,
        base64: attachment.base64,
      };
    case 'text':
      return { source: 'text', name: attachment.name, text: attachment.text };
  }
}

/** What to send, or why nothing can be sent yet. */
export function buildAskRequest(
  question: string,
  attachment: PendingAttachment | null,
): { ok: true; request: AskRequest } | { ok: false; error: string } {
  const trimmed = question.trim();
  if (!trimmed && !attachment) {
    return { ok: false, error: 'Type a question, or paste or drop something to ask about.' };
  }
  if (trimmed.length > MAX_QUESTION_CHARS) {
    return {
      ok: false,
      error: `The question is longer than ${MAX_QUESTION_CHARS} characters — paste long text as an attachment.`,
    };
  }
  const request: AskRequest = {};
  if (trimmed) request.question = trimmed;
  if (attachment) request.attachment = toInput(attachment);
  return { ok: true, request };
}

/** The chip's text for an attachment. */
export function attachmentLabel(attachment: PendingAttachment): string {
  const glyph = attachment.kind === 'image' ? '▧' : attachment.kind === 'pdf' ? '▤' : '≡';
  const name = attachment.name.length > 24 ? `${attachment.name.slice(0, 21)}…` : attachment.name;
  return `${glyph} ${name}`;
}

/** The status line after a question was accepted: what it was read as. */
export function askedNotice(outcome: AskOutcome): string {
  const cut = outcome.truncated ? ' (long text was cut to fit)' : '';
  const read =
    outcome.screens.length > 0
      ? `Read ${outcome.screens.length === 1 ? '1 screen' : `${outcome.screens.length} screens`}`
      : outcome.label
        ? `Read ${outcome.label}`
        : 'Asked';
  return `${read}${cut} → ${outcome.question}`;
}

/** File filters for the picker, matching what is accepted. */
export const PICKER_FILTERS = [
  { name: 'Images, PDFs and text', extensions: [...IMAGE_EXTENSIONS, 'pdf', ...TEXT_EXTENSIONS] },
];
