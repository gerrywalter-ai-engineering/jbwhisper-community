//! Reading a finished transcript and taking the exchanges out of it.
//!
//! The other way to train. [`super::pairing`] works live, one question at a
//! time, and needs the candidate's answer to arrive on its own channel so it can
//! be attributed. That is right for training while you speak, and useless for
//! the case this module exists for: an interview playing through the machine,
//! both voices in one stream, where nothing can be attributed by channel and
//! nothing can be paired until it is over.
//!
//! So this waits. The stream is transcribed exactly as it always is — no new
//! capture path, no new transcription path — and when it stops, a model reads
//! the whole thing at once and says what was asked and what was answered.
//!
//! Reading it whole is the point. A live pairing engine has to decide "is this
//! answer finished" from a pause, because it cannot see the future; a model
//! given the finished transcript can see that the speaker carried on after the
//! pause, that a question was rephrased, and that an exchange three lines later
//! belongs to the question above it. Those are the judgements the live path has
//! to approximate, and here they can simply be made.
//!
//! Two constraints shape the prompt, and both are the same one the rest of this
//! application works under: record what was said, and never improve it. A
//! polished version of an answer becomes something the candidate is later told
//! they gave.

use serde::Deserialize;
use serde_json::json;

use crate::config::{AppConfig, ModelRole};
use crate::error::Result;
use crate::llm::{ChatMessage, ChatRequest, JsonSchema, LlmClient};
use crate::secrets::SecretStore;

/// How much transcript goes into one request.
///
/// Characters rather than tokens, for the reason the chunker in
/// [`crate::vault::markdown`] gives: a tokeniser that varies by model is a poor
/// thing to depend on. Comfortably inside a modern context window, and small
/// enough that one bad reply costs one window rather than the interview.
const WINDOW_CHARS: usize = 12_000;

/// How many lines of the previous window are repeated in the next one.
///
/// An exchange that straddles a boundary would otherwise be lost from both
/// sides: the question at the end of one window with no answer, and the answer
/// at the start of the next with no question. Overlapping means it appears whole
/// in one of them, and the duplicate that produces is cheap to drop.
const OVERLAP_LINES: usize = 12;

/// One exchange a model found in the transcript.
#[derive(Debug, Clone, Deserialize)]
pub struct HarvestedPair {
    pub question: String,
    pub answer: String,
    /// Subject area, one to three words, in the vocabulary the vault already uses.
    pub category: String,
    pub tags: Vec<String>,
    /// How clearly the transcript supports this pairing, 0..=1.
    pub confidence: f64,
    /// Whether the answer was given by the person being interviewed.
    ///
    /// The distinction that decides whether an entry is worth keeping as the
    /// candidate's own knowledge. Both voices arrive on one channel here, so it
    /// cannot be read off the audio — but it is plain in the words, which is
    /// why a model is being asked rather than a heuristic.
    pub answered_by_interviewee: bool,
}

#[derive(Debug, Deserialize)]
struct Harvested {
    pairs: Vec<HarvestedPair>,
}

const SYSTEM_PROMPT: &str = "\
You are reading the transcript of a job interview that has finished, and taking \
out the questions that were asked and the answers that were actually given.

The transcript comes from one audio stream, so every line may be labelled the \
same way however many people were speaking. Work out who is who from the words \
themselves: an interviewer asks, explains the format, moves between topics and \
hands over; the interviewee answers, describes their own work, and gives \
detail when asked for it. Two consecutive lines with the same label may be two \
different people.

For each exchange, return:
- `question`: the question as it was asked, written as one clear sentence. Tidy \
the grammar of speech; do not change what was asked.
- `answer`: the complete answer that was given, gathered from every line that \
belongs to it — an answer is usually several sentences and often continues \
after a pause, a filler word, or a short interjection from the interviewer.
- `category`: the subject area in one to three words, as a person would name a \
folder — 'GenAI', 'Java', 'System Design', 'Databases', 'Leadership', \
'Testing', 'Security', 'Career'. Reuse a name from the list of folders already \
in use whenever the exchange fits one.
- `tags`: up to four specific topics that came up, lowercase.
- `confidence`: between 0 and 1, how clearly this transcript supports this \
question going with this answer. Lower it when the pairing is a judgement \
call, when the answer is fragmentary, or when the transcript is unclear about \
who was speaking.
- `answered_by_interviewee`: true when the answer came from the person being \
interviewed, false when the interviewer answered their own question or was \
explaining something.

Rules that matter more than coverage:

Record only what the transcript shows. Do not improve an answer, do not finish \
one that trailed off, and do not supply a detail that was not said. What you \
write here becomes something the candidate will later be told they said, in an \
interview, with no way to check it — a better version of their answer is the \
worst possible thing to hand them.

Return an exchange only when an answer was actually given. A question nobody \
answered is not an exchange; leave it out rather than inventing a reply to it.

Do not split one answer into several exchanges, and do not merge two different \
questions into one.

Return an empty list when the transcript holds no interview at all.";

fn schema() -> JsonSchema {
    JsonSchema {
        name: "harvested_exchanges".to_owned(),
        schema: json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["pairs"],
            "properties": {
                "pairs": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "additionalProperties": false,
                        "required": [
                            "question",
                            "answer",
                            "category",
                            "tags",
                            "confidence",
                            "answered_by_interviewee"
                        ],
                        "properties": {
                            "question": { "type": "string" },
                            "answer": { "type": "string" },
                            "category": { "type": "string" },
                            "tags": { "type": "array", "items": { "type": "string" } },
                            "confidence": { "type": "number" },
                            "answered_by_interviewee": { "type": "boolean" }
                        }
                    }
                }
            }
        }),
    }
}

/// Take every exchange out of a finished transcript.
///
/// `existing` are the category folders already in the vault, offered so the
/// model reuses a name rather than inventing a synonym — the same courtesy
/// [`crate::ingest::categorise`] extends for a single question.
pub async fn harvest(
    client: &LlmClient,
    config: &AppConfig,
    secrets: &SecretStore,
    lines: &[String],
    existing: &[String],
) -> Result<Vec<HarvestedPair>> {
    let mut found: Vec<HarvestedPair> = Vec::new();
    let mut failures: Vec<String> = Vec::new();
    let mut windows_read = 0usize;

    for window in windows(lines, WINDOW_CHARS, OVERLAP_LINES) {
        windows_read += 1;
        let user = if existing.is_empty() {
            format!("Transcript:\n\n{window}")
        } else {
            format!(
                "Folders already in use: {}\n\nTranscript:\n\n{window}",
                existing.join(", ")
            )
        };

        let request = ChatRequest::new(
            // The answer role rather than the fast one: this is a reading
            // comprehension job over a long text, done once, with nobody
            // waiting on it.
            ModelRole::InterviewAnswer,
            vec![ChatMessage::system(SYSTEM_PROMPT), ChatMessage::user(user)],
        )
        .with_schema(schema())
        .with_temperature(0.1)
        .with_max_output_tokens(8_000);

        match client
            .complete::<Harvested>(config, secrets, &request)
            .await
        {
            Ok(outcome) => found.extend(outcome.value.pairs),
            Err(error) => {
                // One window failing is not the interview failing. The rest of
                // the transcript still holds exchanges worth keeping, and
                // refusing all of them because of one bad reply would throw
                // away the session somebody just recorded.
                tracing::warn!(
                    target: "training",
                    %error,
                    "could not read one window of the transcript; keeping the rest"
                );
                failures.push(error.to_string());
            }
        }
    }

    // Every window failing is a different thing from every window being empty,
    // and they used to be indistinguishable: both produced no exchanges, so a
    // missing credential or a rejected reply looked exactly like an interview
    // with nothing in it. Somebody stops training, nothing appears, and there is
    // nothing anywhere that says which of the two happened.
    if windows_read > 0 && failures.len() == windows_read {
        let reason = failures
            .first()
            .map_or_else(|| "no reason given".to_owned(), Clone::clone);
        return Err(crate::error::AppError::internal(format!(
            "could not read any of the {windows_read} transcript sections: {reason}"
        )));
    }
    if !failures.is_empty() {
        tracing::warn!(
            target: "training",
            failed = failures.len(),
            of = windows_read,
            "some sections of the transcript could not be read"
        );
    }

    Ok(deduplicate(found))
}

/// Split a transcript into overlapping windows.
///
/// Overlap is by line rather than by character so a window never begins
/// mid-sentence, which is the one place a model reliably invents a question to
/// go with the half-answer it can see.
fn windows(lines: &[String], max_chars: usize, overlap: usize) -> Vec<String> {
    if lines.is_empty() {
        return Vec::new();
    }

    let mut windows = Vec::new();
    let mut start = 0;

    while start < lines.len() {
        let mut end = start;
        let mut size = 0;

        while end < lines.len() {
            let line = lines[end].chars().count() + 1;
            // Always take at least one line, or a single line longer than the
            // window would spin here forever producing nothing.
            if size + line > max_chars && end > start {
                break;
            }
            size += line;
            end += 1;
        }

        windows.push(lines[start..end].join("\n"));

        if end >= lines.len() {
            break;
        }
        // Step back over the overlap, but always make progress.
        start = end.saturating_sub(overlap).max(start + 1);
    }

    windows
}

/// Drop the exchanges the overlap produced twice.
///
/// Compared on the normalised question, using the same measure the answer
/// supervisor uses to tell a follow-up from a repeat — so "the same question"
/// means one thing across the application. The more confident reading of a
/// duplicate is the one kept: a window that saw the whole exchange should win
/// over one that only saw the end of it.
fn deduplicate(pairs: Vec<HarvestedPair>) -> Vec<HarvestedPair> {
    let mut kept: Vec<(String, HarvestedPair)> = Vec::new();

    for pair in pairs {
        let normalised = crate::answer::supervisor::normalize_question(&pair.question);
        if normalised.is_empty() || pair.answer.trim().is_empty() {
            continue;
        }

        if let Some((_, existing)) = kept
            .iter_mut()
            .find(|(seen, _)| !crate::answer::supervisor::asks_something_else(seen, &normalised))
        {
            if pair.confidence > existing.confidence
                || (pair.confidence >= existing.confidence
                    && pair.answer.len() > existing.answer.len())
            {
                *existing = pair;
            }
            continue;
        }
        kept.push((normalised, pair));
    }

    kept.into_iter().map(|(_, pair)| pair).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair(question: &str, answer: &str, confidence: f64) -> HarvestedPair {
        HarvestedPair {
            question: question.to_owned(),
            answer: answer.to_owned(),
            category: "Performance".to_owned(),
            tags: Vec::new(),
            confidence,
            answered_by_interviewee: true,
        }
    }

    fn lines(count: usize) -> Vec<String> {
        (0..count)
            .map(|index| format!("[speaker] line {index}"))
            .collect()
    }

    #[test]
    fn a_short_transcript_is_one_window() {
        let windows = windows(&lines(5), 10_000, 2);
        assert_eq!(windows.len(), 1);
        assert!(windows[0].contains("line 0"));
        assert!(windows[0].contains("line 4"));
    }

    #[test]
    fn an_empty_transcript_produces_no_requests() {
        assert!(windows(&[], 10_000, 2).is_empty());
    }

    #[test]
    fn a_long_transcript_is_split_and_every_line_appears() {
        let source = lines(200);
        let windows = windows(&source, 200, 3);

        assert!(windows.len() > 1, "a long transcript must be split");
        for line in &source {
            assert!(
                windows.iter().any(|window| window.contains(line.as_str())),
                "every line must reach a window: {line}"
            );
        }
    }

    #[test]
    fn windows_overlap_so_an_exchange_across_a_boundary_survives() {
        // The failure this exists for: a question at the end of one window and
        // its answer at the start of the next is lost from both.
        let source = lines(60);
        let windows = windows(&source, 200, 5);

        assert!(windows.len() > 1);
        let first_tail = source[..1].to_vec();
        assert!(windows[0].contains(first_tail[0].as_str()));

        // Consecutive windows must share lines, or there is no overlap at all.
        let shared = source
            .iter()
            .filter(|line| windows[0].contains(line.as_str()) && windows[1].contains(line.as_str()))
            .count();
        assert!(shared > 0, "consecutive windows must share lines");
    }

    #[test]
    fn a_single_line_longer_than_the_window_still_makes_progress() {
        // Otherwise this loops forever taking nothing.
        let long = vec!["x".repeat(5_000), "second".to_owned()];
        let windows = windows(&long, 100, 2);

        assert!(!windows.is_empty());
        assert!(windows.iter().any(|window| window.contains("second")));
    }

    #[test]
    fn the_same_exchange_found_in_two_windows_is_kept_once() {
        let harvested = deduplicate(vec![
            pair(
                "How did you cut the tail latency?",
                "We replaced the allocator.",
                0.6,
            ),
            pair(
                "How did you cut the tail latency?",
                "We replaced the allocator.",
                0.9,
            ),
        ]);

        assert_eq!(harvested.len(), 1);
        assert!((harvested[0].confidence - 0.9).abs() < f64::EPSILON);
    }

    #[test]
    fn the_fuller_reading_of_a_duplicate_wins_at_equal_confidence() {
        // The window that saw the whole exchange beats the one that caught the
        // end of it.
        let harvested = deduplicate(vec![
            pair("How did you cut the tail latency?", "The allocator.", 0.8),
            pair(
                "How did you cut the tail latency?",
                "We replaced the allocator and pooled the request buffers.",
                0.8,
            ),
        ]);

        assert_eq!(harvested.len(), 1);
        assert!(harvested[0].answer.contains("pooled"));
    }

    #[test]
    fn two_different_questions_are_both_kept() {
        let harvested = deduplicate(vec![
            pair("How did you cut the tail latency?", "The allocator.", 0.8),
            pair("How big was the team?", "Six engineers.", 0.8),
        ]);

        assert_eq!(harvested.len(), 2);
    }

    #[test]
    fn an_exchange_with_no_answer_is_dropped() {
        // A question nobody answered is not knowledge, and a model that
        // returned one anyway must not put it in somebody's vault.
        let harvested = deduplicate(vec![
            pair("Any questions for us?", "   ", 0.9),
            pair("How big was the team?", "Six engineers.", 0.8),
        ]);

        assert_eq!(harvested.len(), 1);
        assert_eq!(harvested[0].question, "How big was the team?");
    }

    #[test]
    fn an_exchange_with_no_question_is_dropped() {
        let harvested = deduplicate(vec![pair("???", "Six engineers.", 0.9)]);
        assert!(harvested.is_empty());
    }

    #[test]
    fn the_prompt_forbids_improving_what_was_said() {
        // The rule the whole application works under. A polished version of
        // somebody's answer is the worst thing to hand them later.
        assert!(SYSTEM_PROMPT.contains("Do not improve an answer"));
        assert!(SYSTEM_PROMPT.contains("Record only what the transcript shows"));
        assert!(SYSTEM_PROMPT.contains("only when an answer was actually given"));
    }

    #[test]
    fn the_prompt_explains_that_one_channel_may_carry_two_people() {
        // The whole reason this mode needs a model rather than the channel
        // attribution the live path uses.
        assert!(SYSTEM_PROMPT.contains("one audio stream"));
        assert!(SYSTEM_PROMPT.contains("may be two different people"));
    }
}
