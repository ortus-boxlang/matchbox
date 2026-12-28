//! `dataNavigate( data )` and the navigator it returns, a port of BoxLang's `DataNavigator.Navigator`.
//!
//! The navigator walks a struct (given directly, or parsed from a JSON string or JSON file) with plain keys, nested
//! keys and path expressions, as BoxLang's code does (BL-2879 and later): `from()` returns a new navigator scoped from
//! the current one, two arguments to `get()` are two nested keys (never a key and a default; use `getOrDefault()`), and
//! only `query()` and `has()` fan out at wildcards, slices and filters.
//!
//! [`path`] parses path expressions, [`walk`] evaluates them, and [`cast`] does the typed getters' conversions.

mod cast;
pub mod path;
mod walk;

use crate::types::{BxNativeObject, BxVM, BxValue, NativeCallback};
use std::cell::RefCell;
use std::rc::Rc;

/// The Java class BoxLang reports for a navigator, used in its error messages.
const CLASS_NAME: &str = "ortus.boxlang.runtime.util.DataNavigator$Navigator";

/// `dataNavigate( data )`: a navigator over a struct, a JSON string or the path of a JSON file.
///
/// A string that names an existing file is read as JSON; any other string is parsed as JSON. The JSON must be an
/// object. A struct is navigated in place, not copied.
///
/// # Errors
///
/// Fails with BoxLang's messages for a missing argument, a file that cannot be read, text that is not JSON, JSON that
/// is not an object, and a value that is neither a string nor a struct.
pub fn data_navigate(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let data = *args.first().ok_or("dataNavigate() expects 1 argument: data")?;
    let root = if vm.is_struct_value(data) {
        data
    } else if vm.is_string_value(data) {
        let text = vm.to_string(data);
        let path = std::path::Path::new(&text);
        if !text.is_empty() && path.exists() {
            let json = std::fs::read_to_string(path).map_err(|error| error.to_string())?;
            parse_json(vm, &json).map_err(|error| match error {
                JsonError::NotObject(kind) => format!("The JSON data in [{}] must be a Map and it's a [{kind}]", java_path_text(&text)),
                JsonError::Invalid(message) => message,
            })?
        } else {
            parse_json(vm, &text).map_err(|error| match error {
                JsonError::NotObject(kind) => format!("The JSON data must be a Map and it's a [{kind}]"),
                JsonError::Invalid(message) => message,
            })?
        }
    } else {
        return Err("The data is not a valid type for navigation. \nIt must be a Map, a Struct, a JSON string, or file path to a JSON file, etc.".to_string());
    };
    let navigator = NavigatorObject { root, segment: None };
    Ok(BxValue::new_ptr(vm.native_object_new(Rc::new(RefCell::new(navigator)))))
}

/// Why JSON text could not become a navigator's struct.
#[derive(Debug)]
enum JsonError {
    /// The text is not JSON; holds BoxLang's message.
    Invalid(String),
    /// The JSON is not an object; holds the Java type name BoxLang reports for it.
    NotObject(&'static str),
}

/// Parses JSON text into a struct.
///
/// # Errors
///
/// Fails with `Failed to parse JSON {text}` for text that is not JSON, and with the Java type name BoxLang reports for
/// JSON that is not an object.
fn parse_json(vm: &mut dyn BxVM, text: &str) -> Result<BxValue, JsonError> {
    let json: serde_json::Value = serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .map_err(|_| JsonError::Invalid(format!("Failed to parse JSON {text}")))?;
    let kind = match &json {
        serde_json::Value::Object(_) => return Ok(super::json::json_to_bx(vm, json)),
        serde_json::Value::Array(_) => "java.util.ArrayList",
        serde_json::Value::String(_) => "String",
        serde_json::Value::Bool(_) => "Boolean",
        serde_json::Value::Number(number) if number.is_i64() => "Number<Integer>",
        serde_json::Value::Number(_) => "Number<java.math.BigDecimal>",
        serde_json::Value::Null => "null",
    };
    Err(JsonError::NotObject(kind))
}

/// The navigator `dataNavigate()` returns.
#[derive(Debug)]
struct NavigatorObject {
    /// The struct the navigator was made from.
    root: BxValue,
    /// The struct `from()` scoped this navigator to, which `get()`, `has()` and the rest start from; `None` for the
    /// navigator `dataNavigate()` returns.
    segment: Option<BxValue>,
}

impl NavigatorObject {
    /// The struct lookups start from: the `from()` segment, or the root.
    fn current(&self) -> BxValue {
        self.segment.unwrap_or(self.root)
    }

    /// The struct id lookups start from.
    fn current_id(&self, vm: &dyn BxVM) -> usize {
        walk::struct_id(vm, self.current()).expect("a navigator always holds a struct")
    }

    /// `get( keys... )`: one path expression, or keys walked one struct at a time. A key before the last one whose
    /// value is not a struct gives null.
    ///
    /// # Errors
    ///
    /// Fails when a path expression does not parse.
    fn get(&self, vm: &dyn BxVM, keys: &[String]) -> Result<BxValue, String> {
        if let [key] = keys
            && path::is_path_expression(key)
        {
            return Ok(walk::get(vm, self.current(), &path::parse(key)?));
        }
        let mut struct_id = self.current_id(vm);
        let mut last = BxValue::new_null();
        for (index, key) in keys.iter().enumerate() {
            let Some(value) = walk::struct_entry(vm, struct_id, key) else { return Ok(BxValue::new_null()) };
            last = value;
            match walk::struct_id(vm, value) {
                Some(id) => struct_id = id,
                None if index + 1 < keys.len() => return Ok(BxValue::new_null()),
                None => {}
            }
        }
        Ok(last)
    }

    /// `has( keys... )`: whether a path expression matches anything, or whether every key exists along the walk. A key
    /// before the last one whose value is not a struct gives false.
    ///
    /// # Errors
    ///
    /// Fails when a path expression does not parse, or a filter cannot compare its values.
    fn has(&self, vm: &mut dyn BxVM, keys: &[String]) -> Result<bool, String> {
        if let [key] = keys
            && path::is_path_expression(key)
        {
            return Ok(!walk::query(vm, self.current(), &path::parse(key)?)?.is_empty());
        }
        let mut struct_id = self.current_id(vm);
        for (index, key) in keys.iter().enumerate() {
            let Some(value) = walk::struct_entry(vm, struct_id, key) else { return Ok(false) };
            match walk::struct_id(vm, value) {
                Some(id) => struct_id = id,
                None if index + 1 < keys.len() => return Ok(false),
                None => {}
            }
        }
        Ok(true)
    }

    /// `from( keys... )`: a new navigator scoped to the struct under one path expression or the keys, starting at this
    /// navigator's struct. A missing or null segment gives a navigator over a new empty struct. This navigator is
    /// unchanged.
    ///
    /// # Errors
    ///
    /// Fails when a path expression does not parse, or the segment is not a struct.
    fn from(&self, vm: &mut dyn BxVM, keys: &[String]) -> Result<NavigatorObject, String> {
        let segment = if let [key] = keys
            && path::is_path_expression(key)
        {
            let target = walk::get(vm, self.current(), &path::parse(key)?);
            to_segment(vm, target)?
        } else {
            let mut segment = self.current();
            for key in keys {
                let struct_id = walk::struct_id(vm, segment).expect("a segment is always a struct");
                let target = walk::struct_entry(vm, struct_id, key).unwrap_or_else(BxValue::new_null);
                segment = to_segment(vm, target)?;
            }
            segment
        };
        Ok(NavigatorObject { root: self.root, segment: Some(segment) })
    }

    /// `getOrThrow( keys... )`.
    ///
    /// # Errors
    ///
    /// Fails when the value is missing or null, naming the keys joined with `.` and listing the root's keys.
    fn get_or_throw(&self, vm: &dyn BxVM, keys: &[String]) -> Result<BxValue, String> {
        let value = self.get(vm, keys)?;
        if !value.is_null() {
            return Ok(value);
        }
        let root_id = walk::struct_id(vm, self.root).expect("a navigator always holds a struct");
        let top = vm.struct_key_array(root_id).join(", ");
        Err(format!("The key [{}] does not exist in the json contents. Top level keys are: [{top}]", keys.join(".")))
    }
}

/// A value `from()` reached as a navigable struct: null becomes a new empty struct.
///
/// # Errors
///
/// Fails with BoxLang's message when the value is not a struct.
fn to_segment(vm: &mut dyn BxVM, target: BxValue) -> Result<BxValue, String> {
    if target.is_null() {
        return Ok(BxValue::new_ptr(vm.struct_new()));
    }
    if walk::struct_id(vm, target).is_none() {
        return Err(format!("The requested segment is not a Struct, but a [{}]", object_name(vm, target)));
    }
    Ok(target)
}

/// The method arguments as keys: one array is its elements, anything else is each argument as text.
///
/// # Errors
///
/// Fails, as BoxLang's method lookup does, for an array or struct mixed with other arguments.
fn keys_of(vm: &dyn BxVM, method: &str, args: &[BxValue]) -> Result<Vec<String>, String> {
    if let [single] = args
        && vm.is_array_value(*single)
    {
        let id = single.as_gc_id().expect("an array is a heap value");
        return Ok((0..vm.array_len(id)).map(|index| vm.to_string(vm.array_get(id, index))).collect());
    }
    args.iter()
        .map(|arg| {
            if vm.is_array_value(*arg) || vm.is_struct_value(*arg) {
                Err(no_method(method))
            } else {
                Ok(vm.to_string(*arg))
            }
        })
        .collect()
}

/// BoxLang's error when no Java overload fits the arguments.
fn no_method(method: &str) -> String {
    format!("Error getting method [{method}] for class [{CLASS_NAME}]")
}

/// The argument at `index` as text.
///
/// # Errors
///
/// Fails when the argument is missing.
fn text_arg(vm: &dyn BxVM, method: &str, args: &[BxValue], index: usize) -> Result<String, String> {
    args.get(index).map(|value| vm.to_string(*value)).ok_or_else(|| no_method(method))
}

/// The name BoxLang's `TypeUtil.getObjectName` gives a value in error messages.
fn object_name(vm: &dyn BxVM, value: BxValue) -> &'static str {
    if value.is_null() {
        "null"
    } else if vm.is_array_value(value) {
        "Array"
    } else if value.is_bool() {
        "Boolean"
    } else if value.is_int() || (value.is_number() && value.as_number().fract() == 0.0) {
        "Number<Integer>"
    } else if value.is_number() {
        "Number<java.math.BigDecimal>"
    } else if vm.datetime_instant(value).is_some() {
        "DateTime"
    } else {
        "String"
    }
}

/// A file path as Java's `Path` prints it: repeated separators collapse and a trailing one is dropped.
///
/// # Examples
///
/// ```
/// use matchbox_vm::bifs::data_navigator::java_path_text;
/// assert_eq!(java_path_text("/tmp//x.json"), "/tmp/x.json");
/// assert_eq!(java_path_text("dir/"), "dir");
/// assert_eq!(java_path_text("/"), "/");
/// ```
pub fn java_path_text(path: &str) -> String {
    let mut text = String::with_capacity(path.len());
    for c in path.chars() {
        if c == '/' && text.ends_with('/') {
            continue;
        }
        text.push(c);
    }
    if text.len() > 1 && text.ends_with('/') {
        text.pop();
    }
    text
}

/// Calls a BoxLang function value with arguments.
///
/// # Errors
///
/// Fails when there is no running code to call from, or the function fails.
fn call(vm: &mut dyn BxVM, function: BxValue, args: Vec<BxValue>) -> Result<BxValue, String> {
    let chunk = vm.current_chunk().ok_or("No chunk context available")?;
    vm.call_function_by_value(&function, args, chunk)
}

/// `ifPresent( key, consumer )` and `ifPresentOrElse( key, consumer, orElse )`: runs `consumer` with the value of the
/// exact `key` when it exists in the current struct, otherwise `orElse`. Returns the navigator.
///
/// These run as delegated callbacks, which hold no borrow of the navigator, so the functions may call the navigator.
///
/// # Errors
///
/// Fails when the key or the consumer is missing, or a function fails.
fn if_present(vm: &mut dyn BxVM, method: &str, args: &[BxValue]) -> Result<BxValue, String> {
    let [receiver, key, consumer, rest @ ..] = args else { return Err(no_method(method)) };
    let id = receiver.as_gc_id().ok_or("The receiver is not a navigator")?;
    let present = vm.native_object_call_method(id, "hasByKey", &[*key])?;
    if present.as_bool() {
        let value = vm.native_object_call_method(id, "getByKey", &[*key])?;
        call(vm, *consumer, vec![value])?;
    } else if let Some(or_else) = rest.first() {
        call(vm, *or_else, Vec::new())?;
    }
    Ok(*receiver)
}

impl BxNativeObject for NavigatorObject {
    fn get_property(&self, _name: &str) -> BxValue {
        BxValue::new_null()
    }

    fn set_property(&mut self, _name: &str, _value: BxValue) {}

    fn delegated_callback(&self, name: &str) -> Option<NativeCallback> {
        let method = match name.to_ascii_lowercase().as_str() {
            "ifpresent" => "ifPresent",
            "ifpresentorelse" => "ifPresentOrElse",
            _ => return None,
        };
        let parameters = ["receiver", "key", "consumer", "orElse"].into_iter().map(str::to_owned).collect();
        Some(NativeCallback { parameters, callback: Rc::new(move |vm, args| if_present(vm, method, args)) })
    }

    /// The navigator methods: `isEmpty`, `isPresent`, `has`, `hasByKey`, `from`, `get`, `getOrDefault`, `getOrThrow`,
    /// `getByKey`, `query` and the typed getters `getAsString`, `getAsBoolean`, `getAsInteger`, `getAsLong`,
    /// `getAsDouble`, `getAsDate`, `getAsStruct`, `getAsArray` and `getAsKey`. `ifPresent` and `ifPresentOrElse` are
    /// delegated callbacks.
    ///
    /// # Errors
    ///
    /// Fails with BoxLang's messages for a bad path, a missing value in `getOrThrow`, a `from()` onto something that
    /// is not a struct, a failed typed conversion, arguments no overload fits, and an unknown method.
    fn call_method(&mut self, vm: &mut dyn BxVM, _id: usize, name: &str, args: &[BxValue]) -> Result<BxValue, String> {
        let method = name.to_ascii_lowercase();
        if let Some(target) = cast::Target::of_method(&method) {
            let keys = keys_of(vm, name, args)?;
            let value = self.get(vm, &keys)?;
            return cast::convert(vm, target, value);
        }
        match method.as_str() {
            "isempty" => Ok(BxValue::new_bool(vm.struct_len(self.current_id(vm)) == 0)),
            "ispresent" => Ok(BxValue::new_bool(vm.struct_len(self.current_id(vm)) != 0)),
            "has" => {
                let keys = keys_of(vm, name, args)?;
                self.has(vm, &keys).map(BxValue::new_bool)
            }
            "hasbykey" => {
                let key = text_arg(vm, name, args, 0)?;
                Ok(BxValue::new_bool(walk::struct_entry(vm, self.current_id(vm), &key).is_some()))
            }
            "from" => {
                let keys = keys_of(vm, name, args)?;
                let scoped = self.from(vm, &keys)?;
                Ok(BxValue::new_ptr(vm.native_object_new(Rc::new(RefCell::new(scoped)))))
            }
            "get" => {
                let keys = keys_of(vm, name, args)?;
                self.get(vm, &keys)
            }
            "getordefault" => {
                let [key, default] = args else { return Err(no_method(name)) };
                if vm.is_array_value(*key) || vm.is_struct_value(*key) {
                    return Err(no_method(name));
                }
                let key = vm.to_string(*key);
                let value = self.get(vm, &[key])?;
                Ok(if value.is_null() { *default } else { value })
            }
            "getorthrow" => {
                let keys = keys_of(vm, name, args)?;
                self.get_or_throw(vm, &keys)
            }
            "getbykey" => {
                let key = text_arg(vm, name, args, 0)?;
                Ok(walk::struct_entry(vm, self.current_id(vm), &key).unwrap_or_else(BxValue::new_null))
            }
            "query" => {
                let expression = text_arg(vm, name, args, 0)?;
                let matches = walk::query(vm, self.current(), &path::parse(&expression)?)?;
                let array = vm.array_new();
                for value in matches {
                    vm.array_push(array, value);
                }
                Ok(BxValue::new_ptr(array))
            }
            _ => Err(format!("Method {name} not found in class [{CLASS_NAME}]")),
        }
    }

    fn trace(&self, tracer: &mut dyn crate::types::Tracer) {
        tracer.mark(&self.root);
        if let Some(segment) = &self.segment {
            tracer.mark(segment);
        }
    }
}
