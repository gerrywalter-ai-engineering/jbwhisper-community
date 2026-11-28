//! WAV headers.
//!
//! A WAV file states its own length in a header written at the front, which is
//! the one thing a crash reliably ruins: the samples are on disk, the header
//! still says the file is empty, and every player refuses to open it.
//!
//! So nothing is recorded as WAV. Segments are raw PCM, which has no header to
//! be wrong about, and a header is written exactly once — at merge time, when
//! the length is already known.

use std::io::{Read, Seek, SeekFrom, Write};

use crate::error::{AppError, Result};

/// Bytes in a canonical 44-byte PCM WAV header.
pub const HEADER_BYTES: u64 = 44;

/// The shape of the samples in a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Format {
    pub sample_rate: u32,
    pub channels: u16,
    pub bits_per_sample: u16,
}

impl Format {
    /// What the audio pipeline produces: mono 16-bit at the working rate.
    pub const fn mono_16bit(sample_rate: u32) -> Self {
        Self {
            sample_rate,
            channels: 1,
            bits_per_sample: 16,
        }
    }

    pub const fn bytes_per_frame(self) -> u32 {
        self.channels as u32 * (self.bits_per_sample as u32 / 8)
    }

    /// Bytes per second of audio.
    pub const fn byte_rate(self) -> u32 {
        self.sample_rate * self.bytes_per_frame()
    }

    /// How long this many bytes of PCM lasts.
    pub fn duration_ms(self, pcm_bytes: u64) -> u64 {
        let rate = u64::from(self.byte_rate());
        if rate == 0 {
            return 0;
        }
        pcm_bytes * 1_000 / rate
    }
}

/// Write a 44-byte PCM WAV header for `pcm_bytes` of samples.
pub fn write_header(
    writer: &mut impl Write,
    format: Format,
    pcm_bytes: u32,
) -> std::io::Result<()> {
    // `RIFF` size counts everything after the first eight bytes.
    let riff_size = pcm_bytes.saturating_add(36);

    writer.write_all(b"RIFF")?;
    writer.write_all(&riff_size.to_le_bytes())?;
    writer.write_all(b"WAVE")?;

    writer.write_all(b"fmt ")?;
    writer.write_all(&16u32.to_le_bytes())?;
    writer.write_all(&1u16.to_le_bytes())?; // PCM, uncompressed.
    writer.write_all(&format.channels.to_le_bytes())?;
    writer.write_all(&format.sample_rate.to_le_bytes())?;
    writer.write_all(&format.byte_rate().to_le_bytes())?;
    writer.write_all(&(format.bytes_per_frame() as u16).to_le_bytes())?;
    writer.write_all(&format.bits_per_sample.to_le_bytes())?;

    writer.write_all(b"data")?;
    writer.write_all(&pcm_bytes.to_le_bytes())
}

/// Rewrite the sizes in a header that is already on disk.
///
/// Used after streaming the samples: the file is opened, the samples appended,
/// and only then is the length known.
pub fn patch_sizes(file: &mut std::fs::File, pcm_bytes: u32) -> std::io::Result<()> {
    file.seek(SeekFrom::Start(4))?;
    file.write_all(&pcm_bytes.saturating_add(36).to_le_bytes())?;
    file.seek(SeekFrom::Start(40))?;
    file.write_all(&pcm_bytes.to_le_bytes())?;
    file.seek(SeekFrom::End(0))?;
    Ok(())
}

/// What a WAV file on disk claims to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Described {
    pub format: Format,
    /// The sample length written in the header.
    pub declared_pcm_bytes: u64,
    /// The sample length the file actually has.
    pub actual_pcm_bytes: u64,
}

impl Described {
    /// Whether the header agrees with the file.
    ///
    /// A mismatch is the signature of an interrupted write, and it is the thing
    /// worth checking before calling a recording finished.
    pub const fn is_consistent(&self) -> bool {
        self.declared_pcm_bytes == self.actual_pcm_bytes
    }

    pub fn duration_ms(&self) -> u64 {
        self.format.duration_ms(self.actual_pcm_bytes)
    }
}

/// Read back what a WAV file says about itself.
pub fn describe(path: &std::path::Path) -> Result<Described> {
    let mut file = std::fs::File::open(path).map_err(|source| AppError::io(path, source))?;
    let length = file
        .metadata()
        .map_err(|source| AppError::io(path, source))?
        .len();

    if length < HEADER_BYTES {
        return Err(AppError::validation(format!(
            "{} is too short to be a WAV file",
            path.display()
        )));
    }

    let mut header = [0u8; HEADER_BYTES as usize];
    file.read_exact(&mut header)
        .map_err(|source| AppError::io(path, source))?;

    if &header[0..4] != b"RIFF" || &header[8..12] != b"WAVE" {
        return Err(AppError::validation(format!(
            "{} is not a WAV file",
            path.display()
        )));
    }

    Ok(Described {
        format: Format {
            channels: u16::from_le_bytes([header[22], header[23]]),
            sample_rate: u32::from_le_bytes([header[24], header[25], header[26], header[27]]),
            bits_per_sample: u16::from_le_bytes([header[34], header[35]]),
        },
        declared_pcm_bytes: u64::from(u32::from_le_bytes([
            header[40], header[41], header[42], header[43],
        ])),
        actual_pcm_bytes: length - HEADER_BYTES,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const FORMAT: Format = Format::mono_16bit(16_000);

    fn written(pcm: &[u8]) -> (tempfile::TempDir, std::path::PathBuf) {
        let directory = tempfile::tempdir().expect("temp dir");
        let path = directory.path().join("out.wav");

        let mut file = std::fs::File::create(&path).expect("create");
        write_header(&mut file, FORMAT, pcm.len() as u32).expect("header");
        file.write_all(pcm).expect("samples");
        drop(file);

        (directory, path)
    }

    #[test]
    fn a_header_is_forty_four_bytes() {
        let mut buffer = Vec::new();
        write_header(&mut buffer, FORMAT, 0).expect("written");
        assert_eq!(buffer.len() as u64, HEADER_BYTES);
    }

    #[test]
    fn the_format_survives_a_round_trip() {
        let (_directory, path) = written(&[0u8; 320]);
        let described = describe(&path).expect("described");

        assert_eq!(described.format, FORMAT);
        assert_eq!(described.actual_pcm_bytes, 320);
        assert!(described.is_consistent());
    }

    #[test]
    fn a_header_that_disagrees_with_the_file_is_caught() {
        // The signature of an interrupted write: samples on disk, header
        // still describing a shorter file.
        let (_directory, path) = written(&[0u8; 320]);

        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .expect("open");
        file.write_all(&[0u8; 64]).expect("extra samples");
        drop(file);

        let described = describe(&path).expect("described");
        assert!(!described.is_consistent());
        assert_eq!(described.declared_pcm_bytes, 320);
        assert_eq!(described.actual_pcm_bytes, 384);
    }

    #[test]
    fn patching_the_header_makes_it_agree_again() {
        let (_directory, path) = written(&[0u8; 320]);

        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .expect("open");
        file.seek(SeekFrom::End(0)).expect("seek");
        file.write_all(&[0u8; 64]).expect("extra samples");
        patch_sizes(&mut file, 384).expect("patched");
        drop(file);

        assert!(describe(&path).expect("described").is_consistent());
    }

    #[test]
    fn a_file_that_is_not_a_wav_is_rejected_rather_than_misread() {
        let directory = tempfile::tempdir().expect("temp dir");
        let path = directory.path().join("not.wav");
        std::fs::write(&path, vec![0u8; 128]).expect("write");

        assert!(describe(&path).is_err());
    }

    #[test]
    fn a_file_too_short_to_hold_a_header_is_rejected() {
        let directory = tempfile::tempdir().expect("temp dir");
        let path = directory.path().join("stub.wav");
        std::fs::write(&path, b"RIFF").expect("write");

        assert!(describe(&path).is_err());
    }

    #[test]
    fn duration_is_computed_from_the_byte_rate() {
        // 16 kHz mono 16-bit is 32000 bytes a second.
        assert_eq!(FORMAT.byte_rate(), 32_000);
        assert_eq!(FORMAT.duration_ms(32_000), 1_000);
        assert_eq!(FORMAT.duration_ms(16_000), 500);
        assert_eq!(FORMAT.duration_ms(0), 0);
    }

    #[test]
    fn a_zero_rate_format_reports_no_duration_rather_than_dividing_by_zero() {
        let broken = Format {
            sample_rate: 0,
            channels: 1,
            bits_per_sample: 16,
        };
        assert_eq!(broken.duration_ms(1_000), 0);
    }
}
