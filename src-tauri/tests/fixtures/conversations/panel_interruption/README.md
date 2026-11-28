# Canonical four-person panel fixture

`panel_interruption_v1` is a deterministic, device-free input for the
source-aware audio work. Each WAV is a 57-second, timeline-aligned, isolated
speaker track: 16,000 Hz, mono, signed PCM16. Priya and Tom are assigned to the
logical `system` source; Candidate and Host are assigned to logical
`microphone`. The echo instruction deliberately copies Tom onto `microphone`
without contaminating the isolated speaker files.

The recordings were generated locally with the Windows voices and toolchain
recorded in `provenance.json`. They contain only the project-authored synthetic
script in `manifest.json`; no human voice or biometric enrollment data is
present. Run `./generate_fixture.ps1 -VerifyOnly` to verify all checked hashes.
Windows speech output is not byte-stable across OS/voice updates, so the script
generates only into an explicit non-canonical `-OutputDirectory` and refuses to
overwrite this directory. Candidate replacements must be reviewed before their
hashes and baseline change.

The files are approved only as repository test fixtures and are excluded from
application packaging. No speech engine or voice model is redistributed.
External redistribution remains subject to legal review because the Windows
speech documentation does not state an explicit output-redistribution grant;
the exact disposition is recorded in `provenance.json` rather than assumed.

The manifest is the scheduling authority. `expected.rttm` is acoustic speaker
ground truth and intentionally contains concurrent rows. The expected
transcript adds semantic role, hand-off, interruption, backchannel, overlap,
and duplicate disposition annotations. RTTM excludes the echo copy because it
is the same acoustic event, not an additional speaker turn.

Phase 0 validates these artifacts but does not inject them into production.
The direct-mode mixer and capture boundary arrive in Phase 7.
