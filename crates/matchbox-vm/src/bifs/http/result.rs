//! Filling the result struct `send()` returns, with the keys and value types BoxLang's `HttpResponseHelper` and
//! `BoxHttpRequest` give it. The rules for reading headers live in [`super::wire`].

use std::cell::RefCell;
use std::rc::Rc;

use super::request::string;
use super::wire::{self, CookieCell, HeaderGroups};
use crate::query::{BxQuery, QueryColumn, QueryColumnType, QueryResult, SqlValue};
use crate::types::{BxVM, BxValue};

/// Sets `key` of the struct `result`.
pub(super) fn set(vm: &mut dyn BxVM, result: BxValue, key: &str, value: BxValue) {
    if let Some(id) = result.as_gc_id() {
        vm.struct_set(id, key, value);
    }
}

/// Sets `key` of the struct `result` to text.
pub(super) fn set_text(vm: &mut dyn BxVM, result: BxValue, key: &str, text: &str) {
    let value = string(vm, text);
    set(vm, result, key, value);
}

/// Reads `key` of the struct `result`.
pub(super) fn get(vm: &dyn BxVM, result: BxValue, key: &str) -> BxValue {
    result.as_gc_id().map_or_else(BxValue::new_null, |id| vm.struct_get(id, key))
}

/// Whether the struct `result` has `key`.
fn has(vm: &dyn BxVM, result: BxValue, key: &str) -> bool {
    result.as_gc_id().is_some_and(|id| vm.struct_key_exists(id, key))
}

/// The `responseHeader` struct: each header once, a single value as text and repeated values as an array.
fn header_struct(vm: &mut dyn BxVM, groups: &HeaderGroups) -> BxValue {
    let out = vm.struct_new();
    for (name, values) in groups {
        let value = if values.len() == 1 {
            string(vm, &values[0])
        } else {
            let array = vm.array_new();
            for value in values {
                let value = string(vm, value);
                vm.array_push(array, value);
            }
            BxValue::new_ptr(array)
        };
        vm.struct_set(out, name, value);
    }
    BxValue::new_ptr(out)
}

/// The `cookies` query built from the `Set-Cookie` headers.
fn cookies_query(vm: &mut dyn BxVM, groups: &HeaderGroups) -> BxValue {
    let columns: Vec<QueryColumn> = wire::COOKIE_COLUMNS
        .iter()
        .map(|name| QueryColumn { name: (*name).to_string(), col_type: QueryColumnType::Varchar })
        .collect();
    let mut rows = Vec::new();
    let cookies =
        groups.iter().find(|(name, _)| name.eq_ignore_ascii_case("set-cookie")).map(|(_, values)| values.clone());
    for text in cookies.unwrap_or_default() {
        let Some(cells) = wire::parse_cookie(&text) else { continue };
        let row: Vec<SqlValue> = wire::COOKIE_COLUMNS
            .iter()
            .map(|column| match cells.iter().find(|(name, _)| name.eq_ignore_ascii_case(column)) {
                Some((_, CookieCell::Text(text))) => SqlValue::Text(text.clone()),
                Some((_, CookieCell::Flag)) => SqlValue::Bool(true),
                None => SqlValue::Null,
            })
            .collect();
        rows.push(row);
    }
    let query = BxQuery::from_result(QueryResult { columns, rows, ..Default::default() });
    BxValue::new_ptr(vm.native_object_new(Rc::new(RefCell::new(query))))
}

/// An empty cookies query, for results without a response.
pub(super) fn empty_cookies(vm: &mut dyn BxVM) -> BxValue {
    cookies_query(vm, &Vec::new())
}

/// Fills the response metadata, as `populateResponseMetadata`: `responseHeader` (with `HTTP_Version`,
/// `status_code` and `explanation` added), `header`, `HTTP_Version`, the status keys, `cookies` and an empty
/// `mimetype`.
pub(super) fn populate_metadata(vm: &mut dyn BxVM, result: BxValue, groups: &HeaderGroups, version: &str, status: u16) {
    let reason = wire::reason(status);
    let mut groups = groups.clone();
    groups.push(("HTTP_Version".into(), vec![version.into()]));
    groups.push(("status_code".into(), vec![status.to_string()]));
    groups.push(("explanation".into(), vec![reason.into()]));
    let headers = header_struct(vm, &groups);
    set(vm, result, "responseHeader", headers);
    let line = format!("{version} {status} {reason}");
    set_text(vm, result, "header", &wire::header_string(&line, &groups));
    set_text(vm, result, "HTTP_Version", version);
    set(vm, result, "statusCode", BxValue::new_int(i32::from(status)));
    set(vm, result, "status_code", BxValue::new_int(i32::from(status)));
    set_text(vm, result, "statusText", reason);
    set_text(vm, result, "status_text", reason);
    let cookies = cookies_query(vm, &groups);
    set(vm, result, "cookies", cookies);
    set_text(vm, result, "mimetype", "");
}

/// Fills `mimetype`, `charset` and `text` from the `Content-Type`, as `processContentType`, and returns the
/// charset: the one in the header, or `default_charset`.
pub(super) fn process_content_type(
    vm: &mut dyn BxVM,
    result: BxValue,
    content_type: Option<&str>,
    default_charset: &str,
) -> String {
    let mut charset = default_charset.to_string();
    if let Some(content_type) = content_type.filter(|value| !value.is_empty()) {
        set_text(vm, result, "mimetype", wire::mime_of(content_type));
        if let Some(found) = wire::charset_of(content_type) {
            charset = found;
        }
    }
    set_text(vm, result, "charset", &charset);
    set(vm, result, "text", BxValue::new_bool(wire::is_text(content_type)));
    charset
}

/// Fills a failed result, as `populateErrorResponse`.
#[allow(clippy::too_many_arguments)]
pub(super) fn populate_error(
    vm: &mut dyn BxVM,
    result: BxValue,
    status: u16,
    status_text: &str,
    file_content: &str,
    detail: &str,
    charset: &str,
    millis: u64,
) {
    let headers = BxValue::new_ptr(vm.struct_new());
    set(vm, result, "responseHeader", headers);
    set_text(vm, result, "header", "");
    set(vm, result, "statusCode", BxValue::new_int(i32::from(status)));
    set(vm, result, "status_code", BxValue::new_int(i32::from(status)));
    set_text(vm, result, "statusText", status_text);
    set_text(vm, result, "status_text", status_text);
    set_text(vm, result, "fileContent", file_content);
    set_text(vm, result, "errorDetail", detail);
    set_text(vm, result, "charset", charset);
    set(vm, result, "executionTime", BxValue::new_number(millis as f64));
}

/// Adds every key a result always has, with BoxLang's defaults, where it is missing.
pub(super) fn ensure_defaults(vm: &mut dyn BxVM, result: BxValue, charset: &str) {
    if !has(vm, result, "responseHeader") {
        let value = BxValue::new_ptr(vm.struct_new());
        set(vm, result, "responseHeader", value);
    }
    for (key, default) in
        [("header", ""), ("fileContent", ""), ("errorDetail", ""), ("HTTP_Version", ""), ("mimetype", "")]
    {
        if !has(vm, result, key) {
            set_text(vm, result, key, default);
        }
    }
    if !has(vm, result, "statusCode") {
        set(vm, result, "statusCode", BxValue::new_int(500));
    }
    if !has(vm, result, "status_code") {
        let value = get(vm, result, "statusCode");
        set(vm, result, "status_code", value);
    }
    if !has(vm, result, "statusText") {
        set_text(vm, result, "statusText", "Internal Server Error");
    }
    if !has(vm, result, "status_text") {
        let value = get(vm, result, "statusText");
        set(vm, result, "status_text", value);
    }
    if !has(vm, result, "charset") {
        set_text(vm, result, "charset", if charset.is_empty() { "UTF-8" } else { charset });
    }
    if !has(vm, result, "text") {
        set(vm, result, "text", BxValue::new_bool(true));
    }
    if !has(vm, result, "cookies") {
        let value = empty_cookies(vm);
        set(vm, result, "cookies", value);
    }
    if !has(vm, result, "request") {
        let value = BxValue::new_ptr(vm.struct_new());
        set(vm, result, "request", value);
    }
    for key in ["stream", "sse"] {
        if !has(vm, result, key) {
            set(vm, result, key, BxValue::new_bool(false));
        }
    }
    if !has(vm, result, "executionTime") {
        set(vm, result, "executionTime", BxValue::new_number(0.0));
    }
}

/// The first value of a header in the `responseHeader` struct of `result`, which holds text or an array.
pub(super) fn first_response_header(vm: &dyn BxVM, result: BxValue, name: &str) -> Option<String> {
    let headers = get(vm, result, "responseHeader");
    let id = headers.as_gc_id().filter(|_| vm.is_struct_value(headers))?;
    let key = vm.struct_key_array(id).into_iter().find(|key| key.eq_ignore_ascii_case(name))?;
    let value = vm.struct_get(id, &key);
    if vm.is_array_value(value) {
        let array = value.as_gc_id()?;
        (vm.array_len(array) > 0).then(|| vm.to_string(vm.array_get(array, 0)))
    } else if value.is_null() {
        None
    } else {
        Some(vm.to_string(value))
    }
}
