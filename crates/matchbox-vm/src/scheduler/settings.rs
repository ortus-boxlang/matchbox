//! The `scheduler` settings of `boxlang.json` that the executor reads. The cluster settings are in
//! [`super::cluster`].

/// How long a shutdown waits, from the `scheduler` block of `boxlang.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SchedulerSettings {
    /// `shutdownGraceSeconds`: how long a shutdown waits for runs in progress before it interrupts them.
    /// 0 skips the wait.
    pub shutdown_grace_seconds: u64,
    /// `shutdownInterruptGraceSeconds`: how long it waits after interrupting before it gives up on them.
    pub shutdown_interrupt_grace_seconds: u64,
}

impl Default for SchedulerSettings {
    fn default() -> Self {
        Self { shutdown_grace_seconds: 15, shutdown_interrupt_grace_seconds: 5 }
    }
}

impl SchedulerSettings {
    /// Reads the settings from the parsed `boxlang.json`. A missing block or key keeps BoxLang's default.
    ///
    /// # Errors
    ///
    /// Fails when one of the two settings is not a whole number of seconds, 0 or more.
    ///
    /// # Examples
    ///
    /// ```
    /// use matchbox_vm::scheduler::settings::SchedulerSettings;
    /// let json: serde_json::Value = serde_json::from_str(r#"{"scheduler":{"shutdownGraceSeconds":2}}"#).unwrap();
    /// let settings = SchedulerSettings::from_json(&json).unwrap();
    /// assert_eq!((settings.shutdown_grace_seconds, settings.shutdown_interrupt_grace_seconds), (2, 5));
    /// ```
    pub fn from_json(json: &serde_json::Value) -> Result<Self, String> {
        let mut settings = Self::default();
        let Some(scheduler) = json.get("scheduler") else { return Ok(settings) };
        for (key, target) in [
            ("shutdownGraceSeconds", &mut settings.shutdown_grace_seconds),
            ("shutdownInterruptGraceSeconds", &mut settings.shutdown_interrupt_grace_seconds),
        ] {
            if let Some(value) = scheduler.get(key) {
                *target = value.as_u64().ok_or_else(|| format!("scheduler.{key} must be a whole number of seconds"))?;
            }
        }
        Ok(settings)
    }
}
