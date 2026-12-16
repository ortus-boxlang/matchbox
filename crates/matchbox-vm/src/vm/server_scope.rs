//! The `server` scope, seeded with the keys of BoxLang's `ServerScope`.
//!
//! - `boxlang`: this MatchBox build (version, build date, commit), the run mode and the loaded modules.
//! - `os`: the operating system, spelled as the JVM spells it (`amd64`, `Mac OS X`), so code that compares them works on
//!   both runtimes.
//! - `separator`: the file, path and line separators.
//! - `java`: empty, as MatchBox has no JVM. `rust` is its counterpart: the Rust build and the process.
//! - `system`: the environment variables and the properties BoxLang takes from the JVM that mean something here
//!   (`user.home`, `os.name` and the like). Both are empty when `security.populateServerSystemScope` is false.
//! - `cli`: added by [`VM::set_cli_args`].
//!
//! `os`, `separator`, `java`, `rust` and `system` cannot be reassigned, as in BoxLang.
use super::VM;
use crate::build_info;
use crate::types::{BxVM, BxValue};

/// The keys of the `server` scope a script cannot reassign.
const READ_ONLY_KEYS: &[&str] = &["os", "separator", "java", "rust", "system"];

/// `os.name`, as the JVM reports it.
fn os_name() -> &'static str {
    if cfg!(target_os = "espidf") {
        "FreeRTOS"
    } else if cfg!(target_os = "windows") {
        "Windows"
    } else if cfg!(target_os = "macos") {
        "Mac OS X"
    } else if cfg!(target_os = "linux") {
        "Linux"
    } else if cfg!(target_arch = "wasm32") {
        "WebAssembly"
    } else {
        std::env::consts::OS
    }
}

/// `os.arch`, as the JVM reports it: `amd64` for x86_64, `x86` for 32 bit Intel, the Rust name otherwise.
fn os_arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "x86" => "x86",
        arch => arch,
    }
}

/// `os.version`, as the JVM reports it: the kernel release on Linux, the product version on macOS, empty when unknown.
fn os_version() -> String {
    #[cfg(target_os = "macos")]
    {
        // The JVM reads the product version (14.5), not the Darwin release that uname gives (23.5.0).
        let plist = std::fs::read_to_string("/System/Library/CoreServices/SystemVersion.plist").unwrap_or_default();
        plist
            .split("<key>ProductVersion</key>")
            .nth(1)
            .and_then(|rest| rest.split("<string>").nth(1))
            .and_then(|rest| rest.split("</string>").next())
            .unwrap_or_default()
            .to_string()
    }
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "espidf"))))]
    {
        uname_release()
    }
    #[cfg(any(not(unix), target_os = "espidf"))]
    {
        String::new()
    }
}

/// The release field of `uname`, such as `6.8.0-45-generic`.
#[cfg(all(unix, not(any(target_os = "macos", target_os = "espidf"))))]
fn uname_release() -> String {
    // SAFETY: `uname` fills the zeroed struct and its fields are NUL terminated.
    unsafe {
        let mut name: libc::utsname = std::mem::zeroed();
        if libc::uname(&mut name) != 0 {
            return String::new();
        }
        std::ffi::CStr::from_ptr(name.release.as_ptr()).to_string_lossy().into_owned()
    }
}

/// The host name of this machine, empty when it cannot be read.
fn hostname() -> String {
    #[cfg(all(unix, not(target_os = "espidf")))]
    {
        let mut buffer = [0u8; 256];
        // SAFETY: the buffer is valid for its length, and the result is cut at the first NUL.
        let result = unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len()) };
        if result != 0 {
            return String::new();
        }
        let end = buffer.iter().position(|byte| *byte == 0).unwrap_or(buffer.len());
        String::from_utf8_lossy(&buffer[..end]).into_owned()
    }
    #[cfg(windows)]
    {
        std::env::var("COMPUTERNAME").unwrap_or_default()
    }
    #[cfg(not(any(all(unix, not(target_os = "espidf")), windows)))]
    {
        String::new()
    }
}

/// The address of the interface this machine reaches the network through, or `127.0.0.1`.
///
/// A connected UDP socket asks the routing table without sending a packet, so the scope never waits on DNS, where the
/// JVM resolves the host name.
fn ip_address() -> String {
    #[cfg(not(any(target_family = "wasm", target_os = "espidf")))]
    {
        let local = std::net::UdpSocket::bind("0.0.0.0:0")
            .and_then(|socket| socket.connect("192.0.2.1:9").and_then(|()| socket.local_addr()));
        if let Ok(address) = local {
            return address.ip().to_string();
        }
    }
    "127.0.0.1".to_string()
}

/// The `file`, `path` and `line` separators of this platform.
fn separators() -> [(&'static str, &'static str); 3] {
    if cfg!(windows) {
        [("file", "\\"), ("path", ";"), ("line", "\r\n")]
    } else {
        [("file", "/"), ("path", ":"), ("line", "\n")]
    }
}

/// The id of this process, 0 where processes have none (on wasm, in a browser or under WASI, `process::id` panics).
fn process_id() -> i64 {
    if cfg!(target_family = "wasm") {
        0
    } else {
        i64::from(std::process::id())
    }
}

/// The working directory, or empty where there is none.
fn current_dir() -> String {
    std::env::current_dir().map(|path| path.display().to_string()).unwrap_or_default()
}

/// The MatchBox home the process was configured with, empty before the runtime starts or where there is none.
fn runtime_home() -> String {
    crate::services::process_config().map(|(_, home)| home.display().to_string()).unwrap_or_default()
}

/// False when the configuration sets `security.populateServerSystemScope` to false, as in BoxLang.
fn populate_system_scope() -> bool {
    crate::services::process_config()
        .and_then(|(config, _)| config.pointer("/security/populateServerSystemScope").and_then(|value| value.as_bool()))
        .unwrap_or(true)
}

impl VM {
    /// A string value of `text`.
    fn server_string(&mut self, text: &str) -> BxValue {
        BxValue::new_ptr(self.string_new(text.to_string()))
    }

    /// A new struct with each of `fields` as a string.
    fn server_strings(&mut self, fields: &[(&str, &str)]) -> usize {
        let id = self.struct_new();
        for (key, text) in fields {
            let value = self.server_string(text);
            self.struct_set(id, key, value);
        }
        id
    }

    /// Creates the `server` global with every key but `cli`, and the empty `request` scope.
    pub(super) fn init_server_scope(&mut self) {
        let server = self.struct_new();
        BxVM::struct_set_scope(self, server, "server");

        let boxlang = self.server_strings(&[
            ("boxlangId", build_info::COMMIT),
            ("buildDate", build_info::BUILD_DATE),
            ("codename", ""),
            ("compiler", "matchbox"),
            ("version", build_info::VERSION),
        ]);
        let home = runtime_home();
        let home = self.server_string(&home);
        self.struct_set(boxlang, "runtimeHome", home);
        for key in ["cliMode", "debugMode", "jarMode", "webMode"] {
            self.struct_set(boxlang, key, BxValue::new_bool(false));
        }
        let modules = self.struct_new();
        self.struct_set(boxlang, "modules", BxValue::new_ptr(modules));
        self.struct_set(server, "boxlang", BxValue::new_ptr(boxlang));

        let version = os_version();
        let host = hostname();
        let address = ip_address();
        let os = self.server_strings(&[
            ("additionalinformation", ""),
            ("arch", os_arch()),
            ("archModel", os_arch()),
            ("hostname", &host),
            ("ipAddress", &address),
            ("macAddress", ""),
            ("name", os_name()),
            ("version", &version),
        ]);
        self.struct_set(server, "os", BxValue::new_ptr(os));

        let separator = self.server_strings(&separators());
        self.struct_set(server, "separator", BxValue::new_ptr(separator));

        let java = self.struct_new();
        self.struct_set(server, "java", BxValue::new_ptr(java));

        let directory = current_dir();
        let rust = self.server_strings(&[
            ("archModel", std::env::consts::ARCH),
            ("executionPath", &directory),
            ("target", build_info::TARGET),
            ("version", build_info::RUSTC_VERSION),
        ]);
        self.struct_set(rust, "pid", BxValue::new_integer(process_id()));
        self.struct_set(server, "rust", BxValue::new_ptr(rust));

        let system = self.server_system();
        self.struct_set(server, "system", BxValue::new_ptr(system));

        let keys: Vec<u32> = READ_ONLY_KEYS.iter().map(|key| self.interner.intern(key)).collect();
        if let super::gc::GcObject::Struct(scope) = self.heap.get_mut(server) {
            scope.final_keys.get_or_insert_with(Default::default).extend(keys);
        }

        self.insert_global("server".to_string(), BxValue::new_ptr(server));
        // BoxLang's request context owns a `request` scope in CLI scripts too.
        self.insert_empty_struct_global("request");
    }

    /// `server.system`: the environment and the properties, or two empty structs when the configuration says not to.
    fn server_system(&mut self) -> usize {
        let environment = self.struct_new();
        let properties = self.struct_new();
        if populate_system_scope() {
            #[cfg(not(any(target_family = "wasm", target_os = "espidf")))]
            for (key, text) in std::env::vars() {
                let value = self.server_string(&text);
                self.struct_set(environment, &key, value);
            }
            let home = matchbox_utility::home::user_home_dir().map(|path| path.display().to_string()).unwrap_or_default();
            let user = std::env::var("USER").or_else(|_| std::env::var("USERNAME")).unwrap_or_default();
            let directory = current_dir();
            let version = os_version();
            let [file, path, line] = separators();
            for (key, text) in [
                ("file.separator", file.1),
                ("line.separator", line.1),
                ("os.arch", os_arch()),
                ("os.name", os_name()),
                ("os.version", &version),
                ("path.separator", path.1),
                ("user.dir", &directory),
                ("user.home", &home),
                ("user.name", &user),
            ] {
                let value = self.server_string(text);
                self.struct_set(properties, key, value);
            }
        }
        let system = self.struct_new();
        self.struct_set(system, "environment", BxValue::new_ptr(environment));
        self.struct_set(system, "properties", BxValue::new_ptr(properties));
        system
    }

    /// The `server.boxlang` struct, created when a script replaced it with something else.
    fn server_boxlang(&mut self) -> Option<usize> {
        let server = self.get_global("server")?.as_gc_id()?;
        self.struct_get(server, "boxlang").as_gc_id().filter(|id| self.is_struct_value(BxValue::new_ptr(*id)))
    }

    /// Sets `server.boxlang.cliMode`: the program runs from the command line.
    pub(super) fn set_server_cli_mode(&mut self) {
        if let Some(boxlang) = self.server_boxlang() {
            self.struct_set(boxlang, "cliMode", BxValue::new_bool(true));
        }
    }

    /// Adds the module `name` to `server.boxlang.modules` with the fields BoxLang copies from its record: author,
    /// description, enabled, invocationPath, mapping, nestedModules, parentModule, physicalPath, publicMapping,
    /// registeredOn, registrationTime, activatedOn, activationTime and version.
    #[cfg(not(target_os = "espidf"))]
    pub(crate) fn add_server_module(&mut self, name: &str, record: BxValue) {
        let Some(boxlang) = self.server_boxlang() else { return };
        let Some(modules) = self.struct_get(boxlang, "modules").as_gc_id() else { return };
        let entry = self.struct_new();
        for key in [
            "activatedOn",
            "activationTime",
            "author",
            "description",
            "enabled",
            "invocationPath",
            "mapping",
            "nestedModules",
            "parentModule",
            "physicalPath",
            "publicMapping",
            "registeredOn",
            "registrationTime",
            "version",
        ] {
            let value = crate::module_services::record_field(self, record, key);
            self.struct_set(entry, key, value);
        }
        self.struct_set(modules, name, BxValue::new_ptr(entry));
    }
}
