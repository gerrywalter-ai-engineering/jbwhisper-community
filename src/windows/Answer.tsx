/**
 * Answer overlay — the answers, as they are written.
 *
 * Someone reads this aloud in an interview while the other person is waiting,
 * so the priorities are unusual:
 *
 * * **The first clause matters more than the last.** Text appears as it
 *   streams. Waiting for a complete answer would put the reader a sentence
 *   behind the conversation.
 * * **Grounding is stated, not implied.** A badge says whether anything in the
 *   candidate's own notes backs a personal claim. Reading out an ungrounded
 *   anecdote as if it were remembered is the failure this whole application is
 *   built to avoid, and the reader is the last line of defence.
 * * **A failure is shown.** A blank overlay reads as "still thinking", which is
 *   the worst possible thing to believe while somebody waits for you to speak.
 * * **A second question does not erase the first.** Interviewers ask again
 *   before you have answered, and a panel does it constantly. Each answer keeps
 *   its own block, stacked oldest to newest and scrollable, so the one being
 *   read aloud is not replaced mid-sentence by the one that just arrived.
 *
 * Versions still do the work of keeping things honest: a fragment belongs to
 * exactly one block, so two overlapping generations can never be spliced into
 * one paragraph. An answer that was superseded before it finished says so,
 * because a sentence frozen mid-word otherwise looks like one still being
 * written.
 */

import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type CSSProperties,
  type JSX,
  type RefObject,
} from 'react';
import { emit, listen } from '@tauri-apps/api/event';

import { DiagramSteps } from '../components/DiagramSteps';
import { DiagramThumbnail, MermaidDiagram } from '../components/MermaidDiagram';
import { PinButton } from '../components/PinButton';
import { ResizeHandles } from '../components/ResizeHandles';
import {
  ANSWER_DELTA_EVENT,
  ANSWER_DIAGRAM_EVENT,
  ANSWER_DONE_EVENT,
  ANSWER_ERROR_EVENT,
  ANSWER_STARTED_EVENT,
  CONVERSATION_CLEARED_EVENT,
  RUN_RESTORED_EVENT,
  ANSWER_LANGUAGE_EVENT,
  ANSWER_SPOKEN_EVENT,
  STT_FINAL_EVENT,
  STT_PARTIAL_EVENT,
  WORKSPACE_SELECT_EVENT,
  api,
} from '../lib/ipc';
import { useInterview } from '../lib/useInterview';
import { alignTail, markParts, microphoneProgress, pacedWords } from '../lib/spoken';
import type { WorkspaceSelect } from '../lib/workspace';
import type { InterviewState } from '@mirror/protocol';
import { Attachments, CodeCards, LivePart, TurnHeader, turnFor } from './answer/TurnParts';
import {
  diagramKey,
  isExpanded,
  overviewEntries,
  pruneChoices,
  shownDiagram,
  toggleExpanded,
  type ExpandChoices,
} from '../lib/diagramOverview';
import { useOverlaySettings } from '../lib/overlay';
import {
  answerModeLabel,
  answerVariant,
  type AnswerDelta,
  type AnswerDone,
  type AnswerError,
  type AnswerStarted,
  displayModel,
} from '../lib/types';
// The answer-block lifecycle is decided in the shared package, so the Android
// mirror applies the same rules — which asymmetry belongs to which variant, and
// what may create a block — rather than a second implementation of them.
import {
  onDelta,
  onDiagram,
  onDone,
  onError,
  onStarted,
  isFirstVisibleText,
  railTone,
  scrollTargetFor,
  setView as setBlockView,
  splitFences,
  type AnswerBlock,
  type AnswerView,
  type DiagramInput,
} from '@mirror/protocol';

type AnswerLanguage = 'auto' | 'en' | 'de';
const LANGUAGE_ORDER: AnswerLanguage[] = ['auto', 'en', 'de'];
const LANGUAGE_LABEL: Record<AnswerLanguage, string> = { auto: 'Auto', en: 'EN', de: 'DE' };
const LANGUAGE_TITLE: Record<AnswerLanguage, string> = {
  auto: 'Answer language: follows the question (click for English)',
  en: 'Answer language: English (click for German)',
  de: 'Antwortsprache: Deutsch (click for Auto)',
};

/**
 * The answer language, in the answer window's header: Auto follows the
 * question; EN or DE answers — written and spoken — in that language. Every
 * running voice is told at once.
 */
function LanguageSwitch(): JSX.Element {
  const [language, setLanguage] = useState<AnswerLanguage>('auto');
  useEffect(() => {
    void api
      .answerLanguage()
      .then((stored) => setLanguage((stored as AnswerLanguage) ?? 'auto'))
      .catch(() => {});
    const stop = listen<string>(ANSWER_LANGUAGE_EVENT, (event) => setLanguage(event.payload as AnswerLanguage));
    return () => {
      void stop.then((unlisten) => unlisten());
    };
  }, []);
  const next = useCallback(() => {
    const following: AnswerLanguage =
      LANGUAGE_ORDER[(LANGUAGE_ORDER.indexOf(language) + 1) % LANGUAGE_ORDER.length] ?? 'auto';
    setLanguage(following);
    void api.setAnswerLanguage(following).catch(() => setLanguage(language));
  }, [language]);
  return (
    <button
      type="button"
      className={`answer__language ${language !== 'auto' ? 'answer__language--set' : ''}`}
      onClick={next}
      title={LANGUAGE_TITLE[language]}
      aria-label={LANGUAGE_TITLE[language]}
    >
      <svg viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" strokeWidth={2} strokeLinecap="round" aria-hidden="true">
        <circle cx="12" cy="12" r="9" />
        <path d="M3 12h18M12 3a14 14 0 0 1 0 18M12 3a14 14 0 0 0 0 18" />
      </svg>
      {LANGUAGE_LABEL[language]}
    </button>
  );
}

/** Answer blocks rebuilt from an interview record (Undo of a Clear). */
function blocksFromRecord(record: InterviewState): AnswerBlock[] {
  let blocks: AnswerBlock[] = [];
  for (const turn of record.turns) {
    for (const answer of turn.answers) {
      const text = [answer.text.trim(), answer.liveText.trim()].filter(Boolean).join('\n\n');
      if (answer.state !== 'done' || text === '') continue;
      blocks = onStarted(blocks, {
        version: answer.version,
        variant: 'original',
        question: turn.question,
        answerMode: answer.mode as AnswerStarted['answerMode'],
        grounded: answer.basis === 'grounded',
        model: answer.model,
      });
      blocks = onDone(blocks, { version: answer.version, variant: 'original', text, totalMs: answer.totalMs });
    }
  }
  return blocks;
}

export function Answer(): JSX.Element {
  const settings = useOverlaySettings('answer');
  const [hovering, setHovering] = useState(false);
  const [answers, setAnswers] = useState<AnswerBlock[]>([]);
  // The reader's explicit open/closed choices for the full diagram under each
  // question, by picture. Absent means "open only if it is the latest".
  const [diagramChoices, setDiagramChoices] = useState<ExpandChoices>(() => new Map());
  // The interview record: turns, notes, basis, code, screens.
  const interview = useInterview();
  // Versions written in two parts. Their live fragments belong under their
  // own label, not in the block's text.
  const twoPart = useRef(new Set<number>());
  const [selectedTurn, setSelectedTurn] = useState<number | null>(null);
  // How many words Agent 02 has spoken into each answer, for the marking.
  const [spoken, setSpoken] = useState<Record<number, number>>({});
  // The answers as last rendered, for placing the marker from an event.
  const answersRef = useRef<AnswerBlock[]>([]);
  answersRef.current = answers;
  // The answer Agent 02 is speaking now; the view goes to it unless the
  // reader touched this window in the last eight seconds.
  const [speaking, setSpeaking] = useState<number | null>(null);
  const lastTouch = useRef<number | null>(null);
  // When Agent 02 began each answer, and how many words it has received; the
  // marker is paced from these (see `pacedWords`).
  const speakStart = useRef<Record<number, number>>({});
  const received = useRef<Record<number, number>>({});
  const [, setTick] = useState(0);
  useEffect(() => {
    const stop = listen<{ version: number; words: number; tail?: string }>(
      ANSWER_SPOKEN_EVENT,
      (event) => {
        const { version, words, tail } = event.payload;
        if (speakStart.current[version] === undefined) speakStart.current[version] = Date.now();
        // Placed by what Agent 02 said, found in the answer's text; the word
        // count only when those words are not there (a paraphrase).
        const text = answersRef.current.find((answer) => answer.version === version)?.text ?? '';
        received.current[version] = alignTail(splitFences(text), tail, words) ?? words;
        setSpeaking(version);
      },
    );
    return () => {
      void stop.then((unlisten) => unlisten());
    };
  }, []);

  // The candidate answering on the microphone: the same marker, placed by
  // what they have said since the newest answer appeared (spec §2B). Words
  // that are not in the answer — a question asked on the microphone, small
  // talk — are never found, so they never move it.
  const micAnswer = useRef<{ version: number; said: string; live: string } | null>(null);
  useEffect(() => {
    const follow = (text: string, committed: boolean): void => {
      const newest = answersRef.current.at(-1);
      if (!newest || newest.text.trim() === '') return;
      if (micAnswer.current?.version !== newest.version) {
        micAnswer.current = { version: newest.version, said: '', live: '' };
      }
      const current = micAnswer.current;
      if (committed) {
        current.said = `${current.said} ${text}`.trim();
        current.live = '';
      } else {
        current.live = text;
      }
      const at = microphoneProgress(splitFences(newest.text), `${current.said} ${current.live}`);
      if (at === null) return;
      const version = newest.version;
      if (speakStart.current[version] === undefined) speakStart.current[version] = Date.now();
      received.current[version] = Math.max(received.current[version] ?? 0, at);
      setSpeaking(version);
    };
    const subscriptions = [
      listen<{ source: string; text: string }>(STT_FINAL_EVENT, (event) => {
        if (event.payload.source === 'microphone') follow(event.payload.text, true);
      }),
      listen<{ source: string; text: string }>(STT_PARTIAL_EVENT, (event) => {
        if (event.payload.source === 'microphone') follow(event.payload.text, false);
      }),
    ];
    return () => {
      for (const subscription of subscriptions) void subscription.then((unlisten) => unlisten());
    };
  }, []);

  useEffect(() => {
    const subscriptions = [
      listen<AnswerStarted>(ANSWER_STARTED_EVENT, (event) => {
        const started = event.payload;
        if (started.basis === 'grounded' && answerVariant(started.variant) === 'original') {
          twoPart.current.add(started.version);
        }
        setAnswers((previous) =>
          onStarted(previous, {
            version: started.version,
            variant: answerVariant(started.variant),
            question: started.question,
            answerMode: started.answerMode,
            grounded: started.grounded,
            model: started.model,
          }),
        );
      }),

      listen<AnswerDelta>(ANSWER_DELTA_EVENT, (event) => {
        if (event.payload.part === 'live' && twoPart.current.has(event.payload.version)) return;
        const delta = {
          version: event.payload.version,
          variant: answerVariant(event.payload.variant),
          text: event.payload.text,
        };
        setAnswers((previous) => {
          // The backend knows when it emitted this; only this window knows
          // when there was finally something to read.
          if (isFirstVisibleText(previous, delta)) {
            void api.recordVisibleAnswer(delta.version);
          }
          return onDelta(previous, delta);
        });
      }),

      listen<AnswerDone>(ANSWER_DONE_EVENT, (event) => {
        const done = event.payload;
        setAnswers((previous) =>
          onDone(previous, {
            version: done.version,
            variant: answerVariant(done.variant),
            text: done.text,
            totalMs: done.totalMs,
          }),
        );
      }),

      listen<AnswerError>(ANSWER_ERROR_EVENT, (event) => {
        const failure = event.payload;
        setAnswers((previous) =>
          onError(previous, {
            version: failure.version,
            variant: answerVariant(failure.variant),
            message: failure.message,
          }),
        );
      }),

      // Arrives well after the answer it belongs to, or never. The reducer
      // drops one whose answer has already scrolled off, so there is nothing
      // to check here.
      listen<DiagramInput>(ANSWER_DIAGRAM_EVENT, (event) => {
        const diagram = event.payload;
        setAnswers((previous) => onDiagram(previous, diagram));
      }),

      // Cleared from the main window. The answers are gone from the screen
      // only -- every note already written to the vault stays where it is.
      listen(CONVERSATION_CLEARED_EVENT, () => {
        setAnswers([]);
        setDiagramChoices(new Map());
      }),

      // Undo of a Clear: the answers come back from the restored record.
      listen<InterviewState>(RUN_RESTORED_EVENT, (event) => {
        setAnswers(blocksFromRecord(event.payload));
        setDiagramChoices(new Map());
      }),
    ];

    return () => {
      for (const subscription of subscriptions) {
        void subscription.then((unlisten) => {
          unlisten();
        });
      }
    };
  }, []);

  const toggleLock = useCallback(() => {
    if (!settings) return;
    void api.setOverlayLocked('answer', !settings.locked);
  }, [settings]);

  const hide = useCallback(() => {
    void api.setOverlayVisible('answer', false);
  }, []);

  const clear = useCallback(() => {
    setAnswers([]);
    setDiagramChoices(new Map());
  }, []);

  const setAnswerView = useCallback((version: number, view: AnswerView) => {
    setAnswers((previous) => setBlockView(previous, version, view));
  }, []);

  const locked = settings?.locked ?? false;
  const newest = answers.at(-1) ?? null;
  const writing = answers.some((answer) => !answer.done);
  // Advance the marker at speaking pace while an answer is being spoken.
  useEffect(() => {
    if (speaking === null) return;
    const timer = window.setInterval(() => {
      const start = speakStart.current[speaking];
      const words = received.current[speaking] ?? 0;
      if (start === undefined) return;
      const paced = pacedWords(words, start, Date.now());
      setSpoken((previous) => (previous[speaking] === paced ? previous : { ...previous, [speaking]: paced }));
      setTick((tick) => tick + 1);
    }, 200);
    return () => window.clearInterval(timer);
  }, [speaking]);

  const navigation = useAnswerNavigation(answers, writing);
  const { jumpTo } = navigation;

  useEffect(() => {
    if (speaking === null) return;
    if (lastTouch.current !== null && Date.now() - lastTouch.current < 8_000) return;
    const index = answers.findIndex((block) => block.version === speaking);
    if (index >= 0) jumpTo(index);
    // Once per answer: following the words inside it would fight the reader.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [speaking]);

  // A turn chosen in the upper overlay scrolls this one to it.
  useEffect(() => {
    const stop = listen<WorkspaceSelect>(WORKSPACE_SELECT_EVENT, (event) => {
      if (event.payload.from === 'answer') return;
      const turnId = event.payload.turnId;
      setSelectedTurn(turnId);
      const index = answers.findIndex((block) => turnFor(interview, block.version)?.turn.turnId === turnId);
      if (index >= 0) jumpTo(index);
    });
    return () => {
      void stop.then((unlisten) => unlisten());
    };
  }, [answers, interview, jumpTo]);
  // One answer needs no map of itself.
  const railed = answers.length > 1;

  const diagrams = useMemo(() => overviewEntries(answers), [answers]);
  const latestDiagram = diagrams.at(-1) ?? null;
  const latestKey = latestDiagram?.key ?? null;

  // Choices for pictures that left the stack (trimmed, restarted, cleared) are
  // forgotten; same instance back when nothing changed, so this is free.
  useEffect(() => {
    setDiagramChoices((previous) => pruneChoices(previous, answers));
  }, [answers]);

  const toggleDiagram = useCallback(
    (key: string) => {
      setDiagramChoices((previous) => toggleExpanded(previous, key, latestKey));
    },
    [latestKey],
  );

  return (
    <div
      className="overlay overlay--answer"
      style={{ opacity: settings?.opacity ?? 0.92 }}
      onPointerEnter={() => setHovering(true)}
      onPointerLeave={() => setHovering(false)}
      onPointerDown={() => {
        lastTouch.current = Date.now();
      }}
      onWheel={() => {
        lastTouch.current = Date.now();
      }}
    >
      <div className="overlay__glass overlay__glass--column">
        <header className="answer__header" data-tauri-drag-region>
          <span className="answer__mode">
            {newest
              ? newest.error || newest.answerMode === null
                ? 'failed'
                : answerModeLabel(newest.answerMode)
              : 'idle'}
          </span>

          {newest && !newest.error && turnFor(interview, newest.version) ? (
            <span
              className={`answer__grounded ${turnFor(interview, newest.version)!.answer.basis === 'grounded' ? 'answer__grounded--yes' : ''}`}
            >
              {basisWords(interview, newest.version)}
            </span>
          ) : newest && !newest.error ? (
            <span
              className={`answer__grounded ${newest.grounded ? 'answer__grounded--yes' : ''}`}
              title={
                newest.grounded
                  ? 'Something in your notes backs this up'
                  : 'Nothing in your notes backs this up — do not present it as remembered'
              }
            >
              {newest.grounded ? 'grounded' : 'not grounded'}
            </span>
          ) : null}

          {/* Only worth saying while more than one is on screen: it tells the
              reader there is something above the block they are looking at. */}
          {railed ? (
            <span
              className="answer__count"
              title="Which answer you are reading, of the answers on screen"
            >
              {navigation.active + 1}/{answers.length}
            </span>
          ) : null}

          <span className="answer__spacer" data-tauri-drag-region />

          {newest?.done && newest.totalMs !== null ? (
            <span className="answer__timing mono">{newest.totalMs} ms</span>
          ) : null}

          <LanguageSwitch />

          {hovering && !locked ? (
            <div className="overlay__controls overlay__controls--inline">
              <PinButton overlay="answer" />
              {answers.length > 0 ? (
                <button type="button" className="overlay__button" onClick={clear} title="Clear">
                  clear
                </button>
              ) : null}
              <button type="button" className="overlay__button" onClick={toggleLock} title="Lock (click-through)">
                lock
              </button>
              <button type="button" className="overlay__button" onClick={hide} title="Hide">
                hide
              </button>
            </div>
          ) : null}
        </header>


        <Body
          answers={answers}
          railed={railed}
          container={navigation.container}
          registerEntry={navigation.registerEntry}
          onScroll={navigation.onScroll}
          onView={setAnswerView}
          diagramChoices={diagramChoices}
          latestDiagramKey={latestKey}
          onToggleDiagram={toggleDiagram}
          interview={interview}
          spoken={spoken}
          twoPart={twoPart.current}
          selectedTurn={selectedTurn}
          onSelectTurn={(turnId) => {
            setSelectedTurn(turnId);
            const payload: WorkspaceSelect = { turnId, from: 'answer' };
            void emit(WORKSPACE_SELECT_EVENT, payload);
          }}
          // Only while the pointer is here and the window is not click-through.
          // This overlay sits over a video call for an hour at a time; a button
          // that is always drawn is an hour of clutter for one press.
          showActions={hovering && !locked}
        />
      </div>

      {/* Outside the glass, which clips its own content: the rail sits against
          the window edge and stays reachable however far the stack scrolls. */}
      {railed && !locked ? (
        <Rail answers={answers} active={navigation.active} onJump={navigation.jumpTo} />
      ) : null}

      {locked ? null : <ResizeHandles />}
    </div>
  );
}

/**
 * Scrolling the stack, and knowing which answer is being read.
 *
 * Owns the scroll container and one ref per answer, so the rail can jump to a
 * block and say which one you are on. Kept out of `Body` because the rail is
 * drawn outside the glass and the two have to share it.
 */
function useAnswerNavigation(answers: AnswerBlock[], writing: boolean) {
  const container = useRef<HTMLDivElement | null>(null);
  const entries = useRef<(HTMLElement | null)[]>([]);
  const following = useRef(true);
  const [active, setActive] = useState(0);

  const registerEntry = useCallback((index: number, node: HTMLElement | null) => {
    entries.current[index] = node;
  }, []);

  /**
   * Which block the reader is on: the last one whose top has passed a reading
   * line a third of the way down. Measured from `offsetTop` rather than a rect
   * per element, so a scroll event costs a few subtractions and forces no
   * layout of its own.
   */
  const onScroll = useCallback(() => {
    const element = container.current;
    if (!element) return;
    const distance = element.scrollHeight - element.scrollTop - element.clientHeight;
    following.current = distance < 48;

    const line = element.scrollTop + element.clientHeight / 3;
    let current = 0;
    for (let index = 0; index < entries.current.length; index += 1) {
      const entry = entries.current[index];
      if (entry && entry.offsetTop <= line) current = index;
    }
    setActive((previous) => (previous === current ? previous : current));
  }, []);

  /**
   * Jump to one answer. Instant rather than smoothed: this is pressed while
   * somebody is talking, and a 300ms glide is 300ms of not reading.
   */
  const jumpTo = useCallback((index: number) => {
    const element = container.current;
    const entry = entries.current[index];
    if (!element || !entry) return;
    // Jumping is a decision to stop following the newest text. Without this the
    // next delta drags the reader straight back down.
    following.current = false;
    element.scrollTop = scrollTargetFor(entry.offsetTop, entry.offsetHeight, element.clientHeight);
    setActive(index);
  }, []);

  useEffect(() => {
    entries.current.length = answers.length;
    // The stack is trimmed at KEPT, so an index can outlive the answer it
    // pointed at. Clamping keeps the highlight on a marker that exists; the
    // next scroll event puts it back on the right one.
    setActive((previous) => Math.min(previous, Math.max(0, answers.length - 1)));
    if (!writing || !following.current) return;
    const element = container.current;
    if (element) element.scrollTop = element.scrollHeight;
  }, [answers, writing]);

  return { container, registerEntry, onScroll, jumpTo, active };
}

/**
 * The markers, drawn outside the panel.
 *
 * One per answer in the stack's own order, so the rail reads as a map of the
 * thing beside it rather than a list with an order of its own.
 */
function Rail({
  answers,
  active,
  onJump,
}: {
  answers: AnswerBlock[];
  active: number;
  onJump: (index: number) => void;
}): JSX.Element {
  return (
    <nav className="answer__rail" aria-label="Answers on screen">
      {answers.map((answer, index) => {
        const state = answer.error
          ? 'answer__marker--failed'
          : answer.superseded
            ? 'answer__marker--cut'
            : answer.done
              ? ''
              : 'answer__marker--writing';
        return (
          <button
            key={answer.version}
            type="button"
            className={[
              'answer__marker',
              state,
              index === active ? 'answer__marker--on' : '',
            ]
              .filter(Boolean)
              .join(' ')}
            style={
              { '--tone': railTone(answers.length - 1 - index, answers.length) } as CSSProperties
            }
            onClick={() => onJump(index)}
            aria-current={index === active}
            title={answer.error ? `Failed: ${answer.error}` : answer.question || `Answer ${index + 1}`}
          >
            <span className="answer__marker-number">{index + 1}</span>
          </button>
        );
      })}
    </nav>
  );
}

/**
 * The answers themselves, oldest at the top.
 *
 * Follows the newest text only while something is still being written, and only
 * when the reader has not scrolled away. Yanking somebody back to the bottom
 * while they re-read an earlier answer would be worse than not following at
 * all — and with several answers on screen, re-reading an earlier one is
 * exactly what this view is for.
 */
function Body({
  answers,
  railed,
  container,
  registerEntry,
  onScroll,
  onView,
  diagramChoices,
  latestDiagramKey,
  onToggleDiagram,
  showActions,
  interview,
  spoken,
  twoPart,
  selectedTurn,
  onSelectTurn,
}: {
  interview: InterviewState;
  spoken: Record<number, number>;
  twoPart: Set<number>;
  selectedTurn: number | null;
  onSelectTurn: (turnId: number) => void;
  answers: AnswerBlock[];
  railed: boolean;
  container: RefObject<HTMLDivElement | null>;
  registerEntry: (index: number, node: HTMLElement | null) => void;
  onScroll: () => void;
  onView: (version: number, view: AnswerView) => void;
  diagramChoices: ExpandChoices;
  latestDiagramKey: string | null;
  onToggleDiagram: (key: string) => void;
  showActions: boolean;
}): JSX.Element {
  if (answers.length === 0) {
    return (
      <div className="answer__body">
        <p className="answer__placeholder">
          No answer yet. When a question is recognised, the answer streams here as
          it is written.
        </p>
      </div>
    );
  }

  return (
    <div
      className={`answer__body ${railed ? 'answer__body--railed' : ''}`}
      ref={container}
      onScroll={onScroll}
    >
      {answers.map((answer, index) => {
        const diagram = shownDiagram(answer);
        const pictureKey = diagram ? diagramKey(answer.version, diagram) : null;
        const pictureOpen =
          pictureKey !== null && isExpanded(diagramChoices, pictureKey, latestDiagramKey);
        const record = turnFor(interview, answer.version);
        return (
        <article
          key={answer.version}
          ref={(node) => registerEntry(index, node)}
          className={[
            'answer__entry',
            // The newest block is the one being read aloud. Everything above it
            // is reference, and says so by receding rather than by being
            // hidden — an interviewer who asks again before you have answered
            // is the case this stack exists for.
            index === answers.length - 1 ? 'answer__entry--current' : 'answer__entry--earlier',
            answer.error
              ? 'answer__entry--failed'
              : answer.superseded
                ? 'answer__entry--cut'
                : answer.done
                  ? 'answer__entry--done'
                  : 'answer__entry--writing',
          ].join(' ')}
        >
          {answer.error ? (
            <>
              {/* The question is shown on a failure too. Knowing which question
                  went unanswered is the whole of what the reader can act on,
                  and a failure block without one is a red box about nothing. */}
              {answer.question ? (
                <h1 className="answer__question">{answer.question}</h1>
              ) : null}
              <p className="answer__failure">
                <strong>No answer.</strong> {answer.error}
              </p>
              <p className="answer__placeholder">
                Nothing is being shown rather than something invented. Say what
                you actually know.
              </p>
            </>
          ) : (
            <>
              {record ? (
                <TurnHeader
                  turn={record.turn}
                  answer={record.answer}
                  selected={record.turn.turnId === selectedTurn}
                  onSelect={() => onSelectTurn(record.turn.turnId)}
                />
              ) : null}
              <div className="answer__title">
                {/* An h1, and the loudest thing in the block. The reader's eye
                    goes here first to find *which* answer they are looking at,
                    and with several stacked that is the only way to tell them
                    apart at a glance mid-interview. */}
                {answer.question ? (
                  <h1 className="answer__question">{answer.question}</h1>
                ) : null}
                {/* The diagram lives in the question field: a thumbnail beside
                    the question, the full picture under it when opened. It is
                    of the system the question was about, so it belongs to the
                    question rather than to either variant of the answer — the
                    grounded review rewrites the words, not the architecture. */}
                {diagram && pictureKey ? (
                  <button
                    type="button"
                    className={`answer__thumb-button ${pictureOpen ? 'answer__thumb-button--on' : ''}`}
                    onClick={() => onToggleDiagram(pictureKey)}
                    aria-expanded={pictureOpen}
                    title={pictureOpen ? 'Hide the diagram' : 'Show the diagram'}
                  >
                    <DiagramThumbnail version={answer.version} diagram={diagram} size="small" />
                  </button>
                ) : null}
                <VariantSelector answer={answer} onView={onView} />
              </div>
              {diagram && pictureOpen ? (
                <>
                  <MermaidDiagram version={answer.version} diagram={diagram} />
                  <DiagramSteps steps={record?.answer.diagram?.steps} />
                </>
              ) : null}
              {record && record.answer.basis === 'grounded' && record.answer.evidence.length > 0 ? (
                <p className="answer__part-label">say it this way · {basisLabelShort(record.answer.evidence.length)}</p>
              ) : null}
              <AnswerSections answer={answer} spokenWords={spoken[answer.version]} />
              {record && twoPart.has(answer.version) ? <LivePart answer={record.answer} /> : null}
              {record ? <CodeCards answer={record.answer} /> : null}
              {record ? <Attachments turn={record.turn} /> : null}
              {answer.superseded ? (
                <p className="answer__superseded">
                  Cut off — a newer question arrived while this was being written.
                </p>
              ) : null}
              {showActions ? <SoundsLikeMe answer={answer} /> : null}
            </>
          )}
        </article>
        );
      })}
    </div>
  );
}

function VariantSelector({
  answer,
  onView,
}: {
  answer: AnswerBlock;
  onView: (version: number, view: AnswerView) => void;
}): JSX.Element {
  const groundedKnown = hasGroundedReview(answer);
  return (
    <div className="answer__variant-selector" role="group" aria-label="Answer grounding">
      <button
        type="button"
        className={`answer__variant-button ${answer.view === 'original' ? 'answer__variant-button--on' : ''}`}
        onClick={() => onView(answer.version, 'original')}
      >
        original
      </button>
      <button
        type="button"
        className={`answer__variant-button ${answer.view === 'grounded' ? 'answer__variant-button--on' : ''}`}
        onClick={() => onView(answer.version, 'grounded')}
        disabled={!groundedKnown}
        title={
          groundedKnown
            ? 'Show answer from candidate notes'
            : 'Grounded review has not produced an answer'
        }
      >
        grounded
      </button>
      <button
        type="button"
        className={`answer__variant-button ${answer.view === 'both' ? 'answer__variant-button--on' : ''}`}
        onClick={() => onView(answer.version, 'both')}
        disabled={!groundedKnown}
      >
        both
      </button>
    </div>
  );
}

/**
 * "Sounds like me" — keep this answer's phrasing as a model of how you talk.
 *
 * The only route by which anything this application wrote reaches the voice
 * profile, and it needs a finger on it. Everything else the profile learns from
 * is something the candidate actually said; this is text a model produced that
 * happened to land in their register.
 *
 * It is style and nothing else. Nothing is written to the vault, nothing is
 * indexed, and this answer cannot ground a personal claim in a later interview
 * as a result of being approved here — agreeing that something *sounded* like
 * you is not agreeing that it happened. The backend stores it under the weakest
 * source it has, so a profile built mostly from these says it is unsure rather
 * than quietly becoming a model's voice wearing your name.
 */
function SoundsLikeMe({ answer }: { answer: AnswerBlock }): JSX.Element | null {
  const [state, setState] = useState<'idle' | 'saving' | 'kept' | 'refused'>('idle');
  // The text on screen, which is the text being approved: if the grounded
  // review replaced the wording, that is the wording somebody is looking at.
  const text = answer.view === 'grounded' && answer.groundedText ? answer.groundedText : answer.text;
  const finished = answer.done && !answer.error && !answer.superseded && text.trim().length > 0;

  const keep = useCallback(() => {
    setState('saving');
    void api
      .approveVoiceSample(answer.question, text)
      .then(() => setState('kept'))
      // Refused rather than failed: an answer too short to show a shape is the
      // ordinary case, and it is not an error worth a banner over an interview.
      .catch(() => setState('refused'));
  }, [answer.question, text]);

  if (!finished) return null;

  return (
    <div className="answer__actions">
      <button
        type="button"
        className="overlay__button"
        onClick={keep}
        disabled={state !== 'idle'}
        title="Keep this wording as an example of how you speak. Style only — it is not stored as something you did."
      >
        {state === 'kept'
          ? 'kept as your voice'
          : state === 'refused'
            ? 'too short to learn from'
            : state === 'saving'
              ? 'keeping…'
              : 'sounds like me'}
      </button>
    </div>
  );
}

function AnswerSections({
  answer,
  spokenWords,
}: {
  answer: AnswerBlock;
  spokenWords?: number | undefined;
}): JSX.Element {
  const groundedKnown = hasGroundedReview(answer);
  const showOriginal = answer.view === 'original' || answer.view === 'both' || !groundedKnown;
  const showGrounded = groundedKnown && (answer.view === 'grounded' || answer.view === 'both');

  return (
    <div
      className={`answer__sections ${showOriginal && showGrounded ? 'answer__sections--compare' : ''}`}
    >
      {showOriginal ? (
        <AnswerSection
          label="Original"
          tone={answer.grounded ? 'grounded' : 'not grounded'}
          text={answer.text}
          done={answer.done}
          model={answer.model}
          totalMs={answer.totalMs}
          cursor={!answer.done && !answer.superseded}
          spokenWords={spokenWords}
        />
      ) : null}
      {showGrounded ? (
        <AnswerSection
          label="Grounded"
          tone={answer.groundedError ? 'unavailable' : 'grounded'}
          text={answer.groundedText}
          done={answer.groundedDone}
          model={answer.groundedModel}
          totalMs={answer.groundedTotalMs}
          error={answer.groundedError}
          cursor={!answer.groundedDone && !answer.groundedError}
        />
      ) : null}
    </div>
  );
}

function AnswerSection({
  label,
  tone,
  text,
  done,
  model,
  totalMs,
  cursor,
  error,
  spokenWords,
}: {
  spokenWords?: number | undefined;
  label: string;
  tone: string;
  text: string;
  done: boolean;
  model: string;
  totalMs: number | null;
  cursor: boolean;
  error?: string | null;
}): JSX.Element {
  return (
    <section className="answer__section">
      <div className="answer__section-header">
        <span className="answer__section-label">{label}</span>
        <span className={`answer__section-tone answer__section-tone--${tone.replace(' ', '-')}`}>
          {tone}
        </span>
      </div>
      {error ? (
        <p className="answer__grounded-error">{error}</p>
      ) : (
        <div className="answer__text">
          {(() => {
            // Where Agent 02 is: spoken words highlighted, the sentence it is
            // on now on a grey background. Display only; nothing scrolls.
            const parts = splitFences(text);
            // Paced to the voice upstream; here it only marks.
            const marks = markParts(parts, spokenWords);
            return parts.map((part, index) => {
              if (part.fenced) {
                return (
                  <pre className="answer__diagram" key={index}>
                    {part.text}
                  </pre>
                );
              }
              const mark = marks[index];
              if (!mark) return <span key={index}>{part.text}</span>;
              return (
                <span key={index}>
                  {mark.spoken ? <span className="answer__spoken">{mark.spoken}</span> : null}
                  {mark.now ? <span className="answer__now">{mark.now}</span> : null}
                  {mark.rest}
                </span>
              );
            });
          })()}
          {cursor ? <span className="answer__cursor" aria-hidden="true" /> : null}
          {!text && !done ? <span className="answer__placeholder">Checking notes...</span> : null}
        </div>
      )}
      {model ? (
        <p className="answer__model mono">
          {displayModel(model)}
          {totalMs !== null ? ` - ${totalMs} ms` : ''}
        </p>
      ) : null}
    </section>
  );
}

function hasGroundedReview(answer: AnswerBlock): boolean {
  return Boolean(answer.groundedModel || answer.groundedText || answer.groundedError);
}

/** The header badge, in words, from the record. */
function basisWords(interview: InterviewState, version: number): string {
  const record = turnFor(interview, version);
  if (!record) return '';
  const { answer } = record;
  return answer.basis === 'grounded'
    ? `grounded · ${answer.evidence.length} ${answer.evidence.length === 1 ? 'note' : 'notes'}`
    : 'live';
}

function basisLabelShort(notes: number): string {
  return `grounded · ${notes} ${notes === 1 ? 'note' : 'notes'}`;
}
