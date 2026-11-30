//! Provider-agnostic decision gateway (WP-07).
//!
//! The only verified wire format is TypeSafe System One: `POST {base_url}/v1/systemone`
//! with a question **map** and an answers **map** keyed by the question names.
//! URLs, models and credentials come from [`mnemos_core::DecisionsConfig`]; no
//! endpoint, model id or header name is baked into this crate.
//!
//! Flow: validate → cache lookup → provider call (with retry + circuit breaker)
//! → cache store → answers, in the order the questions were requested.
//! A total provider failure is a typed [`GatewayError::Degraded`]; the gateway
//! never invents an answer. Converting degradation into a documented default is
//! the caller's job (WP-11).

mod cache;
mod error;
mod gateway;
mod mock;
mod registry;
mod retry;
mod routing;
mod systemone;
mod transport;
mod types;

pub use cache::{cache_key, to_hex};
pub use error::{GatewayError, Result};
pub use gateway::{Gateway, GatewayStatus};
pub use mock::MockProvider;
pub use registry::Registry;
pub use systemone::{HttpResponse, HttpTransport, ProviderOptions, SystemOneProvider};
pub use transport::{
    host_from_base, instance_headers, transport_from_base, transport_from_base_with_timeout,
    ProviderHttpTransport, TcpTransport, UnixTransport,
};
// The trait itself lives in mnemos-core so providers can depend on a light
// crate; re-exported here so a provider only needs this one import path.
pub use mnemos_core::{ProviderTransport, TransportError};
pub use types::{
    Answer, AnswerValue, CriteriaText, DecisionKind, DecisionProvider, DecisionRequest, Question,
};
