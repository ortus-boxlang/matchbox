extern crate self as matchbox_vm;

pub mod bifs;
pub mod build_info;
pub mod number;
pub mod comparison;
pub mod struct_order;
pub mod cache;
pub mod paths;
pub mod regex_cache;
pub mod stdout;
#[cfg(not(any(target_family = "wasm", target_os = "espidf")))]
pub mod process_groups;
#[cfg(all(feature = "qoq", not(target_arch = "wasm32")))]
pub mod qoq;
pub mod query;
pub mod types;
pub mod vm;
#[cfg(all(not(target_family = "wasm"), not(target_os = "espidf")))]
pub mod plugins;
pub mod platform;
pub mod resources;
pub mod templates;
pub mod scheduler;
pub mod services;
#[cfg(not(target_os = "espidf"))]
pub mod bundle;
#[cfg(not(target_os = "espidf"))]
pub mod payload;
#[cfg(not(target_os = "espidf"))]
pub mod module_bundle;
#[cfg(not(target_os = "espidf"))]
mod module_services;

#[cfg(not(target_arch = "wasm32"))]
pub mod datasource;

pub use matchbox_macros::*;
pub use vm::chunk::Chunk;
