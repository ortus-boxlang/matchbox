//! Database access: the drivers, the registry of named datasources and the driver traits. The query type
//! they return lives in [`crate::query`].

pub mod drivers;
#[cfg(feature = "bif-datasource")]
pub mod events;
pub mod registry;
pub mod traits;
