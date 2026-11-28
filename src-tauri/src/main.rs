// Release builds are a desktop app, not a console program.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    sb_interviewer_lib::run();
}
