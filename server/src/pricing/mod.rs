//! Model pricing catalog sync, strict matching, snapshot resolution, and usage cost calculation.
pub mod backfill;
pub mod calculator;
pub mod decimal;
pub mod identity;
pub mod matcher;
pub mod sync;

pub use calculator::{
    billed_tokens, calculate_cost, BilledTokens, CacheReportingWindow, CalculatedCost, CostBasis,
    CostStatus, PricingRates, PricingSnapshot, PricingSource, ASSUMED_CACHE_EVIDENCE_WINDOW_CALLS,
    ASSUMED_CACHE_MIN_INPUT_TOKENS, ASSUMED_CACHE_MIN_SAMPLE_CALLS,
    DEFAULT_ASSUMED_CACHE_HIT_RATE_BPS,
};
pub use decimal::{canonicalize_custom_price, divide_nano_round_half_up, format_nano_usd};
pub use identity::{
    build_supplier_identity, canonical_supplier_id, canonical_supplier_identity, endpoint_host,
    normalize_endpoint_key, source_kind_for, SourceKind, SupplierIdentity,
};
pub use matcher::{
    model_creator_provider_id, parse_models_dev_catalog, resolve_supplier_pricing, BindingMode,
    CatalogMatchKind, CatalogModel, ModelPricingConfig, ResolvedPricing,
};
pub use sync::{PricingService, PricingSyncState, DEFAULT_SYNC_INTERVAL_HOURS};
