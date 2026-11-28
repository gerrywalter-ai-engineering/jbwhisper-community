//! Executable Phase 0 contract and deterministic before-state baseline.

use jsonschema::{Draft, Validator};
use ring::digest::{digest, SHA256};
use sb_interviewer_lib::audio::vad::Vad;
use sb_interviewer_lib::config::VadConfig;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

const FRAME_MS: u32 = 20;
const SHA256_OUTPUT_HEX_LEN: usize = 64;
const FIXTURE_RELATIVE: &str = "tests/fixtures/conversations/panel_interruption";

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
enum Source {
    System,
    Microphone,
    Aux,
    Synthetic,
}
#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Role {
    Candidate,
    Interviewer,
    Host,
    Unknown,
}
#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum SegmentKind {
    Statement,
    Handoff,
    Question,
    Answer,
    Interruption,
    Backchannel,
    HostTurn,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Manifest {
    #[serde(rename = "$schema")]
    schema: String,
    schema_version: String,
    fixture_id: String,
    seed: u64,
    sample_rate: u32,
    duration_ms: u32,
    clock: String,
    speakers: Vec<Speaker>,
    events: Vec<Event>,
    echoes: Vec<Echo>,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Speaker {
    id: String,
    display_name: String,
    role: Role,
    input: String,
    sha256: String,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Event {
    id: String,
    speaker: String,
    source: Source,
    start_ms: u32,
    end_ms: u32,
    text: String,
    labels: Vec<String>,
    interrupts: Option<String>,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Echo {
    id: String,
    event: String,
    source: Source,
    start_ms: u32,
    end_ms: u32,
    gain_db: f32,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ExpectedTranscript {
    #[serde(rename = "$schema")]
    schema: String,
    schema_version: String,
    fixture_id: String,
    segments: Vec<ExpectedSegment>,
    echoes: Vec<ExpectedEcho>,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ExpectedSegment {
    id: String,
    source: Source,
    speaker: String,
    role: Role,
    start_ms: u32,
    end_ms: u32,
    text: String,
    overlap_group: Option<u32>,
    kind: SegmentKind,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ExpectedEcho {
    id: String,
    canonical_segment: String,
    source: Source,
    start_ms: u32,
    end_ms: u32,
    expected_disposition: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ModelManifest {
    schema_version: String,
    selected: SelectedModels,
    artifacts: Vec<ModelArtifact>,
    runtime: ModelRuntime,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SelectedModels {
    vad: String,
    speaker_embedding: String,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ModelArtifact {
    id: String,
    kind: String,
    version: String,
    file_name: String,
    url: String,
    sha256: String,
    bytes: u64,
    license: String,
    license_url: String,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelRuntime {
    python: String,
    numpy: String,
    onnxruntime: String,
    #[serde(rename = "sherpa-onnx")]
    sherpa_onnx: String,
    provider: String,
}

#[derive(Debug)]
struct Wav {
    format: u16,
    channels: u16,
    sample_rate: u32,
    bits_per_sample: u16,
    samples: Vec<f32>,
}
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct BaselineReport {
    schema_version: &'static str,
    fixture_id: String,
    fixture_seed: u64,
    generator: &'static str,
    current_backend: &'static str,
    frame_ms: u32,
    vad: BaselineVadConfig,
    sources: Vec<SourceBaseline>,
    source_only_behavior: SourceOnlyBehavior,
    remote_latency: RemoteLatencyBaseline,
    text_panel_smoke: TextPanelSmokeBaseline,
}
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct BaselineVadConfig {
    speech_threshold_centidbfs: i32,
    silence_threshold_centidbfs: i32,
    min_speech_ms: u32,
    hangover_ms: u32,
}
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct SourceBaseline {
    source: Source,
    frames: u32,
    samples: u32,
    speech_frames: u32,
    dropped_samples: u32,
    detected_spans: Vec<Interval>,
    ground_truth_spans: Vec<Interval>,
    missed_speech_ms: u32,
    false_speech_ms: u32,
    onset_error_ms: Vec<Option<i32>>,
    endpoint_error_ms: Vec<Option<i32>>,
    unmatched_ground_truth_spans: u32,
    unmatched_detected_spans: u32,
}
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct Interval {
    start_ms: u32,
    end_ms: u32,
}
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct SourceOnlyBehavior {
    sources_processed_independently: bool,
    system_label: &'static str,
    microphone_label: &'static str,
    speaker_count_within_system: u32,
    can_distinguish_candidate_from_host_on_microphone: bool,
    echo_counted_as_microphone_speech: bool,
}
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct RemoteLatencyBaseline {
    speech_event_to_partial_ms: Option<u32>,
    last_partial_to_final_ms: Option<u32>,
    status: &'static str,
    reason: &'static str,
}
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct TextPanelSmokeBaseline {
    test: &'static str,
    status: &'static str,
    acoustic_coverage: bool,
}

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(FIXTURE_RELATIVE)
}
fn read_json(path: &Path) -> Value {
    serde_json::from_slice(
        &fs::read(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display())),
    )
    .unwrap_or_else(|e| panic!("parse {}: {e}", path.display()))
}
fn compile_schema(path: &Path) -> Validator {
    let schema = read_json(path);
    assert!(
        jsonschema::meta::is_valid(&schema),
        "invalid meta-schema: {}",
        path.display()
    );
    jsonschema::options()
        .with_draft(Draft::Draft202012)
        .build(&schema)
        .unwrap_or_else(|e| panic!("compile {}: {e}", path.display()))
}
fn load_manifest() -> Manifest {
    serde_json::from_value(read_json(&fixture_dir().join("manifest.json")))
        .expect("manifest must match strict DTO")
}
fn load_expected() -> ExpectedTranscript {
    serde_json::from_value(read_json(&fixture_dir().join("expected_transcript.json")))
        .expect("transcript must match strict DTO")
}
fn sha256_hex(bytes: &[u8]) -> String {
    digest(&SHA256, bytes).as_ref().iter().fold(
        String::with_capacity(SHA256_OUTPUT_HEX_LEN),
        |mut out, byte| {
            let _ = write!(out, "{byte:02x}");
            out
        },
    )
}
fn le_u16(bytes: &[u8]) -> u16 {
    u16::from_le_bytes([bytes[0], bytes[1]])
}
fn le_u32(bytes: &[u8]) -> u32 {
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

fn read_wav(path: &Path) -> Wav {
    let bytes = fs::read(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    assert!(bytes.len() >= 12);
    assert_eq!(&bytes[0..4], b"RIFF");
    assert_eq!(&bytes[8..12], b"WAVE");
    let (mut cursor, mut format, mut channels, mut sample_rate, mut bits, mut pcm) =
        (12, None, None, None, None, None);
    while cursor + 8 <= bytes.len() {
        let size = le_u32(&bytes[cursor + 4..cursor + 8]) as usize;
        let start = cursor + 8;
        let end = start.checked_add(size).expect("chunk overflow");
        assert!(end <= bytes.len());
        match &bytes[cursor..cursor + 4] {
            b"fmt " => {
                assert!(size >= 16);
                format = Some(le_u16(&bytes[start..start + 2]));
                channels = Some(le_u16(&bytes[start + 2..start + 4]));
                sample_rate = Some(le_u32(&bytes[start + 4..start + 8]));
                bits = Some(le_u16(&bytes[start + 14..start + 16]));
            }
            b"data" => pcm = Some(&bytes[start..end]),
            _ => {}
        }
        cursor = end.checked_add(size % 2).unwrap();
    }
    let pcm = pcm.expect("data chunk");
    assert_eq!(pcm.len() % 2, 0);
    Wav {
        format: format.unwrap(),
        channels: channels.unwrap(),
        sample_rate: sample_rate.unwrap(),
        bits_per_sample: bits.unwrap(),
        samples: pcm
            .chunks_exact(2)
            .map(|p| f32::from(i16::from_le_bytes([p[0], p[1]])) / 32768.0)
            .collect(),
    }
}

fn overlaps(a: Interval, b: Interval) -> bool {
    a.start_ms < b.end_ms && b.start_ms < a.end_ms
}
fn overlap_ms(a: Interval, b: Interval) -> u32 {
    a.end_ms
        .min(b.end_ms)
        .saturating_sub(a.start_ms.max(b.start_ms))
}
fn union(mut intervals: Vec<Interval>) -> Vec<Interval> {
    intervals.sort_by_key(|i| i.start_ms);
    let mut merged: Vec<Interval> = Vec::new();
    for interval in intervals {
        match merged.last_mut() {
            Some(last) if interval.start_ms <= last.end_ms => {
                last.end_ms = last.end_ms.max(interval.end_ms);
            }
            _ => merged.push(interval),
        }
    }
    merged
}
fn source_ground_truth(manifest: &Manifest, source: Source) -> Vec<Interval> {
    let mut values = manifest
        .events
        .iter()
        .filter(|e| e.source == source)
        .map(|e| Interval {
            start_ms: e.start_ms,
            end_ms: e.end_ms,
        })
        .collect::<Vec<_>>();
    values.extend(
        manifest
            .echoes
            .iter()
            .filter(|e| e.source == source)
            .map(|e| Interval {
                start_ms: e.start_ms,
                end_ms: e.end_ms,
            }),
    );
    union(values)
}
fn ms_to_sample(ms: u32, rate: u32) -> usize {
    ms as usize * rate as usize / 1_000
}

fn mix_source(manifest: &Manifest, source: Source, tracks: &BTreeMap<String, Wav>) -> Vec<f32> {
    let mut mixed = vec![0.0; ms_to_sample(manifest.duration_ms, manifest.sample_rate)];
    for event in manifest.events.iter().filter(|e| e.source == source) {
        let start = ms_to_sample(event.start_ms, manifest.sample_rate);
        let end = ms_to_sample(event.end_ms, manifest.sample_rate);
        for (index, sample) in mixed.iter_mut().enumerate().take(end).skip(start) {
            *sample = (*sample + tracks[&event.speaker].samples[index]).clamp(-1.0, 1.0);
        }
    }
    for echo in manifest.echoes.iter().filter(|e| e.source == source) {
        let original = manifest.events.iter().find(|e| e.id == echo.event).unwrap();
        let from = ms_to_sample(original.start_ms, manifest.sample_rate);
        let length = ms_to_sample(original.end_ms - original.start_ms, manifest.sample_rate);
        let destination = ms_to_sample(echo.start_ms, manifest.sample_rate);
        let gain = 10.0_f32.powf(echo.gain_db / 20.0);
        for offset in 0..length {
            mixed[destination + offset] = (mixed[destination + offset]
                + tracks[&original.speaker].samples[from + offset] * gain)
                .clamp(-1.0, 1.0);
        }
    }
    mixed
}

fn detected_spans(samples: &[f32], config: &VadConfig) -> (u32, Vec<Interval>, Vec<bool>) {
    let mut vad = Vad::new(config.clone());
    let (mut flags, mut spans, mut open) = (Vec::new(), Vec::new(), None);
    for (index, frame) in samples.chunks_exact(320).enumerate() {
        let at_ms = index as u32 * FRAME_MS;
        let decision = vad.process(frame, FRAME_MS);
        flags.push(decision.is_speech());
        if decision.changed && decision.is_speech() {
            open = Some(at_ms);
        } else if decision.changed {
            spans.push(Interval {
                start_ms: open.take().unwrap(),
                end_ms: at_ms + FRAME_MS,
            });
        }
    }
    if let Some(start_ms) = open {
        spans.push(Interval {
            start_ms,
            end_ms: samples.len() as u32 * 1_000 / 16_000,
        });
    }
    (flags.iter().filter(|v| **v).count() as u32, spans, flags)
}

fn edge_errors(
    truth: &[Interval],
    detected: &[Interval],
) -> (Vec<Option<i32>>, Vec<Option<i32>>, u32, u32) {
    let mut onset = Vec::new();
    let mut endpoint = Vec::new();
    for expected in truth {
        let matching = detected
            .iter()
            .filter(|actual| overlaps(**actual, *expected))
            .collect::<Vec<_>>();
        onset.push(
            matching
                .first()
                .map(|a| a.start_ms as i32 - expected.start_ms as i32),
        );
        endpoint.push(
            matching
                .last()
                .map(|a| a.end_ms as i32 - expected.end_ms as i32),
        );
    }
    let unmatched_truth = onset.iter().filter(|v| v.is_none()).count() as u32;
    let unmatched_detected = detected
        .iter()
        .filter(|actual| !truth.iter().any(|expected| overlaps(**actual, *expected)))
        .count() as u32;
    (onset, endpoint, unmatched_truth, unmatched_detected)
}

fn source_baseline(
    manifest: &Manifest,
    source: Source,
    samples: &[f32],
    config: &VadConfig,
) -> SourceBaseline {
    let truth = source_ground_truth(manifest, source);
    let (speech_frames, detected, flags) = detected_spans(samples, config);
    let (mut missed, mut false_speech) = (0, 0);
    for (index, detected_speech) in flags.iter().enumerate() {
        let frame = Interval {
            start_ms: index as u32 * FRAME_MS,
            end_ms: (index as u32 + 1) * FRAME_MS,
        };
        match (truth.iter().any(|v| overlaps(frame, *v)), detected_speech) {
            (true, false) => missed += FRAME_MS,
            (false, true) => false_speech += FRAME_MS,
            _ => {}
        }
    }
    let (onset_error_ms, endpoint_error_ms, unmatched_ground_truth_spans, unmatched_detected_spans) =
        edge_errors(&truth, &detected);
    SourceBaseline {
        source,
        frames: flags.len() as u32,
        samples: samples.len() as u32,
        speech_frames,
        dropped_samples: 0,
        detected_spans: detected,
        ground_truth_spans: truth,
        missed_speech_ms: missed,
        false_speech_ms: false_speech,
        onset_error_ms,
        endpoint_error_ms,
        unmatched_ground_truth_spans,
        unmatched_detected_spans,
    }
}

fn generate_report(manifest: &Manifest, tracks: &BTreeMap<String, Wav>) -> BaselineReport {
    let config = VadConfig::default();
    BaselineReport { schema_version: "1.1.0", fixture_id: manifest.fixture_id.clone(), fixture_seed: manifest.seed, generator: "cargo test --test vad_phase0 deterministic_baseline_report -- --exact", current_backend: "energy_dbfs_hysteresis", frame_ms: FRAME_MS, vad: BaselineVadConfig { speech_threshold_centidbfs: (config.speech_threshold_dbfs * 100.0) as i32, silence_threshold_centidbfs: (config.silence_threshold_dbfs * 100.0) as i32, min_speech_ms: config.min_speech_ms, hangover_ms: config.hangover_ms }, sources: [Source::System, Source::Microphone].into_iter().map(|source| { let mixed = mix_source(manifest, source, tracks); source_baseline(manifest, source, &mixed, &config) }).collect(), source_only_behavior: SourceOnlyBehavior { sources_processed_independently: true, system_label: "interviewer", microphone_label: "candidate", speaker_count_within_system: 1, can_distinguish_candidate_from_host_on_microphone: false, echo_counted_as_microphone_speech: true }, remote_latency: RemoteLatencyBaseline { speech_event_to_partial_ms: None, last_partial_to_final_ms: None, status: "not_sampled_offline", reason: "live manager telemetry defines speech-event-to-first-partial and last-partial-to-final; neither is deterministic or capture-callback-to-partial" }, text_panel_smoke: TextPanelSmokeBaseline { test: "smoke_two_interviewers::a_panel_question_is_understood_attributed_and_answered", status: "ignored_real_inference_test_present", acoustic_coverage: false } }
}
fn load_tracks(manifest: &Manifest) -> BTreeMap<String, Wav> {
    manifest
        .speakers
        .iter()
        .map(|s| (s.id.clone(), read_wav(&fixture_dir().join(&s.input))))
        .collect()
}

fn kind_for(event: &Event) -> SegmentKind {
    for (label, kind) in [
        ("interruption", SegmentKind::Interruption),
        ("handoff", SegmentKind::Handoff),
        ("question", SegmentKind::Question),
        ("answer", SegmentKind::Answer),
        ("backchannel", SegmentKind::Backchannel),
        ("host_turn", SegmentKind::HostTurn),
    ] {
        if event.labels.iter().any(|value| value == label) {
            return kind;
        }
    }
    SegmentKind::Statement
}
fn derived_overlap_groups(manifest: &Manifest) -> BTreeMap<String, u32> {
    let mut groups = Vec::<Vec<usize>>::new();
    let mut visited = vec![false; manifest.events.len()];
    for root in 0..manifest.events.len() {
        if visited[root] {
            continue;
        }
        let mut component = Vec::new();
        let mut queue = VecDeque::from([root]);
        visited[root] = true;
        while let Some(index) = queue.pop_front() {
            component.push(index);
            let current = &manifest.events[index];
            for (other_index, other) in manifest.events.iter().enumerate() {
                if !visited[other_index]
                    && current.speaker != other.speaker
                    && overlaps(
                        Interval {
                            start_ms: current.start_ms,
                            end_ms: current.end_ms,
                        },
                        Interval {
                            start_ms: other.start_ms,
                            end_ms: other.end_ms,
                        },
                    )
                {
                    visited[other_index] = true;
                    queue.push_back(other_index);
                }
            }
        }
        if component.len() > 1 {
            groups.push(component);
        }
    }
    for echo in &manifest.echoes {
        let index = manifest
            .events
            .iter()
            .position(|e| e.id == echo.event)
            .unwrap();
        if !groups.iter().any(|group| group.contains(&index)) {
            groups.push(vec![index]);
        }
    }
    groups.sort_by_key(|group| {
        group
            .iter()
            .map(|i| manifest.events[*i].start_ms)
            .min()
            .unwrap()
    });
    groups
        .iter()
        .enumerate()
        .flat_map(|(group, events)| {
            events
                .iter()
                .map(move |index| (manifest.events[*index].id.clone(), group as u32 + 1))
        })
        .collect()
}

#[test]
fn draft_2020_12_schemas_validate_canonical_documents_and_reject_mutations() {
    for (document, schema) in [
        ("manifest.json", "manifest.schema.json"),
        (
            "expected_transcript.json",
            "expected_transcript.schema.json",
        ),
    ] {
        let validator = compile_schema(&fixture_dir().join(schema));
        assert!(
            validator.is_valid(&read_json(&fixture_dir().join(document))),
            "{document} rejected"
        );
    }
    let validator = compile_schema(&fixture_dir().join("manifest.schema.json"));
    let canonical = read_json(&fixture_dir().join("manifest.json"));
    let mut mutations = Vec::new();
    let mut value = canonical.clone();
    value.as_object_mut().unwrap().remove("sampleRate");
    mutations.push(value);
    let mut value = canonical.clone();
    value["sampleRate"] = 8_000.into();
    mutations.push(value);
    let mut value = canonical.clone();
    value["events"][0]["source"] = "bluetooth".into();
    mutations.push(value);
    let mut value = canonical.clone();
    value["unexpected"] = true.into();
    mutations.push(value);
    let mut value = canonical.clone();
    value["speakers"][0]["sha256"] = "short".into();
    mutations.push(value);
    let mut value = canonical;
    value["events"][0]["labels"] = serde_json::json!(["question", "question"]);
    mutations.push(value);
    for (index, mutation) in mutations.iter().enumerate() {
        assert!(
            !validator.is_valid(mutation),
            "mutation {index} unexpectedly valid"
        );
    }
}

#[test]
fn manifest_references_echoes_and_timeline_are_sound() {
    let manifest = load_manifest();
    assert_eq!(manifest.schema, "manifest.schema.json");
    assert_eq!(manifest.schema_version, "1.0.0");
    assert_eq!(manifest.fixture_id, "panel_interruption_v1");
    assert_eq!(manifest.seed, 20_260_904);
    assert_eq!(manifest.sample_rate, 16_000);
    assert_eq!(manifest.clock, "accelerated");
    let speakers = manifest
        .speakers
        .iter()
        .map(|s| s.id.as_str())
        .collect::<BTreeSet<_>>();
    let events = manifest
        .events
        .iter()
        .map(|e| e.id.as_str())
        .collect::<BTreeSet<_>>();
    let echoes = manifest
        .echoes
        .iter()
        .map(|e| e.id.as_str())
        .collect::<BTreeSet<_>>();
    assert_eq!(speakers.len(), manifest.speakers.len());
    assert_eq!(events.len(), manifest.events.len());
    assert_eq!(echoes.len(), manifest.echoes.len());
    for event in &manifest.events {
        assert!(speakers.contains(event.speaker.as_str()));
        assert!(event.start_ms < event.end_ms && event.end_ms <= manifest.duration_ms);
        assert!(!event.text.trim().is_empty() && !event.labels.is_empty());
        if let Some(id) = &event.interrupts {
            assert!(events.contains(id.as_str()));
        }
    }
    for echo in &manifest.echoes {
        let original = manifest.events.iter().find(|e| e.id == echo.event).unwrap();
        assert!(
            echo.start_ms < echo.end_ms
                && echo.end_ms <= manifest.duration_ms
                && echo.gain_db <= 0.0
        );
        assert_eq!(
            echo.end_ms - echo.start_ms,
            original.end_ms - original.start_ms
        );
    }
}

#[test]
fn wav_assets_are_hash_pinned_mono_pcm16_16khz_timeline_tracks() {
    let manifest = load_manifest();
    for speaker in &manifest.speakers {
        assert!(!speaker.display_name.trim().is_empty());
        let path = fixture_dir().join(&speaker.input);
        let bytes = fs::read(&path).unwrap();
        assert_eq!(sha256_hex(&bytes), speaker.sha256);
        let wav = read_wav(&path);
        assert_eq!(wav.format, 1);
        assert_eq!(wav.channels, 1);
        assert_eq!(wav.sample_rate, manifest.sample_rate);
        assert_eq!(wav.bits_per_sample, 16);
        assert_eq!(
            wav.samples.len(),
            ms_to_sample(manifest.duration_ms, manifest.sample_rate)
        );
        for (index, sample) in wav.samples.iter().enumerate() {
            let at_ms = index as u64 * 1_000 / u64::from(manifest.sample_rate);
            let declared = manifest.events.iter().any(|event| {
                event.speaker == speaker.id
                    && u64::from(event.start_ms) <= at_ms
                    && at_ms < u64::from(event.end_ms)
            });
            if !declared {
                assert_eq!(
                    sample.to_bits(),
                    0.0f32.to_bits(),
                    "{} leaked at {index}",
                    speaker.input
                );
            }
        }
    }
}

fn seconds_to_ms(value: &str) -> u32 {
    let (whole, fraction) = value.split_once('.').unwrap();
    assert_eq!(fraction.len(), 3);
    whole
        .parse::<u32>()
        .unwrap()
        .checked_mul(1_000)
        .unwrap()
        .checked_add(fraction.parse::<u32>().unwrap())
        .unwrap()
}

#[test]
fn rttm_transcript_echoes_roles_and_overlaps_exactly_match_manifest() {
    let manifest = load_manifest();
    let expected = load_expected();
    assert_eq!(expected.schema, "expected_transcript.schema.json");
    assert_eq!(expected.schema_version, "1.0.0");
    assert_eq!(expected.fixture_id, manifest.fixture_id);
    let lines = fs::read_to_string(fixture_dir().join("expected.rttm")).unwrap();
    assert_eq!(lines.lines().count(), manifest.events.len());
    for (line, event) in lines.lines().zip(&manifest.events) {
        let f = line.split_whitespace().collect::<Vec<_>>();
        assert_eq!(f.len(), 10);
        assert_eq!(f[0], "SPEAKER");
        assert_eq!(f[1], manifest.fixture_id);
        assert_eq!(seconds_to_ms(f[3]), event.start_ms);
        assert_eq!(seconds_to_ms(f[4]), event.end_ms - event.start_ms);
        assert_eq!(f[7], event.speaker);
    }
    let overlap_groups = derived_overlap_groups(&manifest);
    assert_eq!(expected.segments.len(), manifest.events.len());
    for (segment, event) in expected.segments.iter().zip(&manifest.events) {
        let speaker = manifest
            .speakers
            .iter()
            .find(|s| s.id == event.speaker)
            .unwrap();
        assert_eq!(segment.id, event.id);
        assert_eq!(segment.source, event.source);
        assert_eq!(segment.speaker, event.speaker);
        assert_eq!(segment.role, speaker.role);
        assert_eq!(segment.start_ms, event.start_ms);
        assert_eq!(segment.end_ms, event.end_ms);
        assert_eq!(segment.text, event.text);
        assert_eq!(segment.kind, kind_for(event));
        assert_eq!(
            segment.overlap_group,
            overlap_groups.get(&event.id).copied()
        );
    }
    assert_eq!(expected.echoes.len(), manifest.echoes.len());
    for (annotation, echo) in expected.echoes.iter().zip(&manifest.echoes) {
        assert_eq!(annotation.id, echo.id);
        assert_eq!(annotation.canonical_segment, echo.event);
        assert_eq!(annotation.source, echo.source);
        assert_eq!(annotation.start_ms, echo.start_ms);
        assert_eq!(annotation.end_ms, echo.end_ms);
        assert_eq!(annotation.expected_disposition, "duplicate");
    }
}

#[test]
fn event_level_mixer_uses_only_declared_slices() {
    let manifest = load_manifest();
    let tracks = load_tracks(&manifest);
    for source in [Source::System, Source::Microphone] {
        let mixed = mix_source(&manifest, source, &tracks);
        for (index, sample) in mixed.iter().enumerate() {
            let at_ms = index as u64 * 1_000 / u64::from(manifest.sample_rate);
            let active = manifest.events.iter().any(|e| {
                e.source == source && u64::from(e.start_ms) <= at_ms && at_ms < u64::from(e.end_ms)
            }) || manifest.echoes.iter().any(|e| {
                e.source == source && u64::from(e.start_ms) <= at_ms && at_ms < u64::from(e.end_ms)
            });
            if !active {
                assert_eq!(
                    sample.to_bits(),
                    0.0f32.to_bits(),
                    "mixed source leaked at {index}"
                );
            }
        }
    }
}

#[test]
fn topology_contains_required_cases_and_overlap_math_is_safe() {
    let manifest = load_manifest();
    assert_eq!(
        overlap_ms(
            Interval {
                start_ms: 0,
                end_ms: 10
            },
            Interval {
                start_ms: 20,
                end_ms: 30
            }
        ),
        0
    );
    assert_eq!(
        manifest
            .speakers
            .iter()
            .filter(|s| s.role == Role::Interviewer)
            .count(),
        2
    );
    assert!(manifest
        .events
        .iter()
        .any(|e| e.labels.iter().any(|v| v == "handoff")));
    assert!(manifest
        .events
        .iter()
        .any(|e| e.labels.iter().any(|v| v == "backchannel") && e.end_ms - e.start_ms <= 1_000));
    assert!(manifest
        .events
        .iter()
        .any(|e| e.speaker == "host" && e.source == Source::Microphone));
    assert!(manifest
        .events
        .iter()
        .any(|e| e.speaker == "candidate" && e.source == Source::Microphone));
    assert!(!manifest.echoes.is_empty());
    for incoming in manifest.events.iter().filter(|e| e.interrupts.is_some()) {
        let active = manifest
            .events
            .iter()
            .find(|e| Some(e.id.as_str()) == incoming.interrupts.as_deref())
            .unwrap();
        assert!(
            overlap_ms(
                Interval {
                    start_ms: incoming.start_ms,
                    end_ms: incoming.end_ms
                },
                Interval {
                    start_ms: active.start_ms,
                    end_ms: active.end_ms
                }
            ) >= 500
        );
    }
}

#[test]
fn model_manifest_and_measured_artifacts_are_hash_pinned() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../enhancements/vad/spike");
    let models: ModelManifest = serde_json::from_value(read_json(&root.join("models.json")))
        .expect("strict model manifest");
    assert_eq!(models.schema_version, "1.0.0");
    assert_eq!(models.artifacts.len(), 2);
    let ids = models
        .artifacts
        .iter()
        .map(|a| a.id.as_str())
        .collect::<BTreeSet<_>>();
    assert_eq!(ids.len(), 2);
    assert!(ids.contains(models.selected.vad.as_str()));
    assert!(ids.contains(models.selected.speaker_embedding.as_str()));
    for artifact in &models.artifacts {
        assert!(matches!(
            artifact.kind.as_str(),
            "vad" | "speaker_embedding"
        ));
        assert!(
            !artifact.version.is_empty()
                && Path::new(&artifact.file_name)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("onnx"))
                && artifact.url.starts_with("https://")
                && artifact.license_url.starts_with("https://")
                && !artifact.license.is_empty()
        );
        assert!(
            artifact.sha256.len() == 64
                && artifact
                    .sha256
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        );
        assert!(artifact.bytes > 0);
    }
    let result = read_json(&root.join("windows-i7-1165g7.json"));
    assert_eq!(result["schemaVersion"], "1.1.0");
    assert_eq!(result["python"], models.runtime.python);
    assert_eq!(result["numpy"], models.runtime.numpy);
    assert_eq!(result["onnxRuntime"], models.runtime.onnxruntime);
    assert_eq!(result["sherpaOnnx"], models.runtime.sherpa_onnx);
    assert_eq!(result["provider"], models.runtime.provider);
    for (key, id) in [
        ("sileroVad", &models.selected.vad),
        ("speakerEmbedding", &models.selected.speaker_embedding),
    ] {
        let artifact = models.artifacts.iter().find(|a| &a.id == id).unwrap();
        assert_eq!(result[key]["artifactId"], artifact.id);
        assert_eq!(result[key]["artifactSha256"], artifact.sha256);
        assert_eq!(result[key]["artifactBytes"], artifact.bytes);
    }

    let quality = &result["sileroVad"]["quality"];
    assert_eq!(quality["fixtureId"], "panel_interruption_v1");
    assert_eq!(quality["threshold"], 0.5);
    assert_eq!(quality["chunkMs"], 32);
    assert_eq!(quality["contextSamples"], 64);
    assert_eq!(
        quality["method"],
        "raw_probability_without_phase2_endpointing"
    );
    let sources = quality["sources"]
        .as_array()
        .expect("Silero quality has per-source measurements");
    assert_eq!(sources.len(), 2);
    let measured_sources = sources
        .iter()
        .filter_map(|source| source["source"].as_str())
        .collect::<BTreeSet<_>>();
    assert_eq!(measured_sources, BTreeSet::from(["system", "microphone"]));
    for source in sources {
        assert!(source["chunks"].as_u64().is_some_and(|value| value > 0));
        assert!(source["speechChunks"]
            .as_u64()
            .is_some_and(|value| value > 0));
        assert!(source["groundTruthSpeechMs"]
            .as_u64()
            .is_some_and(|value| value > 0));
        for metric in ["missedSpeechPercent", "falseSpeechPercent"] {
            assert!(source[metric]
                .as_f64()
                .is_some_and(|value| (0.0..=100.0).contains(&value)));
        }
        assert_eq!(source["unmatchedGroundTruthSpans"], 0);
    }
    let aggregate = &quality["aggregate"];
    assert!(aggregate["groundTruthSpeechMs"]
        .as_u64()
        .is_some_and(|value| value > 0));
    for metric in ["missedSpeechPercent", "falseSpeechPercent"] {
        assert!(aggregate[metric]
            .as_f64()
            .is_some_and(|value| (0.0..=100.0).contains(&value)));
    }
    assert_eq!(aggregate["falseSpeechMs"], 0);
    assert_eq!(aggregate["unmatchedGroundTruthSpans"], 0);
}

#[test]
fn deterministic_baseline_report() {
    let manifest = load_manifest();
    let report = generate_report(&manifest, &load_tracks(&manifest));
    let rendered = format!("{}\n", serde_json::to_string_pretty(&report).unwrap());
    let path = fixture_dir().join("baseline.json");
    if std::env::var_os("UPDATE_VAD_PHASE0_BASELINE").is_some() {
        fs::write(&path, &rendered).unwrap();
    }
    assert_eq!(
        rendered,
        fs::read_to_string(path).unwrap(),
        "baseline drift; inspect before regenerating"
    );
}

#[test]
#[ignore = "manual Windows CPU baseline; timing is not deterministic"]
fn energy_vad_windows_cpu_spike() {
    use std::hint::black_box;
    use std::time::Instant;
    let manifest = load_manifest();
    let tracks = load_tracks(&manifest);
    let sources = [
        mix_source(&manifest, Source::System, &tracks),
        mix_source(&manifest, Source::Microphone, &tracks),
    ];
    let rounds = 500_u32;
    let began = Instant::now();
    let mut speech_frames = 0_u64;
    for _ in 0..rounds {
        for samples in &sources {
            let mut vad = Vad::new(VadConfig::default());
            for frame in samples.chunks_exact(320) {
                speech_frames += u64::from(vad.process(black_box(frame), FRAME_MS).is_speech());
            }
        }
    }
    black_box(speech_frames);
    let wall_seconds = began.elapsed().as_secs_f64();
    let audio_seconds = f64::from(rounds) * f64::from(manifest.duration_ms) * 2.0 / 1_000.0;
    println!("energy_vad rounds={rounds} audio_seconds={audio_seconds:.3} wall_seconds={wall_seconds:.6} rtf={:.9} speech_frames={speech_frames}", wall_seconds / audio_seconds);
}
