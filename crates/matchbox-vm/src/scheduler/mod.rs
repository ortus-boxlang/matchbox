//! The BoxLang compatible scheduler, built in layers (see `docs/design/scheduler-parity.md`).
//!
//! Everything here is free of the VM, the clock and threads: time is a parameter, so every rule is
//! a plain unit test. This module holds the time core and the cron parser; the task engine, the
//! scheduler core and the fiber driver build on them.

pub mod cron;
pub mod time;
