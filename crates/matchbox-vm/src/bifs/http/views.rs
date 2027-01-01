//! Read-only views that callbacks and interceptors receive where BoxLang passes Java objects.
//!
//! [`SentRequest`] stands for the `java.net.http.HttpRequest` BoxLang passes as `httpRequest`, and
//! [`RawResponse`] for the `java.net.http.HttpResponse` it passes as `response` or `rawResponse`. Each answers the
//! methods of its Java counterpart that make sense without Java: `uri()`, `method()`, `headers()`, `version()`,
//! `timeout()`, `statusCode()`, `request()` and `body()`.

use std::cell::RefCell;
use std::rc::Rc;

use crate::types::{BxNativeObject, BxVM, BxValue, Tracer};

/// A header list as a struct of name to array of values.
fn header_struct(vm: &mut dyn BxVM, headers: &[(String, Vec<String>)]) -> BxValue {
    let out = vm.struct_new();
    for (name, values) in headers {
        let array = vm.array_new();
        for value in values {
            let value = super::request::string(vm, value);
            vm.array_push(array, value);
        }
        vm.struct_set(out, name, BxValue::new_ptr(array));
    }
    BxValue::new_ptr(out)
}

/// The request as it went out: its final URI, method, headers, HTTP version and timeout.
#[derive(Debug, Clone)]
pub(super) struct SentRequest {
    /// The final URI, with the port and URL params applied.
    pub(super) uri: String,
    /// The method.
    pub(super) method: String,
    /// The headers, grouped by name.
    pub(super) headers: Vec<(String, Vec<String>)>,
    /// `HTTP/1.1` or `HTTP/2`.
    pub(super) version: String,
    /// The timeout in seconds, 0 for none.
    pub(super) timeout: i64,
}

impl SentRequest {
    /// Allocates the view and returns it as a value.
    pub(super) fn value(self, vm: &mut dyn BxVM) -> BxValue {
        BxValue::new_ptr(vm.native_object_new(Rc::new(RefCell::new(self))))
    }

    /// The headers as a struct of arrays, as `result.request.headers` shows them.
    pub(super) fn headers_value(&self, vm: &mut dyn BxVM) -> BxValue {
        header_struct(vm, &self.headers)
    }
}

impl BxNativeObject for SentRequest {
    /// Returns null: the view exposes its data through methods.
    fn get_property(&self, _name: &str) -> BxValue {
        BxValue::new_null()
    }

    /// Ignores the assignment: the view is read-only.
    fn set_property(&mut self, _name: &str, _value: BxValue) {}

    /// Text for string conversion: the method and URI, as Java prints a request.
    fn display_string(&self) -> Option<String> {
        Some(format!("{} {}", self.uri, self.method))
    }

    /// Runs `uri()`, `method()`, `headers()`, `version()` or `timeout()`.
    ///
    /// # Errors
    ///
    /// Fails for any other method.
    fn call_method(&mut self, vm: &mut dyn BxVM, _id: usize, name: &str, _args: &[BxValue]) -> Result<BxValue, String> {
        match name.to_ascii_lowercase().as_str() {
            "uri" | "tostring" => Ok(super::request::string(vm, &self.uri)),
            "method" => Ok(super::request::string(vm, &self.method)),
            "headers" => Ok(self.headers_value(vm)),
            "version" => Ok(super::request::string(vm, &self.version)),
            "timeout" => Ok(BxValue::new_number(self.timeout as f64)),
            _ => Err(format!("HttpRequest has no method [{name}]")),
        }
    }
}

/// The response as it arrived: status, headers, version, URI, the request and, for a buffered response, the body.
#[derive(Debug)]
pub(super) struct RawResponse {
    /// The status code.
    pub(super) status: u16,
    /// The headers, grouped by name.
    pub(super) headers: Vec<(String, Vec<String>)>,
    /// `HTTP/1.1` or `HTTP/2`.
    pub(super) version: String,
    /// The URI of the response, after redirects.
    pub(super) uri: String,
    /// The [`SentRequest`] view this response answers.
    pub(super) request: BxValue,
    /// The body bytes of a buffered response; `None` for a streamed one.
    pub(super) body: Option<Vec<u8>>,
}

impl RawResponse {
    /// Allocates the view and returns it as a value.
    pub(super) fn value(self, vm: &mut dyn BxVM) -> BxValue {
        BxValue::new_ptr(vm.native_object_new(Rc::new(RefCell::new(self))))
    }
}

impl BxNativeObject for RawResponse {
    /// Returns null: the view exposes its data through methods.
    fn get_property(&self, _name: &str) -> BxValue {
        BxValue::new_null()
    }

    /// Ignores the assignment: the view is read-only.
    fn set_property(&mut self, _name: &str, _value: BxValue) {}

    /// Text for string conversion, as Java prints a response.
    fn display_string(&self) -> Option<String> {
        Some(format!("({}) {} {}", self.status, self.uri, self.version))
    }

    /// Keeps the request view alive.
    fn trace(&self, tracer: &mut dyn Tracer) {
        tracer.mark(&self.request);
    }

    /// Runs `statusCode()`, `headers()`, `version()`, `uri()`, `request()` or `body()`.
    ///
    /// # Errors
    ///
    /// Fails for any other method.
    fn call_method(&mut self, vm: &mut dyn BxVM, _id: usize, name: &str, _args: &[BxValue]) -> Result<BxValue, String> {
        match name.to_ascii_lowercase().as_str() {
            "statuscode" => Ok(BxValue::new_int(i32::from(self.status))),
            "headers" => Ok(header_struct(vm, &self.headers)),
            "version" => Ok(super::request::string(vm, &self.version)),
            "uri" => Ok(super::request::string(vm, &self.uri)),
            "request" => Ok(self.request),
            "body" => Ok(match &self.body {
                Some(bytes) => BxValue::new_ptr(vm.bytes_new(bytes.clone())),
                None => BxValue::new_null(),
            }),
            _ => Err(format!("HttpResponse has no method [{name}]")),
        }
    }
}
