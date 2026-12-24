//! A2A Studio desktop shell binary entry point.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    a2a_desktop::run();
}
