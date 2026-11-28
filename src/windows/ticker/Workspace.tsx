/**
 * The expanded upper overlay: slide tabs, the live switches, one slide.
 *
 * Conversation · Q/A · Diagrams · Code · Screens, each counted. Choosing an
 * item selects its turn in the Answer overlay too, and a turn chosen there
 * moves this strip to it. New items arrive with a count; the strip only jumps
 * to them when nobody has touched it for eight seconds.
 */

import { useCallback, useEffect, useMemo, useRef, useState, type JSX, type ReactNode } from 'react';
import { emit, listen } from '@tauri-apps/api/event';

import { answerExcerpts, authorLabel, basisLabel, obsidianLink, type InterviewState } from '@mirror/protocol';

import { ExplainCodeButton } from '../../components/ExplainCodeButton';
import { LiveSwitches } from '../../components/LiveSwitches';
import { DiagramSteps } from '../../components/DiagramSteps';
import { MermaidDiagram } from '../../components/MermaidDiagram';
import { WORKSPACE_SELECT_EVENT } from '../../lib/ipc';
import {
  SLIDES,
  SLIDE_LABELS,
  clampIndex,
  firstSentence,
  itemForTurn,
  keyAction,
  neighbourTurn,
  shouldFollow,
  slideCounts,
  slideItems,
  type Slide,
  type SlideItem,
  type WorkspaceSelect,
} from '../../lib/workspace';

export interface WorkspaceProps {
  interview: InterviewState;
  /** The conversation slide, rendered by the ticker that owns the transcript. */
  conversation: ReactNode;
  onCollapse: () => void;
  onToggle: () => void;
}

export function Workspace({ interview, conversation, onCollapse, onToggle }: WorkspaceProps): JSX.Element {
  const [slide, setSlide] = useState<Slide>('conversation');
  const [index, setIndex] = useState(0);
  const [selectedTurn, setSelectedTurn] = useState<number | null>(null);
  const lastTouch = useRef<number | null>(null);
  const switchesRef = useRef<HTMLDivElement | null>(null);
  const items = useMemo(() => slideItems(interview, slide), [interview, slide]);
  const counts = useMemo(() => slideCounts(interview), [interview]);
  const seen = useRef(counts);

  const touch = useCallback(() => {
    lastTouch.current = Date.now();
  }, []);

  const select = useCallback((turnId: number, on: Slide) => {
    setSelectedTurn(turnId);
    const payload: WorkspaceSelect = { turnId, slide: on, from: 'ticker' };
    void emit(WORKSPACE_SELECT_EVENT, payload);
  }, []);

  // Follow the newest item of the open slide, unless somebody is reading.
  useEffect(() => {
    const grew = counts[slide] > seen.current[slide];
    seen.current = counts;
    if (grew && shouldFollow(lastTouch.current, Date.now())) {
      setIndex(Math.max(0, counts[slide] - 1));
    }
  }, [counts, slide]);

  // A turn selected in the Answer overlay moves this strip to it.
  useEffect(() => {
    const stop = listen<WorkspaceSelect>(WORKSPACE_SELECT_EVENT, (event) => {
      if (event.payload.from === 'ticker') return;
      setSelectedTurn(event.payload.turnId);
      const target = slide === 'conversation' ? 'qa' : slide;
      const at = itemForTurn(slideItems(interview, target), event.payload.turnId);
      if (at >= 0) {
        setSlide(target);
        setIndex(at);
      }
    });
    return () => {
      void stop.then((unlisten) => unlisten());
    };
  }, [interview, slide]);

  // The keyboard map, while this window has focus.
  useEffect(() => {
    const onKey = (event: KeyboardEvent): void => {
      const action = keyAction(event);
      if (!action) return;
      event.preventDefault();
      touch();
      switch (action.type) {
        case 'slide':
          setSlide(action.slide);
          setIndex(Math.max(0, slideItems(interview, action.slide).length - 1));
          break;
        case 'item': {
          const next = clampIndex(index + action.step, items.length);
          setIndex(next);
          const item = items[next];
          if (item) select(item.turnId, slide);
          break;
        }
        case 'turn': {
          const turnId = neighbourTurn(interview, selectedTurn, action.step);
          if (turnId === null) break;
          const target = slide === 'conversation' ? 'qa' : slide;
          const at = itemForTurn(slideItems(interview, target), turnId);
          setSlide(target);
          if (at >= 0) setIndex(at);
          select(turnId, target);
          break;
        }
        case 'switches':
          switchesRef.current?.querySelector('button')?.focus();
          break;
        case 'toggle':
          onToggle();
          break;
        case 'collapse':
          onCollapse();
          break;
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [index, interview, items, onCollapse, onToggle, select, selectedTurn, slide, touch]);

  const shown = items[clampIndex(index, items.length)];

  return (
    <div className="workspace" onPointerDown={touch} onWheel={touch}>
      <div className="workspace__tabs" role="tablist" aria-label="Workspace">
        {SLIDES.map((name, position) => (
          <button
            key={name}
            type="button"
            role="tab"
            aria-selected={slide === name}
            className={`workspace__tab${slide === name ? ' workspace__tab--on' : ''}`}
            title={`Alt+${position + 1}`}
            onClick={() => {
              touch();
              setSlide(name);
              setIndex(Math.max(0, counts[name] - 1));
            }}
          >
            {SLIDE_LABELS[name]}
            {name === 'conversation' ? null : <span className="workspace__count">{counts[name]}</span>}
          </button>
        ))}
      </div>

      <div ref={switchesRef} className="workspace__switches">
        <LiveSwitches switches={interview.switches} answerer={interview.answerer} compact />
      </div>

      <div className="workspace__slide">
        {slide === 'conversation' ? (
          conversation
        ) : items.length === 0 ? (
          <p className="ticker__empty">Nothing here yet.</p>
        ) : (
          <>
            <div className="workspace__item">
              <button
                type="button"
                className="workspace__step"
                aria-label="Previous"
                disabled={index <= 0}
                onClick={() => {
                  touch();
                  const next = clampIndex(index - 1, items.length);
                  setIndex(next);
                  const item = items[next];
                  if (item) select(item.turnId, slide);
                }}
              >
                ‹
              </button>
              <div
                className={`workspace__content${shown && shown.turnId === selectedTurn ? ' workspace__content--selected' : ''}`}
                onClick={() => shown && select(shown.turnId, slide)}
              >
                {shown ? <Item item={shown} interview={interview} /> : null}
              </div>
              <button
                type="button"
                className="workspace__step"
                aria-label="Next"
                disabled={index >= items.length - 1}
                onClick={() => {
                  touch();
                  const next = clampIndex(index + 1, items.length);
                  setIndex(next);
                  const item = items[next];
                  if (item) select(item.turnId, slide);
                }}
              >
                ›
              </button>
            </div>
            <div className="workspace__dots" aria-label={`${clampIndex(index, items.length) + 1} of ${items.length}`}>
              {items.length <= 12
                ? items.map((item, position) => (
                    <span
                      key={`${item.turnId}-${position}`}
                      className={`workspace__dot${position === index ? ' workspace__dot--on' : ''}`}
                    />
                  ))
                : `${clampIndex(index, items.length) + 1} / ${items.length}`}
            </div>
          </>
        )}
      </div>
    </div>
  );
}

function Item({ item, interview }: { item: SlideItem; interview: InterviewState }): JSX.Element {
  const turnNumber = `Q${item.turnId}`;
  switch (item.kind) {
    case 'qa': {
      const answer = item.answer;
      return (
        <div className="workspace__qa">
          <p className="workspace__question">
            <span className="workspace__chip">{turnNumber}</span> {item.turn.question}
          </p>
          <p className="workspace__meta">
            {item.turn.kind}
            {answer ? ` · ${basisLabel(answer)} · ${authorLabel(answer.author)}` : ' · waiting'}
          </p>
          {answer ? <p className="workspace__answer">{firstSentence(answer.text || answer.liveText)}</p> : null}
        </div>
      );
    }
    case 'notes':
      return (
        <div className="workspace__qa">
          <p className="workspace__meta">
            <span className="workspace__chip">{turnNumber}</span> from your notes ·{' '}
            {item.answer.strength ?? 'partial'} · {basisLabel(item.answer)}
          </p>
          <p className="workspace__question">{firstSentence(item.turn.question, 120)}</p>
          {answerExcerpts(interview, item.answer).map((excerpt) => (
            <div key={excerpt.id} className="workspace__note">
              <a className="answer__note-source" href={obsidianLink(excerpt)} title="Open in Obsidian">
                {excerpt.path.replace(/\.md$/, '')}
                {excerpt.heading.length > 0 ? ` › ${excerpt.heading.join(' › ')}` : ''}
              </a>
              <p className="workspace__answer">{excerpt.text}</p>
            </div>
          ))}
        </div>
      );
    case 'diagram':
      return (
        <div className="workspace__diagram">
          <p className="workspace__meta">
            <span className="workspace__chip">{turnNumber}</span> {item.diagram.kind}
            {item.diagram.required ? ' · required' : ''}
          </p>
          <MermaidDiagram version={item.version} diagram={item.diagram} />
          <DiagramSteps steps={item.diagram.steps} />
        </div>
      );
    case 'code':
      return (
        <div className="workspace__code">
          <p className="workspace__meta">
            <span className="workspace__chip">{turnNumber}</span> {item.artifact.language}
            {item.artifact.title ? ` · ${item.artifact.title}` : ''}
            <button
              type="button"
              className="live-switch workspace__copy"
              onClick={(event) => {
                event.stopPropagation();
                void navigator.clipboard.writeText(item.artifact.code);
              }}
            >
              copy
            </button>
            <ExplainCodeButton language={item.artifact.language} code={item.artifact.code} />
          </p>
          {item.artifact.notes ? <p className="workspace__answer">{item.artifact.notes}</p> : null}
          <pre className="workspace__pre">
            <code>{item.artifact.code}</code>
          </pre>
        </div>
      );
    case 'screen': {
      const turn = interview.turns.find((candidate) => candidate.turnId === item.turnId);
      return (
        <div className="workspace__screen">
          <p className="workspace__meta">
            <span className="workspace__chip">{turnNumber}</span> joined
            {turn ? ` “${firstSentence(turn.question, 80)}”` : ''}
            {item.attachment.isNewTask ? ' · new task' : ''}
          </p>
          {item.attachment.thumbnail ? (
            <img className="workspace__thumb" src={item.attachment.thumbnail} alt="What was shown" />
          ) : null}
          <p className="workspace__answer">{item.attachment.summary}</p>
        </div>
      );
    }
  }
}
