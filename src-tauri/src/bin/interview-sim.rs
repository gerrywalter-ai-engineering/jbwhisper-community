//! A scripted two-voice interview, played into the application's own capture.
//!
//! `mirror-sim` develops the phone against a scripted interview by faking the
//! bridge frames. This does the opposite and harder thing: it drives the real
//! pipeline from the outside, through audio, so transcription, understanding,
//! retrieval, the answer and the vault write all happen for real. Nothing here
//! talks to the application — it plays sound, and the application hears it the
//! same way it hears a person.
//!
//! ## The routing, which is the whole trick
//!
//! An interview has two speakers on two channels, and a test that plays both
//! through one speaker gets both channels transcribing the same words. So each
//! voice goes to its own render endpoint, and the application is pointed at a
//! different tap for each:
//!
//! ```text
//!   interviewer.wav ──► "Lautsprecher (RODE)" ──► WASAPI loopback ──► system
//!   candidate.wav   ──► "Speaker (Realtek)"   ──► Stereomix        ──► microphone
//! ```
//!
//! Both taps are digital. Nothing is played out loud that has to be picked up
//! by a real microphone, so the test is silent-capable, repeatable, and immune
//! to the room. The two endpoints are genuinely independent: audio sent to one
//! never appears on the other, which is what makes the interviewer and the
//! candidate distinguishable at all.
//!
//! ## Running it
//!
//! ```text
//! cargo run --bin interview-sim -- devices
//! cargo run --bin interview-sim -- conversation \
//!     --interviewer-device "Lautsprecher (2- RODE NT-USB)" \
//!     --candidate-device   "Speaker (Realtek(R) Audio)" \
//!     --dir <folder with act1/act2/act3 wavs>
//! ```
//!
//! The gaps between acts are not padding. After the interviewer stops there has
//! to be room for the whole loop — understanding, retrieval, the answer, the
//! vault write — before the candidate starts talking over it, and the same
//! again before the follow-up. They are the reason a three-act conversation
//! takes about three minutes rather than two.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, StreamTrait};

use sb_interviewer_lib::audio::devices::{self, DeviceDirection};

const AUDIBLE_ROUTE_PEAK: f32 = 0.01;

/// One turn of the scripted conversation.
struct Act {
    /// What the log and the operator should call it.
    label: &'static str,
    file: &'static str,
    /// Which voice, and therefore which endpoint.
    speaker: Speaker,
    /// How long to wait *after* it finishes, for the pipeline to catch up.
    settle: Duration,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Speaker {
    Interviewer,
    Candidate,
}

/// The conversation.
///
/// An opening question, then three rounds of candidate-answer and follow-up.
/// Each candidate turn plants exactly one fact that appears nowhere else --
/// Redpanda and nineteen partitions, eleven weeks and ninety minutes, Postgres
/// and Materialize -- and each follow-up deliberately names none of them
/// ("why did that matter?", "how did you handle the fallout?").
///
/// That asymmetry is the entire test. An answer that is tracking the
/// conversation reaches back for the fact the follow-up is pointing at; an
/// answer that is merely re-answering the opening question cannot name it,
/// because it was never said anywhere else. "Does it track or is it repeating
/// itself" stops being a judgement call and becomes a string search.
///
/// Candidate turns are short on purpose. A provider commits speech as many
/// small segments, so a minute-long answer used to evict its own opening from
/// the answer's context before anyone could ask about it.
const SCRIPT: &[Act] = &[
    Act {
        label: "the opening question",
        file: "c1-question.wav",
        speaker: Speaker::Interviewer,
        settle: Duration::from_secs(30),
    },
    Act {
        label: "candidate answers - plants Redpanda / nineteen partitions",
        file: "c2-answer.wav",
        speaker: Speaker::Candidate,
        // A candidate turn generates nothing; it only has to be transcribed
        // and committed before the follow-up refers back to it.
        settle: Duration::from_secs(9),
    },
    Act {
        label: "follow-up 1 - names nothing",
        file: "c3-follow1.wav",
        speaker: Speaker::Interviewer,
        settle: Duration::from_secs(30),
    },
    Act {
        label: "candidate answers - plants eleven weeks / ninety minutes",
        file: "c4-answer.wav",
        speaker: Speaker::Candidate,
        settle: Duration::from_secs(9),
    },
    Act {
        label: "follow-up 2 - names nothing",
        file: "c5-follow2.wav",
        speaker: Speaker::Interviewer,
        settle: Duration::from_secs(30),
    },
    Act {
        label: "candidate answers - plants Postgres / Materialize",
        file: "c6-answer.wav",
        speaker: Speaker::Candidate,
        settle: Duration::from_secs(9),
    },
    Act {
        label: "follow-up 3 - names nothing",
        file: "c7-follow3.wav",
        speaker: Speaker::Interviewer,
        settle: Duration::from_secs(32),
    },
];

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let command = args.first().map_or("help", String::as_str);

    match command {
        "devices" => list_devices(),
        "check" => match check_route(&args) {
            Ok(()) => {}
            Err(error) => {
                eprintln!("interview-sim: {error}");
                std::process::exit(1);
            }
        },
        "play" => match play_one(&args) {
            Ok(()) => {}
            Err(error) => {
                eprintln!("interview-sim: {error}");
                std::process::exit(1);
            }
        },
        "live-test" => match run_live_test(&args) {
            Ok(()) => {}
            Err(error) => {
                eprintln!("interview-sim: {error}");
                std::process::exit(1);
            }
        },
        "conversation" => match run_conversation(&args) {
            Ok(()) => {}
            Err(error) => {
                eprintln!("interview-sim: {error}");
                std::process::exit(1);
            }
        },
        _ => {
            eprintln!(
                "usage:\n  \
                 interview-sim devices\n  \
                 interview-sim play --device NAME --wav PATH\n  \
                 interview-sim conversation --interviewer-device NAME --candidate-device NAME --dir PATH\n  \
                 interview-sim live-test --device NAME --dir PATH --sessions PATH"
            );
            std::process::exit(2);
        }
    }
}

/// Does audio played to one endpoint actually arrive on the channel that is
/// supposed to hear it?
///
/// The question that cost a whole four-minute run before this existed. Playing
/// to an endpoint succeeds whether or not anything is listening, so "the file
/// played and no error appeared" says nothing about whether the application
/// heard a word of it.
///
/// Two routes matter here and they fail differently:
///
/// * **Loopback** (no `--listen`): the render endpoint's own digital tap. A
///   render endpoint with nothing plugged into it can accept a stream and hand
///   back silence.
/// * **Acoustic** (`--listen "Mikrofon (...)"`): out of the speakers and back
///   in through a real microphone standing next to them. This is how a
///   candidate answering out loud actually reaches the application, and it
///   depends on speaker volume and the room rather than on anything in code.
///
/// Either way this plays a clip, captures at the same time, and reports the
/// peak. Ten seconds to learn the route is dead, instead of four minutes.
fn check_route(args: &[String]) -> Result<(), String> {
    let name = flag(args, "--device").ok_or("--device is required")?;
    let wav = flag(args, "--wav").ok_or("--wav is required")?;
    let listen = flag(args, "--listen");

    // Absent `--listen` this is the render endpoint's own loopback; with it,
    // a genuinely separate capture endpoint such as a microphone.
    let (listen_name, direction) = match listen {
        Some(other) => (other, DeviceDirection::Input),
        None => (name, DeviceDirection::Output),
    };
    let device = devices::resolve(direction, Some(listen_name))
        .map_err(|error| format!("{listen_name}: {error}"))?;
    let supported = devices::default_config(&device, direction)
        .map_err(|error| format!("{listen_name}: {error}"))?;
    let config: cpal::StreamConfig = supported.config();

    let peak = Arc::new(std::sync::Mutex::new(0.0f32));
    let observed = Arc::clone(&peak);
    let listener = device
        .build_input_stream::<f32, _, _>(
            config,
            move |data: &[f32], _info: &cpal::InputCallbackInfo| {
                let loudest = data
                    .iter()
                    .fold(0.0f32, |acc, sample| acc.max(sample.abs()));
                let mut current = observed
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if loudest > *current {
                    *current = loudest;
                }
            },
            |error| eprintln!("loopback error: {error}"),
            None,
        )
        .map_err(|error| format!("{listen_name}: could not open capture: {error}"))?;
    listener
        .play()
        .map_err(|error| format!("{listen_name}: {error}"))?;

    match listen {
        Some(_) => println!("listening on `{listen_name}` while playing {wav} to `{name}` ..."),
        None => println!("listening on the loopback of `{name}` while playing {wav} ..."),
    }
    play(Path::new(wav), name)?;
    std::thread::sleep(Duration::from_millis(400));
    drop(listener);

    let loudest = *peak
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // A digital tap reproduces the clip, so it peaks near full scale. A
    // microphone across a room is far quieter but still an order of magnitude
    // above its own noise floor, so one threshold serves both.
    if loudest >= AUDIBLE_ROUTE_PEAK {
        println!("OK   peak {loudest:.4} - `{listen_name}` hears audio played to `{name}`");
        Ok(())
    } else {
        Err(format!(
            "peak {loudest:.4} - `{listen_name}` heard nothing while `{name}` played. Audio on \
             this route will never reach the application, whatever the player reports."
        ))
    }
}

fn list_devices() {
    match devices::catalogue() {
        Ok(catalogue) => {
            println!("render endpoints (a voice can be played to these):");
            for device in &catalogue.outputs {
                let flag = if device.is_default { " [default]" } else { "" };
                println!("  {}{flag}", device.name);
            }
            println!("\ncapture endpoints (the application can listen on these):");
            for device in &catalogue.inputs {
                let flag = if device.is_default { " [default]" } else { "" };
                println!("  {}{flag}", device.name);
            }
        }
        Err(error) => eprintln!("could not list devices: {error}"),
    }
}

fn flag<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    let index = args.iter().position(|arg| arg == name)?;
    args.get(index + 1).map(String::as_str)
}

fn run_conversation(args: &[String]) -> Result<(), String> {
    let interviewer = flag(args, "--interviewer-device")
        .ok_or("--interviewer-device is required; run `interview-sim devices` to see the names")?;
    let candidate = flag(args, "--candidate-device").ok_or("--candidate-device is required")?;
    let dir = PathBuf::from(flag(args, "--dir").ok_or("--dir is required")?);

    if interviewer == candidate {
        // The failure this check exists to prevent is subtle and wastes a whole
        // run: both voices land on both channels, every line is transcribed
        // twice, and the reading is nonsense for reasons that look like a model
        // problem rather than a wiring one.
        return Err("the two voices must play to different endpoints, or both \
                    channels hear both speakers"
            .to_owned());
    }

    // Fail before playing anything rather than half way through act two.
    for act in SCRIPT {
        let path = dir.join(act.file);
        if !path.is_file() {
            return Err(format!("missing audio: {}", path.display()));
        }
    }

    println!("interviewer -> {interviewer}");
    println!("candidate   -> {candidate}");
    println!();

    let began = Instant::now();
    for act in SCRIPT {
        let device_name = match act.speaker {
            Speaker::Interviewer => interviewer,
            Speaker::Candidate => candidate,
        };
        let path = dir.join(act.file);

        println!(
            "[{:>6.1}s] {} ({})",
            began.elapsed().as_secs_f32(),
            act.label,
            act.file
        );
        play(&path, device_name)?;
        println!(
            "[{:>6.1}s]   finished; giving the pipeline {}s",
            began.elapsed().as_secs_f32(),
            act.settle.as_secs()
        );
        std::thread::sleep(act.settle);
    }
    println!(
        "\n[{:>6.1}s] conversation complete",
        began.elapsed().as_secs_f32()
    );
    Ok(())
}

/// Play one WAV to one named render endpoint, blocking until it is done.
/// Play one file to one endpoint, and block until it has finished.
///
/// The primitive [`run_conversation`] was built on, exposed so that something
/// outside this binary can decide *when* to speak. A training session is driven
/// by the application rather than by a script — the question comes from a model
/// and arrives when it arrives — so a smoke test has to wait for the question,
/// then answer. A three-act script cannot express that; a play-one-file command
/// can.
///
/// Blocking is the contract. The caller is a test harness that needs to know
/// the answer has been fully spoken before it looks for what the application
/// made of it.
/// A live interview, answered by the running application, one question at a
/// time: each WAV in `--dir` (sorted by name) is played as the interviewer on
/// `--device`, and the next one only once the application's interview record
/// in `--sessions` shows the answer to it has finished.
///
/// It reads the record the application writes anyway and talks to nothing
/// else, so it tests exactly what a real call does.
fn run_live_test(args: &[String]) -> Result<(), String> {
    let device = flag(args, "--device").ok_or("--device is required")?;
    let dir = PathBuf::from(flag(args, "--dir").ok_or("--dir is required")?);
    let sessions = PathBuf::from(flag(args, "--sessions").ok_or("--sessions is required")?);
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .map_err(|error| format!("{}: {error}", dir.display()))?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "wav"))
        .collect();
    files.sort();
    if files.is_empty() {
        return Err(format!("no .wav files in {}", dir.display()));
    }
    let started = std::time::SystemTime::now();
    for (index, file) in files.iter().enumerate() {
        // An interruption is played over the answer to the previous question:
        // wait only until that answer has begun, then a few seconds more.
        let interrupts = file
            .file_name()
            .is_some_and(|name| name.to_string_lossy().contains("interrupt"));
        if interrupts {
            let size = record_size(&sessions, started);
            let deadline = Instant::now() + Duration::from_secs(60);
            while record_size(&sessions, started) == size && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(300));
            }
            std::thread::sleep(Duration::from_secs(5));
            println!("[{:>3}s] interrupting the answer", elapsed_s(started));
        }
        let before = finished_answers(&sessions, started);
        println!(
            "[{:>3}s] question {} of {}: {}",
            elapsed_s(started),
            index + 1,
            files.len(),
            file.file_name().unwrap_or_default().to_string_lossy()
        );
        play(file, device)?;
        if index + 1 == files.len() {
            println!(
                "[{:>3}s] last question played; waiting for its answer",
                elapsed_s(started)
            );
        }
        // The question after an interruption is played straight after it.
        let next_interrupts = files.get(index + 1).is_some_and(|next| {
            next.file_name()
                .is_some_and(|name| name.to_string_lossy().contains("interrupt"))
        });
        if next_interrupts {
            continue;
        }
        // Wait for a new finished answer, then for the record to go quiet:
        // Agent 02 has said what it was going to say.
        let deadline = Instant::now() + Duration::from_secs(90);
        let mut answered = false;
        let mut last_change = Instant::now();
        let mut last_size = record_size(&sessions, started);
        while Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(500));
            let size = record_size(&sessions, started);
            if size != last_size {
                last_size = size;
                last_change = Instant::now();
            }
            if finished_answers(&sessions, started) > before {
                answered = true;
            }
            if answered && last_change.elapsed() >= Duration::from_secs(3) {
                break;
            }
        }
        println!(
            "[{:>3}s] {}",
            elapsed_s(started),
            if answered {
                "answered"
            } else {
                "no answer within 90 s; going on"
            }
        );
    }
    println!("[{:>3}s] live test done", elapsed_s(started));
    Ok(())
}

fn elapsed_s(since: std::time::SystemTime) -> u64 {
    since.elapsed().map_or(0, |elapsed| elapsed.as_secs())
}

/// The interview records written since the test started.
fn records_since(sessions: &Path, since: std::time::SystemTime) -> Vec<PathBuf> {
    std::fs::read_dir(sessions)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter(|entry| {
                    entry
                        .metadata()
                        .and_then(|meta| meta.modified())
                        .is_ok_and(|modified| modified >= since)
                })
                .map(|entry| entry.path())
                .filter(|path| {
                    path.extension()
                        .is_some_and(|extension| extension == "jsonl")
                })
                .collect()
        })
        .unwrap_or_default()
}

fn record_size(sessions: &Path, since: std::time::SystemTime) -> u64 {
    records_since(sessions, since)
        .iter()
        .filter_map(|path| std::fs::metadata(path).ok())
        .map(|meta| meta.len())
        .sum()
}

/// Finished original answers in those records.
fn finished_answers(sessions: &Path, since: std::time::SystemTime) -> usize {
    records_since(sessions, since)
        .iter()
        .filter_map(|path| std::fs::read_to_string(path).ok())
        .flat_map(|text| text.lines().map(str::to_owned).collect::<Vec<_>>())
        .filter(|line| line.contains("\"answer_finished\"") && line.contains("\"done\""))
        .count()
}

fn play_one(args: &[String]) -> Result<(), String> {
    let device = flag(args, "--device").ok_or("--device is required")?;
    let wav = flag(args, "--wav").ok_or("--wav is required")?;
    let path = PathBuf::from(wav);
    if !path.is_file() {
        return Err(format!("{wav}: no such file"));
    }

    let started = Instant::now();
    play(&path, device)?;
    // On stdout and machine-readable: the harness times its next step against
    // how long the answer actually took to speak.
    println!(
        "played {} to {device} in {:.1}s",
        path.display(),
        started.elapsed().as_secs_f64()
    );
    Ok(())
}

fn play(path: &Path, device_name: &str) -> Result<(), String> {
    let clip = Wav::read(path)?;
    let device = devices::resolve(DeviceDirection::Output, Some(device_name))
        .map_err(|error| format!("{device_name}: {error}"))?;
    let supported = device
        .default_output_config()
        .map_err(|error| format!("{device_name}: no output config: {error}"))?;
    let config: cpal::StreamConfig = supported.config();

    let channels = config.channels as usize;
    let device_rate = f64::from(config.sample_rate);
    let source_rate = f64::from(clip.sample_rate);
    // Nearest-neighbour against the device clock. Speech into a transcriber
    // does not need better, and a resampler here would be a second thing that
    // can be wrong when a test fails.
    let step = source_rate / device_rate;

    let done = Arc::new(AtomicBool::new(false));
    let finished = Arc::clone(&done);
    // Taken before the samples move into the callback.
    let clip_secs = clip.duration_secs();
    let samples = clip.samples;
    let mut cursor = 0.0f64;

    let stream = device
        .build_output_stream(
            config,
            move |out: &mut [f32], _info: &cpal::OutputCallbackInfo| {
                for frame in out.chunks_mut(channels) {
                    let index = cursor as usize;
                    let value = if index < samples.len() {
                        cursor += step;
                        samples[index]
                    } else {
                        finished.store(true, Ordering::Relaxed);
                        0.0
                    };
                    // The same sample to every channel: the source is mono and
                    // panning it would only make one ear quieter.
                    for slot in frame.iter_mut() {
                        *slot = value;
                    }
                }
            },
            |error| eprintln!("output stream error: {error}"),
            None,
        )
        .map_err(|error| format!("{device_name}: could not open output: {error}"))?;

    stream
        .play()
        .map_err(|error| format!("{device_name}: could not start: {error}"))?;

    // Bounded by the clip's own length plus slack, so a driver that never
    // reports completion cannot hang the run.
    let expected = Duration::from_secs_f64(clip_secs + 2.0);
    let deadline = Instant::now() + expected;
    while !done.load(Ordering::Relaxed) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    // Let the last buffer actually reach the endpoint before tearing down.
    std::thread::sleep(Duration::from_millis(250));
    drop(stream);
    Ok(())
}

/// The little of the WAV format this needs.
///
/// Deliberately not a dependency. The files come from one generator producing
/// 16-bit PCM, and a parser that handles exactly that is twenty lines and
/// cannot surprise anybody.
struct Wav {
    samples: Vec<f32>,
    sample_rate: u32,
}

impl Wav {
    fn duration_secs(&self) -> f64 {
        self.samples.len() as f64 / f64::from(self.sample_rate)
    }

    fn read(path: &Path) -> Result<Self, String> {
        let bytes = std::fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
        if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
            return Err(format!("{}: not a RIFF/WAVE file", path.display()));
        }

        let mut channels = 0u16;
        let mut sample_rate = 0u32;
        let mut bits = 0u16;
        let mut data: Option<&[u8]> = None;

        // Walk the chunks rather than assuming the layout: SAPI writes a `fact`
        // chunk between `fmt ` and `data` often enough to matter.
        let mut offset = 12usize;
        while offset + 8 <= bytes.len() {
            let id = &bytes[offset..offset + 4];
            let size = u32::from_le_bytes(
                bytes[offset + 4..offset + 8]
                    .try_into()
                    .map_err(|_| "truncated chunk header".to_owned())?,
            ) as usize;
            let body = offset + 8;
            let end = body.saturating_add(size).min(bytes.len());

            if id == b"fmt " && size >= 16 {
                channels = u16::from_le_bytes(bytes[body + 2..body + 4].try_into().unwrap());
                sample_rate = u32::from_le_bytes(bytes[body + 4..body + 8].try_into().unwrap());
                bits = u16::from_le_bytes(bytes[body + 14..body + 16].try_into().unwrap());
            } else if id == b"data" {
                data = Some(&bytes[body..end]);
            }
            // Chunks are word-aligned.
            offset = body + size + (size & 1);
        }

        let data = data.ok_or_else(|| format!("{}: no data chunk", path.display()))?;
        if bits != 16 {
            return Err(format!(
                "{}: only 16-bit PCM is supported, got {bits}",
                path.display()
            ));
        }
        if sample_rate == 0 || channels == 0 {
            return Err(format!("{}: no usable fmt chunk", path.display()));
        }

        // Downmix to mono: one voice, and the endpoints are fed the same sample
        // on every channel anyway.
        let channels = channels as usize;
        let samples: Vec<f32> = data
            .chunks_exact(2 * channels)
            .map(|frame| {
                let sum: f32 = frame
                    .chunks_exact(2)
                    .map(|pair| f32::from(i16::from_le_bytes([pair[0], pair[1]])) / 32_768.0)
                    .sum();
                sum / channels as f32
            })
            .collect();

        Ok(Self {
            samples,
            sample_rate,
        })
    }
}
