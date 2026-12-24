//! The program. Everything is in the library, where tests can reach it.
#![cfg_attr(not(test), no_main)]

use std::ffi::{c_char, c_int};

/// The entry point as C knows it. Rust's own would first change how SIGPIPE is
/// treated and open what is closed, and a command started by `sandhopper run`
/// would inherit both.
///
/// # Safety
/// Called once, by the C runtime, with `argc` strings in `argv`.
#[allow(unsafe_code)]
// SAFETY: there is exactly one `main` in a program, and this is it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn main(argc: c_int, argv: *const *const c_char) -> c_int {
    // SAFETY: the C runtime passes argc C strings that live as long as the process.
    let arguments = unsafe { sandhopper::sys::arguments(argc, argv) };
    sandhopper::cli::main(&arguments)
}
