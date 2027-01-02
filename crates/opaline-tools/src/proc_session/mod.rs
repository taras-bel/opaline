//! O8-08 — managed background and interactive PTY process sessions.
//! What this replaces: the shell tool's own documentation used to advise
//! `start /b CMD > LOG` / `nohup CMD &` for long-running work — orphaned
//! processes outside every discipline the product otherwise enforces
//! (no tree kill, no permission visibility on later reads, no exit
//! status, no way to type into a REPL). This module owns the lifecycle
//! honestly: one registry per agent runtime, ring-buffered output with
//! absolute offsets, cross-session isolation, and tree-kill on close.

pub mod ansi;
pub mod manager;
pub mod pty;
pub mod tools;
pub mod ring;
