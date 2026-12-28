/// Builds the `&'static` parameter list of a [`NativeBif`].
///
/// Each entry is a lowercase parameter name, optionally followed by
/// `= Variant(value)` naming its [`ParamDefault`](crate::types::ParamDefault):
///
/// ```ignore
/// params!["path", "recurse" = Bool(false), "listinfo" = Str("path")]
/// ```
///
/// It expands to struct literals only, so the list is promoted to a static.
macro_rules! params {
    ($($name:literal $(= $variant:ident($value:expr))?),* $(,)?) => {
        &[$($crate::types::NativeParam {
            name: $name,
            default: params!(@default $($variant($value))?),
        }),*]
    };
    (@default) => { $crate::types::ParamDefault::None };
    (@default $variant:ident($value:expr)) => { $crate::types::ParamDefault::$variant($value) };
}

mod application;
mod ast_visit;
pub mod session;
use crate::types::{NativeBif, BxNativeObject, BxVM, BxValue, Tracer};
use chrono::{
    DateTime, Datelike, Duration, FixedOffset, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Timelike, Utc,
};
use rand::{RngExt, SeedableRng, rngs::StdRng};
use std::cmp::Ordering;
use foldhash::{HashMap, HashMapExt, HashSet, HashSetExt};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Mutex, OnceLock};
use web_time::{Instant, SystemTime, UNIX_EPOCH};
use uuid::Uuid;

const MATH_RNG: &str = "__matchboxMathRng";
static UNSYNCHRONIZED_ARRAYS: OnceLock<Mutex<HashSet<(usize, usize)>>> = OnceLock::new();
static ARRAY_DIMENSIONS: OnceLock<Mutex<HashMap<(usize, usize), usize>>> = OnceLock::new();

#[derive(Debug)]
struct MathRng {
    rng: StdRng,
}

impl BxNativeObject for MathRng {
    fn get_property(&self, _name: &str) -> BxValue {
        BxValue::new_null()
    }

    fn set_property(&mut self, _name: &str, _value: BxValue) {}

    fn call_method(
        &mut self,
        _vm: &mut dyn BxVM,
        _id: usize,
        name: &str,
        args: &[BxValue],
    ) -> Result<BxValue, String> {
        match name {
            "random" => Ok(BxValue::new_number(self.rng.random::<f64>())),
            "randomrange" => {
                let [low, high] = args else {
                    return Err("randomrange requires two numbers".to_string());
                };
                if !low.is_number() || !high.is_number() {
                    return Err("randomrange requires two numbers".to_string());
                }
                let low = low.as_number();
                let high = high.as_number();
                let value = if low.fract() == 0.0 && high.fract() == 0.0 {
                    self.rng.random_range((low as i64)..=(high as i64)) as f64
                } else {
                    self.rng.random_range(low..=high)
                };
                Ok(BxValue::new_number(value))
            }
            "seed" => {
                let seed = args
                    .first()
                    .filter(|value| value.is_number())
                    .ok_or_else(|| "seed requires a number".to_string())?;
                self.rng = StdRng::seed_from_u64(seed.as_number() as u64);
                Ok(BxValue::new_null())
            }
            _ => Err(format!("Math RNG method '{}' not found", name)),
        }
    }
}

fn math_rng(vm: &mut dyn BxVM) -> usize {
    vm.get_global_value(MATH_RNG)
        .and_then(|value| value.as_gc_id())
        .unwrap_or_else(|| {
            let id = vm.native_object_new(Rc::new(RefCell::new(MathRng {
                rng: StdRng::seed_from_u64(0),
            })));
            vm.insert_global(MATH_RNG.to_string(), BxValue::new_ptr(id));
            id
        })
}

#[cfg(feature = "bif-jni")]
mod jni;
#[cfg(not(feature = "bif-jni"))]
mod jni {
    use crate::types::{BxVM, BxValue};
    pub fn create_java_class(_vm: &mut dyn BxVM, class_name: &str) -> Result<BxValue, String> {
        Err(format!("Java class not provided: {class_name} (JNI is not enabled)"))
    }
}
mod binary;
pub mod cache;
pub mod cast;
pub mod duration;
pub mod scheduler;
pub(crate) mod cache_component;
#[cfg(feature = "bif-datasource")]
pub(crate) mod jdbc_components;
pub(crate) mod cli;
mod conversion;
pub mod data_navigator;
mod crypto;
mod array_callbacks;
mod async_runtime;
mod function_list;
#[cfg(feature = "bif-datasource")]
pub(crate) mod datasource;
pub(crate) mod lock;
#[cfg(feature = "bif-datasource")]
pub(crate) mod transaction;
#[cfg(feature = "bif-io")]
mod file_handle;
mod fs;
mod http;
#[cfg(all(feature = "bif-socket", not(target_arch = "wasm32"), not(target_os = "espidf")))]
mod socket;
mod i18n;
mod java_time_format;
mod zone;
mod zone_names;
mod java_time_locale;
mod listing;
pub(crate) mod json;
mod list_query_extra;
mod math_datetime;
mod net;
mod resource;
pub(crate) mod set;
mod system_execute;
mod system_output;
mod system;
mod toml;
mod type_format;
mod watcher;
mod yaml;
mod zip;
pub(crate) mod xml;


/// Build feature that provides a BIF, for BIFs that are compiled out by default-off features.
const GATED: &[(&str, &[&str])] = &[
    ("bif-crypto", &[
        "decrypt", "encrypt", "generatepbkdfkey", "generatesecretkey", "hash", "hash40",
        "hmac",
    ]),
    ("bif-cli", &[
        "cliclear", "cliconfirm", "cliexit", "cligetargs", "cliisterminal", "cliread",
        "clireadkey", "clireadpassword", "cliselect", "exit", "__bxrunclassmain", "__bxrunmodulemain", "__bxappnew", "__bxapphook", "__bxapphas",
    ]),
    ("bif-io", &[
        "contractpath", "createtempdirectory", "createtempfile", "directorycopy", "directorycreate", "directorydelete",
        "directoryexists", "directorylist", "directorymove", "directoryrename", "expandpath", "fileappend",
        "fileclose", "filecopy", "filecreatesymlink", "filedelete", "fileexists", "filegetmimetype",
        "fileinfo", "fileiseof", "filemove", "fileopen", "filepublishexclusive", "fileread", "filereadbinary",
        "filereadline", "fileseek", "fileskipbytes", "filesetaccessmode", "filesetattribute", "filesetexecutable", "filesetlastmodified",
        "filewrite", "filewriteexclusive", "filewriteline", "getcanonicalpath", "getdirectoryfrompath", "getfileinfo",
        "gettempdirectory", "gettempfile", "propertyfile",
    ]),
    ("bif-http", &[
        "http",
    ]),
    ("bif-socket", &[
        "socketnew",
    ]),
    ("bif-zip", &[
        "compress", "extract", "iszipfile",
    ]),
    ("bif-datasource", &[
        "datasourceregister", "datasourceunregister", "isintransaction", "queryaddcolumn", "queryaddrow",
        "queryappend", "queryclear", "querycolumnarray", "querycolumncount", "querycolumndata", "querycolumnexists",
        "querycolumnlist", "querycurrentrow", "querydeletecolumn", "querydeleterow", "queryexecute", "querygetcell",
        "querygetresult", "queryinsertat", "querykeyexists", "querynew", "queryprepend", "queryrecordcount",
        "queryreverse", "queryrowdata", "queryrowswap", "querysetcell", "querysetrow", "queryslice",
        "transactioncommit", "transactionrollback", "transactionsetsavepoint", "transactionreleasesavepoint",
        "__bxtransactionbegin", "__bxtransactionabort", "__bxtransactionend", "__bxtransactionaction",
    ]),
];

pub fn required_feature(name: &str) -> Option<&'static str> {
    GATED
        .iter()
        .find(|(_, names)| names.contains(&name))
        .map(|(feature, _)| *feature)
}

#[cfg(test)]
mod gated_tests {
    use super::*;

    #[test]
    fn gated_bifs_are_registered_when_their_feature_is_on() {
        let bifs = register_all();
        for (feature, names) in GATED {
            let enabled = match *feature {
                "bif-crypto" => cfg!(feature = "bif-crypto"),
                "bif-cli" => cfg!(feature = "bif-cli"),
                "bif-io" => cfg!(feature = "bif-io"),
                "bif-http" => cfg!(feature = "bif-http"),
                "bif-socket" => cfg!(feature = "bif-socket"),
                "bif-zip" => cfg!(feature = "bif-zip"),
                "bif-datasource" => cfg!(feature = "bif-datasource"),
                other => panic!("unknown feature {other}"),
            };
            for name in *names {
                assert_eq!(bifs.contains_key(*name), enabled, "{name} ({feature})");
            }
        }
    }
}

/// `socketNew()` where sockets cannot exist (WebAssembly and ESP32): it throws a `BoxSocketException` that says so, which a script can catch.
#[cfg(all(feature = "bif-socket", any(target_arch = "wasm32", target_os = "espidf")))]
fn socket_unavailable(vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    let message = "socketNew() is not available on this platform".to_string();
    let _ = vm.raise_typed_exception("BoxSocketException", &message, "");
    Err(message)
}

/// Every native BIF by name, as [`register_all`] builds it.
pub type BifMap = HashMap<String, NativeBif>;

pub fn register_all() -> BifMap {
    let mut bifs = HashMap::new();

    bifs.insert("systemexecute".to_string(), NativeBif { func: system_execute::system_execute, params: params!["name", "arguments", "timeout", "terminateontimeout" = Bool(false), "directory", "output", "error", "inheritenvironment" = Bool(true), "environment", "online", "iscancelled", "mergeerrors" = Bool(false)] });
    bifs.insert("systemoutput".to_string(), NativeBif { func: system_output::system_output, params: params!["obj", "addnewline" = Bool(false), "doerrorstream" = Bool(false)] });
    bifs.insert("boxregisterinterceptor".to_string(), NativeBif { func: system::box_register_interceptor, params: params!["interceptor", "states"] });
    bifs.insert("boxannounce".to_string(), NativeBif { func: system::box_announce, params: params!["state", "data", "poolname" = Str("global")] });
    bifs.insert("boxunregisterinterceptor".to_string(), NativeBif { func: system::box_unregister_interceptor, params: params!["interceptor", "states"] });
    bifs.insert("boxregisterrequestinterceptor".to_string(), NativeBif { func: system::box_register_request_interceptor, params: params!["interceptor", "states"] });
    bifs.insert("boxunregisterrequestinterceptor".to_string(), NativeBif { func: system::box_unregister_request_interceptor, params: params!["interceptor", "states"] });
    bifs.insert("boxregisterinterceptionpoints".to_string(), NativeBif { func: system::box_register_interception_points, params: params!["states", "poolname" = Str("global")] });
    bifs.insert("__bxclassevents".to_string(), NativeBif { func: system::class_events, params: params!["instance", "classname"] });
    bifs.insert("__bxthrowcall".to_string(), NativeBif { func: system::throw_call, params: params!["fields"] });
    bifs.insert("__bxtemplateevent".to_string(), NativeBif { func: system::template_event, params: params!["phase", "path"] });
    bifs.insert("__bxinterceptionhasstate".to_string(), NativeBif { func: system::interception_has_state, params: params!["state", "poolname" = Str("global")] });
    bifs.insert("boxast".to_string(), NativeBif { func: system::box_ast, params: params!["source", "filepath", "returntype" = Str("struct"), "sourcetype" = Str("script"), "recover" = Bool(false), "includetokens" = Bool(false)] });
    bifs.insert("boxastvisit".to_string(), NativeBif { func: ast_visit::visit, params: params!["tree", "visitor", "state"] });
    bifs.insert("boxmodulereload".to_string(), NativeBif { func: system::box_module_reload, params: params!["module"] });
    bifs.insert("trace".to_string(), NativeBif { func: system::trace, params: params!["text", "category" = Str(""), "type" = Str("Information"), "extrainfo" = Str(""), "abort" = Bool(false)] });
    bifs.insert("__bxlogwrite".to_string(), NativeBif::positional(system::log_write));
    bifs.insert("__bxlogapplication".to_string(), NativeBif::positional(system::log_application));
    bifs.insert("__bxapplicationsettings".to_string(), NativeBif::positional(application::settings));
    bifs.insert("__bxsessionenabled".to_string(), NativeBif::positional(session::enabled));
    bifs.insert("__bxsessionstart".to_string(), NativeBif::positional(session::start));
    bifs.insert("__bxsessionend".to_string(), NativeBif::positional(session::end));
    bifs.insert("sessionrotate".to_string(), NativeBif { func: session::rotate, params: params![] });
    bifs.insert("sessioninvalidate".to_string(), NativeBif { func: session::invalidate, params: params![] });
    bifs.insert("sessionstarttime".to_string(), NativeBif { func: session::start_time, params: params![] });
    bifs.insert("getapplicationmetadata".to_string(), NativeBif { func: application::metadata, params: params![] });
    bifs.insert("getfunctioncalledname".to_string(), NativeBif { func: system::get_function_called_name, params: params![] });
    bifs.insert("getboxcontext".to_string(), NativeBif { func: system::get_box_context, params: params![] });
    bifs.insert("runthreadincontext".to_string(), NativeBif { func: system::run_thread_in_context, params: params!["applicationname", "sessionid", "context", "callback"] });
    bifs.insert("lock".to_string(), NativeBif { func: system::lock, params: params!["name", "timeout", "type"] });
    bifs.insert("__bxlockbegin".to_string(), NativeBif { func: lock::lock_begin, params: params!["attributes"] });
    bifs.insert("__bxlocktry".to_string(), NativeBif { func: lock::lock_try, params: params!["token"] });
    bifs.insert("__bxlockheld".to_string(), NativeBif { func: lock::lock_held, params: params!["token"] });
    bifs.insert("__bxscopenew".to_string(), NativeBif { func: lock::scope_new, params: params!["name"] });
    bifs.insert("__bxlockend".to_string(), NativeBif { func: lock::lock_end, params: params!["token"] });
    bifs.insert("__supercall".to_string(), NativeBif::positional(system::super_call));
    bifs.insert("__mb_catch_matches".into(), NativeBif::positional(system::catch_matches));
    bifs.insert("__supercallnamed".to_string(), NativeBif::positional(system::super_call_named));
    bifs.insert("getbasetagdata".to_string(), NativeBif { func: system::get_base_tag_data, params: params!["tagname", "ancestorlevels" = Int(1)] });
    bifs.insert("getbasetaglist".to_string(), NativeBif { func: system::get_base_tag_list, params: params![] });
    bifs.insert("getbasetemplatepath".to_string(), NativeBif { func: system::get_base_template_path, params: params![] });
    bifs.insert("getcurrenttemplatepath".to_string(), NativeBif { func: system::get_current_template_path, params: params![] });
    bifs.insert("__bxscopelockname".to_string(), NativeBif::positional(system::scope_lock_name));
    bifs.insert("getboxversioninfo".to_string(), NativeBif { func: system::get_box_version_info, params: params![] });
    bifs.insert("getcomponentlist".to_string(), NativeBif { func: system::get_component_list, params: params![] });
    bifs.insert("getfunctionlist".to_string(), NativeBif { func: function_list::get_function_list, params: params![] });
    #[cfg(all(not(target_family = "wasm"), not(target_os = "espidf")))]
    bifs.insert("getboxruntime".to_string(), NativeBif { func: system::get_box_runtime, params: params![] });
    bifs.insert("getmoduleinfo".to_string(), NativeBif { func: system::get_module_info, params: params!["module"] });
    bifs.insert("getmodulelist".to_string(), NativeBif { func: system::get_module_list, params: params![] });
    bifs.insert("invoke".to_string(), NativeBif { func: system::invoke, params: params!["object", "method", "arguments"] });
    bifs.insert("urlencodedformat".to_string(), NativeBif { func: system::url_encoded_format, params: params!["string"] });
    bifs.insert("encodeforhtml".to_string(), NativeBif { func: system::encode_for_html, params: params!["string", "canonicalize" = Bool(false)] });
    bifs.insert("htmleditformat".to_string(), NativeBif { func: system::encode_for_html, params: params!["string", "canonicalize" = Bool(false)] });
    bifs.insert("getfilefrompath".to_string(), NativeBif { func: system::get_file_from_path, params: params!["path"] });

    // Math BIFs
    bifs.insert("round".to_string(), NativeBif { func: round, params: params!["number", "precision" = Int(0)] });
    bifs.insert("floor".to_string(), NativeBif { func: floor_bif, params: params!["number"] });
    bifs.insert("int".to_string(), NativeBif { func: int_bif, params: params!["number"] });
    bifs.insert("ceiling".to_string(), NativeBif { func: ceiling_bif, params: params!["number"] });
    bifs.insert("abs".to_string(), NativeBif { func: abs_bif, params: params!["value"] });
    bifs.insert("min".to_string(), NativeBif { func: min_bif, params: params!["number1", "number2"] });
    bifs.insert("max".to_string(), NativeBif { func: max_bif, params: params!["number1", "number2"] });
    bifs.insert("randrange".to_string(), NativeBif { func: rand_range, params: params!["number1", "number2", "algorithm"] });
    bifs.insert("rand".to_string(), NativeBif { func: rand, params: params!["algorithm"] });
    bifs.insert("randomize".to_string(), NativeBif { func: randomize, params: params!["seed", "algorithm"] });
    bifs.insert("pi".to_string(), NativeBif { func: pi, params: params![] });
    bifs.insert("log".to_string(), NativeBif { func: log_bif, params: params!["number", "base"] });
    bifs.insert("log10".to_string(), NativeBif { func: log10_bif, params: params!["number"] });
    bifs.insert("exp".to_string(), NativeBif { func: exp_bif, params: params!["number"] });
    bifs.insert("sin".to_string(), NativeBif { func: sin_bif, params: params!["number"] });
    bifs.insert("cos".to_string(), NativeBif { func: cos_bif, params: params!["number"] });
    bifs.insert("tan".to_string(), NativeBif { func: tan_bif, params: params!["number"] });
    bifs.insert("asin".to_string(), NativeBif { func: asin_bif, params: params!["number"] });
    bifs.insert("acos".to_string(), NativeBif { func: acos_bif, params: params!["number"] });
    bifs.insert("atan".to_string(), NativeBif { func: atan_bif, params: params!["number"] });
    bifs.insert("atn".to_string(), NativeBif { func: atan_bif, params: params!["number"] });
    bifs.insert("atan2".to_string(), NativeBif::positional(atan2_bif));

    // Array BIFs
    bifs.insert("arrayappend".to_string(), NativeBif { func: array_append, params: params!["array", "value", "merge" = Bool(false)] });
    bifs.insert("arrayappendmember".to_string(), NativeBif::positional(array_append_member));
    bifs.insert("arraymap".to_string(), NativeBif { func: array_map, params: params!["array", "callback", "parallel" = Bool(false), "maxthreads", "virtual" = Bool(false)] });
    bifs.insert("arraylen".to_string(), NativeBif { func: len, params: params!["value"] });
    bifs.insert("arrayprepend".to_string(), NativeBif { func: array_prepend, params: params!["array", "value"] });
    bifs.insert("arraynew".to_string(), NativeBif { func: array_new, params: params!["dimensions" = Int(1), "issynchronized" = Bool(true)] });
    bifs.insert("arrayissynchronized".to_string(), NativeBif::positional(array_is_synchronized_bif));
    bifs.insert("arraypop".to_string(), NativeBif { func: array_pop_bif, params: params!["array", "defaultvalue"] });
    bifs.insert("arraydeleteat".to_string(), NativeBif { func: array_delete_at_bif, params: params!["array", "index"] });
    // Prelude helper: removes without notifying change listeners (only arrayDeleteAt() notifies).
    bifs.insert("_arrayremoveat".to_string(), NativeBif::positional(array_remove_at_bif));
    bifs.insert("arrayinsertat".to_string(), NativeBif { func: array_insert_at_bif, params: params!["array", "position", "value"] });
    bifs.insert("arrayclear".to_string(), NativeBif { func: array_clear_bif, params: params!["array"] });
    bifs.insert("arrayset".to_string(), NativeBif { func: array_set_bif, params: params!["array", "start", "end", "value"] });
    bifs.insert("arrayswap".to_string(), NativeBif { func: array_swap_bif, params: params!["array", "position1", "position2"] });
    bifs.insert("arrayresize".to_string(), NativeBif { func: array_resize_bif, params: params!["array", "size"] });
    bifs.insert("bytesnew".to_string(), NativeBif::positional(bytes_new));
    bifs.insert("byteslen".to_string(), NativeBif::positional(bytes_len_bif));
    bifs.insert("bytesget".to_string(), NativeBif::positional(bytes_get_bif));
    bifs.insert("bytesset".to_string(), NativeBif::positional(bytes_set_bif));
    bifs.insert("isbinary".to_string(), NativeBif { func: is_bytes_bif, params: params!["value"] });
    bifs.insert("resourceread".to_string(), NativeBif { func: resource::resource_read, params: params!["path", "charset"] });
    bifs.insert("resourcereadbinary".to_string(), NativeBif { func: resource::resource_read_binary, params: params!["path"] });
    bifs.insert("resourceexists".to_string(), NativeBif { func: resource::resource_exists, params: params!["path"] });
    bifs.insert("resourceinfo".to_string(), NativeBif { func: resource::resource_info, params: params!["path"] });
    bifs.insert("resourcelist".to_string(), NativeBif { func: resource::resource_list, params: params!["path" = Str(""), "recurse" = Bool(false), "listinfo" = Str("path"), "filter", "sort" = Str("name"), "type" = Str("all")] });

    // Struct BIFs
    bifs.insert("structnew".to_string(), NativeBif { func: struct_new, params: params!["type" = Str("default"), "sorttype", "sortorder" = Str("asc"), "localesensitive" = Bool(false), "callback"] });
    bifs.insert("structinsert".to_string(), NativeBif { func: struct_insert_bif, params: params!["struct", "key", "value", "overwrite" = Bool(false)] });
    bifs.insert("structupdate".to_string(), NativeBif { func: struct_update_bif, params: params!["struct", "key", "value"] });
    bifs.insert("structdelete".to_string(), NativeBif { func: struct_delete_bif, params: params!["struct", "key"] });
    bifs.insert("structkeyexists".to_string(), NativeBif { func: struct_key_exists_bif, params: params!["struct", "key"] });
    bifs.insert("structget".to_string(), NativeBif { func: struct_get_bif, params: params!["path"] });
    bifs.insert("structkeyarray".to_string(), NativeBif { func: struct_key_array_bif, params: params!["structure"] });
    bifs.insert("structclear".to_string(), NativeBif { func: struct_clear_bif, params: params!["structure"] });
    bifs.insert("structfind".to_string(), NativeBif { func: struct_find_bif, params: params!["struct", "key", "defaultvalue"] });
    bifs.insert("structisempty".to_string(), NativeBif { func: struct_is_empty_bif, params: params!["value"] });
    bifs.insert("structcount".to_string(), NativeBif { func: len, params: params!["value"] });
    bifs.insert("structiscasesensitive".to_string(), NativeBif { func: struct_is_case_sensitive_bif, params: params!["struct"] });
    bifs.insert("structisordered".to_string(), NativeBif { func: struct_is_ordered_bif, params: params!["struct"] });
    bifs.insert("structequals".to_string(), NativeBif { func: struct_equals_bif, params: params!["struct1", "struct2"] });
    bifs.insert("structgetmetadata".to_string(), NativeBif { func: struct_get_metadata_bif, params: params!["struct"] });
    bifs.insert("structtoquerystring".to_string(), NativeBif { func: struct_to_query_string_bif, params: params!["struct", "delimiter" = Str("&")] });
    bifs.insert("structtosorted".to_string(), NativeBif { func: struct_to_sorted_bif, params: params!["struct", "sorttype" = Str("text"), "sortorder" = Str("asc"), "localesensitive" = Bool(false), "callback"] });
    bifs.insert("structkeytranslate".to_string(), NativeBif { func: struct_key_translate_bif, params: params!["struct", "deep" = Bool(false), "retainkeys" = Bool(false)] });
    bifs.insert("structfindkey".to_string(), NativeBif { func: struct_find_key_bif, params: params!["struct", "key", "scope" = Str("one")] });

    // StringBuilder BIFs
    bifs.insert("stringbuildernew".to_string(), NativeBif { func: string_builder_new_bif, params: params!["value", "capacity" = Int(0)] });
    bifs.insert("isstringbuilder".to_string(), NativeBif { func: is_string_builder_bif, params: params!["value"] });
    bifs.insert("stringbuilderappend".to_string(), NativeBif { func: string_builder_append_bif, params: params!["stringbuilder", "value"] });
    bifs.insert("stringbuilderclear".to_string(), NativeBif { func: string_builder_clear_bif, params: params!["stringbuilder"] });
    bifs.insert("stringbuildercontains".to_string(), NativeBif { func: string_builder_contains_bif, params: params!["stringbuilder", "substring"] });
    bifs.insert("stringbuilderdelete".to_string(), NativeBif { func: string_builder_delete_bif, params: params!["stringbuilder", "start", "end"] });
    bifs.insert("stringbuilderendswith".to_string(), NativeBif { func: string_builder_ends_with_bif, params: params!["stringbuilder", "substring"] });
    bifs.insert("stringbuilderfind".to_string(), NativeBif { func: string_builder_find_bif, params: params!["stringbuilder", "substring", "start" = Int(1)] });
    bifs.insert("stringbuilderinsert".to_string(), NativeBif { func: string_builder_insert_bif, params: params!["stringbuilder", "position", "value"] });
    bifs.insert("stringbuilderleft".to_string(), NativeBif { func: string_builder_left_bif, params: params!["stringbuilder", "count"] });
    bifs.insert("stringbuildermid".to_string(), NativeBif { func: string_builder_mid_bif, params: params!["stringbuilder", "start", "count"] });
    bifs.insert("stringbuilderprepend".to_string(), NativeBif { func: string_builder_prepend_bif, params: params!["stringbuilder", "value"] });
    bifs.insert("stringbuilderreplace".to_string(), NativeBif { func: string_builder_replace_bif, params: params!["stringbuilder", "start", "end", "value"] });
    bifs.insert("stringbuilderreverse".to_string(), NativeBif { func: string_builder_reverse_bif, params: params!["stringbuilder"] });
    bifs.insert("stringbuilderright".to_string(), NativeBif { func: string_builder_right_bif, params: params!["stringbuilder", "count"] });
    bifs.insert("stringbuilderstartswith".to_string(), NativeBif { func: string_builder_starts_with_bif, params: params!["stringbuilder", "substring"] });
    bifs.insert("stringbuildertrim".to_string(), NativeBif { func: string_builder_trim_bif, params: params!["stringbuilder"] });

    // Core BIFs
    bifs.insert("len".to_string(), NativeBif { func: len, params: params!["value"] });
    bifs.insert("getmetadata".to_string(), NativeBif { func: get_metadata_bif, params: params!["value"] });
    bifs.insert("writeoutput".to_string(), NativeBif { func: write_output_bif, params: params!["message"] });
    bifs.insert("echo".to_string(), NativeBif { func: write_output_bif, params: params!["message"] });
    bifs.insert("preservesinglequotes".to_string(), NativeBif { func: preserve_single_quotes_bif, params: params!["variable"] });
    bifs.insert("duplicate".to_string(), NativeBif { func: duplicate_bif, params: params!["object", "deep" = Bool(true)] });
    bifs.insert("createobject".to_string(), NativeBif { func: create_object, params: params!["type" = Str("class"), "classname", "properties", "externalonly", "classloader"] });
    bifs.insert("__mb_construct_box_class".into(), NativeBif::positional(construct_box_class));
    bifs.insert("__mb_resolve_class".into(), NativeBif::positional(resolve_class));
    bifs.insert("isnull".to_string(), NativeBif { func: is_null_bif, params: params!["object"] });
    bifs.insert("nullvalue".to_string(), NativeBif { func: null_value_bif, params: params![] });
    bifs.insert("isnumeric".to_string(), NativeBif { func: is_numeric_bif, params: params!["string", "locale"] });
    bifs.insert("lsisnumeric".to_string(), NativeBif { func: is_numeric_bif, params: params!["string", "locale"] });
    bifs.insert("isarray".to_string(), NativeBif { func: is_array_bif, params: params!["value", "number"] });
    bifs.insert("isstruct".to_string(), NativeBif { func: is_struct_bif, params: params!["variable"] });
    bifs.insert("isboolean".to_string(), NativeBif { func: is_boolean_bif, params: params!["object"] });
    bifs.insert("isstring".to_string(), NativeBif::positional(is_string_bif));
    bifs.insert("isdate".to_string(), NativeBif { func: is_date_bif, params: params!["date", "locale", "timezone"] });
    bifs.insert("isnumericdate".to_string(), NativeBif { func: is_date_bif, params: params!["date", "locale", "timezone"] });
    bifs.insert("issimplevalue".to_string(), NativeBif { func: is_simple_value_bif, params: params!["value"] });
    bifs.insert("isobject".to_string(), NativeBif { func: is_object_bif, params: params!["value"] });
    bifs.insert("isinstanceof".to_string(), NativeBif { func: is_instance_of_bif, params: params!["object", "typename"] });
    bifs.insert("ucase".to_string(), NativeBif { func: ucase, params: params!["string"] });
    bifs.insert("lcase".to_string(), NativeBif { func: lcase, params: params!["string"] });
    bifs.insert("trim".to_string(), NativeBif { func: trim_bif, params: params!["string", "chars"] });
    bifs.insert("ltrim".to_string(), NativeBif { func: ltrim_bif, params: params!["string", "chars"] });
    bifs.insert("rtrim".to_string(), NativeBif { func: rtrim_bif, params: params!["string", "chars"] });
    bifs.insert("compare".to_string(), NativeBif { func: compare_bif, params: params!["string1", "string2"] });
    bifs.insert("comparenocase".to_string(), NativeBif { func: compare_no_case_bif, params: params!["string1", "string2"] });
    bifs.insert("removechars".to_string(), NativeBif { func: remove_chars_bif, params: params!["string", "start", "count"] });
    bifs.insert("stripcr".to_string(), NativeBif { func: strip_cr_bif, params: params!["string"] });
    bifs.insert("ucfirst".to_string(), NativeBif { func: uc_first_bif, params: params!["string", "doall" = Bool(false), "dolowerifalluppercase" = Bool(false)] });
    bifs.insert("replacenocase".to_string(), NativeBif { func: replace_no_case_bif, params: params!["string" = Str(""), "substring1", "obj", "scope" = Str("one"), "start" = Int(1)] });
    bifs.insert("stringendswithnocase".to_string(), NativeBif { func: string_ends_with_no_case_bif, params: params!["string", "substring"] });
    bifs.insert("stringstartswithnocase".to_string(), NativeBif { func: string_starts_with_no_case_bif, params: params!["string", "substring"] });
    bifs.insert("ascii".to_string(), NativeBif { func: ascii_bif, params: params!["string"] });
    bifs.insert("findoneof".to_string(), NativeBif { func: find_one_of_bif, params: params!["set", "string", "start" = Int(1)] });
    bifs.insert("insert".to_string(), NativeBif { func: insert_bif, params: params!["substring", "string", "position"] });
    bifs.insert("reescape".to_string(), NativeBif { func: re_escape_bif, params: params!["string"] });
    bifs.insert("yesnoformat".to_string(), NativeBif { func: yes_no_format_bif, params: params!["value"] });
    bifs.insert("snakecase".to_string(), NativeBif { func: snake_case_bif, params: params!["string"] });
    bifs.insert("kebabcase".to_string(), NativeBif { func: kebab_case_bif, params: params!["string"] });
    bifs.insert("camelcase".to_string(), NativeBif { func: camel_case_bif, params: params!["string"] });
    bifs.insert("pascalcase".to_string(), NativeBif { func: pascal_case_bif, params: params!["string"] });
    bifs.insert("replacelist".to_string(), NativeBif { func: replace_list_bif, params: params!["string", "list1", "list2", "delimiter_list1" = Str(","), "delimiter_list2" = Str(","), "includeemptyfields" = Bool(false)] });
    bifs.insert("repeatstring".to_string(), NativeBif { func: repeat_string, params: params!["string", "count"] });
    bifs.insert("find".to_string(), NativeBif { func: find_bif, params: params!["substring", "string", "start" = Int(1)] });
    bifs.insert("findnocase".to_string(), NativeBif { func: find_no_case_bif, params: params!["substring", "string", "start" = Int(1)] });
    bifs.insert("stringfind".to_string(), NativeBif::positional(string_find_bif));
    bifs.insert("stringfindnocase".to_string(), NativeBif::positional(string_find_no_case_bif));
    bifs.insert("stringendswith".to_string(), NativeBif { func: string_ends_with_bif, params: params!["string", "substring"] });
    bifs.insert("stringstartswith".to_string(), NativeBif { func: string_starts_with_bif, params: params!["string", "substring"] });
    bifs.insert("val".to_string(), NativeBif { func: val_bif, params: params!["string"] });
    bifs.insert("left".to_string(), NativeBif { func: left_bif, params: params!["string", "count"] });
    bifs.insert("right".to_string(), NativeBif { func: right_bif, params: params!["string", "count"] });
    bifs.insert("reverse".to_string(), NativeBif { func: reverse_bif, params: params!["string"] });
    bifs.insert("spanexcluding".to_string(), NativeBif { func: span_excluding_bif, params: params!["string", "set"] });
    bifs.insert("spanincluding".to_string(), NativeBif { func: span_including_bif, params: params!["string", "set"] });
    bifs.insert("jsstringformat".to_string(), NativeBif { func: js_string_format_bif, params: params!["string"] });
    bifs.insert("ljustify".to_string(), NativeBif { func: l_justify_bif, params: params!["string", "length"] });
    bifs.insert("rjustify".to_string(), NativeBif { func: r_justify_bif, params: params!["string", "length"] });
    bifs.insert("paragraphformat".to_string(), NativeBif { func: paragraph_format_bif, params: params!["string"] });
    bifs.insert("slugify".to_string(), NativeBif { func: slugify_bif, params: params!["string", "maxlength" = Int(0), "allow" = Str("")] });
    bifs.insert("wrap".to_string(), NativeBif { func: wrap_bif, params: params!["string", "limit", "strip" = Bool(false)] });
    bifs.insert("stringbind".to_string(), NativeBif { func: string_bind_bif, params: params!["string", "placeholders"] });
    bifs.insert("querystringtostruct".to_string(), NativeBif { func: query_string_to_struct_bif, params: params!["target", "delimiter" = Str("&")] });
    bifs.insert("charsetdecode".to_string(), NativeBif { func: charset_decode_bif, params: params!["encoded_binary", "encoding" = Str("utf-8")] });
    bifs.insert("charsetencode".to_string(), NativeBif { func: charset_encode_bif, params: params!["binary", "encoding" = Str("utf-8")] });
    bifs.insert("sqlprettify".to_string(), NativeBif { func: sql_prettify_bif, params: params!["sql"] });
    bifs.insert("tostring".to_string(), NativeBif { func: to_string_bif, params: params!["value", "encoding"] });
    bifs.insert("stringlen".to_string(), NativeBif { func: len, params: params!["value"] });
    bifs.insert("cast".to_string(), NativeBif::positional(cast_bif));
    bifs.insert("now".to_string(), NativeBif { func: now, params: params!["timezone"] });
    bifs.insert("createdate".to_string(), NativeBif { func: create_date_time, params: params!["year" = Int(0), "month" = Int(1), "day" = Int(1), "hour" = Int(0), "minute" = Int(0), "second" = Int(0), "millisecond" = Int(0), "timezone"] });
    bifs.insert("createdatetime".to_string(), NativeBif { func: create_date_time, params: params!["year" = Int(0), "month" = Int(1), "day" = Int(1), "hour" = Int(0), "minute" = Int(0), "second" = Int(0), "millisecond" = Int(0), "timezone"] });
    bifs.insert("dateadd".to_string(), NativeBif { func: date_add, params: params!["datepart", "number", "date"] });
    bifs.insert("datediff".to_string(), NativeBif { func: date_diff, params: params!["datepart", "date1", "date2"] });
    bifs.insert("toepochmillis".to_string(), NativeBif::positional(to_epoch_millis));
    bifs.insert("timeformat".to_string(), NativeBif { func: time_format_bif, params: params!["date", "mask", "timezone", "locale"] });
    bifs.insert("offset".to_string(), NativeBif { func: offset_bif, params: params!["date", "timezone", "locale"] });
    bifs.insert("gettimezone".to_string(), NativeBif { func: get_timezone_bif, params: params!["date", "timezone", "locale"] });
    bifs.insert("getnumericdate".to_string(), NativeBif { func: get_numeric_date_bif, params: params!["date", "timezone", "locale"] });
    bifs.insert("gettime".to_string(), NativeBif { func: get_time_bif, params: params!["date", "timezone", "locale"] });
    bifs.insert("dateformat".to_string(), NativeBif { func: date_format_bif, params: params!["date", "mask", "timezone", "locale"] });
    bifs.insert("datetimeformat".to_string(), NativeBif { func: date_time_format_bif, params: params!["date", "mask", "timezone", "locale"] });
    bifs.insert("parsedatetime".to_string(), NativeBif { func: parse_date_time_bif, params: params!["date", "format", "timezone", "locale"] });
    bifs.insert("listtoarray".to_string(), NativeBif { func: list_to_array, params: params!["list", "delimiter" = Str(","), "includeemptyfields" = Bool(false), "multicharacterdelimiter" = Bool(false)] });
    bifs.insert("listlen".to_string(), NativeBif { func: list_len, params: params!["list", "delimiter" = Str(","), "includeemptyfields" = Bool(false), "multicharacterdelimiter" = Bool(false)] });
    bifs.insert("listgetat".to_string(), NativeBif { func: list_get_at, params: params!["list", "position", "delimiter" = Str(","), "includeemptyfields" = Bool(false), "multicharacterdelimiter" = Bool(false)] });
    bifs.insert("listappend".to_string(), NativeBif { func: list_append, params: params!["list", "value", "delimiter" = Str(","), "includeemptyfields" = Bool(false), "multicharacterdelimiter" = Bool(false)] });
    bifs.insert("listfirst".to_string(), NativeBif { func: list_first, params: params!["list", "delimiter" = Str(","), "includeemptyfields" = Bool(false), "multicharacterdelimiter" = Bool(false)] });
    bifs.insert("listlast".to_string(), NativeBif { func: list_last, params: params!["list", "delimiter" = Str(","), "includeemptyfields" = Bool(false), "multicharacterdelimiter" = Bool(false)] });
    bifs.insert("listrest".to_string(), NativeBif { func: list_rest, params: params!["list", "delimiter" = Str(","), "includeemptyfields" = Bool(false), "multicharacterdelimiter" = Bool(false), "offset" = Int(1)] });
    bifs.insert("listdeleteat".to_string(), NativeBif { func: list_delete_at, params: params!["list", "position", "delimiter" = Str(","), "includeemptyfields" = Bool(false), "multicharacterdelimiter" = Bool(false)] });
    bifs.insert("listfind".to_string(), NativeBif { func: list_find, params: params!["list", "value", "delimiter" = Str(","), "includeemptyfields" = Bool(false), "multicharacterdelimiter" = Bool(false)] });
    bifs.insert("listfindnocase".to_string(), NativeBif { func: list_find_no_case, params: params!["list", "value", "delimiter" = Str(","), "includeemptyfields" = Bool(false), "multicharacterdelimiter" = Bool(false)] });
    bifs.insert("listsort".to_string(), NativeBif { func: list_sort, params: params!["list", "sorttype", "sortorder" = Str("asc"), "delimiter" = Str(","), "includeemptyfields" = Bool(false), "multicharacterdelimiter" = Bool(false), "localesensitive" = Bool(false), "callback"] });
    bifs.insert("indexof".to_string(), NativeBif::positional(index_of));
    bifs.insert("rematch".to_string(), NativeBif { func: re_match, params: params!["reg_expression", "string"] });
    bifs.insert("mid".to_string(), NativeBif { func: mid_bif, params: params!["string", "start", "count"] });
    bifs.insert("replace".to_string(), NativeBif { func: replace_bif, params: params!["string", "substring1", "obj", "scope" = Str("one")] });
    bifs.insert("chr".to_string(), NativeBif { func: chr_bif, params: params!["number"] });
    bifs.insert("char".to_string(), NativeBif { func: chr_bif, params: params!["number"] });
    bifs.insert("futureonerror".to_string(), NativeBif::positional(future_on_error));
    bifs.insert("rematch".to_string(), NativeBif { func: re_match, params: params!["reg_expression", "string"] });
    bifs.insert("rematchnocase".to_string(), NativeBif { func: re_match_no_case, params: params!["reg_expression", "string"] });
    bifs.insert("refind".to_string(), NativeBif { func: re_find, params: params!["reg_expression", "string", "start" = Int(1), "returnsubexpressions" = Bool(false), "scope" = Str("one")] });
    bifs.insert("refindnocase".to_string(), NativeBif { func: re_find_no_case, params: params!["reg_expression", "string", "start" = Int(1), "returnsubexpressions" = Bool(false), "scope" = Str("one")] });
    bifs.insert("rereplace".to_string(), NativeBif { func: re_replace, params: params!["string", "regex", "substring", "scope" = Str("one")] });
    bifs.insert("rereplacenocase".to_string(), NativeBif { func: re_replace_no_case, params: params!["string", "regex", "substring", "scope" = Str("one")] });

    // Crypto BIFs
    #[cfg(feature = "bif-crypto")]
    {
        bifs.insert("hash".to_string(), NativeBif { func: crypto::hash_bif, params: params!["input", "algorithm" = Str("MD5"), "encoding" = Str("utf-8"), "numiterations" = Int(1)] });
        bifs.insert("hash40".to_string(), NativeBif { func: crypto::hash40_bif, params: params!["input", "algorithm" = Str("MD5"), "encoding" = Str("utf-8"), "numiterations" = Int(1)] });
        bifs.insert("hmac".to_string(), NativeBif { func: crypto::hmac_bif, params: params!["input", "key", "algorithm" = Str("HmacMD5"), "encoding" = Str("utf-8"), "numiterations" = Int(1)] });
        bifs.insert("generatesecretkey".to_string(), NativeBif { func: crypto::generate_secret_key, params: params!["algorithm" = Str("AES"), "keysize"] });
        bifs.insert("generatepbkdfkey".to_string(), NativeBif { func: crypto::generate_pbkdf_key, params: params!["algorithm" = Str("AES"), "passphrase", "salt", "iterations", "keysize"] });
        bifs.insert("encrypt".to_string(), NativeBif { func: crypto::encrypt_bif, params: params!["object", "key", "algorithm", "encoding" = Str("UU"), "ivorsalt", "iterations", "precise" = Bool(true)] });
        bifs.insert("decrypt".to_string(), NativeBif { func: crypto::decrypt_bif, params: params!["string", "key", "algorithm", "encoding" = Str("UU"), "ivorsalt", "iterations", "precise" = Bool(false)] });
    }

    // System BIFs
    bifs.insert("createuuid".to_string(), NativeBif { func: create_uuid, params: params![] });
    bifs.insert("createguid".to_string(), NativeBif { func: create_guid, params: params![] });
    bifs.insert("getsystemsetting".to_string(), NativeBif { func: get_system_setting, params: params!["key", "defaultvalue"] });

    // Date/Time BIFs
    bifs.insert("now".to_string(), NativeBif { func: now, params: params!["timezone"] });
    bifs.insert("gettickcount".to_string(), NativeBif { func: get_tick_count, params: params!["unit" = Str("milli")] });
    bifs.insert("sleep".to_string(), NativeBif { func: sleep, params: params!["duration"] });
    bifs.insert("yield".to_string(), NativeBif::positional(bx_yield));

    // Extra Math & Date/Time BIFs
    math_datetime::register_math_datetime_bifs(&mut bifs);
    cast::register_cast_bifs(&mut bifs);

    // CLI BIFs
    #[cfg(feature = "bif-cli")]
    {
        bifs.insert("cliclear".to_string(), NativeBif { func: cli::cli_clear, params: params![] });
        bifs.insert("cliexit".to_string(), NativeBif { func: cli::cli_exit, params: params!["exitcode" = Int(0)] });
        bifs.insert("exit".to_string(), NativeBif::positional(cli::cli_exit));
        bifs.insert("cligetargs".to_string(), NativeBif { func: cli::cli_get_args, params: params![] });
        bifs.insert("__bxrunclassmain".to_string(), NativeBif::positional(cli::run_class_main));
        bifs.insert("__bxrunmodulemain".to_string(), NativeBif::positional(cli::run_module_main));
        bifs.insert("__bxappnew".to_string(), NativeBif::positional(cli::app_new));
        bifs.insert("__bxapphas".to_string(), NativeBif::positional(cli::app_has));
        bifs.insert("__bxapphook".to_string(), NativeBif::positional(cli::app_hook));
        bifs.insert("cliread".to_string(), NativeBif { func: cli::cli_read, params: params!["prompt"] });
        bifs.insert("cliisterminal".to_string(), NativeBif::positional(cli::cli_is_terminal));
        bifs.insert("clireadkey".to_string(), NativeBif::positional(cli::cli_read_key));
        bifs.insert("clireadpassword".to_string(), NativeBif::positional(cli::cli_read_password));
        bifs.insert("cliconfirm".to_string(), NativeBif::positional(cli::cli_confirm));
        #[cfg(feature = "bif-cli")]
        bifs.insert("cliselect".to_string(), NativeBif::positional(cli::cli_select));
    }

    // Async BIFs
    async_runtime::register_async_bifs(&mut bifs);

    // IO BIFs
    #[cfg(feature = "bif-io")]
    {
        bifs.insert("directoryexists".to_string(), NativeBif { func: fs::directory_exists, params: params!["path", "allowrealpath" = Bool(true)] });
        bifs.insert("directorycreate".to_string(), NativeBif { func: fs::directory_create, params: params!["path", "createpath" = Bool(true), "ignoreexists" = Bool(false), "mode"] });
        bifs.insert("directorydelete".to_string(), NativeBif { func: fs::directory_delete, params: params!["path", "recursive" = Bool(false), "followlinks" = Bool(false)] });
        bifs.insert("directorylist".to_string(), NativeBif { func: fs::directory_list, params: params!["path", "recurse" = Bool(false), "listinfo" = Str("path"), "filter", "sort" = Str("name"), "type" = Str("all"), "followlinks" = Bool(false)] });
        bifs.insert("fileexists".to_string(), NativeBif { func: fs::file_exists, params: params!["source", "allowrealpath" = Bool(true)] });
        bifs.insert("filedelete".to_string(), NativeBif { func: fs::file_delete, params: params!["file"] });
        bifs.insert("filemove".to_string(), NativeBif { func: fs::file_move, params: params!["source", "destination", "overwrite" = Bool(true), "accept"] });
        bifs.insert("filepublishexclusive".to_string(), NativeBif::positional(fs::file_publish_exclusive));
        bifs.insert("filecopy".to_string(), NativeBif { func: fs::file_copy, params: params!["source", "destination", "createpath" = Bool(true), "overwrite" = Bool(true), "accept"] });
        bifs.insert("fileinfo".to_string(), NativeBif { func: fs::file_info, params: params!["file"] });
        bifs.insert("getfileinfo".to_string(), NativeBif { func: fs::file_info, params: params!["file"] });
        bifs.insert("filecreatesymlink".to_string(), NativeBif { func: fs::file_create_symlink, params: params!["link", "target", "overwrite" = Bool(false)] });
        bifs.insert("filesetexecutable".to_string(), NativeBif::positional(fs::file_set_executable));
        bifs.insert("fileread".to_string(), NativeBif { func: fs::file_read, params: params!["filepath", "charsetorbuffersize", "buffersize"] });
        bifs.insert("filereadbinary".to_string(), NativeBif { func: fs::file_read_binary, params: params!["filepath", "charsetorbuffersize", "buffersize"] });
        bifs.insert("filewrite".to_string(), NativeBif { func: fs::file_write, params: params!["file", "data", "charset" = Str("UTF-8"), "createpath" = Bool(false)] });
        bifs.insert("filewriteexclusive".to_string(), NativeBif::positional(fs::file_write_exclusive));
        bifs.insert("fileappend".to_string(), NativeBif { func: fs::file_append, params: params!["file", "data", "charset" = Str("utf-8"), "addnewline" = Bool(false)] });
        bifs.insert("contractpath".to_string(), NativeBif { func: fs::contract_path, params: params!["path"] });
        bifs.insert("createtempdirectory".to_string(), NativeBif { func: fs::create_temp_directory, params: params!["directory", "prefix" = Str("")] });
        bifs.insert("gettempdirectory".to_string(), NativeBif { func: fs::get_temp_directory, params: params![] });
        bifs.insert("createtempfile".to_string(), NativeBif { func: fs::create_temp_file, params: params!["directory", "prefix" = Str(""), "suffix" = Str("")] });
        bifs.insert("gettempfile".to_string(), NativeBif { func: fs::create_temp_file, params: params!["directory", "prefix" = Str(""), "suffix" = Str("")] });
        bifs.insert("directorycopy".to_string(), NativeBif { func: fs::directory_copy, params: params!["source", "destination", "recurse" = Bool(false), "filter" = Str("*"), "createpath" = Bool(true), "overwrite" = Bool(false), "followlinks" = Bool(false)] });
        bifs.insert("directorymove".to_string(), NativeBif { func: fs::directory_move, params: params!["oldpath", "newpath", "createpath" = Bool(true)] });
        bifs.insert("directoryrename".to_string(), NativeBif { func: fs::directory_move, params: params!["oldpath", "newpath", "createpath" = Bool(true)] });
        bifs.insert("expandpath".to_string(), NativeBif { func: fs::expand_path, params: params!["path"] });
        bifs.insert("fileclose".to_string(), NativeBif { func: fs::file_close, params: params!["file"] });
        bifs.insert("filegetmimetype".to_string(), NativeBif { func: fs::file_get_mime_type, params: params!["file", "strict" = Bool(true)] });
        bifs.insert("fileiseof".to_string(), NativeBif { func: fs::file_is_eof, params: params!["file"] });
        bifs.insert("fileopen".to_string(), NativeBif { func: fs::file_open, params: params!["file", "mode" = Str("read"), "charset" = Str("utf-8"), "seekable"] });
        bifs.insert("filereadline".to_string(), NativeBif { func: fs::file_read_line, params: params!["file"] });
        bifs.insert("fileseek".to_string(), NativeBif { func: fs::file_seek, params: params!["file", "position"] });
        bifs.insert("fileskipbytes".to_string(), NativeBif { func: fs::file_seek, params: params!["file", "position"] });
        bifs.insert("filesetaccessmode".to_string(), NativeBif { func: fs::file_set_access_mode, params: params!["file", "mode"] });
        bifs.insert("filesetattribute".to_string(), NativeBif { func: fs::file_set_attribute, params: params!["file", "attribute"] });
        bifs.insert("filesetlastmodified".to_string(), NativeBif { func: fs::file_set_last_modified, params: params!["file", "date"] });
        bifs.insert("filewriteline".to_string(), NativeBif { func: fs::file_write_line, params: params!["file", "data"] });
        bifs.insert("getcanonicalpath".to_string(), NativeBif { func: fs::get_canonical_path, params: params!["path"] });
        bifs.insert("getdirectoryfrompath".to_string(), NativeBif { func: fs::get_directory_from_path, params: params!["path"] });
        bifs.insert("propertyfile".to_string(), NativeBif { func: fs::property_file, params: params!["path"] });
    }

    // HTTP BIFs
    #[cfg(all(feature = "bif-socket", not(target_arch = "wasm32"), not(target_os = "espidf")))]
    bifs.insert("socketnew".to_string(), NativeBif { func: socket::socket_new, params: params!["type", "options"] });
    #[cfg(all(feature = "bif-socket", any(target_arch = "wasm32", target_os = "espidf")))]
    bifs.insert("socketnew".to_string(), NativeBif { func: socket_unavailable, params: params!["type", "options"] });
    #[cfg(feature = "bif-http")]
    bifs.insert("http".to_string(), NativeBif { func: http::http_bif, params: params!["url", "connectiontimeout" = Int(15), "redirect" = Bool(true), "httpversion" = Str("HTTP/2"), "proxyserver", "proxyport", "proxyuser", "proxypassword", "clientcert", "clientcertpassword"] });

    // ZIP BIFs
    #[cfg(feature = "bif-zip")]
    {
        bifs.insert("extract".to_string(), NativeBif { func: zip::zip_extract, params: params!["format", "source", "destination", "overwrite" = Bool(false), "recurse" = Bool(true), "filter", "entrypaths"] });
        bifs.insert("compress".to_string(), NativeBif { func: zip::zip_compress, params: params!["format", "source", "destination", "includebasefolder" = Bool(true), "overwrite" = Bool(false), "prefix", "filter", "recurse" = Bool(true), "compressionlevel" = Int(6), "modified"] });
        bifs.insert("iszipfile".to_string(), NativeBif { func: zip::zip_is_zip_file, params: params!["path"] });
    }

    // JSON BIFs
    bifs.insert("deserializejson".to_string(), NativeBif { func: json::json_deserialize, params: params!["json", "strictmapping" = Bool(true), "usecustomserializer"] });
    bifs.insert("deserializeyaml".to_string(), NativeBif::positional(yaml::yaml_deserialize));
    bifs.insert("deserializetoml".to_string(), NativeBif::positional(toml::toml_deserialize));
    bifs.insert("jsondeserialize".to_string(), NativeBif { func: json::json_deserialize, params: params!["json", "strictmapping" = Bool(true), "usecustomserializer"] });
    bifs.insert("serializejson".to_string(), NativeBif { func: json::json_serialize, params: params!["data", "queryformat", "usesecurejsonprefix" = Bool(false), "usecustomserializer", "pretty" = Bool(false)] });
    bifs.insert("jsonserialize".to_string(), NativeBif { func: json::json_serialize, params: params!["data", "queryformat", "usesecurejsonprefix" = Bool(false), "usecustomserializer", "pretty" = Bool(false)] });
    bifs.insert("isjson".to_string(), NativeBif { func: json::is_json, params: params!["var"] });
    bifs.insert("loadproperties".to_string(), NativeBif::positional(json::load_properties));

    // Conversion BIFs
    bifs.insert("datanavigate".to_string(), NativeBif { func: data_navigator::data_navigate, params: params!["data"] });
    bifs.insert("jsonprettify".to_string(), NativeBif { func: conversion::json_prettify, params: params!["var"] });
    bifs.insert("parsenumber".to_string(), NativeBif { func: conversion::parse_number, params: params!["number", "locale", "radix"] });
    bifs.insert("tobase64".to_string(), NativeBif { func: conversion::to_base64, params: params!["string_or_object", "encoding" = Str("UTF-8")] });
    bifs.insert("tobinary".to_string(), NativeBif { func: conversion::to_binary, params: params!["base64_or_object"] });
    bifs.insert("tomodifiable".to_string(), NativeBif { func: conversion::to_modifiable, params: params!["value"] });
    bifs.insert("tonumeric".to_string(), NativeBif { func: conversion::to_numeric, params: params!["value", "radix"] });
    bifs.insert("toscript".to_string(), NativeBif { func: conversion::to_script, params: params!["cfvar", "javascriptvar"] });
    bifs.insert("tounmodifiable".to_string(), NativeBif { func: conversion::to_unmodifiable, params: params!["value"] });

    bifs.insert("__bxdatasourceapplicationstart".to_string(), NativeBif::positional(application_datasources_start_bif));
    bifs.insert("__bxqueryapplicationstart".to_string(), NativeBif::positional(application_queries_start_bif));
    bifs.insert("__bxdatasourceapplicationend".to_string(), NativeBif::positional(application_datasources_end_bif));

    // Datasource BIFs
    #[cfg(feature = "bif-datasource")]
    {
        bifs.insert("datasourceregister".to_string(), NativeBif::positional(datasource::datasource_register));
        bifs.insert("datasourceunregister".to_string(), NativeBif::positional(datasource::datasource_unregister));
        bifs.insert("queryexecute".to_string(), NativeBif { func: datasource::query_execute, params: params!["sql", "params", "options"] });
        bifs.insert("querynew".to_string(), NativeBif { func: datasource::query_new, params: params!["columnlist", "columntypelist" = Str(""), "rowdata"] });
        bifs.insert("queryaddrow".to_string(), NativeBif { func: datasource::query_add_row, params: params!["query", "rowdata"] });
        bifs.insert("querycolumndata".to_string(), NativeBif { func: datasource::query_column_data, params: params!["query", "columnname"] });
        bifs.insert("querycolumnlist".to_string(), NativeBif { func: datasource::query_column_list, params: params!["query"] });
        bifs.insert("queryclear".to_string(), NativeBif { func: datasource::query_clear, params: params!["query"] });
        bifs.insert("querycolumnarray".to_string(), NativeBif { func: datasource::query_column_array, params: params!["query"] });
        bifs.insert("querycolumncount".to_string(), NativeBif { func: datasource::query_column_count, params: params!["query"] });
        bifs.insert("querycolumnexists".to_string(), NativeBif { func: datasource::query_column_exists, params: params!["query", "column"] });
        bifs.insert("querykeyexists".to_string(), NativeBif { func: datasource::query_key_exists, params: params!["query", "key"] });
        bifs.insert("queryrecordcount".to_string(), NativeBif { func: datasource::query_record_count, params: params!["value"] });
        bifs.insert("queryrowdata".to_string(), NativeBif { func: datasource::query_row_data, params: params!["query", "rownumber"] });
        bifs.insert("queryreverse".to_string(), NativeBif { func: datasource::query_reverse, params: params!["query"] });
        bifs.insert("queryrowswap".to_string(), NativeBif { func: datasource::query_row_swap, params: params!["query", "source", "destination"] });
        bifs.insert("queryslice".to_string(), NativeBif { func: datasource::query_slice, params: params!["query", "offset", "length" = Int(0)] });
        bifs.insert("querydeletecolumn".to_string(), NativeBif { func: datasource::query_delete_column, params: params!["query", "column"] });
        bifs.insert("querydeleterow".to_string(), NativeBif { func: datasource::query_delete_row, params: params!["query", "row"] });
        bifs.insert("queryaddcolumn".to_string(), NativeBif { func: datasource::query_add_column, params: params!["query", "columnname", "datatype" = Str("object"), "array"] });
        bifs.insert("queryappend".to_string(), NativeBif { func: datasource::query_append, params: params!["query1", "query2"] });
        bifs.insert("queryprepend".to_string(), NativeBif { func: datasource::query_prepend, params: params!["query1", "query2"] });
        bifs.insert("querygetcell".to_string(), NativeBif { func: datasource::query_get_cell, params: params!["query", "column_name", "row_number"] });
        bifs.insert("querysetcell".to_string(), NativeBif { func: datasource::query_set_cell, params: params!["query", "column", "value", "row"] });
        bifs.insert("queryinsertat".to_string(), NativeBif { func: datasource::query_insert_at, params: params!["query", "value", "position"] });
        bifs.insert("querysetrow".to_string(), NativeBif { func: datasource::query_set_row, params: params!["query", "rownumber" = Int(0), "rowdata"] });
        bifs.insert("querycurrentrow".to_string(), NativeBif { func: datasource::query_current_row, params: params!["query"] });
        bifs.insert("querygetresult".to_string(), NativeBif { func: datasource::query_get_result, params: params!["query"] });
        bifs.insert("transactioncommit".to_string(), NativeBif { func: transaction::transaction_commit, params: params![] });
        bifs.insert("transactionrollback".to_string(), NativeBif { func: transaction::transaction_rollback, params: params!["savepoint"] });
        bifs.insert("transactionsetsavepoint".to_string(), NativeBif { func: transaction::transaction_set_savepoint, params: params!["savepoint"] });
        bifs.insert("transactionreleasesavepoint".to_string(), NativeBif { func: transaction::transaction_release_savepoint, params: params!["savepoint"] });
        bifs.insert("isintransaction".to_string(), NativeBif { func: transaction::is_in_transaction, params: params![] });
        bifs.insert("__bxtransactionbegin".to_string(), NativeBif { func: transaction::transaction_block_begin, params: params!["attributes"] });
        bifs.insert("__bxtransactionabort".to_string(), NativeBif { func: transaction::transaction_block_abort, params: params![] });
        bifs.insert("__bxtransactionend".to_string(), NativeBif { func: transaction::transaction_block_end, params: params![] });
        bifs.insert("__bxtransactionaction".to_string(), NativeBif { func: transaction::transaction_action, params: params!["attributes"] });
    }

    // Extra module registrations
    list_query_extra::register_list_query_extra_bifs(&mut bifs);
    type_format::register_type_format_bifs(&mut bifs);
    binary::register_binary_bifs(&mut bifs);
    set::register_set_bifs(&mut bifs);
    array_callbacks::register_array_callback_bifs(&mut bifs);
    i18n::register_i18n_bifs(&mut bifs);
    watcher::register_watcher_bifs(&mut bifs);
    xml::register_xml_bifs(&mut bifs);
    cache::register_cache_bifs(&mut bifs);
    scheduler::register_scheduler_bifs(&mut bifs);
    net::register_net_bifs(&mut bifs);

    bifs
}

// --- Implementation ---

fn preserve_single_quotes_bif(
    _vm: &mut dyn BxVM,
    args: &[BxValue],
) -> Result<BxValue, String> {
    args.first()
        .copied()
        .ok_or_else(|| "preserveSingleQuotes() expects a string argument".to_string())
}

#[derive(Debug)]
struct StringBuilderObject {
    value: String,
    is_buffer: bool,
}

impl BxNativeObject for StringBuilderObject {
    fn native_data(&self, kind: &str) -> Option<*mut std::ffi::c_void> {
        (self.is_buffer && kind == "matchbox.component.buffer").then_some(self as *const Self as *mut std::ffi::c_void)
    }
    fn get_property(&self, _name: &str) -> BxValue {
        BxValue::new_null()
    }

    fn set_property(&mut self, _name: &str, _value: BxValue) {}

    fn call_method(
        &mut self,
        vm: &mut dyn BxVM,
        id: usize,
        name: &str,
        args: &[BxValue],
    ) -> Result<BxValue, String> {
        let name = name.to_ascii_lowercase();
        let self_value = || BxValue::new_ptr(id);
        match name.as_str() {
            "__is_string_builder" => Ok(BxValue::new_bool(!self.is_buffer)),
            "tostring" => Ok(BxValue::new_ptr(vm.string_new(self.value.clone()))),
            "append" => {
                self.value.push_str(&builder_arg_string(vm, args, 0)?);
                Ok(self_value())
            }
            "prepend" => {
                self.value = format!("{}{}", builder_arg_string(vm, args, 0)?, self.value);
                Ok(self_value())
            }
            "clear" => {
                self.value.clear();
                Ok(self_value())
            }
            "contains" => Ok(BxValue::new_bool(self.value.contains(&builder_arg_string(vm, args, 0)?))),
            "containsnocase" => Ok(BxValue::new_bool(
                self.value.to_lowercase().contains(&builder_arg_string(vm, args, 0)?.to_lowercase()),
            )),
            "startswith" => Ok(BxValue::new_bool(self.value.starts_with(&builder_arg_string(vm, args, 0)?))),
            "endswith" => Ok(BxValue::new_bool(self.value.ends_with(&builder_arg_string(vm, args, 0)?))),
            "find" | "findnocase" => {
                let needle = builder_arg_string(vm, args, 0)?;
                let (haystack, needle) = if name == "findnocase" {
                    (self.value.to_lowercase(), needle.to_lowercase())
                } else {
                    (self.value.clone(), needle)
                };
                let start = args.get(1).map(BxValue::as_number).unwrap_or(1.0).max(1.0) as usize;
                let offset = char_to_byte_offset(&haystack, start - 1);
                let found = haystack[offset..]
                    .find(&needle)
                    .map(|idx| byte_to_char_count(&haystack[..offset + idx]) + 1)
                    .unwrap_or(0);
                Ok(BxValue::new_number(found as f64))
            }
            "delete" => {
                self.value = builder_replace_range(
                    &self.value,
                    builder_position(args, 0)?,
                    builder_position(args, 1)?,
                    "",
                );
                Ok(self_value())
            }
            "insert" => {
                self.value = builder_insert_at(
                    &self.value,
                    builder_position(args, 0)?,
                    &builder_arg_string(vm, args, 1)?,
                );
                Ok(self_value())
            }
            "replace" => {
                self.value = builder_replace_range(
                    &self.value,
                    builder_position(args, 0)?,
                    builder_position(args, 1)?,
                    &builder_arg_string(vm, args, 2)?,
                );
                Ok(self_value())
            }
            "reverse" => {
                self.value = self.value.chars().rev().collect();
                Ok(self_value())
            }
            "trim" => {
                self.value = self.value.trim().to_string();
                Ok(self_value())
            }
            "left" => Ok(BxValue::new_ptr(vm.string_new(builder_left(&self.value, builder_position(args, 0)?)))),
            "right" => Ok(BxValue::new_ptr(vm.string_new(builder_right(&self.value, builder_position(args, 0)?)))),
            "mid" => {
                let start = builder_position(args, 0)?;
                let count = args.get(1).map(BxValue::as_number).map(|value| value as usize);
                Ok(BxValue::new_ptr(vm.string_new(builder_mid(&self.value, start, count))))
            }
            _ => Err(format!("StringBuilder method '{}' not found", name)),
        }
    }

    fn trace(&self, _tracer: &mut dyn Tracer) {}
}

fn builder_arg_string(vm: &mut dyn BxVM, args: &[BxValue], index: usize) -> Result<String, String> {
    args.get(index)
        .copied()
        .map(|value| vm.to_string(value))
        .ok_or_else(|| "StringBuilder method is missing an argument".to_string())
}

fn builder_position(args: &[BxValue], index: usize) -> Result<isize, String> {
    args.get(index)
        .map(|value| value.as_number() as isize)
        .ok_or_else(|| "StringBuilder method is missing a position".to_string())
}

fn char_to_byte_offset(value: &str, index: usize) -> usize {
    value.char_indices().nth(index).map_or(value.len(), |(offset, _)| offset)
}

fn byte_to_char_count(value: &str) -> usize {
    value.chars().count()
}

fn builder_insert_at(value: &str, position: isize, text: &str) -> String {
    let position = position.max(1) as usize;
    let offset = char_to_byte_offset(value, position - 1);
    format!("{}{}{}", &value[..offset], text, &value[offset..])
}

fn builder_replace_range(value: &str, start: isize, end: isize, replacement: &str) -> String {
    let start = start.max(1) as usize;
    let end = end.max(start as isize) as usize;
    let start_offset = char_to_byte_offset(value, start - 1);
    let end_offset = char_to_byte_offset(value, end);
    format!("{}{}{}", &value[..start_offset], replacement, &value[end_offset..])
}

fn builder_left(value: &str, count: isize) -> String {
    let length = value.chars().count() as isize;
    let count = if count < 0 { length + count } else { count }.clamp(0, length) as usize;
    value[..char_to_byte_offset(value, count)].to_string()
}

fn builder_right(value: &str, count: isize) -> String {
    let length = value.chars().count() as isize;
    let count = if count < 0 { length + count } else { count }.clamp(0, length) as usize;
    value[char_to_byte_offset(value, length as usize - count)..].to_string()
}

fn builder_mid(value: &str, start: isize, count: Option<usize>) -> String {
    let start = start.max(1) as usize;
    let start_offset = char_to_byte_offset(value, start - 1);
    let end = count.map_or(value.chars().count(), |count| start - 1 + count);
    let end_offset = char_to_byte_offset(value, end);
    value[start_offset..end_offset].to_string()
}

pub(crate) fn string_buffer_new(vm: &mut dyn BxVM) -> BxValue {
    BxValue::new_ptr(vm.native_object_new(Rc::new(RefCell::new(StringBuilderObject { value: String::new(), is_buffer: true }))))
}

pub(crate) fn string_builder_new_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let value = args
        .first()
        .filter(|value| !value.is_null())
        .map(|value| vm.to_string(*value))
        .unwrap_or_default();
    let id = vm.native_object_new(Rc::new(RefCell::new(StringBuilderObject { value, is_buffer: false })));
    Ok(BxValue::new_ptr(id))
}

fn is_string_builder_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let Some(id) = args.first().and_then(BxValue::as_gc_id) else {
        return Ok(BxValue::new_bool(false));
    };
    Ok(BxValue::new_bool(
        vm.native_object_call_method(id, "__is_string_builder", &[]).is_ok(),
    ))
}

fn string_builder_call(vm: &mut dyn BxVM, args: &[BxValue], method: &str) -> Result<BxValue, String> {
    let id = args.first().and_then(BxValue::as_gc_id).ok_or("Expected a StringBuilder")?;
    vm.native_object_call_method(id, method, &args[1..])
}

macro_rules! string_builder_bif {
    ($name:ident, $method:literal) => {
        fn $name(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
            string_builder_call(vm, args, $method)
        }
    };
}

string_builder_bif!(string_builder_append_bif, "append");
string_builder_bif!(string_builder_clear_bif, "clear");
string_builder_bif!(string_builder_contains_bif, "contains");
string_builder_bif!(string_builder_delete_bif, "delete");
string_builder_bif!(string_builder_ends_with_bif, "endsWith");
string_builder_bif!(string_builder_find_bif, "find");
string_builder_bif!(string_builder_insert_bif, "insert");
string_builder_bif!(string_builder_left_bif, "left");
string_builder_bif!(string_builder_mid_bif, "mid");
string_builder_bif!(string_builder_prepend_bif, "prepend");
string_builder_bif!(string_builder_replace_bif, "replace");
string_builder_bif!(string_builder_reverse_bif, "reverse");
string_builder_bif!(string_builder_right_bif, "right");
string_builder_bif!(string_builder_starts_with_bif, "startsWith");
string_builder_bif!(string_builder_trim_bif, "trim");

fn future_on_error(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("onError() expects 2 arguments: (future, callback)".to_string());
    }
    vm.future_derive(args[0], args[1], true)
        .map_err(|_| "First argument to onError must be a future".to_string())
}

fn ucase(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 1 {
        return Err("ucase() expects exactly 1 argument".to_string());
    }
    let s = vm.to_string(args[0]).to_uppercase();
    Ok(BxValue::new_ptr(vm.string_new(s)))
}

fn lcase(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 1 {
        return Err("lcase() expects exactly 1 argument".to_string());
    }
    let s = vm.to_string(args[0]).to_lowercase();
    Ok(BxValue::new_ptr(vm.string_new(s)))
}

fn trim_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 1 {
        return Err("trim() expects exactly 1 argument".to_string());
    }
    let s = vm.to_string(args[0]).trim().to_string();
    Ok(BxValue::new_ptr(vm.string_new(s)))
}

fn ltrim_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() || args.len() > 2 {
        return Err("ltrim() expects 1 or 2 arguments: (string, chars?)".to_string());
    }
    let input = vm.to_string(args[0]);
    if input.is_empty() {
        return Ok(BxValue::new_ptr(vm.string_new(String::new())));
    }
    let result = if args.len() == 2 {
        let chars = vm.to_string(args[1]);
        let chars_vec: Vec<char> = chars.chars().collect();
        let start = input
            .char_indices()
            .find(|(_, c)| !chars_vec.contains(c))
            .map(|(i, _)| i)
            .unwrap_or(input.len());
        input[start..].to_string()
    } else {
        input.trim_start().to_string()
    };
    Ok(BxValue::new_ptr(vm.string_new(result)))
}

fn rtrim_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() || args.len() > 2 {
        return Err("rtrim() expects 1 or 2 arguments: (string, chars?)".to_string());
    }
    let input = vm.to_string(args[0]);
    if input.is_empty() {
        return Ok(BxValue::new_ptr(vm.string_new(String::new())));
    }
    let result = if args.len() == 2 {
        let chars = vm.to_string(args[1]);
        let chars_vec: Vec<char> = chars.chars().collect();
        let end = input
            .char_indices()
            .rev()
            .find(|(_, c)| !chars_vec.contains(c))
            .map(|(i, c)| i + c.len_utf8())
            .unwrap_or(0);
        input[..end].to_string()
    } else {
        input.trim_end().to_string()
    };
    Ok(BxValue::new_ptr(vm.string_new(result)))
}

fn compare_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 2 {
        return Err("compare() expects exactly 2 arguments: (string1, string2)".to_string());
    }
    let s1 = vm.to_string(args[0]);
    let s2 = vm.to_string(args[1]);
    let result = match s1.cmp(&s2) {
        Ordering::Less => -1.0,
        Ordering::Equal => 0.0,
        Ordering::Greater => 1.0,
    };
    Ok(BxValue::new_number(result))
}

fn compare_no_case_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 2 {
        return Err("compareNoCase() expects exactly 2 arguments: (string1, string2)".to_string());
    }
    let s1 = vm.to_string(args[0]).to_lowercase();
    let s2 = vm.to_string(args[1]).to_lowercase();
    let result = match s1.cmp(&s2) {
        Ordering::Less => -1.0,
        Ordering::Equal => 0.0,
        Ordering::Greater => 1.0,
    };
    Ok(BxValue::new_number(result))
}

fn remove_chars_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 3 {
        return Err(
            "removeChars() expects exactly 3 arguments: (string, start, count)".to_string(),
        );
    }
    let input = vm.to_string(args[0]);
    let start = args[1].as_number() as usize;
    let count = args[2].as_number() as usize;
    if start < 1 {
        return Err("removeChars() start position must be >= 1".to_string());
    }
    let chars: Vec<char> = input.chars().collect();
    let start_idx = start - 1;
    let mut result = String::new();
    for (i, c) in chars.iter().enumerate() {
        if i < start_idx || i >= start_idx + count {
            result.push(*c);
        }
    }
    Ok(BxValue::new_ptr(vm.string_new(result)))
}

fn strip_cr_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 1 {
        return Err("stripCR() expects exactly 1 argument".to_string());
    }
    let input = vm.to_string(args[0]);
    let result: String = input.chars().filter(|&c| c != '\r').collect();
    Ok(BxValue::new_ptr(vm.string_new(result)))
}

fn uc_first_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() || args.len() > 3 {
        return Err(
            "ucFirst() expects 1 to 3 arguments: (string, doAll?, doLowerIfAllUppercase?)"
                .to_string(),
        );
    }
    let input = vm.to_string(args[0]);
    if input.is_empty() {
        return Ok(BxValue::new_ptr(vm.string_new(String::new())));
    }
    let do_all = if args.len() > 1 {
        args[1].as_bool()
    } else {
        false
    };
    let do_lower = if args.len() > 2 {
        args[2].as_bool()
    } else {
        false
    };
    let words: Vec<&str> = input.split_whitespace().collect();
    let mut result_parts: Vec<String> = Vec::new();
    for word in words {
        let mut w = word.to_string();
        if do_lower && w.chars().all(|c| c.is_uppercase() || !c.is_alphabetic()) {
            w = w.to_lowercase();
        }
        if do_all || result_parts.is_empty() {
            let mut chars = w.chars();
            if let Some(first) = chars.next() {
                w = first.to_uppercase().to_string() + chars.as_str();
            }
        }
        result_parts.push(w);
    }
    let result = result_parts.join(" ");
    Ok(BxValue::new_ptr(vm.string_new(result)))
}

fn replace_no_case_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 3 {
        return Err("replaceNoCase() expects at least 3 arguments: (string, substring, replacement, scope?)".to_string());
    }
    let input = vm.to_string(args[0]);
    let search = vm.to_string(args[1]);
    let replacement = vm.to_string(args[2]);
    let scope = if args.len() > 3 {
        vm.to_string(args[3]).to_lowercase()
    } else {
        "one".to_string()
    };
    let input_lower = input.to_lowercase();
    let search_lower = search.to_lowercase();
    let result = if scope == "all" {
        let mut result = String::new();
        let mut i = 0;
        let chars: Vec<char> = input.chars().collect();
        let chars_lower: Vec<char> = input_lower.chars().collect();
        let search_chars: Vec<char> = search_lower.chars().collect();
        let search_len = search_chars.len();
        while i < chars.len() {
            if i + search_len <= chars.len() && chars_lower[i..i + search_len] == search_chars[..] {
                result.push_str(&replacement);
                i += search_len;
            } else {
                result.push(chars[i]);
                i += 1;
            }
        }
        result
    } else {
        if let Some(pos) = input_lower.find(&search_lower) {
            format!(
                "{}{}{}",
                &input[..pos],
                replacement,
                &input[pos + search.len()..]
            )
        } else {
            input
        }
    };
    Ok(BxValue::new_ptr(vm.string_new(result)))
}

fn string_ends_with_no_case_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 2 {
        return Err(
            "stringEndsWithNoCase() expects exactly 2 arguments: (string, suffix)".to_string(),
        );
    }
    let input = vm.to_string(args[0]).to_lowercase();
    let suffix = vm.to_string(args[1]).to_lowercase();
    Ok(BxValue::new_bool(input.ends_with(&suffix)))
}

fn string_starts_with_no_case_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 2 {
        return Err(
            "stringStartsWithNoCase() expects exactly 2 arguments: (string, prefix)".to_string(),
        );
    }
    let input = vm.to_string(args[0]).to_lowercase();
    let prefix = vm.to_string(args[1]).to_lowercase();
    Ok(BxValue::new_bool(input.starts_with(&prefix)))
}

pub(crate) fn ascii_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 1 {
        return Err("ascii() expects exactly 1 argument".to_string());
    }
    let input = vm.to_string(args[0]);
    if input.is_empty() {
        return Err("ascii() requires a non-empty string".to_string());
    }
    let first_char = input.chars().next().unwrap();
    Ok(BxValue::new_number(first_char as u32 as f64))
}

fn find_one_of_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("findOneOf() expects at least 2 arguments: (set, string, start?)".to_string());
    }
    let set = vm.to_string(args[0]);
    let input = vm.to_string(args[1]);
    let start = if args.len() > 2 {
        args[2].as_number() as usize
    } else {
        1
    };
    let start = start.max(1);
    let start_idx = start - 1;
    let chars: Vec<char> = input.chars().collect();
    let set_chars: Vec<char> = set.chars().collect();
    for i in start_idx..chars.len() {
        if set_chars.contains(&chars[i]) {
            return Ok(BxValue::new_number((i + 1) as f64));
        }
    }
    Ok(BxValue::new_number(0.0))
}

fn insert_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 3 {
        return Err(
            "insert() expects exactly 3 arguments: (substring, string, position)".to_string(),
        );
    }
    let substring = vm.to_string(args[0]);
    let input = vm.to_string(args[1]);
    let position = args[2].as_number() as usize;
    let chars: Vec<char> = input.chars().collect();
    if position > chars.len() {
        return Err(format!("insert() position {} is out of range", position));
    }
    let result = format!(
        "{}{}{}",
        chars[..position].iter().collect::<String>(),
        substring,
        chars[position..].iter().collect::<String>()
    );
    Ok(BxValue::new_ptr(vm.string_new(result)))
}

fn re_escape_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 1 {
        return Err("reEscape() expects exactly 1 argument".to_string());
    }
    let input = vm.to_string(args[0]);
    let special_chars = "\\.^$|()[]{}*+?";
    let mut result = String::new();
    for c in input.chars() {
        if special_chars.contains(c) {
            result.push('\\');
        }
        result.push(c);
    }
    Ok(BxValue::new_ptr(vm.string_new(result)))
}

fn yes_no_format_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 1 {
        return Err("yesNoFormat() expects exactly 1 argument".to_string());
    }
    let val = args[0];
    let is_true = if val.is_bool() {
        val.as_bool()
    } else if val.is_number() {
        val.as_number() != 0.0
    } else if val.is_int() {
        val.as_int() != 0
    } else if val.is_null() {
        false
    } else if let Some(id) = val.as_gc_id() {
        let s = vm.to_string(val);
        !s.is_empty() && s.to_lowercase() != "false"
    } else {
        false
    };
    Ok(BxValue::new_ptr(vm.string_new(
        if is_true { "Yes" } else { "No" }.to_string(),
    )))
}

fn snake_case_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 1 {
        return Err("snakeCase() expects exactly 1 argument".to_string());
    }
    let input = vm.to_string(args[0]);
    let result = to_case(&input, '_');
    Ok(BxValue::new_ptr(vm.string_new(result)))
}

fn kebab_case_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 1 {
        return Err("kebabCase() expects exactly 1 argument".to_string());
    }
    let input = vm.to_string(args[0]);
    let result = to_case(&input, '-');
    Ok(BxValue::new_ptr(vm.string_new(result)))
}

fn camel_case_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 1 {
        return Err("camelCase() expects exactly 1 argument".to_string());
    }
    let input = vm.to_string(args[0]);
    let words = split_into_words(&input);
    let mut result = String::new();
    for (i, word) in words.iter().enumerate() {
        if i == 0 {
            result.push_str(&word.to_lowercase());
        } else {
            let mut chars = word.chars();
            if let Some(first) = chars.next() {
                result.push(first.to_uppercase().next().unwrap());
                result.push_str(&chars.as_str().to_lowercase());
            }
        }
    }
    Ok(BxValue::new_ptr(vm.string_new(result)))
}

fn pascal_case_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 1 {
        return Err("pascalCase() expects exactly 1 argument".to_string());
    }
    let input = vm.to_string(args[0]);
    let words = split_into_words(&input);
    let mut result = String::new();
    for word in words {
        let mut chars = word.chars();
        if let Some(first) = chars.next() {
            result.push(first.to_uppercase().next().unwrap());
            result.push_str(&chars.as_str().to_lowercase());
        }
    }
    Ok(BxValue::new_ptr(vm.string_new(result)))
}

fn split_into_words(input: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut prev_was_lower = false;
    for c in input.chars() {
        if c == '_' || c == '-' || c == ' ' {
            if !current.is_empty() {
                words.push(current.clone());
                current.clear();
            }
            prev_was_lower = false;
        } else if c.is_uppercase() {
            if prev_was_lower && !current.is_empty() {
                words.push(current.clone());
                current.clear();
            }
            current.push(c);
            prev_was_lower = false;
        } else {
            current.push(c);
            prev_was_lower = c.is_lowercase();
        }
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

fn to_case(input: &str, separator: char) -> String {
    let words = split_into_words(input);
    words
        .iter()
        .map(|w| w.to_lowercase())
        .collect::<Vec<_>>()
        .join(&separator.to_string())
}

fn replace_list_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 3 {
        return Err(
            "replaceList() expects at least 3 arguments: (string, list1, list2)".to_string(),
        );
    }
    let mut input = vm.to_string(args[0]);
    let list1 = vm.to_string(args[1]);
    let list2 = vm.to_string(args[2]);
    let items1: Vec<&str> = list1.split(',').collect();
    let items2: Vec<&str> = list2.split(',').collect();
    if items2.len() < items1.len() {
        let result = input
            .split(',')
            .filter_map(|item| {
                items1
                    .iter()
                    .position(|search| *search == item)
                    .map_or(Some(item), |index| items2.get(index).copied())
            })
            .collect::<Vec<_>>()
            .join(",");
        return Ok(BxValue::new_ptr(vm.string_new(result)));
    }
    for (i, search) in items1.iter().enumerate() {
        input = input.replace(search, items2[i]);
    }
    Ok(BxValue::new_ptr(vm.string_new(input)))
}

fn repeat_string(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 2 {
        return Err("repeatString() expects exactly 2 arguments".to_string());
    }
    let s = vm.to_string(args[0]);
    let count = args[1].as_number() as usize;
    let result = s.repeat(count);
    Ok(BxValue::new_ptr(vm.string_new(result)))
}

fn find_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    find_bif_internal(vm, args, false, true)
}

fn find_no_case_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    find_bif_internal(vm, args, true, true)
}

fn string_find_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    find_bif_internal(vm, args, false, false)
}

fn string_find_no_case_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    find_bif_internal(vm, args, true, false)
}

fn string_ends_with_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 2 {
        return Err("stringEndsWith() expects exactly 2 arguments: (string, suffix)".to_string());
    }
    let input = vm.to_string(args[0]);
    let suffix = vm.to_string(args[1]);
    Ok(BxValue::new_bool(input.ends_with(&suffix)))
}

fn string_starts_with_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 2 {
        return Err("stringStartsWith() expects exactly 2 arguments: (string, prefix)".to_string());
    }
    let input = vm.to_string(args[0]);
    let prefix = vm.to_string(args[1]);
    Ok(BxValue::new_bool(input.starts_with(&prefix)))
}

fn val_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 1 {
        return Err("val() expects exactly 1 argument".to_string());
    }
    let input = vm.to_string(args[0]);

    if input.is_empty() {
        return Ok(BxValue::new_number(0.0));
    }

    let mut result = String::new();
    let mut found_dot = false;
    let mut found_digit = false;

    for (i, c) in input.chars().enumerate() {
        // Only allow digits, one dot, and minus at the start
        if c.is_ascii_digit() {
            found_digit = true;
            result.push(c);
        } else if c == '.' && !found_dot {
            found_dot = true;
            result.push(c);
        } else if c == '-' && i == 0 {
            result.push(c);
        } else {
            break;
        }
    }

    if !found_digit {
        return Ok(BxValue::new_number(0.0));
    }

    // Remove trailing dot if present
    if result.ends_with('.') {
        result.pop();
    }

    let num: f64 = result.parse().unwrap_or(0.0);
    Ok(BxValue::new_number(num))
}

fn find_bif_internal(
    vm: &mut dyn BxVM,
    args: &[BxValue],
    ignore_case: bool,
    substring_first: bool,
) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("find() expects at least 2 arguments: (substring, string)".to_string());
    }

    let (substring, input) = if substring_first {
        (vm.to_string(args[0]), vm.to_string(args[1]))
    } else {
        (vm.to_string(args[1]), vm.to_string(args[0]))
    };
    let start = if args.len() > 2 {
        args[2].as_number() as isize
    } else {
        1
    };
    let start = start.max(1) as usize;
    let start_idx = start.saturating_sub(1);
    let input_chars = input.chars().count();
    let start_byte_idx = if start_idx >= input_chars {
        input.len()
    } else {
        input
            .char_indices()
            .nth(start_idx)
            .map(|(idx, _)| idx)
            .unwrap_or(input.len())
    };
    let haystack = &input[start_byte_idx..];

    // `str::find` returns a byte offset; BoxLang positions count characters.
    let position = if ignore_case {
        let needle = substring.to_lowercase();
        let hay = haystack.to_lowercase();
        hay.find(&needle).map(|idx| hay[..idx].chars().count() + start_idx + 1)
    } else {
        haystack.find(&substring).map(|idx| haystack[..idx].chars().count() + start_idx + 1)
    };

    Ok(BxValue::new_number(position.unwrap_or(0) as f64))
}

fn left_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("left() expects 2 arguments: (string, count)".to_string());
    }
    let input = vm.to_string(args[0]);
    if input.is_empty() {
        return Ok(BxValue::new_ptr(vm.string_new(String::new())));
    }

    let count = args[1].as_number() as isize;
    if count == 0 {
        return Err("Count cannot be zero".to_string());
    }

    let chars: Vec<char> = input.chars().collect();
    let len = chars.len() as isize;
    let end = if count > 0 {
        count.min(len)
    } else {
        (len + count).max(0)
    } as usize;

    Ok(BxValue::new_ptr(
        vm.string_new(chars[..end].iter().collect()),
    ))
}

fn right_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("right() expects 2 arguments: (string, count)".to_string());
    }
    let input = vm.to_string(args[0]);
    if input.is_empty() {
        return Ok(BxValue::new_ptr(vm.string_new(String::new())));
    }

    let count = args[1].as_number() as isize;
    if count == 0 {
        return Err("Count cannot be zero.".to_string());
    }

    let chars: Vec<char> = input.chars().collect();
    let len = chars.len() as isize;
    let start = if count > 0 {
        (len - count.max(0)).max(0)
    } else {
        (-count).min(len)
    } as usize;

    Ok(BxValue::new_ptr(
        vm.string_new(chars[start..].iter().collect()),
    ))
}

fn reverse_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 1 {
        return Err("reverse() expects exactly 1 argument".to_string());
    }

    let reversed = vm.to_string(args[0]).chars().rev().collect::<String>();
    Ok(BxValue::new_ptr(vm.string_new(reversed)))
}

fn span_excluding_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("spanExcluding() expects 2 arguments: (string, set)".to_string());
    }

    let input = vm.to_string(args[0]);
    let set = vm.to_string(args[1]);
    if input.is_empty() {
        return Err("spanExcluding() expects a non-empty string".to_string());
    }

    let end = input
        .chars()
        .position(|ch| set.chars().any(|needle| needle == ch))
        .unwrap_or_else(|| input.chars().count());
    Ok(BxValue::new_ptr(
        vm.string_new(input.chars().take(end).collect()),
    ))
}

fn span_including_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("spanIncluding() expects 2 arguments: (string, set)".to_string());
    }

    let input = vm.to_string(args[0]);
    let set = vm.to_string(args[1]);
    if input.is_empty() {
        return Err("spanIncluding() expects a non-empty string".to_string());
    }

    let end = input
        .chars()
        .position(|ch| !set.chars().any(|needle| needle == ch))
        .unwrap_or_else(|| input.chars().count());
    Ok(BxValue::new_ptr(
        vm.string_new(input.chars().take(end).collect()),
    ))
}

fn to_string_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 1 {
        return Err("toString() expects exactly 1 argument".to_string());
    }
    // toString( null ) is an empty string, as in BoxLang.
    let s = if args[0].is_null() { String::new() } else { vm.to_string(args[0]) };
    Ok(BxValue::new_ptr(vm.string_new(s)))
}

fn cast_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 2 {
        return Err("cast() expects exactly 2 arguments: (value, type)".to_string());
    }

    let value = args[0];
    let type_name = vm.to_string(args[1]);
    match type_name.trim().to_ascii_lowercase().as_str() {
        "string" if value.is_null() => {
            Err("Could not cast null to type [string]".to_string())
        }
        "numeric" | "number" if value.is_null() => Ok(BxValue::new_number(0.0)),
        "numeric" | "number" if value.is_bool() => Err(format!(
            "Could not cast object [{}] to type [{}]",
            vm.to_string(value),
            type_name
        )),
        "double" if value.is_null() => Ok(BxValue::new_number(0.0)),
        _ => vm.cast_value_to_type(value, &type_name),
    }
}

fn list_to_array(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("listToArray() expects at least 1 argument".to_string());
    }
    let parts = parse_list_items(
        &vm.to_string(args[0]),
        if args.len() > 1 {
            vm.to_string(args[1])
        } else {
            ",".to_string()
        },
        if args.len() > 2 {
            args[2].as_bool()
        } else {
            false
        },
        if args.len() > 3 {
            args[3].as_bool()
        } else {
            false
        },
    );
    let array_id = vm.array_new();
    for part in parts {
        let s_id = vm.string_new(part);
        vm.array_push(array_id, BxValue::new_ptr(s_id));
    }
    Ok(BxValue::new_ptr(array_id))
}

fn list_len(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("listLen() expects at least 1 argument".to_string());
    }
    let items = parse_list_items(
        &vm.to_string(args[0]),
        if args.len() > 1 {
            vm.to_string(args[1])
        } else {
            ",".to_string()
        },
        if args.len() > 2 {
            args[2].as_bool()
        } else {
            false
        },
        if args.len() > 3 {
            args[3].as_bool()
        } else {
            false
        },
    );
    Ok(BxValue::new_number(items.len() as f64))
}

fn list_get_at(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("listGetAt() expects at least 2 arguments: (list, position)".to_string());
    }
    let items = parse_list_items(
        &vm.to_string(args[0]),
        if args.len() > 2 {
            vm.to_string(args[2])
        } else {
            ",".to_string()
        },
        if args.len() > 3 {
            args[3].as_bool()
        } else {
            false
        },
        if args.len() > 4 {
            args[4].as_bool()
        } else {
            false
        },
    );
    let pos = args[1].as_number() as isize;
    if pos < 1 || pos as usize > items.len() {
        return Err(format!("Index [{}] out of bounds for list with {} elements.", pos, items.len()));
    }
    Ok(BxValue::new_ptr(
        vm.string_new(items[(pos - 1) as usize].clone()),
    ))
}

fn list_append(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("listAppend() expects at least 2 arguments: (list, value)".to_string());
    }
    let delimiter = if args.len() > 2 {
        vm.to_string(args[2])
    } else {
        ",".to_string()
    };
    let multi = if args.len() > 4 {
        args[4].as_bool()
    } else {
        false
    };
    let mut items = parse_list_items(
        &vm.to_string(args[0]),
        delimiter.clone(),
        if args.len() > 3 {
            args[3].as_bool()
        } else {
            false
        },
        multi,
    );
    if !args[1].is_null() {
        items.push(vm.to_string(args[1]));
    }
    Ok(BxValue::new_ptr(
        vm.string_new(join_list(&items, &delimiter, multi)),
    ))
}

fn list_first(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("listFirst() expects at least 1 argument".to_string());
    }
    let items = parse_list_items(
        &vm.to_string(args[0]),
        if args.len() > 1 {
            vm.to_string(args[1])
        } else {
            ",".to_string()
        },
        if args.len() > 2 {
            args[2].as_bool()
        } else {
            false
        },
        if args.len() > 3 {
            args[3].as_bool()
        } else {
            false
        },
    );
    let first = items.first().cloned().unwrap_or_default();
    Ok(BxValue::new_ptr(vm.string_new(first)))
}

fn list_last(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("listLast() expects at least 1 argument".to_string());
    }
    let items = parse_list_items(
        &vm.to_string(args[0]),
        if args.len() > 1 {
            vm.to_string(args[1])
        } else {
            ",".to_string()
        },
        if args.len() > 2 {
            args[2].as_bool()
        } else {
            false
        },
        if args.len() > 3 {
            args[3].as_bool()
        } else {
            false
        },
    );
    let last = items.last().cloned().unwrap_or_default();
    Ok(BxValue::new_ptr(vm.string_new(last)))
}

fn list_rest(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("listRest() expects at least 1 argument".to_string());
    }
    let delimiter = if args.len() > 1 {
        vm.to_string(args[1])
    } else {
        ",".to_string()
    };
    let multi = if args.len() > 3 {
        args[3].as_bool()
    } else {
        false
    };
    let offset = if args.len() > 4 {
        args[4].as_number() as usize
    } else {
        1
    };
    let mut items = parse_list_items(
        &vm.to_string(args[0]),
        delimiter.clone(),
        if args.len() > 2 {
            args[2].as_bool()
        } else {
            false
        },
        multi,
    );
    let cutoff = offset.min(items.len());
    items.drain(0..cutoff);
    Ok(BxValue::new_ptr(
        vm.string_new(join_list(&items, &delimiter, multi)),
    ))
}

fn list_delete_at(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("listDeleteAt() expects at least 2 arguments: (list, position)".to_string());
    }
    let delimiter = if args.len() > 2 {
        vm.to_string(args[2])
    } else {
        ",".to_string()
    };
    let multi = if args.len() > 4 {
        args[4].as_bool()
    } else {
        false
    };
    let mut items = parse_list_items(
        &vm.to_string(args[0]),
        delimiter.clone(),
        if args.len() > 3 {
            args[3].as_bool()
        } else {
            false
        },
        multi,
    );
    let pos = args[1].as_number() as isize;
    if pos < 1 || pos as usize > items.len() {
        return Err(format!("listDeleteAt() position {} out of range", pos));
    }
    items.remove((pos - 1) as usize);
    Ok(BxValue::new_ptr(
        vm.string_new(join_list(&items, &delimiter, multi)),
    ))
}

fn list_find(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    list_find_internal(vm, args, false)
}

fn list_find_no_case(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    list_find_internal(vm, args, true)
}

fn list_find_internal(
    vm: &mut dyn BxVM,
    args: &[BxValue],
    no_case: bool,
) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("listFind() expects at least 2 arguments: (list, value)".to_string());
    }

    let value = if no_case {
        vm.to_string(args[1]).to_lowercase()
    } else {
        vm.to_string(args[1])
    };
    let items = parse_list_items(
        &vm.to_string(args[0]),
        if args.len() > 2 {
            vm.to_string(args[2])
        } else {
            ",".to_string()
        },
        if args.len() > 3 {
            args[3].as_bool()
        } else {
            false
        },
        if args.len() > 4 {
            args[4].as_bool()
        } else {
            false
        },
    );

    for (idx, part) in items.iter().enumerate() {
        let candidate = if no_case {
            part.to_lowercase()
        } else {
            part.clone()
        };
        if candidate == value {
            return Ok(BxValue::new_number((idx + 1) as f64));
        }
    }
    Ok(BxValue::new_number(0.0))
}

fn list_sort(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("listSort() expects at least 1 argument".to_string());
    }
    let delimiter = if args.len() > 3 {
        vm.to_string(args[3])
    } else {
        ",".to_string()
    };
    let multi = if args.len() > 5 {
        args[5].as_bool()
    } else {
        false
    };
    let mut items = parse_list_items(
        &vm.to_string(args[0]),
        delimiter.clone(),
        if args.len() > 4 {
            args[4].as_bool()
        } else {
            false
        },
        multi,
    );
    let sort_type = if args.len() > 1 {
        vm.to_string(args[1]).to_lowercase()
    } else {
        "text".to_string()
    };
    let sort_order = if args.len() > 2 {
        vm.to_string(args[2]).to_lowercase()
    } else {
        "asc".to_string()
    };

    items.sort_by(|a, b| {
        let ord = match sort_type.as_str() {
            "numeric" => {
                let na = a.trim().parse::<f64>().unwrap_or(0.0);
                let nb = b.trim().parse::<f64>().unwrap_or(0.0);
                na.partial_cmp(&nb).unwrap_or(Ordering::Equal)
            }
            "textnocase" => a.to_lowercase().cmp(&b.to_lowercase()),
            _ => a.cmp(b),
        };
        if sort_order == "desc" {
            ord.reverse()
        } else {
            ord
        }
    });

    Ok(BxValue::new_ptr(
        vm.string_new(join_list(&items, &delimiter, multi)),
    ))
}

pub(super) fn parse_list_items(
    list: &str,
    delimiter: String,
    include_empty: bool,
    multi: bool,
) -> Vec<String> {
    if list.is_empty() {
        return Vec::new();
    }
    if delimiter.is_empty() {
        return list.chars().map(|ch| ch.to_string()).collect();
    }

    let mut items = Vec::new();
    if multi {
        for part in list.split(&delimiter) {
            if include_empty || !part.is_empty() {
                items.push(part.to_string());
            }
        }
    } else {
        let delims: Vec<char> = delimiter.chars().collect();
        let mut current = String::new();
        for ch in list.chars() {
            if delims.contains(&ch) {
                if include_empty || !current.is_empty() {
                    items.push(current.clone());
                }
                current.clear();
            } else {
                current.push(ch);
            }
        }
        if include_empty || !current.is_empty() {
            items.push(current);
        }
    }
    items
}

pub(super) fn join_list(items: &[String], delimiter: &str, multi: bool) -> String {
    if items.is_empty() {
        return String::new();
    }
    if multi {
        items.join(delimiter)
    } else {
        let join_delimiter = delimiter.chars().next().unwrap_or(',');
        items.join(&join_delimiter.to_string())
    }
}

fn index_of(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("indexOf() expects 2 arguments: (string, substring)".to_string());
    }
    let s = vm.to_string(args[0]);
    let sub = vm.to_string(args[1]);

    match s.find(&sub) {
        Some(idx) => Ok(BxValue::new_number(idx as f64 + 1.0)), // 1-based index for BoxLang consistency
        None => Ok(BxValue::new_number(-1.0)),
    }
}

fn chr_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("chr() expects 1 argument".to_string());
    }
    let code = args[0].as_number();
    if code > 0xffff as f64 {
        return Ok(BxValue::new_ptr(vm.string_new(String::new())));
    }
    if code < 0.0 {
        return Err(format!("Invalid character code: {}", code));
    }
    let code = code as u32;
    let c = std::char::from_u32(code).ok_or_else(|| format!("Invalid character code: {}", code))?;
    let s_id = vm.string_new(c.to_string());
    Ok(BxValue::new_ptr(s_id))
}

fn re_match(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    regex_match(vm, args, false)
}

fn re_match_no_case(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    regex_match(vm, args, true)
}

fn re_find(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    regex_find(vm, args, false)
}

fn re_find_no_case(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    regex_find(vm, args, true)
}

fn re_replace(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    regex_replace(vm, args, false)
}

fn re_replace_no_case(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    regex_replace(vm, args, true)
}

fn regex_prepare(pattern: &str, no_case: bool) -> String {
    let pattern = regex_posix_replace(pattern, no_case);
    regex_replace_non_quantifier_curly_braces(&pattern)
}

fn regex_match(vm: &mut dyn BxVM, args: &[BxValue], no_case: bool) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("reMatch() expects 2 arguments: (regex, string)".to_string());
    }
    let pattern = regex_prepare(&vm.to_string(args[0]), no_case);
    let text = vm.to_string(args[1]);
    let regex = regex::RegexBuilder::new(&pattern)
        .case_insensitive(no_case)
        .dot_matches_new_line(true)
        .build()
        .map_err(|e| format!("Invalid regex: {}", e))?;
    let array_id = vm.array_new();
    for cap in regex.find_iter(&text) {
        let s_id = vm.string_new(cap.as_str().to_string());
        vm.array_push(array_id, BxValue::new_ptr(s_id));
    }
    Ok(BxValue::new_ptr(array_id))
}

thread_local! {
    // Compiled programs only: never retain request text, captures or VM values.
    static FIND_REGEX_CACHE: RefCell<std::collections::VecDeque<(String, bool, Rc<regex::Regex>)>> = RefCell::new(std::collections::VecDeque::new());
}

fn compiled_find_regex(pattern: &str, no_case: bool) -> Result<Rc<regex::Regex>, String> {
    if let Some(regex) = FIND_REGEX_CACHE.with(|cache| {
        cache.borrow().iter().find(|(key, flag, _)| key == pattern && *flag == no_case)
            .map(|(_, _, regex)| Rc::clone(regex))
    }) {
        return Ok(regex);
    }
    if pattern.len() <= 256 {
        if let Ok(regex) = regex::RegexBuilder::new(pattern)
            .case_insensitive(no_case)
            .dot_matches_new_line(true)
            .size_limit(64 * 1024)
            .dfa_size_limit(16 * 1024)
            .build()
        {
            let regex = Rc::new(regex);
            FIND_REGEX_CACHE.with(|cache| {
                let mut cache = cache.borrow_mut();
                if cache.len() == 8 {
                    cache.pop_front();
                }
                cache.push_back((pattern.to_owned(), no_case, Rc::clone(&regex)));
            });
            return Ok(regex);
        }
    }
    // Cache admission must not reject patterns accepted by the original builder.
    regex::RegexBuilder::new(pattern)
        .case_insensitive(no_case)
        .dot_matches_new_line(true)
        .build()
        .map(Rc::new)
        .map_err(|e| format!("Invalid regex: {}", e))
}

fn regex_find(vm: &mut dyn BxVM, args: &[BxValue], no_case: bool) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("reFind() expects at least 2 arguments: (regex, string)".to_string());
    }

    let pattern = regex_prepare(&vm.to_string(args[0]), no_case);
    let text = vm.to_string(args[1]);
    let mut start = if args.len() > 2 {
        args[2].as_number() as isize
    } else {
        1
    };
    let return_subs = if args.len() > 3 {
        args[3].as_bool()
    } else {
        false
    };
    let scope = if args.len() > 4 {
        vm.to_string(args[4]).to_lowercase()
    } else {
        "one".to_string()
    };
    if start < 1 {
        start = 1;
    }
    let start_idx = (start - 1) as usize;
    let start_byte_idx = char_to_byte_index(&text, start_idx);
    let regex = compiled_find_regex(&pattern, no_case)?;
    let region = &text[start_byte_idx..];
    let mut matches = Vec::new();
    for cap in regex.captures_iter(region) {
        let Some(m) = cap.get(0) else { continue };
        let mut len_array = vec![BxValue::new_number(m.as_str().chars().count() as f64)];
        let mut match_array = vec![BxValue::new_ptr(vm.string_new(m.as_str().to_string()))];
        let mut pos_array = vec![BxValue::new_number(
            char_count_to_pos(region, m.start()) as f64 + start_idx as f64,
        )];
        for idx in 1..=cap.len().saturating_sub(1) {
            match cap.get(idx) {
                Some(group) => {
                    len_array.push(BxValue::new_number(group.as_str().chars().count() as f64));
                    match_array.push(BxValue::new_ptr(vm.string_new(group.as_str().to_string())));
                    pos_array.push(BxValue::new_number(
                        char_count_to_pos(region, group.start()) as f64 + start_idx as f64,
                    ));
                }
                None => {
                    len_array.push(BxValue::new_number(0.0));
                    match_array.push(BxValue::new_ptr(vm.string_new(String::new())));
                    pos_array.push(BxValue::new_number(0.0));
                }
            }
        }
        let len_id = vm.array_new();
        for item in len_array {
            vm.array_push(len_id, item);
        }
        let match_id = vm.array_new();
        for item in match_array {
            vm.array_push(match_id, item);
        }
        let pos_id = vm.array_new();
        for item in pos_array {
            vm.array_push(pos_id, item);
        }
        let struct_id = vm.struct_new();
        vm.struct_set(struct_id, "len", BxValue::new_ptr(len_id));
        vm.struct_set(struct_id, "match", BxValue::new_ptr(match_id));
        vm.struct_set(struct_id, "pos", BxValue::new_ptr(pos_id));
        matches.push(BxValue::new_ptr(struct_id));
        if scope == "one" {
            break;
        }
    }
    if return_subs {
        if matches.is_empty() {
            let struct_id = vm.struct_new();
            let len_id = vm.array_new();
            vm.array_push(len_id, BxValue::new_number(0.0));
            let match_id = vm.array_new();
            let empty_id = vm.string_new(String::new());
            vm.array_push(match_id, BxValue::new_ptr(empty_id));
            let pos_id = vm.array_new();
            vm.array_push(pos_id, BxValue::new_number(0.0));
            vm.struct_set(struct_id, "len", BxValue::new_ptr(len_id));
            vm.struct_set(struct_id, "match", BxValue::new_ptr(match_id));
            vm.struct_set(struct_id, "pos", BxValue::new_ptr(pos_id));
            if scope == "all" {
                let arr_id = vm.array_new();
                vm.array_push(arr_id, BxValue::new_ptr(struct_id));
                Ok(BxValue::new_ptr(arr_id))
            } else {
                Ok(BxValue::new_ptr(struct_id))
            }
        } else if scope == "all" {
            let arr_id = vm.array_new();
            for m in matches {
                vm.array_push(arr_id, m);
            }
            Ok(BxValue::new_ptr(arr_id))
        } else {
            Ok(matches.remove(0))
        }
    } else {
        if matches.is_empty() {
            Ok(BxValue::new_number(0.0))
        } else if scope == "all" {
            let arr_id = vm.array_new();
            for m in matches {
                if let Some(struct_id) = m.as_gc_id() {
                    let pos_val = vm.struct_get(struct_id, "pos");
                    if let Some(pos_arr_id) = pos_val.as_gc_id() {
                        let first = vm.array_get(pos_arr_id, 0);
                        vm.array_push(arr_id, first);
                    }
                }
            }
            Ok(BxValue::new_ptr(arr_id))
        } else {
            if let Some(struct_id) = matches[0].as_gc_id() {
                let pos_val = vm.struct_get(struct_id, "pos");
                if let Some(pos_arr_id) = pos_val.as_gc_id() {
                    Ok(vm.array_get(pos_arr_id, 0))
                } else {
                    Ok(BxValue::new_number(0.0))
                }
            } else {
                Ok(BxValue::new_number(0.0))
            }
        }
    }
}

fn regex_replace(vm: &mut dyn BxVM, args: &[BxValue], no_case: bool) -> Result<BxValue, String> {
    if args.len() < 3 {
        return Err(
            "reReplace() expects at least 3 arguments: (string, regex, replacement)".to_string(),
        );
    }
    let string = vm.to_string(args[0]);
    let pattern = regex_prepare(&vm.to_string(args[1]), no_case);
    let substring = vm.to_string(args[2]);
    let scope = if args.len() > 3 {
        vm.to_string(args[3]).to_lowercase()
    } else {
        "one".to_string()
    };

    let regex = regex::RegexBuilder::new(&pattern)
        .case_insensitive(no_case)
        .dot_matches_new_line(true)
        .build()
        .map_err(|e| format!("Invalid regex: {}", e))?;

    let result = if scope == "all" {
        regex.replace_all(&string, substring.as_str()).to_string()
    } else {
        regex.replace(&string, substring.as_str()).to_string()
    };
    Ok(BxValue::new_ptr(vm.string_new(result)))
}

fn char_to_byte_index(text: &str, char_idx: usize) -> usize {
    if char_idx == 0 {
        return 0;
    }
    text.char_indices()
        .nth(char_idx)
        .map(|(idx, _)| idx)
        .unwrap_or(text.len())
}

fn char_count_to_pos(text: &str, byte_idx: usize) -> usize {
    text[..byte_idx].chars().count() + 1
}

fn regex_posix_replace(expression: &str, no_case: bool) -> String {
    let mut return_expression = expression.to_string();
    let replacements = [
        ("[:alnum:]", "a-zA-Z0-9"),
        ("[:alpha:]", "a-zA-Z"),
        ("[:blank:]", " \\t"),
        ("[:cntrl:]", "\\x00-\\x1F\\x7F"),
        ("[:digit:]", "0-9"),
        ("[:graph:]", "\\x21-\\x7E"),
        ("[:lower:]", if no_case { "a-zA-Z" } else { "a-z" }),
        ("[:print:]", "\\x20-\\x7E"),
        ("[:punct:]", "!\"#$%&'()*+,-./:;<=>?@\\[\\]^_`{|}~"),
        ("[:space:]", "\\s"),
        ("[:upper:]", if no_case { "a-zA-Z" } else { "A-Z" }),
        ("[:xdigit:]", "0-9a-fA-F"),
    ];
    for (needle, replacement) in replacements {
        return_expression = return_expression.replace(needle, replacement);
        return_expression =
            return_expression.replace(&format!("[{}]", needle), &format!("[{}]", replacement));
    }
    return_expression
}

fn regex_replace_non_quantifier_curly_braces(input: &str) -> String {
    let mut escaped = String::new();
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if c == '\\' {
            if i + 1 < chars.len() {
                escaped.push(c);
                escaped.push(chars[i + 1]);
                i += 2;
                continue;
            }
        }
        if c == '{' {
            let mut j = i + 1;
            let mut has_digit = false;
            while j < chars.len() && chars[j].is_ascii_digit() {
                has_digit = true;
                j += 1;
            }
            if has_digit {
                if j < chars.len() && chars[j] == ',' {
                    j += 1;
                    while j < chars.len() && chars[j].is_ascii_digit() {
                        j += 1;
                    }
                }
                if j < chars.len() && chars[j] == '}' {
                    escaped.extend(chars[i..=j].iter());
                    i = j + 1;
                    continue;
                }
            }
            escaped.push_str("\\{");
        } else if c == '}' {
            escaped.push_str("\\}");
        } else {
            escaped.push(c);
        }
        i += 1;
    }
    escaped
}

fn mid_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("mid() expects at least 2 arguments: (string, start)".to_string());
    }
    let s = vm.to_string(args[0]);
    let start = args[1].as_number() as usize;
    if start == 0 {
        return Err("mid() start index must be 1-based".to_string());
    }
    let count = if args.len() > 2 {
        args[2].as_number() as usize
    } else {
        s.len()
    };
    let start_idx = start.saturating_sub(1);
    let result = s.chars().skip(start_idx).take(count).collect::<String>();
    Ok(BxValue::new_ptr(vm.string_new(result)))
}

fn replace_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 3 {
        return Err(
            "replace() expects at least 3 arguments: (string, substring1, substring2)".to_string(),
        );
    }
    let s = vm.to_string(args[0]);
    let old = vm.to_string(args[1]);
    let new = vm.to_string(args[2]);
    let scope = if args.len() > 3 {
        vm.to_string(args[3]).to_lowercase()
    } else {
        "one".to_string()
    };
    let result = if scope == "all" {
        s.replace(&old, &new)
    } else {
        s.replacen(&old, &new, 1)
    };
    Ok(BxValue::new_ptr(vm.string_new(result)))
}

/// A numeric argument: a number, or text that is a number ("60", " 2.5 "), as BoxLang converts it.
/// Anything else is an error that names the function.
fn numeric_arg(vm: &mut dyn BxVM, value: BxValue, name: &str) -> Result<f64, String> {
    if value.is_number() {
        return Ok(value.as_number());
    }
    if vm.is_string_value(value) {
        if let Ok(parsed) = vm.to_string(value).trim().parse::<f64>() {
            if parsed.is_finite() {
                return Ok(parsed);
            }
        }
    }
    Err(format!("{name}() expects a number"))
}

fn round(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() || args.len() > 2 {
        return Err("round() expects 1 or 2 arguments".to_string());
    }
    let number = numeric_arg(vm, args[0], "round")?;
    let precision = match args.get(1) {
        Some(value) => numeric_arg(vm, *value, "round")? as i32,
        None => 0,
    };
    let factor = 10_f64.powi(precision);
    Ok(BxValue::new_number((crate::number::snap(number * factor)).round() / factor))
}

fn floor_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 1 {
        return Err("floor() expects exactly 1 argument".to_string());
    }
    let number = numeric_arg(vm, args[0], "floor")?;
    Ok(BxValue::new_number(crate::number::snap(number).floor()))
}

/// `int()`: the largest whole number not above the argument, so `int(-1.5)` is `-2` as in BoxLang.
/// It is `floor()` under another name; `fix()` is the one that cuts toward zero.
pub(crate) fn int_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 1 {
        return Err("int() expects exactly 1 argument".to_string());
    }
    let number = numeric_arg(vm, args[0], "int")?;
    Ok(BxValue::new_number(crate::number::snap(number).floor()))
}

fn ceiling_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 1 {
        return Err("ceiling() expects exactly 1 argument".to_string());
    }
    let number = numeric_arg(vm, args[0], "ceiling")?;
    Ok(BxValue::new_number(crate::number::snap(number).ceil()))
}

fn abs_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 1 {
        return Err("abs() expects exactly 1 argument".to_string());
    }
    let number = numeric_arg(vm, args[0], "abs")?;
    Ok(BxValue::new_number(number.abs()))
}

fn min_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 2 {
        return Err("min() expects exactly 2 arguments".to_string());
    }
    let first = numeric_arg(vm, args[0], "min")?;
    let second = numeric_arg(vm, args[1], "min")?;
    Ok(BxValue::new_number(first.min(second)))
}

fn max_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 2 {
        return Err("max() expects exactly 2 arguments".to_string());
    }
    let first = numeric_arg(vm, args[0], "max")?;
    let second = numeric_arg(vm, args[1], "max")?;
    Ok(BxValue::new_number(first.max(second)))
}

fn rand_range(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 2 {
        return Err("randRange() expects exactly 2 arguments".to_string());
    }
    if !args[0].is_number() || !args[1].is_number() {
        return Err("randRange() expects numbers".to_string());
    }
    let id = math_rng(vm);
    vm.native_object_call_method(id, "randomrange", args)
}

fn rand(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if !args.is_empty() {
        return Err("rand() expects no arguments".to_string());
    }
    let id = math_rng(vm);
    vm.native_object_call_method(id, "random", &[])
}

fn randomize(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("randomize() expects at least 1 argument".to_string());
    }
    if let Some(id) = args[0].as_gc_id() {
        return Err(format!("randomize() expects a numeric seed, not {}", id));
    }
    if !args[0].is_number() {
        return Err("randomize() expects a number".to_string());
    }
    let id = math_rng(vm);
    vm.native_object_call_method(id, "seed", &[args[0]])
}

fn pi(_vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if !args.is_empty() {
        return Err("pi() expects no arguments".to_string());
    }
    Ok(BxValue::new_number(std::f64::consts::PI))
}

fn log_bif(_vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() || args.len() > 2 {
        return Err("log() expects 1 or 2 arguments".to_string());
    }
    if !args[0].is_number() {
        return Err("log() expects a number".to_string());
    }
    let value = args[0].as_number();
    if args.len() == 1 {
        Ok(BxValue::new_number(value.ln()))
    } else if args[1].is_number() {
        Ok(BxValue::new_number(value.log(args[1].as_number())))
    } else {
        Err("log() expects numeric arguments".to_string())
    }
}

fn log10_bif(_vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 1 || !args[0].is_number() {
        return Err("log10() expects exactly 1 numeric argument".to_string());
    }
    Ok(BxValue::new_number(args[0].as_number().log10()))
}

fn exp_bif(_vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 1 || !args[0].is_number() {
        return Err("exp() expects exactly 1 numeric argument".to_string());
    }
    Ok(BxValue::new_number(args[0].as_number().exp()))
}

fn sin_bif(_vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 1 || !args[0].is_number() {
        return Err("sin() expects exactly 1 numeric argument".to_string());
    }
    Ok(BxValue::new_number(args[0].as_number().sin()))
}

fn cos_bif(_vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 1 || !args[0].is_number() {
        return Err("cos() expects exactly 1 numeric argument".to_string());
    }
    Ok(BxValue::new_number(args[0].as_number().cos()))
}

fn tan_bif(_vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 1 || !args[0].is_number() {
        return Err("tan() expects exactly 1 numeric argument".to_string());
    }
    Ok(BxValue::new_number(args[0].as_number().tan()))
}

fn asin_bif(_vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 1 || !args[0].is_number() {
        return Err("asin() expects exactly 1 numeric argument".to_string());
    }
    let value = args[0].as_number();
    if !(-1.0..=1.0).contains(&value) {
        return Err("asin() argument must be between -1 and 1".to_string());
    }
    Ok(BxValue::new_number(value.asin()))
}

fn acos_bif(_vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 1 || !args[0].is_number() {
        return Err("acos() expects exactly 1 numeric argument".to_string());
    }
    let value = args[0].as_number();
    if !(-1.0..=1.0).contains(&value) {
        return Err("acos() argument must be between -1 and 1".to_string());
    }
    Ok(BxValue::new_number(value.acos()))
}

fn atan_bif(_vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 1 || !args[0].is_number() {
        return Err("atan() expects exactly 1 numeric argument".to_string());
    }
    Ok(BxValue::new_number(args[0].as_number().atan()))
}

fn atan2_bif(_vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 2 || !args[0].is_number() || !args[1].is_number() {
        return Err("atan2() expects exactly 2 numeric arguments".to_string());
    }
    Ok(BxValue::new_number(
        args[0].as_number().atan2(args[1].as_number()),
    ))
}

fn len(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 1 {
        return Err("len() expects exactly 1 argument".to_string());
    }
    if args[0].is_null() {
        return Ok(BxValue::new_number(0.0));
    }
    // A simple value is measured as the text it prints as, as BoxLang does: len(false) is 5, len(true) is 4, len(123) is 3.
    if args[0].is_number() || args[0].is_int() || args[0].is_bool() {
        return Ok(BxValue::new_number(vm.to_string(args[0]).chars().count() as f64));
    }
    // A string's length is its characters, not its UTF-8 bytes (get_len counts bytes), so len("é") is 1.
    if vm.is_string_value(args[0]) {
        return Ok(BxValue::new_number(vm.to_string(args[0]).chars().count() as f64));
    }
    if let Some(id) = args[0].as_gc_id() {
        // A query measures as its row count, as in BoxLang.
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(rows) = vm.native_object_query_row_count(id) {
            return Ok(BxValue::new_number(rows as f64));
        }
        Ok(BxValue::new_number(vm.get_len(id) as f64))
    } else {
        Err("len() expects a string, array, or struct".to_string())
    }
}

fn get_metadata_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 1 {
        return Err("getMetadata() expects exactly 1 argument".to_string());
    }
    if let Some(info) = vm.function_info(args[0]) {
        return Ok(function_metadata(vm, info));
    }
    let metadata = vm.struct_new();
    let class_name = if vm.is_array_value(args[0]) {
        "array".to_string()
    } else if vm.is_struct_value(args[0]) {
        "struct".to_string()
    } else if vm.is_string_value(args[0]) {
        "string".to_string()
    } else if let Some(name) = vm.type_name_from_value(args[0]) {
        name
    } else if args[0].is_number() || args[0].is_int() {
        "numeric".to_string()
    } else {
        "object".to_string()
    };
    let class_value = BxValue::new_ptr(vm.string_new(class_name));
    vm.struct_set(metadata, "class", class_value);
    Ok(BxValue::new_ptr(metadata))
}

/// The struct `getMetadata()` returns for a function: `access`, `annotations`, `closure`, `documentation`, `lambda`,
/// `name`, `nameAsKey`, `output`, `parameters`, `returnType` and `static`, as BoxLang reports them.
fn function_metadata(vm: &mut dyn BxVM, info: crate::types::FunctionInfo) -> BxValue {
    let text = |vm: &mut dyn BxVM, value: &str| BxValue::new_ptr(vm.string_new(value.to_string()));
    let annotations = |vm: &mut dyn BxVM, declared: &[(String, String)]| {
        let annotations = vm.struct_new();
        for (name, value) in declared {
            let value = match value.as_str() {
                "true" => BxValue::new_bool(true),
                "false" => BxValue::new_bool(false),
                other => text(vm, other),
            };
            vm.struct_set(annotations, name, value);
        }
        BxValue::new_ptr(annotations)
    };
    let signature = &info.signature;
    let metadata = vm.struct_new();
    let access = text(vm, info.access.as_deref().unwrap_or("public"));
    vm.struct_set(metadata, "access", access);
    let declared = annotations(vm, &signature.annotations);
    vm.struct_set(metadata, "annotations", declared);
    vm.struct_set(metadata, "closure", BxValue::new_bool(info.kind == crate::types::FunctionKind::Closure));
    let documentation = BxValue::new_ptr(vm.struct_new());
    vm.struct_set(metadata, "documentation", documentation);
    vm.struct_set(metadata, "lambda", BxValue::new_bool(info.kind == crate::types::FunctionKind::Lambda));
    let name = text(vm, &info.name);
    vm.struct_set(metadata, "name", name);
    let name_as_key = text(vm, &info.name);
    vm.struct_set(metadata, "nameAsKey", name_as_key);
    // `output` is true unless the function says `output=false`.
    let output = signature.annotations.iter().find(|(name, _)| name.eq_ignore_ascii_case("output")).map_or(true, |(_, value)| !value.eq_ignore_ascii_case("false"));
    vm.struct_set(metadata, "output", BxValue::new_bool(output));
    let parameters = vm.array_new();
    for (index, (name, type_name, required)) in signature.parameters.iter().enumerate() {
        let parameter = vm.struct_new();
        let no_annotations = annotations(vm, &[]);
        vm.struct_set(parameter, "annotations", no_annotations);
        let default = match signature.defaults.get(index).and_then(|default| default.as_deref()) {
            Some(value) => match value.parse::<f64>() {
                Ok(number) if !value.is_empty() => BxValue::new_whole(number),
                _ => match value {
                    "true" => BxValue::new_bool(true),
                    "false" => BxValue::new_bool(false),
                    other => text(vm, other),
                },
            },
            None => BxValue::new_null(),
        };
        vm.struct_set(parameter, "default", default);
        let documentation = BxValue::new_ptr(vm.struct_new());
        vm.struct_set(parameter, "documentation", documentation);
        let parameter_name = text(vm, name);
        vm.struct_set(parameter, "name", parameter_name);
        let parameter_key = text(vm, name);
        vm.struct_set(parameter, "nameAsKey", parameter_key);
        vm.struct_set(parameter, "required", BxValue::new_bool(*required));
        let type_text = if type_name.eq_ignore_ascii_case("any") { "Any".to_string() } else { type_name.clone() };
        let parameter_type = text(vm, &type_text);
        vm.struct_set(parameter, "type", parameter_type);
        vm.array_push(parameters, BxValue::new_ptr(parameter));
    }
    vm.struct_set(metadata, "parameters", BxValue::new_ptr(parameters));
    // BoxLang writes its own return types capitalized and any other one as it was declared; a closure or lambda says `any`.
    const CAPITALIZED: [&str; 9] = ["any", "array", "boolean", "numeric", "query", "string", "struct", "void", "component"];
    let return_type = match signature.declared_result.as_deref() {
        Some(declared) => match CAPITALIZED.iter().find(|known| known.eq_ignore_ascii_case(declared)) {
            Some(known) => format!("{}{}", known[..1].to_ascii_uppercase(), &known[1..]),
            None => declared.to_string(),
        },
        None if matches!(info.kind, crate::types::FunctionKind::Closure | crate::types::FunctionKind::Lambda) => "any".to_string(),
        None => "Any".to_string(),
    };
    let return_type = text(vm, &return_type);
    vm.struct_set(metadata, "returnType", return_type);
    vm.struct_set(metadata, "static", BxValue::new_bool(info.is_static));
    BxValue::new_ptr(metadata)
}

fn write_output_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    for arg in args {
        let s = vm.to_string(*arg);
        vm.write_output(&s);
    }
    Ok(BxValue::new_bool(true))
}

fn duplicate_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("duplicate() expects at least 1 argument".to_string());
    }
    let deep = args.get(1).map(|v| v.as_bool()).unwrap_or(true);
    let mut seen = HashMap::new();
    duplicate_value(vm, args[0], deep, &mut seen)
}

pub(super) fn duplicate_value(
    vm: &mut dyn BxVM,
    value: BxValue,
    deep: bool,
    seen: &mut HashMap<usize, BxValue>,
) -> Result<BxValue, String> {
    if value.is_null() || value.is_bool() || value.is_number() {
        return Ok(value);
    }

    if vm.is_string_value(value) {
        return Ok(BxValue::new_ptr(vm.string_new(vm.to_string(value))));
    }

    if vm.is_bytes(value) {
        return Ok(BxValue::new_ptr(vm.bytes_new(vm.to_bytes(value)?)));
    }

    if let Some(type_name) = vm.type_name_from_value(value) {
        if type_name.eq_ignore_ascii_case("datetime") {
            let dt = parse_datetime_input(&vm.to_string(value), None, None)?;
            return Ok(BxValue::new_ptr(vm.datetime_new(dt)));
        }
    }

    let Some(id) = value.as_gc_id() else {
        return Ok(value);
    };

    if let Some(existing) = seen.get(&id) {
        return Ok(*existing);
    }

    if vm.is_array_value(value) {
        let new_id = vm.array_new();
        let duplicated = BxValue::new_ptr(new_id);
        seen.insert(id, duplicated);
        for idx in 0..vm.array_len(id) {
            let item = vm.array_get(id, idx);
            let copied = if deep {
                duplicate_value(vm, item, true, seen)?
            } else {
                item
            };
            vm.array_push(new_id, copied);
        }
        return Ok(duplicated);
    }

    if vm.is_struct_value(value) {
        let new_id = vm.struct_new();
        let duplicated = BxValue::new_ptr(new_id);
        seen.insert(id, duplicated);
        for key in vm.struct_key_array(id) {
            let item = vm.struct_get(id, &key);
            let copied = if deep {
                duplicate_value(vm, item, true, seen)?
            } else {
                item
            };
            vm.struct_set(new_id, &key, copied);
        }
        return Ok(duplicated);
    }

    Ok(value)
}

// --- System BIFs ---

fn create_uuid(vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    let id = Uuid::new_v4().to_string().to_uppercase();
    Ok(BxValue::new_ptr(vm.string_new(id)))
}

fn create_guid(vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    let id = Uuid::new_v4().to_string().to_uppercase();
    Ok(BxValue::new_ptr(vm.string_new(id)))
}

fn get_system_setting(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("getSystemSetting() expects at least 1 argument".to_string());
    }
    let key = vm.to_string(args[0]);

    match std::env::var(&key) {
        Ok(val) => Ok(BxValue::new_ptr(vm.string_new(val))),
        Err(_) => {
            if args.len() > 1 {
                Ok(args[1])
            } else {
                Ok(BxValue::new_null())
            }
        }
    }
}

// --- Array BIFs ---

/// `arrayAppend( array, value [, merge ] )`: adds `value` to the end and returns the array, as in BoxLang. With
/// `merge` true and an array as `value`, its items are added one by one.
pub(crate) fn array_append(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 2 && args.len() != 3 {
        return Err("arrayAppend() expects 2 or 3 arguments".to_string());
    }
    if let Some(id) = args[0].as_gc_id() {
        let merge = args.get(2).is_some_and(|flag| flag.is_bool() && flag.as_bool());
        match args[1].as_gc_id().filter(|_| merge && vm.is_array_value(args[1])) {
            Some(source) => {
                for index in 0..vm.array_len(source) {
                    let item = vm.array_get(source, index);
                    vm.array_push_checked(id, item)?;
                }
            }
            None => vm.array_push_checked(id, args[1])?,
        }
        Ok(args[0])
    } else {
        Err("arrayAppend() expects an array as the first argument".to_string())
    }
}

fn array_append_member(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    array_append(vm, args)?;
    Ok(args[0])
}

fn array_prepend(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 2 {
        return Err("arrayPrepend() expects exactly 2 arguments".to_string());
    }
    let id = args[0]
        .as_gc_id()
        .ok_or_else(|| "arrayPrepend() expects an array as the first argument".to_string())?;
    vm.array_insert_at(id, 0, args[1])?;
    Ok(args[0])
}

fn array_map(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("arrayMap() expects an array and callback".to_string());
    }
    let array_id = args[0]
        .as_gc_id()
        .ok_or_else(|| "arrayMap() expects an array as the first argument".to_string())?;
    let chunk = vm
        .current_chunk()
        .ok_or_else(|| "arrayMap() requires an active execution chunk".to_string())?;
    let result_id = vm.array_new();
    for index in 0..vm.array_len(array_id) {
        let value = vm.array_get(array_id, index);
        let mapped = vm.call_function_by_value(
            &args[1],
            vec![value, BxValue::new_number((index + 1) as f64), args[0]],
            chunk.clone(),
        )?;
        vm.array_push(result_id, mapped);
    }
    Ok(BxValue::new_ptr(result_id))
}

fn array_new(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let id = vm.array_new();
    let key = (vm as *mut dyn BxVM as *mut () as usize, id);
    let dimensions = args
        .first()
        .filter(|value| value.is_number() || value.is_int())
        .map(|value| value.as_number() as usize)
        .unwrap_or(1)
        .max(1);
    ARRAY_DIMENSIONS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .map_err(|_| "Array dimension metadata lock poisoned".to_string())?
        .insert(key, dimensions);
    let arrays = UNSYNCHRONIZED_ARRAYS.get_or_init(|| Mutex::new(HashSet::new()));
    let mut arrays = arrays.lock().map_err(|_| "Array metadata lock poisoned".to_string())?;
    if args.len() > 1 && !args[1].as_bool() {
        arrays.insert(key);
    } else {
        arrays.remove(&key);
    }
    Ok(BxValue::new_ptr(id))
}

fn array_is_synchronized_bif(
    vm: &mut dyn BxVM,
    args: &[BxValue],
) -> Result<BxValue, String> {
    if args.is_empty() || !vm.is_array_value(args[0]) {
        return Ok(BxValue::new_bool(true));
    }
    let id = args[0]
        .as_gc_id()
        .ok_or_else(|| "arrayIsSynchronized() expects an array".to_string())?;
    let key = (vm as *mut dyn BxVM as *mut () as usize, id);
    let arrays = UNSYNCHRONIZED_ARRAYS.get_or_init(|| Mutex::new(HashSet::new()));
    let arrays = arrays.lock().map_err(|_| "Array metadata lock poisoned".to_string())?;
    Ok(BxValue::new_bool(!arrays.contains(&key)))
}

fn array_pop_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("arrayPop() expects 1 argument".to_string());
    }
    if let Some(id) = args[0].as_gc_id() {
        if vm.array_len(id) == 0 && args.len() > 1 {
            return Ok(args[1]);
        }
        vm.array_pop(id)
    } else {
        Err("arrayPop() expects an array".to_string())
    }
}

fn array_remove_at_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let [array, index] = args else {
        return Err("_arrayRemoveAt() expects 2 arguments: (array, index)".to_string());
    };
    let Some(id) = array.as_gc_id() else {
        return Err("_arrayRemoveAt() expects an array as the first argument".to_string());
    };
    let position = index.as_number() as usize;
    if position == 0 {
        return Err("Array index must be 1-based".to_string());
    }
    vm.array_delete_at(id, position - 1)
}

fn array_delete_at_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("arrayDeleteAt() expects 2 arguments: (array, index)".to_string());
    }
    if let Some(id) = args[0].as_gc_id() {
        let idx = args[1].as_number() as usize;
        if idx == 0 {
            return Err("Array index must be 1-based".to_string());
        }
        vm.array_delete_at_observed(id, idx - 1)?;
        // As in BoxLang, the array comes back, not the removed item.
        Ok(args[0])
    } else {
        Err("arrayDeleteAt() expects an array as the first argument".to_string())
    }
}

fn array_insert_at_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 3 {
        return Err("arrayInsertAt() expects 3 arguments: (array, index, value)".to_string());
    }
    if let Some(id) = args[0].as_gc_id() {
        let idx = args[1].as_number() as usize;
        if idx == 0 {
            return Err("Array index must be 1-based".to_string());
        }
        vm.array_insert_at(id, idx - 1, args[2])?;
        Ok(args[0])
    } else {
        Err("arrayInsertAt() expects an array as the first argument".to_string())
    }
}

fn array_clear_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("arrayClear() expects 1 argument".to_string());
    }
    if let Some(id) = args[0].as_gc_id() {
        vm.array_clear(id)?;
        Ok(args[0])
    } else {
        Err("arrayClear() expects an array".to_string())
    }
}

fn array_swap_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 3 {
        return Err("arraySwap() expects 3 arguments: (array, fromIndex, toIndex)".to_string());
    }
    if let Some(id) = args[0].as_gc_id() {
        let from = args[1].as_number() as usize;
        let to = args[2].as_number() as usize;
        if from == 0 || to == 0 {
            return Err("Array index must be 1-based".to_string());
        }
        let from_idx = from - 1;
        let to_idx = to - 1;
        let len = vm.array_len(id);
        if from_idx >= len || to_idx >= len {
            return Err("arraySwap() index out of bounds".to_string());
        }
        let left = vm.array_get(id, from_idx);
        let right = vm.array_get(id, to_idx);
        vm.array_set(id, from_idx, right)?;
        vm.array_set(id, to_idx, left)?;
        Ok(args[0])
    } else {
        Err("arraySwap() expects an array as the first argument".to_string())
    }
}

fn array_resize_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("arrayResize() expects 2 arguments: (array, size)".to_string());
    }
    if let Some(id) = args[0].as_gc_id() {
        let size = args[1].as_number() as isize;
        if size < 0 {
            return Err("arrayResize() size must be non-negative".to_string());
        }
        let size = size as usize;
        let current = vm.array_len(id);
        if size > current {
            for _ in current..size {
                vm.array_push(id, BxValue::new_null());
            }
        }
        Ok(args[0])
    } else {
        Err("arrayResize() expects an array as the first argument".to_string())
    }
}

fn array_set_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 3 {
        return Err("arraySet() expects 3 arguments: (array, index, value)".to_string());
    }
    if let Some(id) = args[0].as_gc_id() {
        let from = args[1].as_number() as usize;
        let (to, value) = if args.len() >= 4 {
            (args[2].as_number() as usize, args[3])
        } else {
            (from, args[2])
        };
        if from == 0 || to == 0 || to < from {
            return Err("Array index must be 1-based".to_string());
        }
        for idx in from..=to {
            vm.array_set(id, idx - 1, value)?;
        }
        Ok(args[0])
    } else {
        Err("arraySet() expects an array as the first argument".to_string())
    }
}

fn bytes_new(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 1 {
        return Err("bytesNew() expects 1 argument: (array)".to_string());
    }
    if let Some(id) = args[0].as_gc_id() {
        let len = vm.array_len(id);
        let mut out = Vec::with_capacity(len);
        for idx in 0..len {
            let value = vm.array_get(id, idx);
            if !value.is_number() {
                return Err("bytesNew() expects an array of byte values".to_string());
            }
            let byte = value.as_number();
            if !(0.0..=255.0).contains(&byte) || byte.fract() != 0.0 {
                return Err(
                    "bytesNew() byte values must be integers in the range 0..255".to_string(),
                );
            }
            out.push(byte as u8);
        }
        Ok(BxValue::new_ptr(vm.bytes_new(out)))
    } else {
        Err("bytesNew() expects an array".to_string())
    }
}

fn bytes_len_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 1 {
        return Err("bytesLen() expects 1 argument".to_string());
    }
    if let Some(id) = args[0].as_gc_id() {
        Ok(BxValue::new_number(vm.bytes_len(id) as f64))
    } else {
        Err("bytesLen() expects bytes".to_string())
    }
}

fn bytes_get_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 2 {
        return Err("bytesGet() expects 2 arguments: (bytes, index)".to_string());
    }
    if let Some(id) = args[0].as_gc_id() {
        let idx = args[1].as_number() as usize;
        if idx == 0 {
            return Err("Byte index must be 1-based".to_string());
        }
        Ok(BxValue::new_number(vm.bytes_get(id, idx - 1)? as f64))
    } else {
        Err("bytesGet() expects bytes as the first argument".to_string())
    }
}

fn bytes_set_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 3 {
        return Err("bytesSet() expects 3 arguments: (bytes, index, value)".to_string());
    }
    if let Some(id) = args[0].as_gc_id() {
        let idx = args[1].as_number() as usize;
        if idx == 0 {
            return Err("Byte index must be 1-based".to_string());
        }
        if !args[2].is_number() {
            return Err("bytesSet() expects a numeric byte value".to_string());
        }
        let value = args[2].as_number();
        if !(0.0..=255.0).contains(&value) || value.fract() != 0.0 {
            return Err("bytesSet() byte values must be integers in the range 0..255".to_string());
        }
        vm.bytes_set(id, idx - 1, value as u8)?;
        Ok(args[0])
    } else {
        Err("bytesSet() expects bytes as the first argument".to_string())
    }
}

fn is_bytes_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Ok(BxValue::new_bool(false));
    }
    Ok(BxValue::new_bool(vm.is_bytes(args[0])))
}

// --- Struct BIFs ---

fn struct_new(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let options = args.iter().map(|value| vm.to_string(*value)).collect::<Vec<_>>();
    Ok(BxValue::new_ptr(vm.struct_new_with_options(&options)))
}

fn struct_insert_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 3 {
        return Err("structInsert() expects 3 arguments: (struct, key, value)".to_string());
    }
    if let Some(id) = args[0].as_gc_id() {
        let key = vm.to_string(args[1]);
        let overwrite = args
            .get(3)
            .is_some_and(|value| value.is_bool() && value.as_bool());
        if vm.struct_key_exists(id, &key) && !overwrite {
            return Err(format!("Key '{}' already exists in struct", key));
        }
        vm.struct_assign(id, &key, args[2])?;
        Ok(args[0])
    } else {
        Err("structInsert() expects a struct as the first argument".to_string())
    }
}

fn struct_update_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 3 {
        return Err("structUpdate() expects 3 arguments: (struct, key, value)".to_string());
    }
    if let Some(id) = args[0].as_gc_id() {
        let key = vm.to_string(args[1]);
        vm.struct_assign(id, &key, args[2])?;
        Ok(args[0])
    } else {
        Err("structUpdate() expects a struct as the first argument".to_string())
    }
}

fn struct_get_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() == 1 {
        let path = vm.to_string(args[0]);
        return Ok(vm.resolve_variable_path(&path).unwrap_or(BxValue::new_null()));
    }
    if args.len() < 2 {
        return Err("structGet() expects 2 arguments: (struct, key)".to_string());
    }
    if let Some(id) = args[0].as_gc_id() {
        let key = vm.to_string(args[1]);
        Ok(vm.struct_get(id, &key))
    } else {
        Err("structGet() expects a struct as the first argument".to_string())
    }
}

fn struct_delete_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("structDelete() expects 2 arguments: (struct, key)".to_string());
    }
    if let Some(id) = args[0].as_gc_id() {
        let key = vm.to_string(args[1]);
        vm.struct_remove(id, &key)?;
        // As in BoxLang, the struct comes back whether or not the key was there.
        Ok(args[0])
    } else {
        Err("structDelete() expects a struct as the first argument".to_string())
    }
}

pub(crate) fn struct_key_exists_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("structKeyExists() expects 2 arguments: (struct, key)".to_string());
    }
    if let Some(id) = args[0].as_gc_id() {
        let key = vm.to_string(args[1]);
        // The keys of a query are its columns.
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(columns) = vm.native_object_query_columns(id) {
            return Ok(BxValue::new_bool(columns.iter().any(|column| column.name.eq_ignore_ascii_case(&key))));
        }
        Ok(BxValue::new_bool(vm.struct_key_exists(id, &key)))
    } else {
        Err("structKeyExists() expects a struct as the first argument".to_string())
    }
}

fn struct_key_array_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("structKeyArray() expects 1 argument".to_string());
    }
    if let Some(id) = args[0].as_gc_id() {
        #[cfg(not(target_arch = "wasm32"))]
        let keys = match vm.native_object_query_columns(id) {
            Some(columns) => columns.into_iter().map(|column| column.name).collect(),
            None => vm.struct_key_array(id),
        };
        // A browser build has no queries.
        #[cfg(target_arch = "wasm32")]
        let keys = vm.struct_key_array(id);
        let arr_id = vm.array_new();
        for key in keys {
            let s_id = vm.string_new(key);
            vm.array_push(arr_id, BxValue::new_ptr(s_id));
        }
        Ok(BxValue::new_ptr(arr_id))
    } else {
        Err("structKeyArray() expects a struct".to_string())
    }
}

fn struct_clear_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("structClear() expects 1 argument".to_string());
    }
    if let Some(id) = args[0].as_gc_id() {
        vm.struct_clear(id);
        Ok(args[0])
    } else {
        Err("structClear() expects a struct".to_string())
    }
}

fn struct_find_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("structFind() expects at least 2 arguments: (struct, key)".to_string());
    }
    if let Some(id) = args[0].as_gc_id() {
        let key = vm.to_string(args[1]);
        let found = vm.struct_get(id, &key);
        if found.is_null() {
            if args.len() >= 3 {
                Ok(args[2])
            } else {
                Err(format!("The key [{}] could not be found in the struct", key))
            }
        } else {
            Ok(found)
        }
    } else {
        Err("structFind() expects a struct as the first argument".to_string())
    }
}

fn struct_is_empty_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("structIsEmpty() expects 1 argument".to_string());
    }
    if let Some(id) = args[0].as_gc_id() {
        Ok(BxValue::new_bool(vm.struct_len(id) == 0))
    } else {
        Err("structIsEmpty() expects a struct".to_string())
    }
}

fn struct_is_case_sensitive_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("structIsCaseSensitive() expects 1 argument".to_string());
    }
    if let Some(id) = args[0].as_gc_id() {
        Ok(BxValue::new_bool(vm.struct_is_case_sensitive(id)))
    } else {
        Err("structIsCaseSensitive() expects a struct".to_string())
    }
}

fn struct_is_ordered_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("structIsOrdered() expects 1 argument".to_string());
    }
    if let Some(id) = args[0].as_gc_id() {
        Ok(BxValue::new_bool(vm.struct_is_ordered(id)))
    } else {
        Err("structIsOrdered() expects a struct".to_string())
    }
}

fn struct_equals_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("structEquals() expects 2 arguments: (struct1, struct2)".to_string());
    }
    let id1 = args[0]
        .as_gc_id()
        .ok_or("structEquals() expects a struct as the first argument")?;
    let id2 = args[1]
        .as_gc_id()
        .ok_or("structEquals() expects a struct as the second argument")?;
    let len1 = vm.struct_len(id1);
    let len2 = vm.struct_len(id2);
    if len1 != len2 {
        return Ok(BxValue::new_bool(false));
    }
    let keys1 = vm.struct_key_array(id1);
    for key in &keys1 {
        if !vm.struct_key_exists(id2, key) {
            return Ok(BxValue::new_bool(false));
        }
        let v1 = vm.struct_get(id1, key);
        let v2 = vm.struct_get(id2, key);
        if !values_equal(vm, v1, v2) {
            return Ok(BxValue::new_bool(false));
        }
    }
    Ok(BxValue::new_bool(true))
}

fn values_equal(vm: &mut dyn BxVM, a: BxValue, b: BxValue) -> bool {
    if a.is_ptr() && b.is_ptr() {
        let id_a = a.as_gc_id().unwrap();
        let id_b = b.as_gc_id().unwrap();
        if vm.is_struct_value(a) && vm.is_struct_value(b) {
            let len_a = vm.struct_len(id_a);
            let len_b = vm.struct_len(id_b);
            if len_a != len_b {
                return false;
            }
            let keys = vm.struct_key_array(id_a);
            for key in &keys {
                if !vm.struct_key_exists(id_b, key) {
                    return false;
                }
                let va = vm.struct_get(id_a, key);
                let vb = vm.struct_get(id_b, key);
                if !values_equal(vm, va, vb) {
                    return false;
                }
            }
            return true;
        }
        if vm.is_array_value(a) && vm.is_array_value(b) {
            let len_a = vm.array_len(id_a);
            let len_b = vm.array_len(id_b);
            if len_a != len_b {
                return false;
            }
            for i in 0..len_a {
                let va = vm.array_get(id_a, i);
                let vb = vm.array_get(id_b, i);
                if !values_equal(vm, va, vb) {
                    return false;
                }
            }
            return true;
        }
    }
    a == b
}

fn struct_get_metadata_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("structGetMetadata() expects 1 argument".to_string());
    }
    if args[0].as_gc_id().is_none() {
        return Err("structGetMetadata() expects a struct".to_string());
    }
    let meta_id = vm.struct_new();
    vm.struct_set(meta_id, "casesensitive", BxValue::new_bool(false));
    vm.struct_set(meta_id, "ordered", BxValue::new_bool(true));
    vm.struct_set(meta_id, "unmodifiable", BxValue::new_bool(false));
    vm.struct_set(meta_id, "soft", BxValue::new_bool(false));
    let type_str = vm.string_new("linked".to_string());
    vm.struct_set(meta_id, "type", BxValue::new_ptr(type_str));
    Ok(BxValue::new_ptr(meta_id))
}

fn percent_encode(s: &str) -> String {
    let mut result = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                result.push(b as char);
            }
            _ => {
                result.push_str(&format!("%{:02X}", b));
            }
        }
    }
    result
}

fn struct_to_query_string_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("structToQueryString() expects at least 1 argument".to_string());
    }
    let id = args[0]
        .as_gc_id()
        .ok_or("structToQueryString() expects a struct as the first argument")?;
    let delimiter = if args.len() >= 2 {
        vm.to_string(args[1])
    } else {
        "&".to_string()
    };
    let keys = vm.struct_key_array(id);
    let mut parts = Vec::new();
    for key in &keys {
        let val = vm.struct_get(id, key);
        let val_str = vm.to_string(val);
        parts.push(format!(
            "{}={}",
            percent_encode(key),
            percent_encode(&val_str)
        ));
    }
    let qs = parts.join(&delimiter);
    let qs_id = vm.string_new(qs);
    Ok(BxValue::new_ptr(qs_id))
}

fn struct_to_sorted_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("structToSorted() expects at least 1 argument".to_string());
    }
    let id = args[0]
        .as_gc_id()
        .ok_or("structToSorted() expects a struct as the first argument")?;
    let sort_order_desc = if args.len() >= 3 {
        let order = vm.to_string(args[2]);
        order.eq_ignore_ascii_case("desc")
    } else {
        false
    };
    let keys = vm.struct_key_array(id);
    let mut sorted_keys: Vec<(String, usize)> = keys
        .iter()
        .enumerate()
        .map(|(i, k)| (k.to_lowercase(), i))
        .collect();
    sorted_keys.sort_by(|a, b| a.0.cmp(&b.0));
    if sort_order_desc {
        sorted_keys.reverse();
    }
    let new_id = vm.struct_new_ordered();
    for (_, orig_idx) in &sorted_keys {
        let key = &keys[*orig_idx];
        let val = vm.struct_get(id, key);
        vm.struct_set(new_id, key, val);
    }
    Ok(BxValue::new_ptr(new_id))
}

/// Writes one translated path, propagating refused scope mutations to the caller.
fn struct_key_translate_path(
    vm: &mut dyn BxVM,
    struct_id: usize,
    parts: &[&str],
    value: BxValue,
) -> Result<(), String> {
    if parts.len() == 1 {
        return vm.struct_assign(struct_id, parts[0], value);
    }

    let parent_id = match vm.struct_get(struct_id, parts[0]).as_gc_id() {
        Some(id) if vm.is_struct_value(vm.struct_get(struct_id, parts[0])) => id,
        _ => {
            let id = vm.struct_new();
            vm.struct_assign(struct_id, parts[0], BxValue::new_ptr(id))?;
            id
        }
    };
    struct_key_translate_path(vm, parent_id, &parts[1..], value)
}

fn struct_key_translate_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("structKeyTranslate() expects at least 1 argument".to_string());
    }
    let id = args[0]
        .as_gc_id()
        .ok_or("structKeyTranslate() expects a struct as the first argument")?;
    let deep = args.len() >= 2 && args[1] == BxValue::new_bool(true);
    let retain_keys = args.len() >= 3 && args[2] == BxValue::new_bool(true);
    let keys = vm.struct_key_array(id);
    let dot_keys: Vec<String> = keys.iter().filter(|k| k.contains('.')).cloned().collect();
    for dot_key in &dot_keys {
        let val = vm.struct_get(id, dot_key);
        let parts: Vec<&str> = if deep {
            dot_key.split('.').collect()
        } else {
            dot_key.splitn(2, '.').collect()
        };
        if parts.len() >= 2 {
            struct_key_translate_path(vm, id, &parts, val)?;
            if !retain_keys {
                vm.struct_remove(id, dot_key)?;
            }
        }
    }
    Ok(args[0])
}

fn struct_find_key_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("structFindKey() expects at least 2 arguments: (struct, key)".to_string());
    }
    let id = args[0]
        .as_gc_id()
        .ok_or("structFindKey() expects a struct as the first argument")?;
    let search_key = vm.to_string(args[1]);
    let scope_all = args.len() >= 3 && vm.to_string(args[2]).eq_ignore_ascii_case("all");
    let results_id = vm.array_new();
    if search_key.contains('.') {
        let parts: Vec<&str> = search_key.splitn(2, '.').collect();
        let first_key = parts[0];
        let rest_key = parts[1];
        let val = vm.struct_get(id, first_key);
        if !val.is_null() {
            if let Some(nested_id) = val.as_gc_id() {
                if vm.is_struct_value(val) {
                    let rest_str = BxValue::new_ptr(vm.string_new(rest_key.to_string()));
                    let scope_str = BxValue::new_ptr(
                        vm.string_new(if scope_all { "all" } else { "one" }.to_string()),
                    );
                    let nested_args = vec![BxValue::new_ptr(nested_id), rest_str, scope_str];
                    let nested_result = struct_find_key_bif(vm, &nested_args)?;
                    if let Some(nested_arr_id) = nested_result.as_gc_id() {
                        let nested_len = vm.array_len(nested_arr_id);
                        for i in 0..nested_len {
                            let item = vm.array_get(nested_arr_id, i);
                            if let Some(item_id) = item.as_gc_id() {
                                if vm.is_struct_value(item) {
                                    let path = vm.struct_get(item_id, "path");
                                    let path_str = vm.to_string(path);
                                    let new_path =
                                        vm.string_new(format!("{}.{}", first_key, path_str));
                                    vm.struct_set(item_id, "path", BxValue::new_ptr(new_path));
                                }
                            }
                            vm.array_push(results_id, item);
                            if !scope_all {
                                break;
                            }
                        }
                    }
                }
            }
        }
    } else {
        let keys = vm.struct_key_array(id);
        for key in &keys {
            if key.eq_ignore_ascii_case(&search_key) {
                let val = vm.struct_get(id, key);
                let entry_id = vm.struct_new();
                vm.struct_set(entry_id, "owner", BxValue::new_ptr(id));
                let path_str = vm.string_new(key.clone());
                vm.struct_set(entry_id, "path", BxValue::new_ptr(path_str));
                vm.struct_set(entry_id, "value", val);
                vm.array_push(results_id, BxValue::new_ptr(entry_id));
                if !scope_all {
                    break;
                }
            }
            let val = vm.struct_get(id, key);
            if !scope_all && vm.array_len(results_id) > 0 {
                break;
            }
            if let Some(nested_id) = val.as_gc_id() {
                if vm.is_struct_value(val) {
                    let rest_str = BxValue::new_ptr(vm.string_new(search_key.clone()));
                    let scope_str = BxValue::new_ptr(
                        vm.string_new(if scope_all { "all" } else { "one" }.to_string()),
                    );
                    let nested_args = vec![BxValue::new_ptr(nested_id), rest_str, scope_str];
                    let nested_result = struct_find_key_bif(vm, &nested_args)?;
                    if let Some(nested_arr_id) = nested_result.as_gc_id() {
                        let nested_len = vm.array_len(nested_arr_id);
                        for i in 0..nested_len {
                            let item = vm.array_get(nested_arr_id, i);
                            if let Some(item_id) = item.as_gc_id() {
                                if vm.is_struct_value(item) {
                                    let path = vm.struct_get(item_id, "path");
                                    let path_str = vm.to_string(path);
                                    let new_path = vm.string_new(format!("{}.{}", key, path_str));
                                    vm.struct_set(item_id, "path", BxValue::new_ptr(new_path));
                                    vm.struct_set(item_id, "owner", BxValue::new_ptr(nested_id));
                                }
                            }
                            vm.array_push(results_id, item);
                            if !scope_all {
                                break;
                            }
                        }
                    }
                }
            }
            if !scope_all && vm.array_len(results_id) > 0 {
                break;
            }
        }
    }
    Ok(BxValue::new_ptr(results_id))
}

// --- Date/Time BIFs ---

pub(super) fn parse_timezone_offset(tz: Option<&str>) -> Option<FixedOffset> {
    let tz = tz?.trim();
    let normalized = tz.to_ascii_lowercase();
    let named_offset = match normalized.as_str() {
        "america/new_york" => -4 * 3600,
        "america/chicago" => -5 * 3600,
        "america/los_angeles" => -8 * 3600,
        "europe/zurich" | "europe/berlin" => 1 * 3600,
        "europe/london" => 0,
        "asia/tokyo" => 9 * 3600,
        "australia/sydney" => 10 * 3600,
        "pst" => -8 * 3600,
        "mst" => -7 * 3600,
        "cst" => -6 * 3600,
        "est" => -5 * 3600,
        "us/hawaii" | "pacific/honolulu" => -10 * 3600,
        _ => 0,
    };
    if matches!(normalized.as_str(), "america/new_york" | "america/chicago" | "america/los_angeles" | "europe/zurich" | "europe/berlin" | "europe/london" | "asia/tokyo" | "australia/sydney" | "pst" | "mst" | "cst" | "est" | "us/hawaii" | "pacific/honolulu") {
        return FixedOffset::east_opt(named_offset);
    }
    if tz.is_empty()
        || tz.eq_ignore_ascii_case("utc")
        || tz.eq_ignore_ascii_case("gmt")
        || tz == "z"
    {
        return FixedOffset::east_opt(0);
    }

    let raw = tz
        .strip_prefix("UTC")
        .or_else(|| tz.strip_prefix("utc"))
        .or_else(|| tz.strip_prefix("GMT"))
        .or_else(|| tz.strip_prefix("gmt"))
        .unwrap_or(tz);
    let raw = raw.trim();
    if raw.is_empty() {
        return FixedOffset::east_opt(0);
    }

    let sign = match raw.chars().next()? {
        '+' => 1,
        '-' => -1,
        _ => return None,
    };
    let digits = &raw[1..];
    let digits = digits.replace(':', "");
    if digits.len() != 2 && digits.len() != 4 {
        return None;
    }
    let hours: i32 = digits[0..2].parse().ok()?;
    let mins: i32 = if digits.len() == 4 {
        digits[2..4].parse().ok()?
    } else {
        0
    };
    let total = sign * (hours * 3600 + mins * 60);
    FixedOffset::east_opt(total)
}

fn translate_datetime_format(fmt: &str) -> String {
    let mut out = String::new();
    let mut chars = fmt.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\'' {
            while let Some(next) = chars.next() {
                if next == '\'' {
                    break;
                }
                out.push(next);
            }
            continue;
        }

        if ch.is_ascii_alphabetic() {
            let mut count = 1usize;
            while chars.peek().copied() == Some(ch) {
                count += 1;
                chars.next();
            }
            let token = match (ch, count) {
                ('Y', 4) => "%Y",
                ('Y', 2) => "%y",
                ('y', 4) => "%Y",
                ('y', 2) => "%y",
                ('M', 4) => "%B",
                ('M', 3) => "%b",
                ('M', 2) => "%m",
                ('M', 1) => "%-m",
                ('d', 2) => "%d",
                ('d', 1) => "%-d",
                ('E', 4) => "%A",
                ('E', 3) => "%a",
                ('H', 2) => "%H",
                ('H', 1) => "%-H",
                ('h', 2) => "%I",
                ('h', 1) => "%-I",
                ('m', 2) => "%M",
                ('m', 1) => "%-M",
                ('s', 2) => "%S",
                ('s', 1) => "%-S",
                ('S', n) => {
                    if out.ends_with('.') {
                        out.pop();
                    }
                    out.push_str(&format!("%.{}f", n));
                    continue;
                }
                ('X', 1) => "%:z",
                ('X', 2) => "%:z",
                ('X', 3) => "%:z",
                ('Z', _) => "%z",
                ('v', _) => "%:z",
                ('a', _) => "%p",
                _ => {
                    for _ in 0..count {
                        out.push(ch);
                    }
                    continue;
                }
            };
            out.push_str(token);
        } else {
            out.push(ch);
        }
    }
    out
}

/// Canonical `ZoneOffset` id for an offset in seconds (`Z`, `+05:30`, `-08:00`).
fn zone_offset_id(total: i32) -> String {
    if total == 0 {
        return "Z".to_string();
    }
    let abs = total.abs();
    let mut id = format!("{}{:02}:{:02}", if total < 0 { '-' } else { '+' }, abs / 3600, (abs / 60) % 60);
    if abs % 60 != 0 {
        id.push_str(&format!(":{:02}", abs % 60));
    }
    id
}

/// Resolve a BoxLang timezone argument to the zone used for formatting an instant.
/// Offsets and `Z` become offset zones; names keep their id and give the offset and the short name
/// (`EST`, `EDT`) the zone has at `instant`.
pub(super) fn java_zone(tz: Option<&str>, instant: DateTime<Utc>) -> java_time_format::JavaZone {
    let Some(tz) = tz.map(str::trim).filter(|tz| !tz.is_empty()) else {
        return java_time_format::JavaZone::utc();
    };
    let zone = zone::Zone::resolve(tz);
    let offset = zone.as_ref().map_or(0, |zone| zone.offset_at(instant).local_minus_utc());
    if tz.eq_ignore_ascii_case("z") || tz.starts_with('+') || tz.starts_with('-') {
        return java_time_format::JavaZone { id: zone_offset_id(offset), region: false, offset_secs: offset, short_name: None };
    }
    let id = if tz.eq_ignore_ascii_case("utc") {
        "UTC".to_string()
    } else if tz.eq_ignore_ascii_case("gmt") {
        "GMT".to_string()
    } else {
        zone.as_ref().map_or_else(|| tz.to_string(), |zone| zone.id().to_string())
    };
    let short_name = zone.and_then(|zone| zone.short_name_at(instant));
    java_time_format::JavaZone { id, region: true, offset_secs: offset, short_name }
}

/// Format a value like BoxLang's `DateTimeFormat` BIF: Java `DateTimeFormatter` masks,
/// named masks, `epoch`/`epochms`, localized text.
pub(super) fn format_datetime(
    dt: DateTime<Utc>,
    mode: java_time_format::Mode,
    mask: Option<&str>,
    tz: Option<&str>,
    locale: Option<&str>,
) -> Result<String, String> {
    let zone = java_zone(tz, dt);
    let local = (dt + Duration::seconds(zone.offset_secs as i64)).naive_utc();
    let fields = java_time_format::ZonedFields { local, zone };
    java_time_format::format_mask(&fields, mode, mask, java_time_format::find_locale(locale))
}

fn parse_datetime_with_format(
    input: &str,
    format: &str,
    tz: Option<&str>,
) -> Result<DateTime<Utc>, String> {
    let mut chrono_format = translate_datetime_format(format);
    for digits in 1..=9 {
        chrono_format = chrono_format.replace(&format!("%.{}f", digits), "%.f");
    }
    let has_offset = chrono_format.contains("%:z") || chrono_format.contains("%z");
    if has_offset {
        let normalized = if input.ends_with('Z') {
            format!("{}+00:00", &input[..input.len().saturating_sub(1)])
        } else if input.len() >= 5 {
            let suffix = &input[input.len() - 5..];
            if (suffix.starts_with('+') || suffix.starts_with('-'))
                && suffix[1..].chars().all(|c| c.is_ascii_digit())
            {
                format!(
                    "{}{}:{}",
                    &input[..input.len() - 5],
                    &suffix[..3],
                    &suffix[3..5]
                )
            } else {
                input.to_string()
            }
        } else {
            input.to_string()
        };
        let parsed = DateTime::parse_from_str(&normalized, &chrono_format)
            .or_else(|_| DateTime::parse_from_str(input, &chrono_format))
            .map_err(|e| e.to_string())?;
        Ok(parsed.with_timezone(&Utc))
    } else if chrono_format.contains("%Y")
        || chrono_format.contains("%m")
        || chrono_format.contains("%d")
    {
        if let Ok(parsed) = NaiveDateTime::parse_from_str(input, &chrono_format) {
            Ok(local_to_utc(tz, parsed))
        } else if let Ok(parsed) = NaiveDate::parse_from_str(input, &chrono_format) {
            let naive = parsed.and_hms_opt(0, 0, 0).unwrap();
            Ok(local_to_utc(tz, naive))
        } else {
            Err(format!("Unable to parse date '{}'", input))
        }
    } else {
        Err(format!("Unsupported date format '{}'", format))
    }
}

fn parse_named_month_datetime(input: &str, tz: Option<&str>) -> Option<DateTime<Utc>> {
    let cleaned = input.replace(',', "");
    let parts: Vec<&str> = cleaned.split_whitespace().collect();
    let month_index = parts.iter().position(|part| month_from_name(part).is_some())?;
    let month = month_from_name(parts[month_index])?;
    let day = parts[..month_index]
        .iter()
        .rev()
        .find_map(|part| part.parse::<u32>().ok().filter(|day| (1..=31).contains(day)))
        .or_else(|| parts.get(month_index + 1)?.parse::<u32>().ok())?;
    let year = parts.iter().find_map(|part| part.parse::<i32>().ok().filter(|year| *year >= 1000))?;
    let time = parts.iter().find(|part| part.matches(':').count() >= 1).copied()?;
    let time = NaiveTime::parse_from_str(time, "%H:%M:%S")
        .or_else(|_| NaiveTime::parse_from_str(time, "%H:%M"))
        .ok()?;
    let timezone = parts.iter().find(|part| matches!(part.to_ascii_uppercase().as_str(), "UTC" | "GMT" | "CET" | "CEST" | "PST" | "PDT"));
    if timezone.is_none() && parts.iter().any(|part| part.to_ascii_uppercase().starts_with("GMT")) {
        return None;
    }
    let offset = match timezone.map(|value| value.to_ascii_uppercase()).as_deref() {
        Some("CET") => FixedOffset::east_opt(3600),
        Some("CEST") => FixedOffset::east_opt(7200),
        Some("PST") => FixedOffset::west_opt(8 * 3600),
        Some("PDT") => FixedOffset::west_opt(7 * 3600),
        Some("UTC") | Some("GMT") => FixedOffset::east_opt(0),
        _ => parse_timezone_offset(tz).or_else(|| FixedOffset::east_opt(0)),
    }?;
    let date = NaiveDate::from_ymd_opt(year, month, day)?;
    // A leading weekday has to be the weekday of the date: "Tue, 01 Jan 2024" is not a date, 1 January 2024 was a Monday.
    const WEEKDAYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];
    if let Some(first) = parts.first().map(|part| part.to_ascii_lowercase()) {
        if let Some(index) = WEEKDAYS.iter().position(|day_name| first.starts_with(day_name)) {
            if date.weekday().num_days_from_monday() as usize != index {
                return None;
            }
        }
    }
    let date = date.and_time(time);
    offset.from_local_datetime(&date).single().map(|value| value.with_timezone(&Utc))
}

/// The error for text that is not a date: `Can't cast [text] to a DateTime.`, BoxLang's wording.
fn date_cast_error(text: &str) -> String {
    format!("Can't cast [{}] to a DateTime.", text)
}

/// Last day of `month` in `year` (Gregorian), or `None` when `month` is not 1 to 12.
fn last_day_of_month(year: i32, month: u32) -> Option<u32> {
    let first = NaiveDate::from_ymd_opt(year, month, 1)?;
    let next = if month == 12 { NaiveDate::from_ymd_opt(year + 1, 1, 1)? } else { NaiveDate::from_ymd_opt(year, month + 1, 1)? };
    Some(next.signed_duration_since(first).num_days() as u32)
}

/// Month number for an English month name or its three letter abbreviation, in any case.
fn month_from_name(name: &str) -> Option<u32> {
    const NAMES: [&str; 12] = ["january", "february", "march", "april", "may", "june", "july", "august", "september", "october", "november", "december"];
    let lower = name.to_ascii_lowercase();
    NAMES.iter().position(|full| lower == *full || (lower.len() == 3 && full.starts_with(lower.as_str()))).map(|i| i as u32 + 1)
}

/// Rewrites date text the way BoxLang reads it, before it is parsed.
///
/// - Surrounding white space is dropped and a `{ts '...'}` or `{d '...'}` literal is unwrapped.
/// - A day past the end of its month is moved to the last day of that month (`2024-02-30` reads as
///   `2024-02-29`), for `yyyy-mm-dd`, `yyyy/mm/dd`, `m/d/yyyy`, `Mon d, yyyy` and `d Mon yyyy`. A day above 31
///   stays as it is, so the parser rejects it.
/// - A time of `24:00` becomes `00:00` and the second value of the pair is `true`: the caller adds one day.
///
/// Text that needs none of this comes back unchanged, so the result can be fed to the parser again.
fn normalize_date_text(input: &str) -> (String, bool) {
    use regex::Regex;
    use std::sync::OnceLock;
    static LITERAL: OnceLock<Regex> = OnceLock::new();
    static MIDNIGHT: OnceLock<Regex> = OnceLock::new();
    static YMD: OnceLock<Regex> = OnceLock::new();
    static MDY: OnceLock<Regex> = OnceLock::new();
    static NAMED_MDY: OnceLock<Regex> = OnceLock::new();
    static NAMED_DMY: OnceLock<Regex> = OnceLock::new();
    let literal = LITERAL.get_or_init(|| Regex::new(r"^\{\s*(?:ts|d)\s+'([^']*)'\s*\}$").unwrap());
    let midnight = MIDNIGHT.get_or_init(|| Regex::new(r"^((?:.*[ T])?)24:00(:00(?:\.0+)?)?((?:Z|[+-]\d{2}:?\d{2})?)$").unwrap());
    let ymd = YMD.get_or_init(|| Regex::new(r"^(\d{4})([-/])(\d{1,2})[-/](\d{1,2})(.*)$").unwrap());
    let mdy = MDY.get_or_init(|| Regex::new(r"^(\d{1,2})/(\d{1,2})/(\d{2}|\d{4})(.*)$").unwrap());
    let named_mdy = NAMED_MDY.get_or_init(|| Regex::new(r"^([A-Za-z]{3,9})\.? (\d{1,2}),? (\d{4})(.*)$").unwrap());
    let named_dmy = NAMED_DMY.get_or_init(|| Regex::new(r"^(\d{1,2}) ([A-Za-z]{3,9})\.? (\d{4})(.*)$").unwrap());

    let mut text = input.trim().to_string();
    if let Some(caps) = literal.captures(&text) {
        text = caps[1].trim().to_string();
    }
    let mut next_day = false;
    if let Some(caps) = midnight.captures(&text) {
        text = format!("{}00:00{}{}", &caps[1], caps.get(2).map_or("", |m| m.as_str()), &caps[3]);
        next_day = true;
    }
    // The last day of the month when `day` is past the end of it; `None` leaves the text alone.
    let clamp = |year: i32, month: u32, day: u32| -> Option<u32> {
        let last = last_day_of_month(year, month)?;
        (day > last && day <= 31).then_some(last)
    };
    let clamped = if let Some(c) = ymd.captures(&text) {
        let (year, month, day): (i32, u32, u32) = (c[1].parse().unwrap_or(0), c[3].parse().unwrap_or(0), c[4].parse().unwrap_or(0));
        clamp(year, month, day).map(|last| format!("{}{}{}{}{:02}{}", &c[1], &c[2], &c[3], &c[2], last, &c[5]))
    } else if let Some(c) = mdy.captures(&text) {
        let (first, second, mut year): (u32, u32, i32) = (c[1].parse().unwrap_or(0), c[2].parse().unwrap_or(0), c[3].parse().unwrap_or(0));
        if c[3].len() == 2 {
            year += 2000;
        }
        // "30/02/2024" can only be day first; written back as month, day, year for the parser.
        let (month, day) = if first > 12 && second <= 12 { (second, first) } else { (first, second) };
        let last = clamp(year, month, day).unwrap_or(day);
        (last != second || month != first).then(|| format!("{}/{}/{}{}", month, last, &c[3], &c[4]))
    } else if let Some(c) = named_mdy.captures(&text) {
        let (month, day, year): (u32, u32, i32) = (month_from_name(&c[1]).unwrap_or(0), c[2].parse().unwrap_or(0), c[3].parse().unwrap_or(0));
        clamp(year, month, day).map(|last| format!("{} {}, {}{}", &c[1], last, &c[3], &c[4]))
    } else if let Some(c) = named_dmy.captures(&text) {
        let (day, month, year): (u32, u32, i32) = (c[1].parse().unwrap_or(0), month_from_name(&c[2]).unwrap_or(0), c[3].parse().unwrap_or(0));
        clamp(year, month, day).map(|last| format!("{} {} {}{}", last, &c[2], &c[3], &c[4]))
    } else {
        None
    };
    (clamped.unwrap_or(text), next_day)
}

pub(super) fn parse_datetime_input(
    input: &str,
    format: Option<&str>,
    tz: Option<&str>,
) -> Result<DateTime<Utc>, String> {
    if let Some(format) = format {
        if let Some(parsed) = parse_named_month_datetime(input, tz) {
            return Ok(parsed);
        }
        if format.contains('S') && format.contains('X') {
            return parse_datetime_input(input, None, tz);
        }
        return parse_datetime_with_format(input, format, tz);
    }

    let (normalized, next_day) = normalize_date_text(input);
    if next_day || normalized != input {
        let parsed = parse_datetime_input(&normalized, None, tz).map_err(|_| date_cast_error(input))?;
        return Ok(if next_day { parsed + Duration::days(1) } else { parsed });
    }
    let parsed = parse_datetime_text(input, tz)?;
    // BoxLang has no year 0.
    if parsed.year() < 1 {
        return Err(date_cast_error(input));
    }
    Ok(parsed)
}

/// Parses date text that [`normalize_date_text`] has already settled, with no explicit format.
///
/// # Errors
/// Returns an error when no supported date, date and time, or time layout matches.
fn parse_datetime_text(input: &str, tz: Option<&str>) -> Result<DateTime<Utc>, String> {
    if let Some(parsed) = parse_named_month_datetime(input, tz) {
        return Ok(parsed);
    }

    if let Some(paren) = input.find(" (") {
        let value = &input[..paren];
        let parts: Vec<&str> = value.split_whitespace().collect();
        if parts.len() == 6 && parts[4].contains(':') && parts[5].starts_with("GMT") {
            let date = NaiveDate::parse_from_str(&format!("{} {} {}", parts[1], parts[2], parts[3]), "%b %d %Y");
            let time = NaiveTime::parse_from_str(parts[4], "%H:%M:%S");
            if let (Ok(date), Ok(time), Some(offset)) = (date, time, parse_timezone_offset(Some(parts[5]))) {
                return Ok(offset
                    .from_local_datetime(&date.and_time(time))
                    .single()
                    .ok_or_else(|| date_cast_error(input))?
                    .with_timezone(&Utc));
            }
        }
    }

    if let Ok(parsed) = DateTime::parse_from_rfc3339(input) {
        return Ok(parsed.with_timezone(&Utc));
    }

    let normalized = if input.ends_with('Z') {
        format!("{}+00:00", &input[..input.len().saturating_sub(1)])
    } else if input.len() >= 5 {
        let suffix = &input[input.len() - 5..];
        if (suffix.starts_with('+') || suffix.starts_with('-'))
            && suffix[1..].chars().all(|c| c.is_ascii_digit())
        {
            format!(
                "{}{}:{}",
                &input[..input.len() - 5],
                &suffix[..3],
                &suffix[3..5]
            )
        } else {
            input.to_string()
        }
    } else {
        input.to_string()
    };
    if let Ok(parsed) = DateTime::parse_from_rfc3339(&normalized) {
        return Ok(parsed.with_timezone(&Utc));
    }

    // Signed years outside 0000-9999, as written for datetime values (e.g. "+10000-01-01T00:00:00Z").
    // Only the UTC form is handled here; unzoned input falls through to the timezone-aware parsing.
    if input.starts_with(['+', '-']) && input.ends_with('Z') {
        if let Ok(parsed) = NaiveDateTime::parse_from_str(input.trim_end_matches('Z'), "%Y-%m-%dT%H:%M:%S%.f") {
            return Ok(Utc.from_utc_datetime(&parsed));
        }
    }

    let naive_patterns = [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%dT%H:%M",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%d %H:%M",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%d",
        "%Y.%m.%d",
        "%d.%m.%Y",
        "%Y/%m/%d",
        "%m/%d/%Y",
        "%b %d, %Y %H:%M:%S",
        "%B %d, %Y %H:%M:%S",
        "%b %d %Y %H:%M",
        "%B %d %Y %H:%M",
        "%B, %d %Y",
        "%b, %d %Y",
        "%B %d %Y",
        "%b %d %Y",
        "%B %d, %Y",
        "%b %d, %Y",
        "%d %B %Y",
        "%d %b %Y",
    ];
    let meridian_patterns = [
        "%Y-%m-%d %I:%M:%S %p",
        "%b-%d-%Y %I:%M%p",
        "%m/%d/%Y %I:%M %p",
        "%b %d, %Y %I:%M %p",
        "%B %d, %Y %I:%M %p",
        "%b %d, %Y %I:%M:%S %p",
        "%B %d, %Y %I:%M:%S %p",
    ];
    let lower_input = input.to_ascii_lowercase();
    if lower_input.ends_with(" am") || lower_input.ends_with(" pm") || lower_input.ends_with("am") || lower_input.ends_with("pm") {
        let is_pm = lower_input.ends_with("pm") || lower_input.ends_with(" pm");
        let core = input[..input.len() - if input.ends_with(' ') { 3 } else { 2 }].trim();
        let parts: Vec<&str> = core.split_whitespace().collect();
        if parts.len() == 2 {
            let date = if parts[0].contains('/') {
                let values: Vec<&str> = parts[0].split('/').collect();
                if values.len() == 3 {
                    values[0].parse::<u32>().ok().and_then(|month| values[1].parse::<u32>().ok().and_then(|day| values[2].parse::<i32>().ok().and_then(|year| NaiveDate::from_ymd_opt(year, month, day))))
                } else {
                    None
                }
            } else {
                NaiveDate::parse_from_str(parts[0], "%Y-%m-%d")
                    .or_else(|_| NaiveDate::parse_from_str(parts[0], "%b-%d-%Y"))
                    .ok()
            };
            let time_parts: Vec<&str> = parts[1].split(':').collect();
            if let (Some(date), Some(hour), Some(minute)) = (date, time_parts.first().and_then(|v| v.parse::<u32>().ok()), time_parts.get(1).and_then(|v| v.parse::<u32>().ok())) {
                let hour = if is_pm { if hour == 12 { 12 } else { hour + 12 } } else if hour == 12 { 0 } else { hour };
                if let Some(naive) = date.and_hms_opt(hour, minute, 0) {
                    return Ok(local_to_utc(tz, naive));
                }
            }
        }
    }
    for pattern in meridian_patterns {
        let parsed = NaiveDateTime::parse_from_str(input, pattern)
            .or_else(|_| NaiveDateTime::parse_from_str(&input.to_ascii_uppercase(), pattern));
        if let Ok(parsed) = parsed {
            return Ok(local_to_utc(tz, parsed));
        }
    }
    // "12/2025" is a two digit month and a four digit year: the first of that month. "1/2025" and "12/25" are not dates.
    if let Some((month, year)) = input
        .split_once('/')
        .filter(|(month, year)| month.len() == 2 && year.len() == 4)
        .and_then(|(month, year)| Some((month.parse::<u32>().ok()?, year.parse::<i32>().ok()?)))
    {
        let date = NaiveDate::from_ymd_opt(year, month, 1).ok_or_else(|| date_cast_error(input))?.and_hms_opt(0, 0, 0).unwrap();
        return Ok(local_to_utc(tz, date));
    }
    // A time is two digit minutes (`1:5` is not one) with optional seconds.
    let clock_shape = input.split(':').skip(1).all(|part| part.len() >= 2 && part.chars().take(2).all(|c| c.is_ascii_digit()));
    for pattern in ["%H:%M:%S%.f", "%H:%M:%S", "%H:%M"] {
        if !clock_shape {
            break;
        }
        if let Ok(parsed) = NaiveTime::parse_from_str(input, pattern) {
            let date = NaiveDate::from_ymd_opt(1970, 1, 1).unwrap().and_time(parsed);
            return Ok(local_to_utc(tz, date));
        }
    }
    for pattern in naive_patterns {
        // chrono lets a space in a pattern match nothing, so "Mar 2024" would read as March 20, year 24.
        if input.split_whitespace().count() < pattern.split_whitespace().count() {
            continue;
        }
        if let Ok(parsed) = NaiveDateTime::parse_from_str(input, pattern) {
            return Ok(local_to_utc(tz, parsed));
        }
        if let Ok(parsed) = NaiveDate::parse_from_str(input, pattern) {
            return Ok(local_to_utc(tz, parsed.and_hms_opt(0, 0, 0).unwrap()));
        }
    }

    Err(date_cast_error(input))
}

/// The default time zone of the program (`setTimezone()` or the `timezone` setting of its `Application.bx`).
pub(super) fn default_timezone(vm: &dyn BxVM) -> Option<String> {
    vm.resolve_variable_path("__default_timezone").filter(|value| !value.is_null()).map(|value| vm.to_string(value))
}

/// The instant at which the clocks of the zone `tz` show `local`: `local` as UTC when there is no zone or it is
/// unknown. A time the clocks of the zone skip or repeat is resolved as `java.time` does.
pub(super) fn local_to_utc(tz: Option<&str>, local: NaiveDateTime) -> DateTime<Utc> {
    match tz.and_then(zone::Zone::resolve) {
        Some(zone) => zone.local_to_utc(local),
        None => local.and_utc(),
    }
}

pub(super) fn datetime_from_parts(
    year: i32,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
    millis: u32,
    tz: Option<&str>,
) -> Result<DateTime<Utc>, String> {
    let date = NaiveDate::from_ymd_opt(year, month, day)
        .ok_or_else(|| format!("Invalid date {}-{}-{}", year, month, day))?;
    let naive = date
        .and_hms_milli_opt(hour, minute, second, millis)
        .ok_or_else(|| "Invalid time components".to_string())?;
    Ok(local_to_utc(tz, naive))
}

fn parse_date_value(vm: &dyn BxVM, value: BxValue) -> Result<DateTime<Utc>, String> {
    if value.is_number() || value.is_int() {
        let epoch = Utc
            .timestamp_millis_opt(0)
            .single()
            .ok_or_else(|| "Invalid epoch".to_string())?;
        return Ok(epoch + Duration::milliseconds((value.as_number() * 86_400_000.0).round() as i64));
    }
    parse_datetime_input(&vm.to_string(value), None, None)
}

pub(super) fn add_months(dt: DateTime<Utc>, months: i32) -> DateTime<Utc> {
    let total_months = dt.year() * 12 + (dt.month() as i32 - 1) + months;
    let new_year = total_months.div_euclid(12);
    let new_month = total_months.rem_euclid(12) + 1;
    let last_day = match new_month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            let leap = (new_year % 4 == 0 && new_year % 100 != 0) || (new_year % 400 == 0);
            if leap { 29 } else { 28 }
        }
        _ => 30,
    };
    let day = dt.day().min(last_day);
    let naive = NaiveDate::from_ymd_opt(new_year, new_month as u32, day)
        .unwrap()
        .and_hms_milli_opt(
            dt.hour(),
            dt.minute(),
            dt.second(),
            dt.timestamp_subsec_millis(),
        )
        .unwrap();
    Utc.from_utc_datetime(&naive)
}

fn add_weekdays(mut dt: DateTime<Utc>, amount: f64) -> DateTime<Utc> {
    let mut remaining = amount.round() as i64;
    let step = if remaining < 0 { -1 } else { 1 };
    while remaining != 0 {
        dt += Duration::days(step);
        if !matches!(dt.weekday(), chrono::Weekday::Sat | chrono::Weekday::Sun) {
            remaining -= step;
        }
    }
    dt
}

fn date_diff_months(a: DateTime<Utc>, b: DateTime<Utc>) -> i64 {
    let a_total = a.year() as i64 * 12 + a.month() as i64 - 1;
    let b_total = b.year() as i64 * 12 + b.month() as i64 - 1;
    let mut months = a_total - b_total;
    let adjusted = add_months(b, months as i32);
    if months > 0 && adjusted > a {
        months -= 1;
    } else if months < 0 && adjusted < a {
        months += 1;
    }
    months
}

fn date_diff_weekdays(left: DateTime<Utc>, right: DateTime<Utc>) -> i64 {
    let (start, end, sign) = if right <= left {
        (right.date_naive(), left.date_naive(), -1)
    } else {
        (left.date_naive(), right.date_naive(), 1)
    };
    let mut current = start;
    let mut weekdays = 0;
    while current < end {
        if !matches!(current.weekday(), chrono::Weekday::Sat | chrono::Weekday::Sun) {
            weekdays += 1;
        }
        current += chrono::Duration::days(1);
    }
    sign * weekdays
}

fn now(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let now = Utc::now();
    if let Some(timezone) = args.first().map(|value| vm.to_string(*value)) {
        // As on the JVM, an unknown zone is not an error: the date is in UTC.
        return Ok(BxValue::new_ptr(vm.datetime_new_with_timezone(now, &timezone)));
    }
    Ok(BxValue::new_ptr(vm.datetime_new(now)))
}

/// `CreateDateTime.java`: every argument is optional (year 0, month 1, day 1, time 0, then timezone);
/// no arguments means now. `createDate` is the same BIF in BoxLang.
fn create_date_time(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return now(vm, &[]);
    }
    let int_arg = |index: usize, default: i64| -> i64 {
        args.get(index)
            .filter(|v| !v.is_null())
            .map(|v| v.as_number().trunc() as i64)
            .unwrap_or(default)
    };
    let year = int_arg(0, 0);
    let month = int_arg(1, 1);
    let day = int_arg(2, 1);
    if year == 0 {
        return Err("The year argument passed to this method must be greater than zero".to_string());
    }
    if month == 0 {
        return Err("The month argument passed to this method must be greater than zero".to_string());
    }
    if day == 0 {
        return Err("The day argument passed to this method must be greater than zero".to_string());
    }
    // The fields are the clock of the zone asked for, else of the default zone (`setTimezone()`, `this.timezone`).
    // As on the JVM, the date then lives in the default zone, whichever zone the fields were read in.
    let default_zone = default_timezone(vm);
    let tz = args.get(7).filter(|v| !v.is_null()).map(|v| vm.to_string(*v)).or_else(|| default_zone.clone());
    let dt = datetime_from_parts(
        year as i32,
        month as u32,
        day as u32,
        int_arg(3, 0) as u32,
        int_arg(4, 0) as u32,
        int_arg(5, 0) as u32,
        int_arg(6, 0) as u32,
        tz.as_deref(),
    )?;
    Ok(BxValue::new_ptr(match default_zone.as_deref() {
        Some(zone) => vm.datetime_new_with_timezone(dt, zone),
        None => vm.datetime_new(dt),
    }))
}

fn date_add(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 3 {
        return Err("dateAdd() expects 3 arguments".to_string());
    }
    let is_member = args[0].as_gc_id().is_some() && !vm.is_string_value(args[0]);
    let (datepart, number, value) = if is_member {
        (vm.to_string(args[1]), args[2].as_number(), args[0])
    } else {
        (vm.to_string(args[0]), args[1].as_number(), args[2])
    };
    let dt = parse_date_value(vm, value)?;
    let result = match datepart.trim().to_ascii_lowercase().as_str() {
        "yyyy" | "yy" | "year" | "years" => add_months(dt, (number.round() as i32) * 12),
        "m" | "month" | "months" => add_months(dt, number.round() as i32),
        "ww" | "week" | "weeks" => dt + Duration::days((number * 7.0).round() as i64),
        "w" => add_weekdays(dt, number),
        "d" | "day" | "days" => dt + Duration::days(number.round() as i64),
        "h" | "hour" | "hours" => dt + Duration::hours(number.round() as i64),
        "n" | "minute" | "minutes" => dt + Duration::minutes(number.round() as i64),
        "l" | "millisecond" | "milliseconds" => dt + Duration::milliseconds(number.round() as i64),
        "s" | "second" | "seconds" => dt + Duration::seconds(number.round() as i64),
        _ => return Err(format!("Unsupported date part '{}'", datepart)),
    };
    Ok(BxValue::new_ptr(vm.datetime_new(result)))
}

fn date_diff(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 3 {
        return Err("dateDiff() expects 3 arguments".to_string());
    }
    let is_member = args[0].as_gc_id().is_some() && !vm.is_string_value(args[0]);
    let (datepart, left, right) = if is_member {
        (vm.to_string(args[1]), args[0], args[2])
    } else {
        (vm.to_string(args[0]), args[1], args[2])
    };
    let left_dt = parse_date_value(vm, left)?;
    let right_dt = parse_date_value(vm, right)?;
    let diff = match datepart.trim().to_ascii_lowercase().as_str() {
        "yyyy" | "yy" | "year" | "years" => (-date_diff_months(left_dt, right_dt) / 12) as f64,
        "m" | "month" | "months" => -date_diff_months(left_dt, right_dt) as f64,
        "ww" | "w" | "week" | "weeks" => {
            (right_dt.signed_duration_since(left_dt).num_days() / 7) as f64
        }
        "wd" | "weekday" | "weekdays" => date_diff_weekdays(left_dt, right_dt) as f64,
        "d" | "day" | "days" => right_dt.signed_duration_since(left_dt).num_days() as f64,
        "h" | "hour" | "hours" => right_dt.signed_duration_since(left_dt).num_hours() as f64,
        "n" | "minute" | "minutes" => right_dt.signed_duration_since(left_dt).num_minutes() as f64,
        "s" | "second" | "seconds" => right_dt.signed_duration_since(left_dt).num_seconds() as f64,
        "l" | "millisecond" | "milliseconds" => right_dt.signed_duration_since(left_dt).num_milliseconds() as f64,
        _ => return Err(format!("Unsupported date part '{}'", datepart)),
    };
    Ok(BxValue::new_number(diff))
}

fn to_epoch_millis(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let value = args.first().copied().ok_or_else(|| "toEpochMillis() expects a date".to_string())?;
    let dt = parse_datetime_input(&vm.to_string(value), None, None)?;
    Ok(BxValue::new_number(dt.timestamp_millis() as f64))
}

fn time_format_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    java_format_bif(vm, args, java_time_format::Mode::Time, "timeFormat")
}

fn offset_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let date = args.first().copied().unwrap_or_else(|| BxValue::new_ptr(vm.string_new("1970-01-01T00:00:00Z".to_string())));
    let timezone = args.get(1).copied();
    let mut forwarded = vec![BxValue::new_ptr(vm.string_new("offset".to_string())), date];
    if let Some(timezone) = timezone {
        forwarded.push(timezone);
    }
    math_datetime::time_units(vm, &forwarded)
}

fn get_timezone_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let date = args.first().copied().unwrap_or_else(|| BxValue::new_ptr(vm.string_new("1970-01-01T00:00:00Z".to_string())));
    let mut forwarded = vec![BxValue::new_ptr(vm.string_new("gettimezone".to_string())), date];
    if let Some(timezone) = args.get(1).copied() {
        forwarded.push(timezone);
    }
    math_datetime::time_units(vm, &forwarded)
}

fn get_numeric_date_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let date = args.first().copied().ok_or_else(|| "getNumericDate() expects a date".to_string())?;
    let forwarded = [BxValue::new_ptr(vm.string_new("getnumericdate".to_string())), date];
    math_datetime::time_units(vm, &forwarded)
}

fn get_time_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let date = args.first().copied().ok_or_else(|| "getTime() expects a date".to_string())?;
    let forwarded = [BxValue::new_ptr(vm.string_new("gettime".to_string())), date];
    math_datetime::time_units(vm, &forwarded)
}

fn date_format_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    java_format_bif(vm, args, java_time_format::Mode::Date, "dateFormat")
}

fn date_time_format_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    java_format_bif(vm, args, java_time_format::Mode::DateTime, "dateTimeFormat")
}

fn java_format_bif(vm: &mut dyn BxVM, args: &[BxValue], mode: java_time_format::Mode, name: &str) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err(format!("{}() expects at least 1 argument", name));
    }
    let value = args[0];
    let mask = args.get(1).filter(|v| !v.is_null()).map(|v| vm.to_string(*v));
    // The date is shown in the zone asked for, else in the zone it carries (`now( "UTC" )`, `dateConvert()`), else in
    // the default zone. BoxLang's own tests (`NowTest`, `DateConvertTest`) rely on the zone a date carries.
    let tz = args
        .get(2)
        .filter(|v| !v.is_null())
        .map(|v| vm.to_string(*v))
        .or_else(|| vm.datetime_timezone(value))
        .or_else(|| default_timezone(vm));
    let locale = args
        .get(3)
        .filter(|v| !v.is_null())
        .map(|v| vm.to_string(*v))
        .or_else(|| vm.resolve_variable_path("__default_locale").map(|v| vm.to_string(v)));
    let text = vm.to_string(value);
    let dt = parse_datetime_input(&text, None, None).map_err(|_| format!("Can't cast [{}] to a DateTime.", text))?;
    let formatted = format_datetime(dt, mode, mask.as_deref(), tz.as_deref(), locale.as_deref())?;
    Ok(BxValue::new_ptr(vm.string_new(formatted)))
}

fn parse_date_time_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("parseDateTime() expects at least 1 argument".to_string());
    }
    let value = vm.to_string(args[0]);
    let format = args.get(1).filter(|v| !v.is_null()).map(|v| vm.to_string(*v));
    let tz = args
        .get(2)
        .filter(|v| !v.is_null())
        .map(|v| vm.to_string(*v))
        .or_else(|| vm.resolve_variable_path("__default_timezone").map(|v| vm.to_string(v)));
    let locale = args
        .get(3)
        .filter(|v| !v.is_null())
        .map(|v| vm.to_string(*v))
        .or_else(|| vm.resolve_variable_path("__default_locale").map(|v| vm.to_string(v)))
        .unwrap_or_else(|| "en_US".to_string());
    let locale_lower = locale.to_ascii_lowercase();
    let dt = if format.is_none() && locale_lower.starts_with("es") && value.to_ascii_lowercase().contains(" de ") {
        let words: Vec<&str> = value.split_whitespace().collect();
        let month_names = ["enero", "febrero", "marzo", "abril", "mayo", "junio", "julio", "agosto", "septiembre", "octubre", "noviembre", "diciembre"];
        let month = words
            .get(2)
            .and_then(|name| month_names.iter().position(|month| month.eq_ignore_ascii_case(name)))
            .map(|month| month as u32 + 1)
            .ok_or_else(|| date_cast_error(&value))?;
        let day = words.first().and_then(|value| value.parse::<u32>().ok()).ok_or_else(|| date_cast_error(&value))?;
        let year = words.last().and_then(|value| value.parse::<i32>().ok()).ok_or_else(|| date_cast_error(&value))?;
        datetime_from_parts(year, month, day, 0, 0, 0, 0, tz.as_deref())?
    } else if format.is_none() && locale_lower.starts_with("zh") && value.contains('年') {
        let parts: Vec<&str> = value.split(['年', '月', '日']).filter(|part| !part.is_empty()).collect();
        if parts.len() != 3 {
            return Err(date_cast_error(&value));
        }
        let year = parts[0].parse::<i32>().map_err(|_| date_cast_error(&value))?;
        let month = parts[1].parse::<u32>().map_err(|_| date_cast_error(&value))?;
        let day = parts[2].parse::<u32>().map_err(|_| date_cast_error(&value))?;
        datetime_from_parts(year, month, day, 0, 0, 0, 0, tz.as_deref())?
    } else if format.is_none() && value.matches('/').count() == 2 && (locale_lower.starts_with("en_au") || locale_lower.starts_with("en_gb")) {
        let parts: Vec<&str> = value.split('/').collect();
        let day = parts[0].trim().parse::<u32>().map_err(|_| date_cast_error(&value))?;
        let month = parts[1].trim().parse::<u32>().map_err(|_| date_cast_error(&value))?;
        let year = parts[2].trim().parse::<i32>().map_err(|_| date_cast_error(&value))?;
        datetime_from_parts(year, month, day, 0, 0, 0, 0, tz.as_deref())?
    } else {
        parse_datetime_input(&value, format.as_deref(), tz.as_deref())?
    };
    let object_timezone = args
        .get(2)
        .filter(|v| !v.is_null())
        .map(|v| vm.to_string(*v))
        .or_else(|| {
            value.find(" GMT").and_then(|start| {
                value[start + 1..]
                    .split_whitespace()
                    .next()
                    .map(str::to_string)
            })
        });
    let id = if let Some(timezone) = object_timezone {
        vm.datetime_new_with_timezone(dt, &timezone)
    } else {
        vm.datetime_new(dt)
    };
    Ok(BxValue::new_ptr(id))
}

/// The start of the monotonic timer that `getTickCount( "nano" )` reads, fixed by its first call.
static NANO_TICK_ORIGIN: OnceLock<Instant> = OnceLock::new();

/// `getTickCount( [unit] )`: the current time in `milli` (the default, epoch milliseconds), `second` (epoch
/// seconds) or `nano` (a monotonic timer in nanoseconds with an arbitrary origin, like Java's `System.nanoTime()`).
/// The unit ignores case and surrounding spaces, as in BoxLang.
///
/// # Errors
///
/// Fails when the unit is not `nano`, `milli` or `second`.
fn get_tick_count(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let unit = args.first().map_or_else(|| "milli".to_string(), |unit| vm.to_string(*unit)).trim().to_lowercase();
    let since_the_epoch = || SystemTime::now().duration_since(UNIX_EPOCH).expect("Time went backwards");
    match unit.as_str() {
        "nano" => {
            let origin = *NANO_TICK_ORIGIN.get_or_init(Instant::now);
            Ok(BxValue::new_integer(origin.elapsed().as_nanos() as i64))
        }
        "milli" => Ok(BxValue::new_integer(since_the_epoch().as_millis() as i64)),
        "second" => Ok(BxValue::new_integer(since_the_epoch().as_secs() as i64)),
        _ => Err(format!("Invalid unit [{}] for getTickCount(). Valid units are: nano, milli, second.", unit)),
    }
}

fn sleep(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 1 {
        return Err("sleep() expects exactly 1 argument".to_string());
    }
    if args[0].is_number() {
        vm.sleep(args[0].as_number() as u64);
        watcher::poll_watchers(vm);
        Ok(BxValue::new_null())
    } else {
        Err("sleep() expects a number (milliseconds)".to_string())
    }
}

fn bx_yield(vm: &mut dyn BxVM, _args: &[BxValue]) -> Result<BxValue, String> {
    vm.yield_fiber();
    Ok(BxValue::new_null())
}

pub(crate) fn jni_class_reference(vm: &mut dyn BxVM, name: &str) -> Result<BxValue, String> {
    jni::create_java_class(vm, name)
}

fn resolve_class(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() != 1 || !vm.is_string_value(args[0]) { return Err("Class resolution requires a class name".into()); }
    vm.resolve_class_reference(&vm.to_string(args[0]))
}

/// Constructs a class by its runtime name. The compiler supplies parallel value/name arrays.
fn construct_box_class(vm: &mut dyn BxVM, values: &[BxValue]) -> Result<BxValue, String> {
    if values.len() != 3 || !vm.is_string_value(values[0]) || !vm.is_array_value(values[1]) || !vm.is_array_value(values[2]) {
        return Err("Class construction requires a name, arguments and argument names".into());
    }
    let class = vm.to_string(values[0]);
    let args_id = values[1].as_gc_id().unwrap();
    let names_id = values[2].as_gc_id().unwrap();
    if vm.array_len(args_id) != vm.array_len(names_id) { return Err("Class argument names must match arguments".into()); }
    let args = (0..vm.array_len(args_id)).map(|index| vm.array_get(args_id, index)).collect();
    let names: Vec<_> = (0..vm.array_len(names_id)).map(|index| vm.to_string(vm.array_get(names_id, index))).collect();
    let named = names.iter().any(|name| !name.is_empty());
    vm.construct_box_class(&class, args, named.then_some(names))
}

fn create_object(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("createObject() expects at least 2 arguments: (type, class)".to_string());
    }
    let obj_type = vm.to_string(args[0]).to_lowercase();
    let class_name = vm.to_string(args[1]);

    match obj_type.as_str() {
        "java" => {
            if args.len() != 2 { return Err("Java class paths, JARs and class loaders are not supported".into()); }
            vm.resolve_class_reference(&format!("java:{class_name}"))
        }
        "rust" => vm.construct_native_class(&class_name, &args[2..]),
        "native" => Err("Use 'rust' type for native objects".to_string()),
        _ => Err(format!("Unknown object type: {}", obj_type)),
    }
}

fn is_null_bif(_vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Ok(BxValue::new_bool(true));
    }
    Ok(BxValue::new_bool(args[0].is_null()))
}

fn null_value_bif(_vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if !args.is_empty() {
        return Err("nullValue() expects no arguments".to_string());
    }
    Ok(BxValue::new_null())
}

fn is_array_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Ok(BxValue::new_bool(false));
    }
    let is_array = vm.is_array_value(args[0]);
    if !is_array || args.len() < 2 {
        return Ok(BxValue::new_bool(is_array));
    }
    let dimension = vm.to_string(args[1]).parse::<usize>().unwrap_or(0);
    if let Some(id) = args[0].as_gc_id() {
        let key = (vm as *mut dyn BxVM as *mut () as usize, id);
        if let Some(declared) = ARRAY_DIMENSIONS
            .get_or_init(|| Mutex::new(HashMap::new()))
            .lock()
            .map_err(|_| "Array dimension metadata lock poisoned".to_string())?
            .get(&key)
            .copied()
        {
            return Ok(BxValue::new_bool(dimension == declared));
        }
    }
    Ok(BxValue::new_bool(dimension > 0 && array_depth(vm, args[0]) == dimension))
}

fn array_depth(vm: &dyn BxVM, value: BxValue) -> usize {
    if !vm.is_array_value(value) {
        return 0;
    }
    let Some(id) = value.as_gc_id() else {
        return 0;
    };
    if vm.array_len(id) == 0 {
        return 1;
    }
    1 + array_depth(vm, vm.array_get(id, 0))
}

pub(crate) fn is_struct_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Ok(BxValue::new_bool(false));
    }
    Ok(BxValue::new_bool(vm.is_struct_value(args[0])))
}

fn is_boolean_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Ok(BxValue::new_bool(false));
    }
    let value = args[0];
    let is_bool = value.is_bool()
        || value.is_number()
        || matches!(
            vm.to_string(value).to_ascii_lowercase().as_str(),
            "true" | "false" | "yes" | "no" | "1" | "0"
        );
    Ok(BxValue::new_bool(is_bool))
}

fn is_string_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Ok(BxValue::new_bool(false));
    }
    Ok(BxValue::new_bool(vm.is_string_value(args[0])))
}

fn is_date_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Ok(BxValue::new_bool(false));
    }
    let value = args[0];
    let is_date = vm
        .type_name_from_value(value)
        .map(|name| name.eq_ignore_ascii_case("datetime"))
        .unwrap_or(false)
        || parse_datetime_input(&vm.to_string(value), None, None).is_ok();
    Ok(BxValue::new_bool(is_date))
}

fn is_object_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Ok(BxValue::new_bool(false));
    }
    let value = args[0];
    #[cfg(not(target_arch = "wasm32"))]
    let is_query = value
        .as_gc_id()
        .is_some_and(|id| vm.native_object_query_row_count(id).is_some());
    #[cfg(target_arch = "wasm32")]
    let is_query = false;
    let is_object = if value.is_null()
        || value.is_bool()
        || value.is_number()
        || vm.is_string_value(value)
        || vm.is_array_value(value)
        || vm.is_struct_value(value)
        || vm.is_bytes(value)
        || is_query
    {
        false
    } else if let Some(type_name) = vm.type_name_from_value(value) {
        !matches!(
            type_name.to_ascii_lowercase().as_str(),
            "datetime" | "query" | "range"
        )
    } else {
        value.as_gc_id().is_some()
    };
    Ok(BxValue::new_bool(is_object))
}

fn is_instance_of_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Ok(BxValue::new_bool(false));
    }
    let type_name = vm.to_string(args[1]);
    Ok(BxValue::new_bool(vm.value_matches_type_name(args[0], &type_name)))
}

fn is_numeric_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Ok(BxValue::new_bool(false));
    }
    let val = &args[0];
    if val.is_number() {
        return Ok(BxValue::new_bool(true));
    }
    if val.is_null() {
        return Ok(BxValue::new_bool(false));
    }
    let mut s = vm.to_string(*val).trim().to_string();
    if let Some(locale) = args.get(1).map(|value| vm.to_string(*value).to_ascii_lowercase()) {
        let comma_decimal = [
            "de_", "fr_", "it_", "es_", "pt_", "da_", "nl_", "el_", "tr_", "ru_", "pl_",
            "cs_", "hu_",
        ]
        .iter()
        .any(|prefix| locale.starts_with(prefix));
        s = s.replace('\u{00a0}', "").replace(' ', "");
        if comma_decimal {
            s = s.replace('.', "").replace(',', ".");
        } else {
            s = s.replace(',', "");
        }
    }
    let is_num = s.parse::<f64>().is_ok() || s.parse::<i64>().is_ok();
    Ok(BxValue::new_bool(is_num))
}

fn is_simple_value_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Ok(BxValue::new_bool(false));
    }
    let val = &args[0];
    let is_simple = val.is_number()
        || val.is_bool()
        || vm.is_string_value(*val)
        || vm
            .type_name_from_value(*val)
            .map(|name| name.eq_ignore_ascii_case("datetime"))
            .unwrap_or(false);
    Ok(BxValue::new_bool(is_simple))
}

fn js_string_format_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("jsStringFormat() expects at least 1 argument".to_string());
    }
    let input = vm.to_string(args[0]);
    let mut result = String::with_capacity(input.len() + 10);
    for c in input.chars() {
        match c {
            '\\' => result.push_str("\\\\"),
            '\n' => result.push_str("\\n"),
            '\r' => result.push_str("\\r"),
            '\x0c' => result.push_str("\\f"),
            '\t' => result.push_str("\\t"),
            '"' => result.push_str("\\\""),
            '\'' => result.push_str("\\'"),
            _ => result.push(c),
        }
    }
    Ok(BxValue::new_ptr(vm.string_new(result)))
}

fn l_justify_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("lJustify() expects exactly 2 arguments".to_string());
    }
    let input = vm.to_string(args[0]);
    let length = args[1].as_number() as usize;
    if length == 0 {
        return Err("lJustify() length must be greater than 0".to_string());
    }
    let input_len = input.chars().count();
    if input_len >= length {
        return Ok(BxValue::new_ptr(vm.string_new(input)));
    }
    let padding = length - input_len;
    let mut result = String::with_capacity(length);
    result.push_str(&input);
    for _ in 0..padding {
        result.push(' ');
    }
    Ok(BxValue::new_ptr(vm.string_new(result)))
}

fn r_justify_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("rJustify() expects exactly 2 arguments".to_string());
    }
    let input = vm.to_string(args[0]);
    let length = args[1].as_number() as usize;
    if length == 0 {
        return Err("rJustify() length must be greater than 0".to_string());
    }
    let input_len = input.chars().count();
    if input_len >= length {
        return Ok(BxValue::new_ptr(vm.string_new(input)));
    }
    let padding = length - input_len;
    let mut result = String::with_capacity(length);
    for _ in 0..padding {
        result.push(' ');
    }
    result.push_str(&input);
    Ok(BxValue::new_ptr(vm.string_new(result)))
}

fn paragraph_format_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("paragraphFormat() expects at least 1 argument".to_string());
    }
    let input = vm.to_string(args[0]);
    let lines: Vec<&str> = input.lines().collect();
    let mut result = String::new();
    for (i, line) in lines.iter().enumerate() {
        if i > 0 {
            result.push('\n');
        }
        result.push_str("<p>");
        result.push_str(line);
        result.push_str("</p>");
    }
    Ok(BxValue::new_ptr(vm.string_new(result)))
}

fn slugify_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("slugify() expects at least 1 argument".to_string());
    }
    let input = vm.to_string(args[0]);
    let max_length = args.get(1).map(|v| v.as_number() as usize).unwrap_or(0);
    let allow = args.get(2).map(|v| vm.to_string(*v)).unwrap_or_default();

    let slug = input.trim().to_lowercase();
    let slug = slug.split_whitespace().collect::<Vec<_>>().join("-");
    let pattern = format!("[^a-z0-9{}]", allow);
    let re = regex::Regex::new(&pattern).map_err(|e| format!("slugify() invalid regex: {}", e))?;
    let mut slug = re.replace_all(&slug, "-").to_string();
    let multi_dash = regex::Regex::new("-+").unwrap();
    slug = multi_dash.replace_all(&slug, "-").to_string();
    slug = slug.trim_matches('-').to_string();

    if max_length > 0 && slug.len() > max_length {
        slug = slug[..max_length].to_string();
    }

    Ok(BxValue::new_ptr(vm.string_new(slug)))
}

fn wrap_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("wrap() expects at least 2 arguments".to_string());
    }
    let mut input = vm.to_string(args[0]);
    let limit = args[1].as_number() as usize;
    let strip = args.get(2).map(|v| v.as_bool()).unwrap_or(false);

    if limit == 0 {
        return Err("wrap() limit must be greater than 0".to_string());
    }

    if strip {
        input = input.replace('\r', " ").replace('\n', " ");
        let multi_space = regex::Regex::new("\\s+").unwrap();
        input = multi_space.replace_all(&input, " ").to_string();
    }

    let mut result = String::new();
    let mut index = 0;
    let chars: Vec<char> = input.chars().collect();

    while index < chars.len() {
        if index + limit > chars.len() {
            result.extend(&chars[index..]);
            break;
        }

        let mut space_idx = None;
        for i in (0..=limit).rev() {
            if index + i < chars.len() && chars[index + i] == ' ' {
                space_idx = Some(i);
                break;
            }
        }

        if let Some(space_pos) = space_idx {
            if space_pos == 0 {
                result.extend(&chars[index..index + limit]);
                result.push('\n');
                index += limit;
            } else {
                result.extend(&chars[index..index + space_pos]);
                result.push('\n');
                index += space_pos + 1;
            }
        } else {
            result.extend(&chars[index..index + limit]);
            result.push('\n');
            index += limit;
        }
    }

    Ok(BxValue::new_ptr(vm.string_new(result)))
}

fn string_bind_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.len() < 2 {
        return Err("stringBind() expects exactly 2 arguments".to_string());
    }
    let input = vm.to_string(args[0]);
    let struct_id = args[1]
        .as_gc_id()
        .ok_or("stringBind() second argument must be a struct")?;

    if !vm.is_struct_value(args[1]) {
        return Err("stringBind() second argument must be a struct".to_string());
    }

    let re = regex::Regex::new(r"\$\{([^:}]+)(?::([^}]+))?\}")
        .map_err(|e| format!("stringBind() regex error: {}", e))?;
    let result = re
        .replace_all(&input, |caps: &regex::Captures| {
            let placeholder = &caps[1];
            let default_val = caps.get(2).map(|m| m.as_str());
            let value = vm.struct_get(struct_id, placeholder);
            if value.is_null() {
                if let Some(def) = default_val {
                    def.to_string()
                } else {
                    caps[0].to_string()
                }
            } else {
                vm.to_string(value)
            }
        })
        .to_string();

    Ok(BxValue::new_ptr(vm.string_new(result)))
}

fn query_string_to_struct_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("queryStringToStruct() expects at least 1 argument".to_string());
    }
    let mut target = vm.to_string(args[0]).trim().to_string();
    let delimiter = args
        .get(1)
        .map(|v| vm.to_string(*v))
        .unwrap_or_else(|| "&".to_string());

    if target.is_empty() {
        let id = vm.struct_new();
        return Ok(BxValue::new_ptr(id));
    }

    if target.starts_with('?') {
        target = target[1..].to_string();
    }

    let struct_id = vm.struct_new();
    for pair in target.split(&delimiter) {
        let parts: Vec<&str> = pair.splitn(2, '=').collect();
        if parts.is_empty() {
            continue;
        }
        let key = urlencoding::decode(parts[0].trim())
            .unwrap_or_else(|_| parts[0].trim().into())
            .to_string();
        let value = if parts.len() > 1 {
            urlencoding::decode(parts[1].trim())
                .unwrap_or_else(|_| parts[1].trim().into())
                .to_string()
        } else {
            String::new()
        };
        let value_id = vm.string_new(value);
        vm.struct_set(struct_id, &key, BxValue::new_ptr(value_id));
    }

    Ok(BxValue::new_ptr(struct_id))
}

fn charset_decode_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("charsetDecode() expects at least 1 argument".to_string());
    }
    let input = vm.to_string(args[0]);
    let encoding = args
        .get(1)
        .map(|v| vm.to_string(*v))
        .unwrap_or_else(|| "utf-8".to_string())
        .to_lowercase();

    let bytes = match encoding.as_str() {
        "utf-8" | "utf8" => input.as_bytes().to_vec(),
        "ascii" | "us-ascii" => input.as_bytes().to_vec(),
        "iso-8859-1" | "latin1" | "latin-1" => input.as_bytes().to_vec(),
        _ => {
            return Err(format!(
                "charsetDecode() unsupported encoding: {}",
                encoding
            ));
        }
    };

    let id = vm.bytes_new(bytes);
    Ok(BxValue::new_ptr(id))
}

fn charset_encode_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("charsetEncode() expects at least 1 argument".to_string());
    }
    let bytes = vm
        .to_bytes(args[0])
        .map_err(|_| "charsetEncode() first argument must be binary data".to_string())?;
    let encoding = args
        .get(1)
        .map(|v| vm.to_string(*v))
        .unwrap_or_else(|| "utf-8".to_string())
        .to_lowercase();

    let result = match encoding.as_str() {
        "utf-8" | "utf8" => String::from_utf8_lossy(&bytes).to_string(),
        "ascii" | "us-ascii" => String::from_utf8_lossy(&bytes).to_string(),
        "iso-8859-1" | "latin1" | "latin-1" => String::from_utf8_lossy(&bytes).to_string(),
        _ => {
            return Err(format!(
                "charsetEncode() unsupported encoding: {}",
                encoding
            ));
        }
    };

    Ok(BxValue::new_ptr(vm.string_new(result)))
}

fn sql_prettify_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    if args.is_empty() {
        return Err("sqlPrettify() expects at least 1 argument".to_string());
    }
    if args[0].is_null() {
        return Ok(BxValue::new_ptr(vm.string_new(String::new())));
    }
    let input = vm.to_string(args[0]);
    if input.trim().is_empty() {
        return Ok(BxValue::new_ptr(vm.string_new(String::new())));
    }

    let sql_keywords = [
        "ALTER TABLE",
        "CREATE TABLE",
        "CASE",
        "NULLIF",
        "DELETE",
        "DROP TABLE",
        "FROM",
        "GROUP BY",
        "HAVING",
        "INSERT INTO",
        "LIMIT",
        "ORDER BY",
        "OFFSET",
        "SELECT",
        "UNION",
        "UPDATE",
        "WHERE",
    ];
    let sql_indented_keywords = [
        "FULL JOIN",
        "INNER JOIN",
        "JOIN",
        "LEFT JOIN",
        "OUTER JOIN",
        "LIKE",
        "BETWEEN",
        "IS NULL",
        "IS NOT NULL",
        "EXISTS",
        "DISTINCT",
        "UNION ALL",
        "INTERSECT",
        "MINUS",
        "EXCEPT",
    ];
    let sql_logical_operators = ["AND", "OR", "NOT"];
    let indent = "  ";

    let mut result = input.clone();

    for keyword in &sql_keywords {
        let pattern = format!(r"(?i)\b{}\b", regex::escape(keyword));
        let re = regex::Regex::new(&pattern).unwrap();
        result = re
            .replace_all(&result, format!("\n{}\n{}", keyword.to_uppercase(), indent))
            .to_string();
    }

    for keyword in &sql_indented_keywords {
        let pattern = format!(r"(?i)\b{}\b", regex::escape(keyword));
        let re = regex::Regex::new(&pattern).unwrap();
        result = re
            .replace_all(&result, format!("\n{}{}", indent, keyword.to_uppercase()))
            .to_string();
    }

    for op in &sql_logical_operators {
        let pattern = format!(r"(?i)\b{}\b", regex::escape(op));
        let re = regex::Regex::new(&pattern).unwrap();
        result = re
            .replace_all(&result, format!("{}\n", op.to_uppercase()))
            .to_string();
    }

    let multi_newline = regex::Regex::new(r"\n\s*\n").unwrap();
    result = multi_newline.replace_all(&result, "\n").to_string();
    result = result.trim().to_string();

    Ok(BxValue::new_ptr(vm.string_new(result)))
}

#[cfg(test)]
mod tests {
    use super::{rand, randomize};
    use crate::{types::BxValue, vm::VM};

    #[test]
    fn seeded_random_generators_are_vm_local() {
        let mut first = VM::new();
        let mut second = VM::new();
        let seed = [BxValue::new_int(12345)];

        randomize(&mut first, &seed).unwrap();
        let expected = rand(&mut first, &[]).unwrap();
        randomize(&mut first, &seed).unwrap();
        rand(&mut second, &[]).unwrap();
        let actual = rand(&mut first, &[]).unwrap();

        assert_eq!(actual, expected);
    }
}


/// Registers the datasources an application declares in `this.datasources`. Does nothing in a
/// build without `bif-datasource`, which has no datasources to register.
///
/// # Errors
///
/// Fails when `datasources` is not a struct of structs, or a datasource cannot be registered.
pub fn application_datasources_start(vm: &mut dyn BxVM, datasources: Option<BxValue>) -> Result<(), String> {
    #[cfg(feature = "bif-datasource")]
    {
        datasource::application_datasources_start(vm, datasources)
    }
    #[cfg(not(feature = "bif-datasource"))]
    {
        let _ = (vm, datasources);
        Ok(())
    }
}

/// Unregisters the datasources an application declared.
///
/// # Errors
///
/// Fails when `datasources` is not a struct of structs.
pub fn application_datasources_end(vm: &mut dyn BxVM, datasources: Option<BxValue>) -> Result<(), String> {
    #[cfg(feature = "bif-datasource")]
    {
        datasource::application_datasources_end(vm, datasources)
    }
    #[cfg(not(feature = "bif-datasource"))]
    {
        let _ = (vm, datasources);
        Ok(())
    }
}

/// `__bxDatasourceApplicationStart( datasources, datasource )`, called by the application wrapper of a program.
/// `datasource` is the optional `this.datasource` setting: the default datasource.
fn application_datasources_start_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    application_datasources_start(vm, args.first().copied())?;
    #[cfg(feature = "bif-datasource")]
    datasource::application_default_datasource(vm, args.get(1).copied())?;
    Ok(BxValue::new_null())
}

/// Keeps the `queryOptions` and `queryTransformers` an application declares for `queryExecute`. Does nothing in
/// a build without `bif-datasource`.
pub fn application_queries_start(vm: &mut dyn BxVM, options: Option<BxValue>, transformers: Option<BxValue>) {
    #[cfg(feature = "bif-datasource")]
    datasource::application_queries_start(vm, options, transformers);
    #[cfg(not(feature = "bif-datasource"))]
    let _ = (vm, options, transformers);
}

/// `__bxQueryApplicationStart( queryOptions, queryTransformers )`, called by the application wrapper of a program.
fn application_queries_start_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    application_queries_start(vm, args.first().copied(), args.get(1).copied());
    Ok(BxValue::new_null())
}

/// `__bxDatasourceApplicationEnd( datasources )`.
fn application_datasources_end_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    application_datasources_end(vm, args.first().copied())?;
    #[cfg(feature = "bif-datasource")]
    datasource::application_default_datasource_end(vm, args.get(1).copied());
    Ok(BxValue::new_null())
}
