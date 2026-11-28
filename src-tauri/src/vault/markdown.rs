//! Markdown parsing and semantic chunking.
//!
//! A note is not a bag of words. "Deployment" under *Projects → Alpha →
//! Incidents* means something different from "Deployment" under *Projects →
//! Beta → Setup*, so every chunk carries the heading path that led to
//! it, and retrieval can show the model where a fact came from.
//!
//! Two rules the splitter never breaks:
//!
//! * **A fenced code block is atomic**, even when it is larger than a chunk.
//!   Half a function is worse than no function — it reads as complete and is
//!   silently wrong. An oversized code chunk is trimmed later, in phase 10,
//!   where the budget is known and the whole block is visible to the decision.
//! * **A chunk never spans two headings.** Merging sections would attribute one
//!   section's claims to another's title.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

/// Size limits for one chunk, in characters.
///
/// Characters rather than tokens because the chunker must not depend on a
/// tokeniser that varies by model. The budget that matters — how much evidence
/// reaches the answer model — is enforced in phase 10, where the model is known.
#[derive(Debug, Clone, Copy)]
pub struct ChunkLimits {
    pub max_chars: usize,
    /// Chunks shorter than this are merged into the next one rather than
    /// standing alone: a two-line section retrieves poorly by itself.
    pub min_chars: usize,
}

impl Default for ChunkLimits {
    fn default() -> Self {
        Self {
            max_chars: 1_600,
            min_chars: 120,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VaultChunk {
    /// Stable across re-indexing: same note, same heading, same position.
    pub id: String,
    /// Relative to the vault root, with forward slashes.
    pub path: String,
    /// Headings from the document root down to this chunk.
    pub heading_path: Vec<String>,
    pub text: String,
    /// Content hash. Unchanged hash means no re-embedding.
    pub hash: String,
    pub modified_at: String,
}

impl VaultChunk {
    /// Heading path rendered for a prompt, e.g. `Projects > Alpha > Incidents`.
    pub fn heading_trail(&self) -> String {
        self.heading_path.join(" > ")
    }
}

/// One indivisible piece of a document.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Block {
    Prose(String),
    /// Fenced code, kept whole.
    Code(String),
}

impl Block {
    fn text(&self) -> &str {
        match self {
            Self::Prose(text) | Self::Code(text) => text,
        }
    }

    fn len(&self) -> usize {
        self.text().chars().count()
    }
}

/// Split a note into chunks.
pub fn chunk_markdown(
    relative_path: &str,
    content: &str,
    modified_at: &str,
    limits: ChunkLimits,
) -> Vec<VaultChunk> {
    let body = strip_front_matter(content);
    let sections = split_into_sections(body);

    let mut chunks = Vec::new();
    let mut ordinals: HashMap<String, usize> = HashMap::new();

    for (heading_path, blocks) in sections {
        for text in pack(&blocks, limits) {
            let trail = heading_path.join("/");
            let ordinal = ordinals.entry(trail.clone()).or_insert(0);
            let id = chunk_id(relative_path, &trail, *ordinal);
            *ordinal += 1;

            chunks.push(VaultChunk {
                id,
                path: relative_path.to_owned(),
                heading_path: heading_path.clone(),
                hash: hash_text(&text),
                text,
                modified_at: modified_at.to_owned(),
            });
        }
    }

    chunks
}

/// Blake3 of the chunk text, hex encoded.
pub fn hash_text(text: &str) -> String {
    blake3::hash(text.as_bytes()).to_hex().to_string()
}

/// A stable identifier for a chunk position.
fn chunk_id(path: &str, heading_trail: &str, ordinal: usize) -> String {
    let key = format!("{path}#{heading_trail}#{ordinal}");
    // Short prefix: unique enough for a vault, short enough to read in logs.
    format!("vc_{}", &blake3::hash(key.as_bytes()).to_hex()[..16])
}

/// Remove YAML front matter.
///
/// Obsidian puts tags and aliases there. It is metadata about the note rather
/// than something the note says, and leaving it in makes every chunk of every
/// note start with the same boilerplate, which is poor retrieval material.
fn strip_front_matter(content: &str) -> &str {
    let trimmed = content.trim_start_matches('\u{feff}');
    let Some(rest) = trimmed.strip_prefix("---") else {
        return trimmed;
    };
    // The opening fence must be its own line.
    let Some(rest) = rest.strip_prefix(['\n', '\r']) else {
        return trimmed;
    };

    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_end() == "---" {
            return &rest[offset + line.len()..];
        }
        offset += line.len();
    }

    // Unterminated front matter: treat the whole file as body rather than
    // silently discarding it.
    trimmed
}

/// Group blocks under the heading path they belong to.
fn split_into_sections(body: &str) -> Vec<(Vec<String>, Vec<Block>)> {
    let mut sections: Vec<(Vec<String>, Vec<Block>)> = Vec::new();
    let mut heading_stack: Vec<(usize, String)> = Vec::new();
    let mut current: Vec<Block> = Vec::new();
    let mut paragraph = String::new();
    let mut fence: Option<String> = None;
    let mut code = String::new();

    let flush_paragraph = |paragraph: &mut String, current: &mut Vec<Block>| {
        let text = paragraph.trim().to_owned();
        if !text.is_empty() {
            current.push(Block::Prose(text));
        }
        paragraph.clear();
    };

    for line in body.lines() {
        // Inside a fence, everything is code until the matching close.
        if let Some(marker) = &fence {
            code.push_str(line);
            code.push('\n');
            if line.trim_start().starts_with(marker.as_str()) {
                current.push(Block::Code(code.trim_end().to_owned()));
                code.clear();
                fence = None;
            }
            continue;
        }

        let trimmed = line.trim_start();
        if let Some(marker) = fence_marker(trimmed) {
            flush_paragraph(&mut paragraph, &mut current);
            fence = Some(marker);
            code.push_str(line);
            code.push('\n');
            continue;
        }

        if let Some((level, title)) = heading(trimmed) {
            flush_paragraph(&mut paragraph, &mut current);
            if !current.is_empty() {
                sections.push((path_of(&heading_stack), std::mem::take(&mut current)));
            }
            // A heading closes every heading at or below its level.
            heading_stack.retain(|(existing, _)| *existing < level);
            heading_stack.push((level, title));
            continue;
        }

        if trimmed.is_empty() {
            flush_paragraph(&mut paragraph, &mut current);
        } else {
            if !paragraph.is_empty() {
                paragraph.push('\n');
            }
            paragraph.push_str(line.trim_end());
        }
    }

    // An unterminated fence still holds real content.
    if !code.is_empty() {
        current.push(Block::Code(code.trim_end().to_owned()));
    }
    flush_paragraph(&mut paragraph, &mut current);
    if !current.is_empty() {
        sections.push((path_of(&heading_stack), current));
    }

    sections
}

fn path_of(stack: &[(usize, String)]) -> Vec<String> {
    stack.iter().map(|(_, title)| title.clone()).collect()
}

/// `## Title` → `(2, "Title")`.
fn heading(line: &str) -> Option<(usize, String)> {
    let hashes = line
        .chars()
        .take_while(|character| *character == '#')
        .count();
    if hashes == 0 || hashes > 6 {
        return None;
    }
    let rest = line[hashes..].strip_prefix(' ')?;
    let title = rest.trim().trim_end_matches('#').trim();
    if title.is_empty() {
        return None;
    }
    Some((hashes, title.to_owned()))
}

/// The fence that opens a code block, if this line opens one.
fn fence_marker(line: &str) -> Option<String> {
    for marker in ["```", "~~~"] {
        if line.starts_with(marker) {
            return Some(marker.to_owned());
        }
    }
    None
}

/// Pack blocks into chunks, never splitting one and never exceeding the limit
/// unless a single block already does.
fn pack(blocks: &[Block], limits: ChunkLimits) -> Vec<String> {
    let mut chunks: Vec<String> = Vec::new();
    let mut current = String::new();

    for block in blocks {
        if block.len() > limits.max_chars {
            if !current.is_empty() {
                chunks.push(std::mem::take(&mut current));
            }
            match block {
                // Code is atomic even when it is larger than a whole chunk.
                // Half a function reads as complete and is silently wrong,
                // which is worse than one oversized chunk; the token budget in
                // phase 10 is where oversized evidence gets trimmed, and it can
                // see the whole thing when it decides.
                Block::Code(text) => chunks.push(text.clone()),
                // Prose is split on line boundaries — the least-bad cut, and
                // nothing smaller is safe.
                Block::Prose(text) => chunks.extend(split_oversized(text, limits.max_chars)),
            }
            continue;
        }

        let separator = usize::from(!current.is_empty()) * 2;
        if current.chars().count() + separator + block.len() > limits.max_chars {
            chunks.push(std::mem::take(&mut current));
        }
        if !current.is_empty() {
            current.push_str("\n\n");
        }
        current.push_str(block.text());
    }

    if !current.is_empty() {
        chunks.push(current);
    }

    // A stub section retrieves poorly alone; fold it into its neighbour.
    merge_short(chunks, limits)
}

fn merge_short(chunks: Vec<String>, limits: ChunkLimits) -> Vec<String> {
    let mut merged: Vec<String> = Vec::new();

    for chunk in chunks {
        let short = chunk.chars().count() < limits.min_chars;
        match merged.last_mut() {
            Some(previous)
                if short
                    && previous.chars().count() + chunk.chars().count() <= limits.max_chars =>
            {
                previous.push_str("\n\n");
                previous.push_str(&chunk);
            }
            _ => merged.push(chunk),
        }
    }

    merged
}

fn split_oversized(text: &str, max_chars: usize) -> Vec<String> {
    let mut pieces = Vec::new();
    let mut current = String::new();

    for line in text.lines() {
        if !current.is_empty() && current.chars().count() + line.chars().count() + 1 > max_chars {
            pieces.push(std::mem::take(&mut current));
        }
        if !current.is_empty() {
            current.push('\n');
        }
        current.push_str(line);
    }

    if !current.is_empty() {
        pieces.push(current);
    }
    pieces
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(content: &str) -> Vec<VaultChunk> {
        chunk_markdown(
            "Projects/Alpha.md",
            content,
            "2026-01-01T00:00:00Z",
            ChunkLimits::default(),
        )
    }

    #[test]
    fn headings_become_the_trail_a_chunk_carries() {
        let chunks = chunk(
            "# Alpha\n\nAn inference runtime.\n\n## Incidents\n\n### GPU residency\n\nMemory thrashed under load.\n",
        );

        let incident = chunks
            .iter()
            .find(|chunk| chunk.text.contains("thrashed"))
            .expect("the incident chunk exists");
        assert_eq!(
            incident.heading_path,
            vec!["Alpha", "Incidents", "GPU residency"]
        );
        assert_eq!(
            incident.heading_trail(),
            "Alpha > Incidents > GPU residency"
        );
    }

    #[test]
    fn a_sibling_heading_pops_the_previous_one() {
        let chunks =
            chunk("# Note\n\n## First\n\nAlpha content here.\n\n## Second\n\nBeta content here.\n");

        let beta = chunks
            .iter()
            .find(|chunk| chunk.text.contains("Beta"))
            .expect("found");
        assert_eq!(beta.heading_path, vec!["Note", "Second"]);
    }

    #[test]
    fn a_chunk_never_spans_two_headings() {
        let chunks = chunk("## One\n\nAlpha.\n\n## Two\n\nBeta.\n");
        for chunk in &chunks {
            let mentions_both = chunk.text.contains("Alpha") && chunk.text.contains("Beta");
            assert!(
                !mentions_both,
                "sections must not be merged across headings"
            );
        }
    }

    #[test]
    fn a_code_block_is_never_split() {
        let code_lines = (0..200)
            .map(|index| format!("    let value_{index} = compute({index});"))
            .collect::<Vec<_>>()
            .join("\n");
        let content = format!("## Snippet\n\n```rust\nfn main() {{\n{code_lines}\n}}\n```\n");

        let chunks = chunk(&content);
        let holding = chunks
            .iter()
            .filter(|chunk| chunk.text.contains("fn main()"))
            .count();

        assert_eq!(holding, 1, "the function opens in exactly one chunk");
        let chunk = chunks
            .iter()
            .find(|chunk| chunk.text.contains("fn main()"))
            .expect("found");
        assert!(
            chunk.text.contains("```rust") && chunk.text.trim_end().ends_with("```"),
            "the fence is kept whole even though it exceeds the limit"
        );
    }

    #[test]
    fn front_matter_is_not_indexed_as_content() {
        let chunks = chunk(
            "---\ntags: [ai, runtime]\naliases: [Alpha]\n---\n\n# Alpha\n\nBody text here.\n",
        );

        assert!(!chunks.is_empty());
        for chunk in &chunks {
            assert!(!chunk.text.contains("aliases"), "front matter is metadata");
        }
    }

    #[test]
    fn unterminated_front_matter_is_treated_as_content_rather_than_discarded() {
        // Losing a whole note to a typo would be much worse than indexing a
        // stray delimiter.
        let chunks = chunk("---\ntags: [ai]\n\n# Real heading\n\nImportant content.\n");
        assert!(chunks
            .iter()
            .any(|chunk| chunk.text.contains("Important content")));
    }

    #[test]
    fn chunks_stay_within_the_size_limit() {
        let paragraph = "This sentence is here to take up room. ".repeat(20);
        let content = (0..12).fold(String::new(), |mut content, index| {
            use std::fmt::Write as _;
            let _ = write!(content, "## Section {index}\n\n{paragraph}\n");
            content
        });

        let limits = ChunkLimits::default();
        for chunk in chunk_markdown("n.md", &content, "t", limits) {
            assert!(
                chunk.text.chars().count() <= limits.max_chars,
                "chunk of {} characters exceeds the limit",
                chunk.text.chars().count()
            );
        }
    }

    #[test]
    fn identifiers_are_stable_across_reindexing() {
        let content = "# A\n\nSome content here that is long enough to stand alone as a chunk.\n";
        let first = chunk(content);
        let second = chunk(content);

        assert_eq!(
            first
                .iter()
                .map(|chunk| chunk.id.clone())
                .collect::<Vec<_>>(),
            second
                .iter()
                .map(|chunk| chunk.id.clone())
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn the_same_text_in_a_different_note_gets_a_different_identifier() {
        let content = "# A\n\nSome content here that is long enough to stand alone as a chunk.\n";
        let here = chunk_markdown("one.md", content, "t", ChunkLimits::default());
        let there = chunk_markdown("two.md", content, "t", ChunkLimits::default());
        assert_ne!(here[0].id, there[0].id);
    }

    #[test]
    fn the_hash_follows_the_text_not_the_position() {
        // This is what makes incremental indexing possible: edit one section
        // and only its hash changes.
        let before = chunk("# A\n\nOriginal wording that is long enough to be its own chunk.\n");
        let after = chunk("# A\n\nRevised wording that is long enough to be its own chunk.\n");

        assert_eq!(before[0].id, after[0].id, "same position, same identifier");
        assert_ne!(
            before[0].hash, after[0].hash,
            "different text, different hash"
        );
    }

    #[test]
    fn a_note_with_no_headings_still_produces_chunks() {
        let chunks = chunk("Just a loose thought, written down without any structure at all.\n");
        assert_eq!(chunks.len(), 1);
        assert!(chunks[0].heading_path.is_empty());
    }

    #[test]
    fn an_empty_note_produces_nothing() {
        assert!(chunk("").is_empty());
        assert!(chunk("\n\n   \n").is_empty());
    }

    #[test]
    fn a_stub_section_is_folded_into_its_neighbour_rather_than_standing_alone() {
        let limits = ChunkLimits {
            max_chars: 400,
            min_chars: 100,
        };
        let content = "## Notes\n\nTiny.\n\nA much longer paragraph that comfortably exceeds the minimum length on its own and therefore stands as a chunk.\n";

        let chunks = chunk_markdown("n.md", content, "t", limits);
        assert_eq!(chunks.len(), 1, "the stub is merged, not left alone");
        assert!(chunks[0].text.contains("Tiny."));
    }

    #[test]
    fn a_setext_style_hash_run_is_not_mistaken_for_a_heading() {
        let chunks = chunk("Some prose.\n\n#hashtag not a heading, and #### too deep is fine\n");
        assert!(chunks.iter().all(|chunk| chunk.heading_path.is_empty()));
    }
}
