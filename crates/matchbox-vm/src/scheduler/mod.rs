//! The BoxLang compatible scheduler, built in layers (see `docs/design/scheduler-parity.md`).
//!
//! Everything here is free of the VM, the clock and threads: time is a parameter, so every rule is
//! a plain unit test. This module holds the time core, the cron parser and the task engine ([`task`]); the
//! scheduler core and the fiber driver build on them.

pub mod calendar;
pub mod cluster;
pub mod cron;
pub mod record;
pub mod scheduler;
pub mod settings;
pub mod task;
pub mod time;
