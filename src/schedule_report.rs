//! `matchbox schedule` without a file: the report of how scheduling is configured, which
//! schedulers are loaded and which tasks `tasks.json` holds, as text or as JSON (`--json`), and
//! `matchbox schedule --help`. It follows `boxlang schedule`.

use std::path::{Path, PathBuf};

use matchbox_vm::scheduler::settings::SchedulerSettings;
use serde_json::{Map, Value};

/// The tasks file used when `scheduler.tasksFile` is not set.
const DEFAULT_TASKS_FILE: &str = "${boxlang-home}/config/tasks.json";

/// What the report knows about the scheduling configuration.
pub struct Landscape {
    /// The `scheduler` settings.
    pub settings: SchedulerSettings,
    /// The MatchBox home, where the default tasks file lives.
    pub home: PathBuf,
}

impl Landscape {
    /// The tasks file as configured, with its placeholders unexpanded when it is the default.
    fn tasks_file(&self) -> String {
        self.settings.tasks_file.clone().unwrap_or_else(|| DEFAULT_TASKS_FILE.to_string())
    }

    /// The tasks file as an absolute path.
    fn resolved_tasks_file(&self) -> PathBuf {
        let configured = self.tasks_file();
        let expanded = configured.replace("${boxlang-home}", &self.home.to_string_lossy()).replace("${matchbox-home}", &self.home.to_string_lossy());
        let path = PathBuf::from(expanded);
        std::path::absolute(&path).unwrap_or(path)
    }
}

/// Reads the persisted tasks of `file`.
///
/// # Errors
///
/// Returns BoxLang's message when the file is not valid JSON or not a JSON array.
fn load_tasks(file: &Path) -> Result<Vec<Value>, String> {
    let text = std::fs::read_to_string(file).map_err(|e| format!("Scheduled tasks file [{}] is corrupted or unreadable: {e}", file.display()))?;
    let parsed: Value = serde_json::from_str(&text).map_err(|e| format!("Scheduled tasks file [{}] is corrupted or unreadable: {e}", file.display()))?;
    match parsed {
        Value::Array(tasks) => Ok(tasks),
        _ => Err(format!("Scheduled tasks file [{}] is corrupted: it does not contain a JSON array.", file.display())),
    }
}

/// The text of a field of a task definition, empty when it is missing or null.
fn field(task: &Value, key: &str) -> String {
    match task.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    }
}

/// How a persisted task is scheduled: a cron expression, an interval or daily.
fn describe_schedule(task: &Value) -> String {
    let cron = field(task, "cronTime");
    if !cron.trim().is_empty() {
        return format!("cron({cron})");
    }
    let interval = field(task, "interval");
    if !interval.trim().is_empty() {
        return format!("interval({interval})");
    }
    if task.get("isDaily").and_then(Value::as_bool).unwrap_or(false) {
        return "interval(daily)".to_string();
    }
    "n/a".to_string()
}

/// What a persisted task runs: a URL, or a class and method.
fn describe_target(task: &Value) -> String {
    let url = field(task, "url");
    if !url.trim().is_empty() {
        return format!("URL {url}");
    }
    let class = field(task, "class");
    if !class.trim().is_empty() {
        let method = field(task, "method");
        return if method.trim().is_empty() { format!("Class {class}") } else { format!("Class {class}::{method}") };
    }
    "n/a".to_string()
}

/// Prints the report as text.
pub fn print_report(landscape: &Landscape) {
    let settings = &landscape.settings;
    let resolved = landscape.resolved_tasks_file();
    println!("⏰ MatchBox Scheduler Report");
    println!("=========================================");
    println!();
    println!("⚙️  SCHEDULER CONFIGURATION (boxlang.json → \"scheduler\")");
    println!("  • Executor          : {}", settings.executor);
    println!("  • Cache             : {}", settings.cache_name);
    println!("  • Tasks File        : {}", landscape.tasks_file());
    println!("                        → resolved: {}", resolved.display());
    println!("  • Reload On Change  : {}", settings.reload_on_change);
    if settings.schedulers.is_empty() {
        println!("  • Boot Schedulers   : (none configured)");
    } else {
        println!("  • Boot Schedulers   : {} configured", settings.schedulers.len());
        for path in &settings.schedulers {
            println!("      - {path}");
        }
    }
    println!();
    println!("📡 LOADED SCHEDULERS (0)");
    println!("  No schedulers are currently loaded in this runtime.");
    println!();
    println!("📋 TASKS CONFIGURED IN tasks.json");
    println!("  File: {}", resolved.display());
    if !resolved.exists() {
        println!("  (file not found — no persisted tasks configured yet)");
    } else {
        match load_tasks(&resolved) {
            Err(message) => {
                println!("  ⚠ Unable to read tasks.json: {message}");
                println!("  (no tasks defined)");
            }
            Ok(tasks) if tasks.is_empty() => println!("  (no tasks defined)"),
            Ok(tasks) => {
                println!("  {} task(s) defined:", tasks.len());
                for task in tasks.iter().filter(|t| t.is_object()) {
                    let scheduler = Some(field(task, "scheduler")).filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "bxschedule".to_string());
                    println!(
                        "  ▸ {}  [scheduler: {scheduler}]  [schedule: {}]  [target: {}]  [paused: {}]",
                        field(task, "task"),
                        describe_schedule(task),
                        describe_target(task),
                        task.get("paused").and_then(Value::as_bool).unwrap_or(false)
                    );
                }
            }
        }
    }
    println!();
    println!("💡 RUN AN À LA CARTE SCHEDULER");
    println!("  matchbox schedule <SCHEDULER_FILE.bx>");
    println!();
    println!("  Example:");
    println!("    matchbox schedule ./schedulers/MainScheduler.bx");
    println!();
    println!("  Full usage & options:");
    println!("    matchbox schedule --help");
    println!();
}

/// The report as a JSON value. Credentials of persisted tasks are never included.
pub fn report_json(landscape: &Landscape) -> Value {
    let settings = &landscape.settings;
    let resolved = landscape.resolved_tasks_file();
    let exists = resolved.exists();
    let (mut tasks, mut error) = (Vec::new(), Value::Null);
    if exists {
        match load_tasks(&resolved) {
            Ok(list) => {
                for mut task in list.into_iter().filter(Value::is_object) {
                    if let Some(map) = task.as_object_mut() {
                        for key in ["username", "password", "proxyUser", "proxyPassword"] {
                            map.remove(key);
                        }
                    }
                    tasks.push(task);
                }
            }
            Err(message) => error = Value::String(message),
        }
    }
    let mut configuration = Map::new();
    configuration.insert("executor".into(), settings.executor.clone().into());
    configuration.insert("cacheName".into(), settings.cache_name.clone().into());
    configuration.insert("tasksFile".into(), landscape.tasks_file().into());
    configuration.insert("tasksFileResolved".into(), resolved.to_string_lossy().to_string().into());
    configuration.insert("reloadOnChange".into(), settings.reload_on_change.into());
    configuration.insert("bootSchedulers".into(), Value::Array(settings.schedulers.iter().cloned().map(Value::String).collect()));
    let mut tasks_file = Map::new();
    tasks_file.insert("path".into(), resolved.to_string_lossy().to_string().into());
    tasks_file.insert("exists".into(), exists.into());
    tasks_file.insert("error".into(), error);
    tasks_file.insert("tasks".into(), Value::Array(tasks));
    let mut report = Map::new();
    report.insert("configuration".into(), Value::Object(configuration));
    report.insert("loadedSchedulers".into(), Value::Array(Vec::new()));
    report.insert("tasksFile".into(), Value::Object(tasks_file));
    Value::Object(report)
}

/// Renders JSON the way BoxLang's pretty printer does: two spaces, `"key" : value`, and `[ ]` or `{ }` for an empty container.
pub fn pretty(value: &Value) -> String {
    let mut out = String::new();
    write_pretty(value, 0, &mut out);
    out
}

/// Writes `value` at nesting `depth` into `out`.
fn write_pretty(value: &Value, depth: usize, out: &mut String) {
    let pad = |n: usize| "  ".repeat(n);
    match value {
        Value::Array(items) if items.is_empty() => out.push_str("[ ]"),
        Value::Object(map) if map.is_empty() => out.push_str("{ }"),
        Value::Array(items) => {
            out.push_str("[ ");
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_pretty(item, depth + 1, out);
            }
            out.push_str(" ]");
        }
        Value::Object(map) => {
            out.push_str("{\n");
            let last = map.len() - 1;
            for (i, (key, item)) in map.iter().enumerate() {
                out.push_str(&pad(depth + 1));
                out.push_str(&serde_json::to_string(key).unwrap_or_default());
                out.push_str(" : ");
                write_pretty(item, depth + 1, out);
                if i < last {
                    out.push(',');
                }
                out.push('\n');
            }
            out.push_str(&pad(depth));
            out.push('}');
        }
        other => out.push_str(&serde_json::to_string(other).unwrap_or_default()),
    }
}

/// Prints `matchbox schedule --help`.
pub fn print_help() {
    println!("⏰ MatchBox Scheduler - Run and manage MatchBox scheduler files");
    println!();
    println!("📋 USAGE:");
    println!("  matchbox schedule                                # 📊 Print a report of configured/loaded schedulers and tasks");
    println!("  matchbox schedule --json                         # 🤖 Print that same report as JSON");
    println!("  matchbox schedule <SCHEDULER_FILE>               # 🔧 Run a scheduler class");
    println!();
    println!("⚙️  OPTIONS:");
    println!("  -h, --help                      ❓ Show this help message and exit");
    println!("  --json                          🤖 Print the scheduler report as JSON instead of text");
    println!("  --bx-home <dir>                 📁 The MatchBox home");
    println!("  --bx-config <file>              🛠  A configuration file layered over the home's");
    println!();
    println!("📂 SCHEDULER FILE REQUIREMENTS:");
    println!("  • Must be a .bx (BoxLang) file");
    println!("  • File should contain a BoxLang class with scheduler definitions");
    println!("  • Scheduler will run continuously until Ctrl+C is pressed");
    println!("  • File path can be absolute or relative to current directory");
    println!();
    println!("🔄 SCHEDULER LIFECYCLE:");
    println!("  1. File is compiled and validated");
    println!("  2. Scheduler class is instantiated");
    println!("  3. Scheduler is registered with the MatchBox runtime");
    println!("  4. Scheduler tasks begin execution");
    println!("  5. Press Ctrl+C to gracefully shutdown");
    println!();
    println!("💡 EXAMPLES:");
    println!("  # ⏰ Run a basic scheduler");
    println!("  matchbox schedule ./schedulers/MainScheduler.bx");
    println!();
    println!("  # 📁 Run scheduler with absolute path");
    println!("  matchbox schedule /opt/myapp/schedulers/TaskRunner.bx");
    println!();
    println!("📖 More Information:");
    println!("  📖 Documentation: https://matchbox.ortusbooks.com/");
    println!("  💾 GitHub: https://github.com/ortus-boxlang/matchbox");
    println!();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_is_printed_like_boxlang() {
        let value: Value = serde_json::from_str(r#"{"a":[],"b":{"c":1,"d":[1,2]},"e":null}"#).unwrap();
        assert_eq!(pretty(&value), "{\n  \"a\" : [ ],\n  \"b\" : {\n    \"c\" : 1,\n    \"d\" : [ 1, 2 ]\n  },\n  \"e\" : null\n}");
    }

    #[test]
    fn a_task_is_described_by_its_schedule_and_target() {
        let task: Value = serde_json::from_str(r#"{"task":"t","cronTime":"0 * * * *","url":"http://x"}"#).unwrap();
        assert_eq!(describe_schedule(&task), "cron(0 * * * *)");
        assert_eq!(describe_target(&task), "URL http://x");
        let task: Value = serde_json::from_str(r#"{"interval":"3600","class":"A","method":"run"}"#).unwrap();
        assert_eq!((describe_schedule(&task).as_str(), describe_target(&task).as_str()), ("interval(3600)", "Class A::run"));
        let task: Value = serde_json::from_str(r#"{"isDaily":true}"#).unwrap();
        assert_eq!((describe_schedule(&task).as_str(), describe_target(&task).as_str()), ("interval(daily)", "n/a"));
    }
}
