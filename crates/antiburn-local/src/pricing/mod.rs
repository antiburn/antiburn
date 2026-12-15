//! Local, dependency-light pricing primitives.
//!
//! This module owns model-key normalization and cost calculation. The engine
//! reads bundled comparison rates without network access.

pub mod calc;
pub mod model;
pub(crate) mod rates;
pub mod table;

pub use calc::{CostResult, calculate_cost};
pub use model::{Cost, ModelPricing, ModelTokens};
pub use table::{canonical_model_key, lookup_pricing, normalize_model_key};
