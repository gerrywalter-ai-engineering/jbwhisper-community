//! The GPT-Live voices, for the voice pickers.
//!
//! Copied from OpenAI's voice table ("Managing GPT-Live sessions", Voice
//! options, read 2026-12-22). The renderer groups them by language.
//!
//! `marin` is the documented default voice but is not a row of the published
//! table; it is listed first so the default is always offered. The table has
//! no Thai voice.

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveVoice {
    /// The API name sent in `audio.output.voice`.
    pub id: &'static str,
    pub name: &'static str,
    pub language: &'static str,
    /// "Regional influence" in OpenAI's table; empty where it says unspecified.
    pub region: &'static str,
    pub presentation: &'static str,
}

const fn voice(
    id: &'static str,
    name: &'static str,
    language: &'static str,
    region: &'static str,
    presentation: &'static str,
) -> LiveVoice {
    LiveVoice {
        id,
        name,
        language,
        region,
        presentation,
    }
}

pub const LIVE_VOICES: &[LiveVoice] = &[
    voice("marin", "Marin", "English", "", "Default"),
    voice("yomna", "Yomna", "Arabic", "Egyptian", "Feminine"),
    voice("nader", "Nader", "Arabic", "Egyptian", "Masculine"),
    voice("pearl", "Pearl", "English", "Australian", "Feminine"),
    voice("quartz", "Quartz", "English", "Australian", "Feminine"),
    voice("ripple", "Ripple", "English", "Australian", "Masculine"),
    voice("halo", "Halo", "English", "British", "Feminine"),
    voice("vesper", "Vesper", "English", "British", "Masculine"),
    voice("aabha", "Aabha", "English", "Indian", "Feminine"),
    voice("willow", "Willow", "English", "Irish", "Feminine"),
    voice("stone", "Stone", "English", "Irish", "Masculine"),
    voice("gleam", "Gleam", "English", "North American", "Feminine"),
    voice("meridian", "Meridian", "English", "North American", "Masculine"),
    voice("bossa", "Bossa", "Portuguese", "Brazilian", "Feminine"),
    voice("tempo", "Tempo", "Portuguese", "Brazilian", "Masculine"),
    voice("beacon", "Beacon", "English", "Filipino", "Masculine"),
    voice("delta", "Delta", "English", "Southern U.S.", "Feminine"),
    voice("cinder", "Cinder", "English", "Southern U.S.", "Masculine"),
    voice("calandria", "Calandria", "Spanish", "Argentine", "Feminine"),
    voice("compas", "Compás", "Spanish", "Argentine", "Masculine"),
    voice("hornero", "Hornero", "Spanish", "Argentine", "Masculine"),
    voice("luciernaga", "Luciérnaga", "Spanish", "Mexican", "Feminine"),
    voice("destello", "Destello", "Spanish", "Mexican", "Masculine"),
    voice("senda", "Senda", "Spanish", "Spain", "Feminine"),
    voice("lino", "Lino", "Spanish", "Spain", "Masculine"),
    voice("nuri", "Nuri", "German", "", "Feminine"),
    voice("juni", "Juni", "German", "", "Feminine"),
    voice("flitz", "Flitz", "German", "", "Masculine"),
    voice("brise", "Brise", "French", "", "Feminine"),
    voice("sillage", "Sillage", "French", "", "Masculine"),
    voice("nira", "Nira", "Hindi", "", "Feminine"),
    voice("harema", "Harema", "Japanese", "", "Feminine"),
    voice("shida", "Shida", "Japanese", "", "Masculine"),
    voice("noeul", "Noeul", "Korean", "", "Feminine"),
    voice("sandeul", "Sandeul", "Korean", "", "Masculine"),
    voice("bailin", "Bailin", "Mandarin Chinese", "", "Feminine"),
    voice("tanyang", "Tanyang", "Mandarin Chinese", "", "Masculine"),
    voice("yaz", "Yaz", "Turkish", "", "Feminine"),
    voice("orkun", "Orkun", "Turkish", "", "Masculine"),
];

/// Whether a configured voice is a listed API name. Unknown names are still
/// sent (OpenAI accepts names missing from its schema suggestions), so this is
/// for the picker's warning only.
pub fn is_known(voice: &str) -> bool {
    let voice = voice.trim();
    LIVE_VOICES.iter().any(|known| known.id == voice)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_holds_every_published_voice_once_and_the_defaults() {
        assert_eq!(LIVE_VOICES.len(), 39, "38 published rows plus the default marin");
        let mut ids: Vec<_> = LIVE_VOICES.iter().map(|voice| voice.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), LIVE_VOICES.len(), "no voice twice");
        // The configured defaults must be offered.
        for default in ["marin", "meridian"] {
            assert!(is_known(default), "{default}");
        }
        assert!(!is_known("alloy-ish"));
    }
}
