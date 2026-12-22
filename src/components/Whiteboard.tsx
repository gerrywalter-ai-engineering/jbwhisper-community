/**
 * The JBWhisper whiteboard: a plain drawing canvas GPT-Live can watch
 * (spec 02). Pen, eraser, text and clear — nothing that needs explaining in
 * the middle of a Practice question.
 *
 * The canvas is shared with `canvas.captureStream(5)` by the media layer; this
 * component only draws and tells the layer which canvas it is. A canvas that
 * is not painted sends no new frames, so it repaints one corner pixel once a
 * second — the picture GPT-Live holds never goes stale.
 */

import { useCallback, useEffect, useRef, useState, type JSX, type PointerEvent } from 'react';

import { t } from '../lib/i18n';
import type { LiveRole } from '../live/media/contract';
import { liveMedia } from '../live/media/manager';

export const BOARD_WIDTH = 1280;
export const BOARD_HEIGHT = 720;
const BACKGROUND = '#ffffff';
const INK = '#1d1d1f';

type Tool = 'pen' | 'eraser' | 'text';

export interface WhiteboardProps {
  role: LiveRole;
  /** Called once the canvas exists (to start sharing it). */
  onReady?: (canvas: HTMLCanvasElement) => void;
}

export function Whiteboard({ role, onReady }: WhiteboardProps): JSX.Element {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const last = useRef<{ x: number; y: number } | null>(null);
  const [tool, setTool] = useState<Tool>('pen');
  const [textAt, setTextAt] = useState<{ x: number; y: number } | null>(null);
  const [text, setText] = useState('');
  const ready = useRef(onReady);
  ready.current = onReady;

  const context = useCallback((): CanvasRenderingContext2D | null => canvasRef.current?.getContext('2d') ?? null, []);

  const clear = useCallback(() => {
    const ctx = context();
    if (!ctx) return;
    ctx.fillStyle = BACKGROUND;
    ctx.fillRect(0, 0, BOARD_WIDTH, BOARD_HEIGHT);
  }, [context]);

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return undefined;
    clear();
    liveMedia().registerCanvas(role, canvas);
    ready.current?.(canvas);
    // Keep frames coming while nothing is drawn.
    let flip = false;
    const timer = window.setInterval(() => {
      const ctx = canvas.getContext('2d');
      if (!ctx) return;
      flip = !flip;
      ctx.fillStyle = flip ? '#fefefe' : BACKGROUND;
      ctx.fillRect(BOARD_WIDTH - 1, BOARD_HEIGHT - 1, 1, 1);
    }, 1000);
    return () => {
      window.clearInterval(timer);
      liveMedia().registerCanvas(role, null);
    };
  }, [role, clear]);

  const point = (event: PointerEvent<HTMLCanvasElement>): { x: number; y: number } => {
    const rect = event.currentTarget.getBoundingClientRect();
    return {
      x: ((event.clientX - rect.left) / rect.width) * BOARD_WIDTH,
      y: ((event.clientY - rect.top) / rect.height) * BOARD_HEIGHT,
    };
  };

  const onDown = (event: PointerEvent<HTMLCanvasElement>): void => {
    const at = point(event);
    if (tool === 'text') {
      setTextAt(at);
      return;
    }
    event.currentTarget.setPointerCapture(event.pointerId);
    last.current = at;
    stroke(at, at);
  };

  const onMove = (event: PointerEvent<HTMLCanvasElement>): void => {
    if (!last.current) return;
    const at = point(event);
    stroke(last.current, at);
    last.current = at;
  };

  const onUp = (): void => {
    last.current = null;
  };

  const stroke = (from: { x: number; y: number }, to: { x: number; y: number }): void => {
    const ctx = context();
    if (!ctx) return;
    ctx.strokeStyle = tool === 'eraser' ? BACKGROUND : INK;
    ctx.lineWidth = tool === 'eraser' ? 28 : 4;
    ctx.lineCap = 'round';
    ctx.lineJoin = 'round';
    ctx.beginPath();
    ctx.moveTo(from.x, from.y);
    ctx.lineTo(to.x, to.y);
    ctx.stroke();
  };

  const placeText = (): void => {
    const ctx = context();
    if (ctx && textAt && text.trim() !== '') {
      ctx.fillStyle = INK;
      ctx.font = '32px "IBM Plex Mono", monospace';
      ctx.textBaseline = 'top';
      ctx.fillText(text, textAt.x, textAt.y);
    }
    setText('');
    setTextAt(null);
  };

  const tools: { id: Tool; label: string }[] = [
    { id: 'pen', label: t('wb.pen') },
    { id: 'eraser', label: t('wb.eraser') },
    { id: 'text', label: t('wb.text') },
  ];

  return (
    <div className="whiteboard">
      <div className="asks__choices" role="toolbar" aria-label={t('video.source.canvas')}>
        {tools.map((option) => (
          <button
            key={option.id}
            type="button"
            className={tool === option.id ? 'chip chip--on' : 'chip'}
            aria-pressed={tool === option.id}
            onClick={() => setTool(option.id)}
          >
            {option.label}
          </button>
        ))}
        <button type="button" className="chip" onClick={clear}>
          {t('wb.clear')}
        </button>
      </div>
      {tool === 'text' ? (
        <div className="whiteboard__text">
          <span className="note">{t('wb.textHint')}</span>
          {textAt ? (
            <input
              className="text-input"
              aria-label={t('wb.textInput')}
              value={text}
              maxLength={200}
              autoFocus
              onChange={(event) => setText(event.target.value)}
              onKeyDown={(event) => {
                if (event.key === 'Enter') placeText();
                if (event.key === 'Escape') setTextAt(null);
              }}
              onBlur={placeText}
            />
          ) : null}
        </div>
      ) : null}
      <canvas
        ref={canvasRef}
        className={`whiteboard__canvas whiteboard__canvas--${tool}`}
        width={BOARD_WIDTH}
        height={BOARD_HEIGHT}
        aria-label={t('wb.label')}
        onPointerDown={onDown}
        onPointerMove={onMove}
        onPointerUp={onUp}
        onPointerCancel={onUp}
      />
    </div>
  );
}
