use serde::Serialize;

/// A build receipt is entirely determined at compile time.
#[derive(Debug, Serialize)]
pub struct BuildReceipt {
    version: &'static str,
    target: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    revision: Option<&'static str>,
}

pub fn version() -> BuildReceipt {
    let revision = env!("RINNEGAN_EMBEDDED_REVISION");
    BuildReceipt {
        version: env!("CARGO_PKG_VERSION"),
        target: env!("RINNEGAN_EMBEDDED_TARGET"),
        revision: (!revision.is_empty()).then_some(revision),
    }
}
