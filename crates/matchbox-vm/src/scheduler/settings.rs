//! The `scheduler` settings of `boxlang.json` that the executor reads. The cluster settings are in
//! [`super::cluster`].

/// The `scheduler` block of `boxlang.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchedulerSettings {
    /// `executor`: the name of the executor that tasks of `tasks.json` run on. MatchBox has one, so this is only reported.
    pub executor: String,
    /// `cacheName`: the cache the scheduler used before `cluster.cacheName` took over. Only reported.
    pub cache_name: String,
    /// `tasksFile`, `None` when it is not set (the default is `config/tasks.json` in the MatchBox home).
    pub tasks_file: Option<String>,
    /// `reloadOnChange`: whether a change to `tasks.json` reloads the schedulers.
    pub reload_on_change: bool,
    /// `schedulers`: paths of scheduler classes to register at startup.
    pub schedulers: Vec<String>,
    /// `shutdownGraceSeconds`: how long a shutdown waits for runs in progress before it interrupts them.
    /// 0 skips the wait.
    pub shutdown_grace_seconds: u64,
    /// `shutdownInterruptGraceSeconds`: how long it waits after interrupting before it gives up on them.
    pub shutdown_interrupt_grace_seconds: u64,
}

impl Default for SchedulerSettings {
    fn default() -> Self {
        Self {
            executor: "scheduled-tasks".to_string(),
            cache_name: "default".to_string(),
            tasks_file: None,
            reload_on_change: false,
            schedulers: Vec::new(),
            shutdown_grace_seconds: 15,
            shutdown_interrupt_grace_seconds: 5,
        }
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
    /// assert_eq!(settings.executor, "scheduled-tasks");
    /// ```
    pub fn from_json(json: &serde_json::Value) -> Result<Self, String> {
        let mut settings = Self::default();
        let Some(scheduler) = json.get("scheduler") else { return Ok(settings) };
        let text = |key: &str| scheduler.get(key).and_then(serde_json::Value::as_str).map(str::to_string);
        settings.executor = text("executor").unwrap_or(settings.executor);
        settings.cache_name = text("cacheName").unwrap_or(settings.cache_name);
        settings.tasks_file = text("tasksFile");
        settings.reload_on_change = scheduler.get("reloadOnChange").and_then(serde_json::Value::as_bool).unwrap_or(false);
        if let Some(list) = scheduler.get("schedulers") {
            settings.schedulers = list
                .as_array()
                .ok_or("scheduler.schedulers must be an array of paths")?
                .iter()
                .map(|p| p.as_str().map(str::to_string).ok_or("scheduler.schedulers must be an array of paths"))
                .collect::<Result<_, _>>()?;
        }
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

/// The `security` settings of `boxlang.json` that encrypt the credentials of persisted tasks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecuritySettings {
    /// `secretSeed`: the Base64 key, `None` to use the key in `config/.seed` of the MatchBox home.
    pub secret_seed: Option<String>,
    /// `secretAlgorithm`: the cipher, `AES` unless set.
    pub secret_algorithm: String,
}

impl Default for SecuritySettings {
    fn default() -> Self {
        Self { secret_seed: None, secret_algorithm: "AES".to_string() }
    }
}

impl SecuritySettings {
    /// Reads the settings from the parsed `boxlang.json`. A missing block or key keeps BoxLang's default.
    ///
    /// # Examples
    ///
    /// ```
    /// use matchbox_vm::scheduler::settings::SecuritySettings;
    /// let json: serde_json::Value = serde_json::from_str(r#"{"security":{"secretSeed":"abc"}}"#).unwrap();
    /// let settings = SecuritySettings::from_json(&json);
    /// assert_eq!(settings.secret_seed.as_deref(), Some("abc"));
    /// assert_eq!(settings.secret_algorithm, "AES");
    /// ```
    pub fn from_json(json: &serde_json::Value) -> Self {
        let text = |key: &str| json.get("security").and_then(|s| s.get(key)).and_then(serde_json::Value::as_str).map(str::trim).filter(|v| !v.is_empty()).map(str::to_string);
        Self { secret_seed: text("secretSeed"), secret_algorithm: text("secretAlgorithm").unwrap_or_else(|| "AES".to_string()) }
    }
}
