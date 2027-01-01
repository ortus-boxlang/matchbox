//! `http()`: BoxLang's fluent HTTP client.
//!
//! `http( url, [connectionTimeout], [redirect], [httpVersion], [proxyServer], [proxyPort], [proxyUser],
//! [proxyPassword], [clientCert], [clientCertPassword] )` returns a request builder ([`request::HttpRequest`]) bound
//! to a pooled client ([`client::ClientCore`]) for those connection settings. Chained methods refine the request and
//! `send()` runs it ([`send`]), returning BoxLang's result struct.
//!
//! The modules split the work: [`wire`] holds the pure rules for reading responses, [`result`] fills the result
//! struct, [`exchange`] puts a request on the wire (with `reqwest` natively, `fetch` in the browser), [`sse`] splits
//! streams, [`multipart`] and [`ntlm`] build request bodies and authentication, and [`views`] are the objects
//! callbacks get where BoxLang passes Java objects.

#[cfg(all(feature = "bif-http", target_arch = "wasm32", feature = "js"))]
mod browser;
#[cfg(feature = "bif-http")]
mod client;
#[cfg(feature = "bif-http")]
mod exchange;
#[cfg(feature = "bif-http")]
mod multipart;
#[cfg(feature = "bif-http")]
mod ntlm;
#[cfg(feature = "bif-http")]
mod request;
#[cfg(feature = "bif-http")]
mod result;
#[cfg(feature = "bif-http")]
mod send;
#[cfg(feature = "bif-http")]
mod sse;
#[cfg(feature = "bif-http")]
mod views;
#[cfg(feature = "bif-http")]
mod wire;

#[cfg(feature = "bif-http")]
use crate::types::{BxVM, BxValue};

/// The message for the struct form `http()` no longer takes.
#[cfg(feature = "bif-http")]
const STRUCT_FORM: &str = "http() no longer takes a struct of options. Pass the URL and chain the request instead, as BoxLang does: \
http( url ).method( \"POST\" ).header( name, value ).body( text ).timeout( seconds ).send(). See docs/http.md.";

/// The argument at `index` when it is given and not null.
#[cfg(feature = "bif-http")]
fn given(args: &[BxValue], index: usize) -> Option<BxValue> {
    args.get(index).copied().filter(|value| !value.is_null())
}

/// Implements `http( url, ... )`: validates the connection settings and returns a new request on the pooled client
/// for them.
///
/// # Errors
///
/// Fails when the first argument is a struct (the old form), the URL is missing, a setting does not cast, or a proxy
/// setting comes without its pair.
#[cfg(feature = "bif-http")]
pub fn http_bif(vm: &mut dyn BxVM, args: &[BxValue]) -> Result<BxValue, String> {
    let url = given(args, 0).ok_or("Required argument [url] is missing for function [http]")?;
    if vm.is_struct_value(url) {
        return Err(STRUCT_FORM.to_string());
    }
    let url = vm.to_string(url);
    let number = |vm: &mut dyn BxVM, index: usize, default: f64| -> Result<f64, String> {
        match given(args, index) {
            None => Ok(default),
            Some(value) => {
                let value = vm.cast_value_to_type(value, "numeric")?;
                Ok(if value.is_int() { value.as_int() as f64 } else { value.as_number() })
            }
        }
    };
    let text = |vm: &dyn BxVM, index: usize| given(args, index).map(|value| vm.to_string(value));
    let connect_timeout = number(vm, 1, 15.0)?;
    let redirect = match given(args, 2) {
        None => true,
        Some(value) => vm.cast_value_to_type(value, "boolean")?.as_bool(),
    };
    let http_version = text(vm, 3).unwrap_or_else(|| "HTTP/2".into());
    let proxy_server = text(vm, 4);
    let proxy_port = given(args, 5).map(|_| number(vm, 5, 0.0)).transpose()?;
    let proxy_user = text(vm, 6);
    let proxy_password = text(vm, 7);
    for (name, present, pair, pair_present) in [
        ("proxyServer", proxy_server.is_some(), "proxyPort", proxy_port.is_some()),
        ("proxyPort", proxy_port.is_some(), "proxyServer", proxy_server.is_some()),
        ("proxyUser", proxy_user.is_some(), "proxyPassword", proxy_password.is_some()),
        ("proxyPassword", proxy_password.is_some(), "proxyUser", proxy_user.is_some()),
    ] {
        if present && !pair_present {
            let message =
                format!("Input [{name}] for component [http] requires the following records to be present: {pair}");
            let _ = vm.raise_typed_exception("BoxValidationException", &message, "");
            return Err(message);
        }
    }
    let proxy_port = proxy_port
        .map(|port| u16::try_from(port as i64).map_err(|_| format!("Invalid proxyPort [{port}]")))
        .transpose()?;
    let settings = client::ClientSettings {
        http_version,
        redirect,
        connect_timeout: connect_timeout.max(0.0) as u64,
        proxy_server,
        proxy_port,
        proxy_user,
        proxy_password,
        client_cert: text(vm, 8),
        client_cert_password: text(vm, 9),
    };
    #[cfg(all(target_arch = "wasm32", feature = "js"))]
    browser::check_client(&settings)?;
    let core = client::client_for(settings);
    Ok(request::HttpRequest::value(vm, core, url))
}
