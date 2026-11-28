//! Device enumeration.
//!
//! Windows exposes capture endpoints (microphones) and render endpoints
//! (speakers, headsets, virtual cables). Both matter here: the candidate's voice
//! arrives on a capture endpoint, and the interviewer's voice arrives on a
//! *render* endpoint, because it is being played by Teams or Meet. WASAPI can
//! record a render endpoint in loopback mode, and cpal enables that
//! automatically when an input stream is opened on an output device.

use cpal::traits::{DeviceTrait, HostTrait};
use serde::Serialize;

use crate::audio::frame::AudioSource;
use crate::error::{AppError, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceDirection {
    /// A capture endpoint: microphones, line in.
    Input,
    /// A render endpoint, recorded in loopback: speakers, headsets.
    Output,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioDeviceInfo {
    pub name: String,
    pub direction: DeviceDirection,
    pub is_default: bool,
    /// The rate the driver reports for its shared-mode format. Everything is
    /// resampled to the pipeline rate regardless.
    pub sample_rate: u32,
    pub channels: u16,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceCatalogue {
    pub inputs: Vec<AudioDeviceInfo>,
    pub outputs: Vec<AudioDeviceInfo>,
}

impl DeviceCatalogue {
    /// Cheap identity for change detection, so hot-plug polling can tell
    /// "same devices" from "something moved" without deep comparison.
    pub fn fingerprint(&self) -> String {
        let mut parts: Vec<&str> = self
            .inputs
            .iter()
            .chain(self.outputs.iter())
            .map(|device| device.name.as_str())
            .collect();
        parts.sort_unstable();
        parts.join("\u{1f}")
    }
}

/// Enumerate everything currently attached.
///
/// Blocking: WASAPI enumeration talks to the audio service and can take tens of
/// milliseconds, so callers run this off the async runtime.
pub fn catalogue() -> Result<DeviceCatalogue> {
    let host = cpal::default_host();

    let default_input = host
        .default_input_device()
        .and_then(|device| device_name(&device));
    let default_output = host
        .default_output_device()
        .and_then(|device| device_name(&device));

    let inputs = host
        .input_devices()
        .map_err(|error| AppError::internal(format!("could not list input devices: {error}")))?
        .filter_map(|device| describe(&device, DeviceDirection::Input, default_input.as_deref()))
        .collect();

    let outputs = host
        .output_devices()
        .map_err(|error| AppError::internal(format!("could not list output devices: {error}")))?
        .filter_map(|device| describe(&device, DeviceDirection::Output, default_output.as_deref()))
        .collect();

    Ok(DeviceCatalogue { inputs, outputs })
}

/// Which endpoint direction a source is captured from.
///
/// System audio is the interesting one: it is recorded from an *output* device
/// in loopback.
pub const fn direction_for(source: AudioSource) -> DeviceDirection {
    match source {
        AudioSource::System => DeviceDirection::Output,
        AudioSource::Microphone | AudioSource::Aux => DeviceDirection::Input,
    }
}

/// Find a device by name, falling back to the platform default.
///
/// A named device that has been unplugged deliberately does *not* silently fall
/// back: capturing the built-in microphone when the user selected a headset
/// would be worse than reporting the problem.
pub fn resolve(direction: DeviceDirection, requested: Option<&str>) -> Result<cpal::Device> {
    let host = cpal::default_host();

    let Some(requested) = requested else {
        return match direction {
            DeviceDirection::Input => host.default_input_device(),
            DeviceDirection::Output => host.default_output_device(),
        }
        .ok_or_else(|| {
            AppError::internal(format!(
                "Windows reports no default {} device",
                match direction {
                    DeviceDirection::Input => "recording",
                    DeviceDirection::Output => "playback",
                }
            ))
        });
    };

    let mut devices = match direction {
        DeviceDirection::Input => host.input_devices(),
        DeviceDirection::Output => host.output_devices(),
    }
    .map_err(|error| AppError::internal(format!("could not list audio devices: {error}")))?;

    devices
        .find(|device| device_name(device).as_deref() == Some(requested))
        .ok_or_else(|| {
            AppError::validation(format!(
                "audio device `{requested}` is not connected; choose another in the audio settings"
            ))
        })
}

/// Default shared-mode format for a device, in the direction it will be used.
pub fn default_config(
    device: &cpal::Device,
    direction: DeviceDirection,
) -> Result<cpal::SupportedStreamConfig> {
    let config = match direction {
        DeviceDirection::Input => device.default_input_config(),
        // Loopback capture runs at the render endpoint's own format.
        DeviceDirection::Output => device.default_output_config(),
    };

    config.map_err(|error| {
        AppError::internal(format!(
            "could not read the default format for `{}`: {error}",
            device_name(device).unwrap_or_else(|| "unknown device".into())
        ))
    })
}

pub fn device_name(device: &cpal::Device) -> Option<String> {
    device
        .description()
        .ok()
        .map(|description| description.name().to_owned())
}

fn describe(
    device: &cpal::Device,
    direction: DeviceDirection,
    default_name: Option<&str>,
) -> Option<AudioDeviceInfo> {
    let name = device_name(device)?;
    // A device that cannot report a format cannot be opened either; leaving it
    // out of the list is kinder than offering a choice that fails.
    let config = default_config(device, direction).ok()?;

    Some(AudioDeviceInfo {
        is_default: Some(name.as_str()) == default_name,
        name,
        direction,
        sample_rate: config.sample_rate(),
        channels: config.channels(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_audio_comes_from_a_render_endpoint() {
        // This is the whole trick behind hearing the interviewer: their voice is
        // being *played*, not recorded.
        assert_eq!(direction_for(AudioSource::System), DeviceDirection::Output);
        assert_eq!(
            direction_for(AudioSource::Microphone),
            DeviceDirection::Input
        );
    }

    #[test]
    fn fingerprints_ignore_ordering_but_notice_a_new_device() {
        let make = |names: &[&str]| DeviceCatalogue {
            inputs: names
                .iter()
                .map(|name| AudioDeviceInfo {
                    name: (*name).to_owned(),
                    direction: DeviceDirection::Input,
                    is_default: false,
                    sample_rate: 48_000,
                    channels: 2,
                })
                .collect(),
            outputs: Vec::new(),
        };

        assert_eq!(
            make(&["Headset", "Webcam"]).fingerprint(),
            make(&["Webcam", "Headset"]).fingerprint()
        );
        assert_ne!(
            make(&["Headset"]).fingerprint(),
            make(&["Headset", "Webcam"]).fingerprint()
        );
    }

    /// Enumeration must not panic on whatever hardware the developer has, and
    /// must not require a device to exist (CI runners have none).
    #[test]
    fn enumeration_succeeds_or_fails_cleanly() {
        match catalogue() {
            Ok(devices) => {
                for device in devices.inputs.iter().chain(devices.outputs.iter()) {
                    assert!(!device.name.is_empty());
                    assert!(device.sample_rate > 0);
                    assert!(device.channels > 0);
                }
            }
            Err(error) => assert_eq!(error.kind(), "internal"),
        }
    }
}
