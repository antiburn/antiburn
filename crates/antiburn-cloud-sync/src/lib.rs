//! Run approved Cloud deliveries without Desktop or a local analysis index.
//! Enable the explicit `cloud` feature to use the runtime.

#[cfg(feature = "cloud")]
pub mod policy;
#[cfg(feature = "cloud")]
pub mod queue;
#[cfg(feature = "cloud")]
pub mod runtime;
#[cfg(feature = "cloud")]
pub mod transport;
