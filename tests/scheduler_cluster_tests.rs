//! Clustered tasks: two MatchBox processes share a cache and run each occurrence of a task once.

use std::{
    fs,
    path::Path,
    process::{Command, Stdio},
};

/// The `matchbox` binary under test.
fn matchbox() -> Command {
    Command::new(env!("CARGO_BIN_EXE_matchbox"))
}

/// A scratch directory of this test, empty.
fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("mb-cluster-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Starts a node: a script that runs a clustered cron task for `run_ms`, logging each run.
fn start_node(dir: &Path, name: &str, run_ms: u64) -> std::process::Child {
    start_node_with(dir, name, run_ms, "eager", "*/5 * * * * *")
}

/// `path` as the inside of a JSON string. A Windows path has backslashes, which JSON reads as escapes.
fn json_path(path: &Path) -> String {
    path.display().to_string().replace('\\', "\\\\").replace('"', "\\\"")
}

/// Starts a node in the given cluster mode whose task fires on `cron`.
fn start_node_with(dir: &Path, name: &str, run_ms: u64, mode: &str, cron: &str) -> std::process::Child {
    let node_dir = dir.join(name);
    fs::create_dir_all(&node_dir).unwrap();
    fs::write(
        node_dir.join("boxlang.json"),
        format!(
            r#"{{ "cluster": {{ "enabled": true, "heartbeatSeconds": 1 }}, "scheduler": {{ "clusterMode": "{mode}" }}, "caches": {{ "bxcluster": {{ "provider": "BoxCacheProvider", "properties": {{ "objectStore": "FileSystemStore", "directory": "{}/cache" }} }} }} }}"#,
            json_path(dir),
            mode = mode
        ),
    )
    .unwrap();
    fs::write(
        node_dir.join("node.bxs"),
        format!(r#"
shared = getSystemSetting( "CLUSTER_SHARED" );
s = schedulerNew( "jobs" );
s.task( "tick" ).call( function() {{ fileAppend( shared & "/runs.log", getSystemSetting( "NODE_NAME" ) & chr( 10 ) ); }} ).cron( "{cron}" );
s.startup();
sleep( val( getSystemSetting( "RUN_MS" ) ) );
s.shutdown();
"#, cron = cron),
    )
    .unwrap();
    matchbox()
        .arg("node.bxs")
        .current_dir(&node_dir)
        .env("CLUSTER_SHARED", dir)
        .env("NODE_NAME", name)
        .env("RUN_MS", run_ms.to_string())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

#[test]
fn two_nodes_run_each_occurrence_once() {
    let dir = scratch("two");
    let mut a = start_node(&dir, "a", 18_000);
    let mut b = start_node(&dir, "b", 18_000);
    let (out_a, out_b) = (a.wait_with_output_after().unwrap(), b.wait_with_output_after().unwrap());
    let runs = fs::read_to_string(dir.join("runs.log")).unwrap_or_default();
    let total = runs.lines().count();
    // 18 seconds hold three or four fires of a 5 second cron, and a node needs about three seconds to claim.
    assert!((2..=4).contains(&total), "total runs {total}\n{runs}\n{out_a}\n{out_b}");
    // Each run left one record for its occurrence. One more record can belong to an occurrence that was
    // claimed as the scheduler shut down and so never ran.
    let records = fs::read_dir(dir.join("cache")).map(|d| d.filter_map(Result::ok).filter(|e| e.file_name().to_string_lossy().to_ascii_lowercase().contains("occurrence")).count()).unwrap_or(0);
    assert!((total..=total + 1).contains(&records), "records {records}, runs {total}\n{runs}\n{out_a}\n{out_b}");
    let _ = fs::remove_dir_all(dir);
}

/// Whether the bytes of a cache file hold `needle`.
fn has(bytes: &[u8], needle: &str) -> bool {
    bytes.windows(needle.len()).any(|w| w == needle.as_bytes())
}

/// Waits for a child and gives what it printed.
trait WaitOutput {
    /// Waits for the process to end and returns its standard output and error as text.
    fn wait_with_output_after(&mut self) -> std::io::Result<String>;
}

impl WaitOutput for std::process::Child {
    fn wait_with_output_after(&mut self) -> std::io::Result<String> {
        use std::io::Read;
        let mut text = String::new();
        if let Some(mut out) = self.stdout.take() {
            out.read_to_string(&mut text)?;
        }
        if let Some(mut err) = self.stderr.take() {
            err.read_to_string(&mut text)?;
        }
        self.wait()?;
        Ok(text)
    }
}

#[test]
fn a_clustered_task_needs_a_clustered_node() {
    let dir = scratch("single");
    fs::write(
        dir.join("one.bxs"),
        "s = schedulerNew( 'main' );\ns.task( 'report' ).call( function() {} ).every( 10, 'seconds' ).onOneServer();\ntry { s.startup(); } catch ( any e ) { println( e.message ); }\n",
    )
    .unwrap();
    let out = matchbox().arg("one.bxs").current_dir(&dir).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("Task [report] in scheduler [main] is marked as clustered, but clustering is not enabled on this node."),
        "{text}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let _ = fs::remove_dir_all(dir);
}

/// Runs a script that starts a scheduler with one clustered task and prints the error of `startup()`.
fn startup_error(dir: &Path, args: &[&str]) -> String {
    fs::write(
        dir.join("one.bxs"),
        "s = schedulerNew( 'main' );\ns.task( 'report' ).call( function() {} ).every( 10, 'seconds' ).onOneServer();\ntry { s.startup(); println( 'started' ); } catch ( any e ) { println( e.message ); }\n",
    )
    .unwrap();
    let out = matchbox().args(args).arg("one.bxs").current_dir(dir).output().unwrap();
    format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
}

#[test]
fn startup_needs_the_coordination_cache() {
    let dir = scratch("nocache");
    fs::write(dir.join("boxlang.json"), r#"{ "cluster": { "enabled": true, "cacheName": "shared" } }"#).unwrap();
    let text = startup_error(&dir, &[]);
    assert!(text.contains("The cluster coordination cache [shared] does not exist. Declare it under [caches] and point every node at the same data."), "{text}");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn startup_needs_a_cache_that_returns_what_it_stores() {
    let dir = scratch("blackhole");
    // The cache is declared in the configuration, as BoxLang needs it: the cluster service proves it when the runtime starts.
    fs::write(
        dir.join("boxlang.json"),
        r#"{ "cluster": { "enabled": true, "cacheName": "void" }, "caches": { "void": { "provider": "BoxCacheProvider", "properties": { "objectStore": "BlackHoleStore" } } } }"#,
    )
    .unwrap();
    let text = startup_error(&dir, &[]);
    assert!(text.contains("The cluster coordination cache [void] did not return what was written to it."), "{text}");
    assert!(!text.contains("started"), "the program must not run: {text}");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn cluster_settings_come_from_every_config_layer() {
    let dir = scratch("layers");
    let layer = dir.join("extra.json");
    fs::write(&layer, "{ // a comment\n \"cluster\": { \"enabled\": true, \"cacheName\": \"layered\" } }").unwrap();
    let text = startup_error(&dir, &["--bx-config", layer.to_str().unwrap()]);
    assert!(text.contains("The cluster coordination cache [layered] does not exist."), "{text}");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn balanced_nodes_publish_records_and_share_occurrences() {
    let dir = scratch("balanced");
    let mut a = start_node_with(&dir, "a", 26_000, "balanced", "*/10 * * * * *");
    let mut b = start_node_with(&dir, "b", 26_000, "balanced", "*/10 * * * * *");
    std::thread::sleep(std::time::Duration::from_secs(8));
    let names: Vec<String> = fs::read_dir(dir.join("cache")).map(|d| d.filter_map(Result::ok).map(|e| e.file_name().to_string_lossy().to_ascii_lowercase()).collect()).unwrap_or_default();
    let node_records = names.iter().filter(|n| n.contains("node") && !n.contains("nodes")).count();
    let member_lists = names.iter().filter(|n| n.contains("nodes")).count();
    // A node record names the machine it runs on.
    let (host, ip) = (matchbox_vm::scheduler::cluster::local_hostname(), matchbox_vm::scheduler::cluster::local_ip());
    let node_file = fs::read_dir(dir.join("cache")).unwrap().filter_map(Result::ok).find(|e| { let n = e.file_name().to_string_lossy().to_ascii_lowercase(); n.contains("node") && !n.contains("nodes") }).expect("a node record");
    let node_bytes = fs::read(node_file.path()).unwrap();
    assert!(has(&node_bytes, host) && has(&node_bytes, ip), "node record lacks {host} / {ip}");
    let (out_a, out_b) = (a.wait_with_output_after().unwrap(), b.wait_with_output_after().unwrap());
    // So does the record of an occurrence.
    let occurrence_file = fs::read_dir(dir.join("cache")).unwrap().filter_map(Result::ok).find(|e| e.file_name().to_string_lossy().to_ascii_lowercase().contains("occurrence")).expect("an occurrence record");
    let occurrence_bytes = fs::read(occurrence_file.path()).unwrap();
    assert!(has(&occurrence_bytes, host) && has(&occurrence_bytes, ip), "occurrence record lacks {host} / {ip}");
    let runs = fs::read_to_string(dir.join("runs.log")).unwrap_or_default();
    let total = runs.lines().count();
    assert_eq!(node_records, 2, "node records {names:?}\n{out_a}\n{out_b}");
    assert_eq!(member_lists, 1, "{names:?}");
    // 26 seconds hold two or three fires of a 10 second cron.
    assert!((2..=3).contains(&total), "total runs {total}\n{runs}\n{out_a}\n{out_b}");
    // The nodes withdraw their records when their schedulers stop.
    let left = fs::read_dir(dir.join("cache")).map(|d| d.filter_map(Result::ok).filter(|e| { let n = e.file_name().to_string_lossy().to_ascii_lowercase(); n.contains("node") && !n.contains("nodes") }).count()).unwrap_or(0);
    assert_eq!(left, 0, "records left after shutdown");
    let _ = fs::remove_dir_all(dir);
}

/// A node reads the records of its peers without touching them. A file store writes the access counters
/// back on a plain `get`, which can bring back a record its owner has just withdrawn (the leftover
/// record of `balanced_nodes_publish_records_and_share_occurrences`) or overwrite a fresher heartbeat,
/// so the cluster reads quietly.
#[test]
fn a_node_leaves_the_records_of_its_peers_untouched() {
    let dir = scratch("quiet-peer");
    let mut node = start_node_with(&dir, "a", 6_000, "balanced", "*/10 * * * * *");
    let cache = dir.join("cache");
    let is_node_record = |e: &fs::DirEntry| { let n = e.file_name().to_string_lossy().to_ascii_lowercase(); n.contains("node") && !n.contains("nodes") };
    for _ in 0..50 {
        if fs::read_dir(&cache).is_ok_and(|d| d.filter_map(Result::ok).any(|e| is_node_record(&e))) { break; }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    // Plant a peer whose heartbeat stays fresh for an hour, in the cache the node shares.
    let node_dir = dir.join("a");
    fs::write(
        node_dir.join("plant.bxs"),
        "c = cache( 'bxcluster' );\nc.set( 'bxcluster:default:node:ghost', { nodeId: 'ghost', heartbeatAt: dateDiff( 'l', createDateTime( 1970, 1, 1, 0, 0, 0 ), dateAdd( 'h', 1, now() ) ), attributes: { scheduler: { taskSeconds: 0 } } }, 600 );\nc.set( 'bxcluster:default:nodes', 'ghost' & chr( 10 ) & 'a', 600 );\n",
    )
    .unwrap();
    let out = matchbox().arg("plant.bxs").current_dir(&node_dir).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let ghost = fs::read_dir(&cache).unwrap().filter_map(Result::ok).find(|e| e.file_name().to_string_lossy().to_ascii_lowercase().contains("ghost")).expect("the planted peer").path();
    let before = fs::read(&ghost).unwrap();
    std::thread::sleep(std::time::Duration::from_secs(3));
    let list = fs::read_dir(&cache).unwrap().filter_map(Result::ok).filter(|e| e.file_name().to_string_lossy().to_ascii_lowercase().contains("nodes")).count();
    assert_eq!(list, 1);
    assert_eq!(before, fs::read(&ghost).unwrap(), "the node rewrote the record of a peer it only reads");
    let _ = node.wait();
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn balanced_mode_needs_a_longer_period() {
    let dir = scratch("balanced-floor");
    fs::write(
        dir.join("boxlang.json"),
        r#"{ "cluster": { "enabled": true, "cacheName": "x" }, "scheduler": { "clusterMode": "balanced" }, "caches": { "x": { "provider": "BoxCacheProvider", "properties": {} } } }"#,
    )
    .unwrap();
    fs::write(
        dir.join("one.bxs"),
        "s = schedulerNew( 'main' );\ns.task( 'report' ).call( function() {} ).every( 6, 'seconds' ).onOneServer();\ntry { s.startup(); } catch ( any e ) { println( e.message ); }\n",
    )
    .unwrap();
    let out = matchbox().arg("one.bxs").current_dir(&dir).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("is clustered with a period of 6s, below the minimum of 8s for cluster mode [balanced]."), "{text}");
    let _ = fs::remove_dir_all(dir);
}

/// A node directory with a cluster config (a file store cache under `dir/cache`), `node_id` and the cache `cache_name`
/// that the cluster coordinates through, and `script` as `node.bxs`.
fn cluster_node_dir(dir: &Path, node_id: &str, cache_name: &str, script: &str) -> std::path::PathBuf {
    let node_dir = dir.join(node_id);
    fs::create_dir_all(&node_dir).unwrap();
    fs::write(
        node_dir.join("boxlang.json"),
        format!(
            r#"{{ "cluster": {{ "enabled": true, "nodeId": "{node_id}", "cacheName": "{cache_name}", "heartbeatSeconds": 1 }}, "caches": {{ "bxcluster": {{ "provider": "BoxCacheProvider", "properties": {{ "objectStore": "FileSystemStore", "directory": "{}/cache" }} }} }} }}"#,
            json_path(&dir)
        ),
    )
    .unwrap();
    fs::write(node_dir.join("node.bxs"), script).unwrap();
    node_dir
}

/// Runs `node.bxs` of `node_dir` and returns what it printed and whether it succeeded.
fn run_node(node_dir: &Path) -> (String, bool) {
    let out = matchbox().arg("node.bxs").current_dir(node_dir).output().unwrap();
    (format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)), out.status.success())
}

#[test]
fn the_cluster_service_publishes_the_node_while_the_program_runs_and_withdraws_it_at_the_end() {
    let dir = scratch("service");
    let node_dir = cluster_node_dir(
        &dir,
        "solo",
        "bxcluster",
        "sleep( 2500 );\ns = __bxClusterSettings();\nprintln( \"node \" & cache( \"bxcluster\" ).get( s.nodeKeyPrefix & s.node ).isPresent() );\n",
    );
    let (text, ok) = run_node(&node_dir);
    assert!(ok, "{text}");
    assert_eq!(text.trim(), "node true", "no scheduler runs, the service alone keeps the node: {text}");
    // After the program ended the node withdrew its record.
    let left: Vec<String> = fs::read_dir(dir.join("cache"))
        .map(|entries| entries.filter_map(Result::ok).map(|e| e.file_name().to_string_lossy().to_string()).collect())
        .unwrap_or_default();
    assert!(!left.iter().any(|name| name.contains("node") && name.contains("solo")), "the node record is withdrawn: {left:?}");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn a_missing_coordination_cache_fails_at_startup_before_the_program_runs() {
    let dir = scratch("nocache");
    let node_dir = cluster_node_dir(&dir, "solo", "nowhere", "println( \"ran\" );\n");
    let (text, ok) = run_node(&node_dir);
    assert!(!ok, "{text}");
    assert!(text.contains("The cluster coordination cache [nowhere] does not exist"), "{text}");
    assert!(!text.contains("ran"), "the program must not run: {text}");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn applications_still_running_end_before_the_cache_service() {
    let dir = scratch("apps");
    fs::write(dir.join("boxlang.json"), "{}").unwrap();
    fs::write(
        dir.join("node.bxs"),
        r#"
function listen( state, fn ) { boxRegisterInterceptor( fn, state ); }
listen( "afterCacheRemoval", ( data ) => { println( "removed " & data.cacheName ); } );
listen( "beforeCacheServiceShutdown", ( data ) => { println( "service shutdown" ); } );
__bxCacheApplicationStart( "demo", { c: { provider: "BoxCacheProvider", properties: {} } } );
println( "body" );
"#,
    )
    .unwrap();
    let (text, ok) = run_node(&dir);
    assert!(ok, "{text}");
    let lines: Vec<&str> = text.lines().collect();
    let removed = lines.iter().position(|l| l.starts_with("removed demo:c")).unwrap_or(usize::MAX);
    let service = lines.iter().position(|l| *l == "service shutdown").unwrap_or(usize::MAX);
    assert!(lines.first() == Some(&"body"), "{text}");
    assert!(removed < service, "the application ends first: {text}");
    let _ = fs::remove_dir_all(dir);
}
