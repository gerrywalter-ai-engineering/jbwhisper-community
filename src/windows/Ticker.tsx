/**
 * Ticker overlay — live transcription, one line, with the conversation behind it.
 *
 * Shows whichever source spoke most recently. The interviewer (system audio)
 * and the candidate (microphone) are separate transcripts, so the badge says
 * which one is on screen rather than merging them into an ambiguous stream.
 *
 * Two things make it usable during a real conversation:
 *
 * * **The line follows the newest words.** A sentence longer than the window
 *   used to be cut off with an ellipsis, which hides exactly the part being
 *   spoken right now. It scrolls to the right edge instead.
 * * **Hovering the right edge opens the whole conversation**, scrolled to where
 *   things currently are — for the moment you realise you missed the sentence
 *   before last.
 *
 * When nothing is transcribing it says so plainly. It never shows stale text as
 * if it were current: a failed or reconnecting session clears the line, because
 * a sentence frozen mid-word looks exactly like a sentence still being spoken.
 */

import { LiveSeesIndicator } from '../components/LiveSeesIndicator';
import {
  useCallback,
  useEffect,
  useRef,
  useState,
  type ClipboardEvent as ReactClipboardEvent,
  type JSX,
} from 'react';
import { emit, listen } from '@tauri-apps/api/event';
import { getCurrentWebview } from '@tauri-apps/api/webview';
import { LogicalSize, getCurrentWindow } from '@tauri-apps/api/window';
import { open } from '@tauri-apps/plugin-dialog';

import { PinButton } from '../components/PinButton';
import { ResizeHandles } from '../components/ResizeHandles';
import {
  CONVERSATION_CLEARED_EVENT,
  CONVERSATION_STATE_EVENT,
  HOTKEY_TRIGGERED_EVENT,
  RUN_RESTORED_EVENT,
  STT_CLEARED_EVENT,
  RUN_IDLE_EVENT,
  STT_ATTRIBUTION_EVENT,
  STT_FINAL_EVENT,
  STT_PARTIAL_EVENT,
  STT_STATUS_EVENT,
  LIVE_TRANSCRIPT_EVENT,
  SESSION_TERMINATED_EVENT,
  WORKSPACE_SELECT_EVENT,
  api,
  describeError,
} from '../lib/ipc';
import { useOverlaySettings } from '../lib/overlay';
import { useInterview } from '../lib/useInterview';
import { Workspace } from './ticker/Workspace';
import { matchesSearch, onAgentTalk, recordConversation, turnForLine, type AgentLine, type WorkspaceSelect } from '../lib/workspace';
import type { InterviewState } from '@mirror/protocol';
import { formatIdle, type IdleRunNotice } from '../lib/runWatchdog';
import {
  PICKER_FILTERS,
  attachmentFromBlob,
  attachmentFromPath,
  attachmentFromText,
  askedNotice,
  attachmentLabel,
  buildAskRequest,
  clipboardImageName,
  decidePaste,
  type PendingAttachment,
} from '../lib/tickerAsk';
import {
  audioSourceLabel,
  transcriptAttributionLabel,
  type AskOutcome,
  type HotkeyTriggered,
  type SessionState,
  type SttStatusEvent,
  type TranscriptPartial,
  type TranscriptSegment,
  type VersionedState,
} from '../lib/types';
// What the ticker shows is decided in the shared package, so the Android
// mirror shows the same thing rather than a second implementation of it.
import {
  EMPTY_TICKER,
  onAttributionCorrection,
  onFinal,
  onPartial,
  onSessionState,
  onStatus,
  summarise,
  type Line,
  type Room,
  type TickerState,
} from '@mirror/protocol';

/** Height of the expanded panel, in logical pixels: tabs, switches, a slide. */
const EXPANDED_HEIGHT = 520;

export function Ticker(): JSX.Element {
  const settings = useOverlaySettings('ticker');
  const [hovering, setHovering] = useState(false);
  // Peeking (hover) and pinned open (click or Alt+W). Pinned stays open when
  // the pointer leaves, so nobody loses their place mid-interview.
  const [peeking, setPeeking] = useState(false);
  // Open by default, on the conversation: during an interview it is what
  // somebody wants to see without reaching for the arrow.
  const [pinnedOpen, setPinnedOpen] = useState(true);
  const expanded = peeking || pinnedOpen;
  const interview = useInterview();
  // The backend ended the session (Stop, a fatal error, or its watchdog):
  // say so, with the reason, where the person is looking.
  useEffect(() => {
    const stop = listen<{ message: string; clean: boolean; stillRunning: string[] }>(
      SESSION_TERMINATED_EVENT,
      (event) => {
        const { message, clean, stillRunning } = event.payload;
        setAskStatus({
          tone: clean ? 'info' : 'bad',
          text: clean ? `${message} Everything is stopped.` : `${message} Still running: ${stillRunning.join(', ')}.`,
        });
      },
    );
    return () => {
      void stop.then((unlisten) => unlisten());
    };
  }, []);
  // The agents' own conversation in a training duplex: Agent 01 asking,
  // Agent 02 answering, as they say it.
  const [agentTalk, setAgentTalk] = useState<AgentLine[]>([]);
  useEffect(() => {
    const stop = listen<{ speaker: string; text: string; mode?: string }>(LIVE_TRANSCRIPT_EVENT, (event) => {
      setAgentTalk((previous) => onAgentTalk(previous, event.payload));
    });
    return () => {
      void stop.then((unlisten) => unlisten());
    };
  }, []);
  const togglePinned = useCallback(() => {
    setPinnedOpen((open) => !open);
    setPeeking(false);
  }, []);
  const collapse = useCallback(() => {
    setPinnedOpen(false);
    setPeeking(false);
  }, []);
  // Alt+W opens and closes the workspace even while it is collapsed.
  useEffect(() => {
    const onKey = (event: KeyboardEvent): void => {
      if (!expanded && event.altKey && (event.key === 'w' || event.key === 'W')) {
        event.preventDefault();
        togglePinned();
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [expanded, togglePinned]);
  const [view, setView] = useState<TickerState>(EMPTY_TICKER);
  const { line, history, states, room } = view;
  // One status line for both ways of asking — the screenshot button and the
  // input — so what was read, and what blocked it, is said in words.
  const [askStatus, setAskStatus] = useState<AskStatus | null>(null);
  const noteAsked = useCallback((outcome: AskOutcome) => {
    setAskStatus({ tone: 'info', text: askedNotice(outcome) });
  }, []);
  const controls = useTickerControls(noteAsked);
  // Destructured because these two are stable and the object around them is
  // not: depending on the object tore every listener down and rebuilt it on
  // each render, and an event landing in one of those gaps is unheard.
  const { refresh: refreshControls, noteTranscriptionState } = controls;
  // A run left running with nothing happening. The main window's watchdog
  // decides; the ticker repeats it, because during an interview the ticker is
  // the window somebody is actually looking at.
  const [idleRun, setIdleRun] = useState<IdleRunNotice | null>(null);

  useEffect(() => {
    const subscription = listen<IdleRunNotice | null>(RUN_IDLE_EVENT, (event) => {
      setIdleRun(event.payload);
    });
    return () => {
      void subscription.then((unlisten) => unlisten());
    };
  }, []);

  useEffect(() => {
    const subscriptions = [
      // The partial is only the sentence currently being spoken. Showing it
      // alone meant every committed sentence vanished the instant the next one
      // began, so a reader following along lost whole clauses — the line was
      // never wrong, it was just missing most of what had been said.
      //
      // What is shown is the tail of the conversation: recently committed
      // sentences with the live one after them. The element scrolls to the
      // right, so the newest words stay in view and the older ones are still
      // there to scroll back to.
      listen<TranscriptPartial>(STT_PARTIAL_EVENT, (event) => {
        setView((previous) => onPartial(previous, event.payload));
      }),

      // A committed segment supersedes the partial it came from: it becomes
      // part of the settled tail, and the line waits for whatever is said next.
      listen<TranscriptSegment>(STT_FINAL_EVENT, (event) => {
        setView((previous) => onFinal(previous, event.payload));
      }),

      listen<TranscriptSegment>(STT_ATTRIBUTION_EVENT, (event) => {
        setView((previous) => onAttributionCorrection(previous, event.payload));
      }),

      listen<SttStatusEvent>(STT_STATUS_EVENT, (event) => {
        // The fold also clears the line when this source's socket dies: half-
        // recognised words from a dead socket are not current.
        setView((previous) => onStatus(previous, event.payload));
        // The button follows the socket rather than a poll. Waiting up to five
        // seconds to show that listening started leaves somebody pressing it
        // again because nothing appeared to happen.
        noteTranscriptionState(event.payload.state);
      }),

      // The same three actions are reachable from the keyboard, the ticker, and
      // the main window. The buttons follow the backend rather than their own
      // memory of what they last did, or they would disagree with the hotkeys.
      listen<HotkeyTriggered>(HOTKEY_TRIGGERED_EVENT, () => {
        refreshControls();
      }),

      // Who is in the room. The transcript labels a *channel* — everything
      // played through the machine is one `interviewer` stream — so without
      // this the overlay cannot say that the person now speaking is not the
      // person who spoke a minute ago.
      // The header's Clear (and a discarded run): nothing of it stays here —
      // not the line, not its history, not the agents' talk.
      listen(STT_CLEARED_EVENT, () => {
        setView((previous) => ({ ...EMPTY_TICKER, room: previous.room }));
        setAgentTalk([]);
        setAskStatus(null);
      }),
      listen(CONVERSATION_CLEARED_EVENT, () => {
        setView((previous) => ({ ...EMPTY_TICKER, room: previous.room }));
        setAgentTalk([]);
        setAskStatus(null);
      }),
      // Undo of a Clear: the transcript is back in the store.
      listen(RUN_RESTORED_EVENT, () => {
        void api
          .recentTranscript(40)
          .then((segments) => {
            setView((previous) => segments.reduce((view, segment) => onFinal(view, segment), previous));
          })
          .catch(() => {
            // The next line said refreshes it anyway.
          });
      }),

      listen<VersionedState>(CONVERSATION_STATE_EVENT, (event) => {
        setView((previous) =>
          onSessionState(previous, {
            currentSpeaker: event.payload.current_speaker ?? null,
            interviewerCount: event.payload.interviewer_count,
          }),
        );
      }),
    ];

    return () => {
      for (const subscription of subscriptions) {
        void subscription.then((unlisten) => {
          unlisten();
        });
      }
    };
  }, [refreshControls, noteTranscriptionState]);

  const toggleLock = useCallback(() => {
    if (!settings) return;
    void api.setOverlayLocked('ticker', !settings.locked);
  }, [settings]);

  const hide = useCallback(() => {
    void api.setOverlayVisible('ticker', false);
  }, []);

  // The panel cannot overflow an OS window, so the window itself grows.
  useExpandingWindow(expanded);

  const locked = settings?.locked ?? false;
  const status = summarise(states);

  return (
    <div
      className={`overlay overlay--ticker ${expanded ? 'overlay--expanded' : ''}`}
      style={{ opacity: settings?.opacity ?? 0.92 }}
      onPointerEnter={() => setHovering(true)}
      onPointerLeave={() => {
        setHovering(false);
        setPeeking(false);
      }}
    >
      <div className="overlay__glass">
        <div className="ticker__row" data-tauri-drag-region>
          <span
            className={`ticker__source ${status.tone === 'bad' ? 'ticker__source--bad' : ''}`}
            data-tauri-drag-region
            title={
              room.interviewers > 1
                ? `${room.interviewers} interviewers have spoken`
                : undefined
            }
          >
            {line ? speakerLabel(line, room) : status.label}
          </span>

          {/* Only shown once a second voice has actually been heard. On an
              ordinary one-to-one interview it would be noise. */}
          {room.interviewers > 1 ? (
            <span
              className="ticker__room"
              title={`${room.interviewers} interviewers have spoken so far`}
            >
              ×{room.interviewers}
            </span>
          ) : null}

          <Controls controls={controls} />

          <AskBox
            status={
              controls.error ? { tone: 'bad', text: controls.error } : askStatus
            }
            onStatus={(status) => {
              controls.clearError();
              setAskStatus(status);
            }}
            onAsked={noteAsked}
          />

          {/* Whenever GPT-Live receives frames, it says so here (spec 02). */}
          <LiveSeesIndicator />

          {idleRun ? (
            <IdleRunNoticeLine notice={idleRun} onHandled={() => setIdleRun(null)} />
          ) : (
            <LiveLine text={line ? line.text : status.detail} live={line !== null} />
          )}

          {/* The right tenth. Hovering it opens the conversation; it is a
              region rather than a button because reaching for a small target
              is not something to ask of somebody mid-interview. */}
          <div
            className={`ticker__reveal ${expanded ? 'ticker__reveal--open' : ''}`}
            onPointerEnter={() => setPeeking(true)}
            onClick={togglePinned}
            role="button"
            aria-pressed={pinnedOpen}
            title={pinnedOpen ? 'Close the workspace (Alt+W)' : 'Open the workspace (click or Alt+W keeps it open)'}
            aria-label="Workspace"
          >
            <span aria-hidden="true">{expanded ? '⌄' : '⌃'}</span>
          </div>
        </div>

        {expanded ? (
          <Workspace
            interview={interview}
            conversation={<Conversation history={history} line={line} interview={interview} agentTalk={agentTalk} />}
            onCollapse={collapse}
            onToggle={togglePinned}
          />
        ) : null}

        {hovering && !locked ? (
          <div className="overlay__controls">
            <PinButton overlay="ticker" />
            <button type="button" className="overlay__button" onClick={toggleLock} title="Lock (click-through)">
              lock
            </button>
            <button type="button" className="overlay__button" onClick={hide} title="Hide">
              hide
            </button>
            <button
              type="button"
              className="overlay__button"
              onClick={() => void getCurrentWindow().startDragging()}
              title="Move"
            >
              move
            </button>
          </div>
        ) : null}
      </div>

      {locked ? null : <ResizeHandles />}
    </div>
  );
}

/**
 * The compact "still running" notice, in place of the live line.
 *
 * The same two choices as the dialog in the main window: stop everything, or
 * keep running for another idle window. Stop goes straight to the backend, so
 * it works even if the main window is minimised.
 */
function IdleRunNoticeLine({
  notice,
  onHandled,
}: {
  notice: IdleRunNotice;
  onHandled: () => void;
}): JSX.Element {
  const [busy, setBusy] = useState(false);
  const [failed, setFailed] = useState<string | null>(null);
  const detail = `${notice.running.join(' · ')} · nothing heard for ${formatIdle(notice.idleMs)}`;

  const stop = useCallback(() => {
    setBusy(true);
    setFailed(null);
    api
      .stopAllRuns()
      .then(onHandled)
      .catch((raw: unknown) => setFailed(describeError(raw)))
      .finally(() => setBusy(false));
  }, [onHandled]);

  const keep = useCallback(() => {
    onHandled();
    void api.snoozeIdleRun().catch(() => undefined);
  }, [onHandled]);

  return (
    <div className="ticker__idle" role="alert" title={failed ?? detail}>
      <span className="ticker__idle-text">
        <strong>{notice.title}</strong> — {failed ?? detail}
      </span>
      <button
        type="button"
        className="ticker__idle-button ticker__idle-button--stop"
        onClick={stop}
        disabled={busy}
      >
        {busy ? 'Stopping…' : 'Stop the run'}
      </button>
      <button type="button" className="ticker__idle-button" onClick={keep} disabled={busy}>
        Keep running
      </button>
    </div>
  );
}

/**
 * What to call whoever is speaking.
 *
 * `interviewer` is a channel: everything played through the machine arrives on
 * it, however many people are in the room. When understanding has worked out a
 * name or a role, that is what the reader needs to see — "Marcus" tells you the
 * engineer is asking, and `interviewer` does not. The candidate is always the
 * person using this application, so their own label never changes.
 */
function speakerLabel(line: Line, room: Room): string {
  if (line.speaker) return transcriptAttributionLabel(line);
  if (line.source !== 'system') return audioSourceLabel(line.source);
  return room.speaker ?? audioSourceLabel(line.source);
}

/**
 * The three controls, always visible.
 *
 * Deliberately not hidden behind a hover like `lock` and `hide` are. Those are
 * arrangement; these are the interview. Someone reaching for "stop listening"
 * because the conversation turned private cannot be asked to find the overlay
 * with a pointer first — which is also why each one has a global chord, shown
 * in its tooltip so the button teaches the shortcut that replaces it.
 */
function Controls({ controls }: { controls: TickerControls }): JSX.Element {
  return (
    <div className="ticker__controls">
      <ControlButton
        active={controls.capturing}
        onClick={controls.toggleCapture}
        busy={controls.busy}
        label={controls.capturing ? 'Stop listening' : 'Start listening'}
        chord={controls.chords.toggle_capture}
        glyph={controls.capturing ? '◼' : '▶'}
      />
      <ControlButton
        active={controls.understanding}
        onClick={controls.toggleUnderstanding}
        busy={controls.busy}
        label={controls.understanding ? 'Stop understanding' : 'Start understanding'}
        chord={controls.chords.toggle_understanding}
        glyph="◎"
      />
      <ControlButton
        active={controls.screenArmed}
        onClick={controls.captureScreen}
        busy={controls.busy}
        label={
          controls.busy
            ? 'Reading every screen…'
            : 'Read every screen and answer what is on them'
        }
        chord={controls.chords.capture_screen}
        glyph="▣"
      />
      {controls.error ? (
        <span className="ticker__control-error" title={controls.error}>
          !
        </span>
      ) : null}
    </div>
  );
}

function ControlButton({
  active,
  busy,
  onClick,
  label,
  chord,
  glyph,
}: {
  active: boolean;
  busy: boolean;
  onClick: () => void;
  label: string;
  chord: string | null;
  glyph: string;
}): JSX.Element {
  // A chord is only advertised when one was actually claimed. Naming a
  // shortcut that another application owns would send somebody pressing keys
  // mid-interview and getting whatever that application does instead.
  const described = chord ? `${label} (${chord})` : label;

  return (
    <button
      type="button"
      className={`ticker__control ${active ? 'ticker__control--on' : ''} ${
        busy ? 'ticker__control--busy' : ''
      }`}
      onClick={onClick}
      disabled={busy}
      title={busy ? `${described} — working…` : described}
      aria-label={described}
      aria-busy={busy}
      aria-pressed={active}
    >
      <span aria-hidden="true">{glyph}</span>
    </button>
  );
}

/** What the input says under itself: what was asked, or what blocked it. */
interface AskStatus {
  tone: 'info' | 'bad';
  text: string;
}

/**
 * Ask by typing, pasting or dropping.
 *
 * Enter sends. Ctrl+V with an image on the clipboard attaches it (anywhere in
 * the overlay, not only in the field); a long text paste is attached rather
 * than poured into a one-line field. A file dropped anywhere on the overlay,
 * or chosen with the clip button, is attached. The answer arrives in the
 * Answer window as its own block.
 */
function AskBox({
  status,
  onStatus,
  onAsked,
}: {
  status: AskStatus | null;
  onStatus: (status: AskStatus | null) => void;
  onAsked: (outcome: AskOutcome) => void;
}): JSX.Element {
  const [text, setText] = useState('');
  const [attachment, setAttachment] = useState<PendingAttachment | null>(null);
  const [sending, setSending] = useState(false);
  const [dragging, setDragging] = useState(false);
  const input = useRef<HTMLInputElement | null>(null);
  // The parent's callbacks change on every render; the listeners below must
  // not be torn down and rebuilt each time, or a drop in that gap is lost.
  const latest = useRef({ onStatus, onAsked });
  latest.current = { onStatus, onAsked };

  const attach = useCallback((result: PendingAttachment | { error: string }) => {
    if ('error' in result) {
      latest.current.onStatus({ tone: 'bad', text: result.error });
      return;
    }
    setAttachment(result);
    latest.current.onStatus({
      tone: 'info',
      text: `${result.name} attached — add a question or press Enter`,
    });
    input.current?.focus();
  }, []);

  const pasteInto = useCallback(
    (data: DataTransfer | null): boolean => {
      if (!data) return false;
      const decision = decidePaste(data.items, data.getData('text/plain'));
      if (decision.type === 'image') {
        void attachmentFromBlob(decision.file, clipboardImageName(decision.file.type)).then(attach);
        return true;
      }
      if (decision.type === 'longText') {
        attach(attachmentFromText(decision.text));
        return true;
      }
      return false;
    },
    [attach],
  );

  // A paste anywhere in the overlay: an image copied from a snipping tool is
  // pasted wherever the pointer happens to be, not necessarily into the field.
  useEffect(() => {
    const onPaste = (event: ClipboardEvent) => {
      if (event.target === input.current) return; // the field handles its own
      if (pasteInto(event.clipboardData)) event.preventDefault();
    };
    document.addEventListener('paste', onPaste);
    return () => document.removeEventListener('paste', onPaste);
  }, [pasteInto]);

  // Tauri hands a drop over as file paths, not as a DOM drop event.
  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let disposed = false;
    void getCurrentWebview()
      .onDragDropEvent((event) => {
        const payload = event.payload;
        if (payload.type === 'enter' || payload.type === 'over') {
          setDragging(true);
        } else if (payload.type === 'leave') {
          setDragging(false);
        } else {
          setDragging(false);
          const [first, ...rest] = payload.paths;
          if (first) attach(attachmentFromPath(first));
          if (first && rest.length > 0) {
            latest.current.onStatus({
              tone: 'info',
              text: 'Only the first file was attached — one at a time.',
            });
          }
        }
      })
      .then((stop) => {
        if (disposed) stop();
        else unlisten = stop;
      })
      .catch(() => {
        // Without drag and drop the field, the paste and the picker still work.
      });
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [attach]);

  const choose = useCallback(() => {
    void open({ multiple: false, filters: PICKER_FILTERS })
      .then((chosen) => {
        const path = Array.isArray(chosen) ? chosen[0] : chosen;
        if (path) attach(attachmentFromPath(path));
      })
      .catch((raw: unknown) => latest.current.onStatus({ tone: 'bad', text: describeError(raw) }));
  }, [attach]);

  const send = useCallback(() => {
    const built = buildAskRequest(text, attachment);
    if (!built.ok) {
      latest.current.onStatus({ tone: 'bad', text: built.error });
      return;
    }
    setSending(true);
    latest.current.onStatus({
      tone: 'info',
      text: attachment ? `Reading ${attachment.name}…` : 'Asking…',
    });
    void api
      .askWithAttachment(built.request)
      .then((outcome) => {
        setText('');
        setAttachment(null);
        latest.current.onAsked(outcome);
      })
      .catch((raw: unknown) => latest.current.onStatus({ tone: 'bad', text: describeError(raw) }))
      .finally(() => setSending(false));
  }, [text, attachment]);

  const onFieldPaste = (event: ReactClipboardEvent<HTMLInputElement>) => {
    if (pasteInto(event.clipboardData)) event.preventDefault();
  };

  return (
    <div className={`ticker__ask ${dragging ? 'ticker__ask--drop' : ''}`}>
      <div className="ticker__ask-field">
        {attachment ? (
          <span className="ticker__ask-chip" title={attachment.name}>
            {attachmentLabel(attachment)}
            <button
              type="button"
              className="ticker__ask-chip-remove"
              onClick={() => {
                setAttachment(null);
                latest.current.onStatus(null);
              }}
              aria-label={`Remove ${attachment.name}`}
              title="Remove"
            >
              ×
            </button>
          </span>
        ) : null}
        <input
          ref={input}
          className="ticker__ask-input"
          type="text"
          value={text}
          placeholder={dragging ? 'Drop to attach' : attachment ? 'Question (optional)' : 'Ask, paste or drop…'}
          disabled={sending}
          maxLength={2_000}
          onChange={(event) => setText(event.target.value)}
          onPaste={onFieldPaste}
          onKeyDown={(event) => {
            if (event.key === 'Enter' && !event.shiftKey) {
              event.preventDefault();
              send();
            } else if (event.key === 'Escape') {
              setText('');
              setAttachment(null);
              latest.current.onStatus(null);
            }
          }}
          aria-label="Ask a question, paste text or an image, or drop a file"
        />
        <button
          type="button"
          className="ticker__ask-button"
          onClick={choose}
          disabled={sending}
          title="Attach an image, a PDF or a text file"
          aria-label="Attach a file"
        >
          <span aria-hidden="true">⎘</span>
        </button>
        <button
          type="button"
          className="ticker__ask-button ticker__ask-button--send"
          onClick={send}
          disabled={sending || (!text.trim() && !attachment)}
          title="Ask (Enter)"
          aria-label="Ask"
          aria-busy={sending}
        >
          <span aria-hidden="true">{sending ? '…' : '↵'}</span>
        </button>
      </div>
      <p
        className={`ticker__ask-status ${status?.tone === 'bad' ? 'ticker__ask-status--bad' : ''}`}
        title={status?.text}
        role={status?.tone === 'bad' ? 'alert' : undefined}
      >
        {status?.text ?? ''}
      </p>
    </div>
  );
}

/** Action name → the chord it actually got. Absent means none was free. */
type Chords = Record<'toggle_capture' | 'toggle_understanding' | 'capture_screen', string | null>;

interface TickerControls {
  capturing: boolean;
  understanding: boolean;
  screenArmed: boolean;
  chords: Chords;
  busy: boolean;
  error: string | null;
  clearError: () => void;
  /** Follow the transcription socket, so the button does not lag a poll. */
  noteTranscriptionState: (state: SessionState) => void;
  toggleCapture: () => void;
  toggleUnderstanding: () => void;
  captureScreen: () => void;
  refresh: () => void;
}

/**
 * What the three controls do, and what they currently show.
 *
 * State is read back from the backend after every action rather than assumed
 * from what was just clicked. The same three actions are reachable from a
 * global hotkey and from the main window, so a button that trusted its own
 * memory would start lying the moment somebody used one of the others.
 */
function useTickerControls(onAsked: (outcome: AskOutcome) => void): TickerControls {
  const [capturing, setCapturing] = useState(false);
  const [understanding, setUnderstanding] = useState(false);
  const [screenArmed, setScreenArmed] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [chords, setChords] = useState<Chords>({
    toggle_capture: null,
    toggle_understanding: null,
    capture_screen: null,
  });

  // Read once: chords are claimed at startup and do not change afterwards.
  useEffect(() => {
    void api
      .hotkeyBindings()
      .then((bindings) => {
        setChords((previous) => ({
          ...previous,
          ...Object.fromEntries(bindings),
        }));
      })
      .catch(() => {
        // A failure here costs a tooltip, not a feature. The buttons work.
      });
  }, []);

  const refresh = useCallback(() => {
    void (async () => {
      try {
        const [transcription, conversation, armed] = await Promise.all([
          api.transcriptionTelemetry(),
          api.conversationTelemetry(),
          api.manualScreenActive(),
        ]);
        setCapturing(transcription.running);
        setUnderstanding(conversation.running);
        setScreenArmed(armed);
      } catch (raw: unknown) {
        setError(describeError(raw));
      }
    })();
  }, []);

  useEffect(() => {
    refresh();
    // The explicit screenshot expires on its own, and nothing emits an event
    // when it does. A slow poll is enough for a badge nobody stares at.
    const timer = setInterval(refresh, 2_000);
    return () => clearInterval(timer);
  }, [refresh]);

  const noteTranscriptionState = useCallback((state: SessionState) => {
    // `connecting` counts as on: the button should show that the thing it was
    // pressed for is under way, not wait for the socket to settle.
    setCapturing(state === 'ready' || state === 'connecting' || state === 'reconnecting');
  }, []);

  const run = useCallback(
    (action: () => Promise<unknown>) => {
      setBusy(true);
      setError(null);
      void action()
        .catch((raw: unknown) => setError(describeError(raw)))
        .finally(() => {
          setBusy(false);
          // Immediately, then again shortly after: starting a session brings up
          // audio, a socket and the conversation engine, and the flags do not
          // all flip in the same instant the command returns.
          refresh();
          setTimeout(refresh, 600);
        });
    },
    [refresh],
  );

  const toggleCapture = useCallback(() => {
    run(() => (capturing ? api.stopTranscription() : api.startTranscription()));
  }, [capturing, run]);

  const toggleUnderstanding = useCallback(() => {
    run(() => (understanding ? api.stopConversation() : api.startConversation()));
  }, [understanding, run]);

  // Every monitor is captured and read, then answered in the Answer window.
  // The wait here is the reading; the answer streams on its own afterwards.
  const captureScreen = useCallback(() => {
    run(async () => {
      onAsked(await api.captureScreenNow());
    });
  }, [run, onAsked]);

  const clearError = useCallback(() => setError(null), []);

  return {
    capturing,
    understanding,
    screenArmed,
    chords,
    busy,
    error,
    clearError,
    noteTranscriptionState,
    toggleCapture,
    toggleUnderstanding,
    captureScreen,
    refresh,
  };
}

/**
 * The line being spoken, scrolled so its newest words stay visible.
 *
 * An ellipsis at the right edge would hide precisely the part that is arriving.
 */
function LiveLine({ text, live }: { text: string; live: boolean }): JSX.Element {
  const ref = useRef<HTMLParagraphElement | null>(null);

  useEffect(() => {
    const element = ref.current;
    if (element) element.scrollLeft = element.scrollWidth;
  }, [text]);

  return (
    <p
      ref={ref}
      className={`ticker__line ${live ? '' : 'ticker__line--idle'}`}
      data-tauri-drag-region
      title={text}
    >
      {text}
    </p>
  );
}

/**
 * Everything said so far, newest at the bottom.
 *
 * Scrolled to the bottom whenever it grows, because the reason somebody opens
 * this is to re-read the last thing they missed, not the start of the
 * interview.
 */
function Conversation({
  history,
  line,
  interview,
  agentTalk,
}: {
  history: TranscriptSegment[];
  line: Line | null;
  interview: InterviewState;
  agentTalk: AgentLine[];
}): JSX.Element {
  const ref = useRef<HTMLDivElement | null>(null);
  const [query, setQuery] = useState('');
  // The agents' talk, on by default; the choice is remembered on this machine.
  const [showAgents, setShowAgents] = useState<boolean>(() => {
    try {
      return window.localStorage.getItem('ticker.agentTalk') !== 'off';
    } catch {
      return true;
    }
  });
  const toggleAgents = (): void => {
    setShowAgents((on) => {
      try {
        window.localStorage.setItem('ticker.agentTalk', on ? 'off' : 'on');
      } catch {
        // Storage unavailable: the switch still works for this window.
      }
      return !on;
    });
  };
  // From the record, so the ticker and the answer field show the same text.
  const agents = showAgents
    ? recordConversation(interview, agentTalk).filter((entry) => matchesSearch(entry.text, query))
    : [];
  // Follow the newest line unless the reader scrolled up; then offer a way back.
  const [following, setFollowing] = useState(true);
  const searchRef = useRef<HTMLInputElement | null>(null);

  useEffect(() => {
    const element = ref.current;
    if (element && following && query === '') element.scrollTop = element.scrollHeight;
  }, [history, line, following, query, agents.length]);

  useEffect(() => {
    const onKey = (event: KeyboardEvent): void => {
      if ((event.ctrlKey || event.metaKey) && (event.key === 'f' || event.key === 'F')) {
        event.preventDefault();
        searchRef.current?.focus();
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, []);

  const shown = history.filter((segment) => matchesSearch(segment.text, query));

  return (
    <div className="ticker__conversation-wrap">
      <div className="ticker__conversation-bar">
        <button
          type="button"
          className={`live-switch${showAgents ? ' live-switch--on' : ''}`}
          aria-pressed={showAgents}
          title="Show what Agent 01 and Agent 02 say to each other"
          onClick={toggleAgents}
        >
          <span className="live-switch__label">Agent talk</span>
          <span className="live-switch__word">{showAgents ? 'on' : 'off'}</span>
        </button>
      <input
        ref={searchRef}
        className="ticker__search"
        type="search"
        placeholder="Search the conversation (Ctrl+F)"
        value={query}
        onChange={(event) => setQuery(event.target.value)}
      />
      </div>
      <div
        className="ticker__conversation"
        ref={ref}
        onScroll={(event) => {
          const element = event.currentTarget;
          setFollowing(element.scrollHeight - element.scrollTop - element.clientHeight < 32);
        }}
      >
      {agents.length > 0 ? (
        <ol className="ticker__history ticker__agents" aria-label="Agent talk">
          {agents.map((entry) => (
            <li key={entry.key} className={entry.pending ? 'ticker__pending' : undefined}>
              <span className={`ticker__who ticker__who--${entry.speaker === 'interviewer' ? 'system' : 'microphone'}`}>
                {entry.who}
              </span>
              <span>{entry.text}</span>
            </li>
          ))}
        </ol>
      ) : null}
      {agents.length > 0 ? null : history.length === 0 && !line ? (
        <p className="ticker__empty">Nothing has been transcribed yet.</p>
      ) : (
        <ol className="ticker__history">
          {shown.map((segment) => {
            const turnId = segment.source === 'system' ? turnForLine(interview, segment.text) : null;
            return (
            <li key={segment.id}>
              {turnId !== null ? (
                <button
                  type="button"
                  className="workspace__chip ticker__turn-chip"
                  title="Select this turn in both overlays"
                  onClick={() => {
                    const payload: WorkspaceSelect = { turnId, slide: 'qa', from: 'ticker' };
                    void emit(WORKSPACE_SELECT_EVENT, payload);
                  }}
                >
                  Q{turnId}
                </button>
              ) : null}
              <span className={`ticker__who ticker__who--${segment.source}`}>
                {transcriptAttributionLabel(segment)}
              </span>
              <span>{segment.text}</span>
            </li>
            );
          })}
          {line && !history.some((segment) => segment.text === line.text) ? (
            <li className="ticker__pending">
              <span className={`ticker__who ticker__who--${line.source}`}>
                {transcriptAttributionLabel(line)}
              </span>
              <span>{line.text}</span>
            </li>
          ) : null}
        </ol>
      )}
      </div>
      {!following && query === '' ? (
        <button
          type="button"
          className="live-switch ticker__latest"
          onClick={() => {
            const element = ref.current;
            if (element) element.scrollTop = element.scrollHeight;
            setFollowing(true);
          }}
        >
          jump to latest
        </button>
      ) : null}
    </div>
  );
}

/**
 * Grow and shrink the window as the panel opens.
 *
 * The overlay is a real OS window, so the panel cannot simply overflow it. The
 * collapsed height is remembered rather than assumed, because the user is free
 * to resize the ticker and coming back to a height they never chose would be
 * worse than not expanding at all.
 */
function useExpandingWindow(expanded: boolean): void {
  const collapsed = useRef<number | null>(null);

  useEffect(() => {
    const window_ = getCurrentWindow();

    void (async () => {
      const size = await window_.innerSize();
      const factor = await window_.scaleFactor();
      const logical = size.toLogical(factor);

      if (expanded) {
        if (collapsed.current === null) collapsed.current = logical.height;
        if (logical.height < EXPANDED_HEIGHT) {
          await window_.setSize(new LogicalSize(logical.width, EXPANDED_HEIGHT));
        }
      } else if (collapsed.current !== null) {
        await window_.setSize(new LogicalSize(logical.width, collapsed.current));
        collapsed.current = null;
      }
    })();
  }, [expanded]);
}
