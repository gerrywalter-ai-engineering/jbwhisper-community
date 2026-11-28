// Real-time virus scanning of `target` is the usual cause of intermittent
// `link.exe` STATUS_IN_PAGE_ERROR failures on this project, and
// `npm run setup:build-env` fixes it. That check used to live here and has been
// removed: reading Defender's exclusion list requires administrator rights, so
// an ordinary build cannot tell whether the exclusion exists and warned every
// time regardless. A warning that is always wrong trains you to ignore linker
// output, which on Windows is where the real failures appear. See
// `docs/OPERATIONS.md`.

fn main() {
    tauri_build::build();
}
