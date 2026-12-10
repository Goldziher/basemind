//! Who the component under test claims to be, and the `component.json` that tells alef so.
//!
//! The suite spawns the binary directly instead of installing a verified archive, so it writes the
//! manifest alef would have installed. It is built from alef's own manifest types rather than a
//! hand-written JSON string: a field alef adds or renames then breaks this crate at compile time
//! instead of failing at the component's handshake.

use alef_component_runtime::{
    COMPONENT_ABI_VERSION, COMPONENT_MANIFEST_SCHEMA, ComponentIdentity, ComponentLibrary, ComponentManifest,
    ComponentProvidedContract,
};
use basemind_component_protocol::sidecar::CONTRACT;
use basemind_component_protocol::{Describe, PROTOCOL_VERSION};

use crate::error::CaseError;

/// The identity a component is installed under: what its manifest says, and what the host compares
/// its own `Describe` answer against before the first call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    /// The component id alef's manifest and the host's index both name, e.g. `resolver-python`.
    pub component: String,
    /// The release version the manifest records.
    pub version: String,
}

impl Identity {
    /// The identity `component` was installed at `version`.
    pub fn new(component: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            component: component.into(),
            version: version.into(),
        }
    }
}

/// The `component.json` alef installs beside a verified component, built from `identity`.
///
/// The digests are dummies: alef verifies them against the archive it installed, and this crate
/// spawns the binary itself, so nothing reads them. Every other field is the real shape, which is
/// what lets the producer answer the handshake as it does in an install.
///
/// # Errors
///
/// The manifest is a plain struct of strings and numbers, so encoding fails only on a memory
/// error; it is returned rather than panicked on so the harness reports it like any other failure.
pub fn manifest(identity: &Identity) -> Result<Vec<u8>, serde_json::Error> {
    let digest = |byte: &str| byte.repeat(32);
    let manifest = ComponentManifest {
        schema_version: COMPONENT_MANIFEST_SCHEMA,
        abi_version: COMPONENT_ABI_VERSION,
        identity: ComponentIdentity {
            crate_name: format!("basemind-component-{}", identity.component),
            component: identity.component.clone(),
            version: identity.version.clone(),
            target: "conformance".to_string(),
            feature_hash: digest("aa"),
            contract_hash: digest("bb"),
        },
        provides: vec![ComponentProvidedContract {
            contract: CONTRACT.to_string(),
            interface_version: 1,
            contract_hash: digest("bb"),
            implementation: "BasemindComponent".to_string(),
        }],
        features: Vec::new(),
        default_features: true,
        library: ComponentLibrary {
            file: identity.component.clone(),
            sha256: digest("cc"),
            size: 1,
        },
    };
    alef_component_runtime::canonical_json(&manifest)
}

/// The rule the host applies to a `Describe` answer (`src/components/host/sidecar.rs`), so a
/// component that names another identity or another protocol version is refused before it answers
/// a call.
///
/// # Errors
///
/// [`CaseError::Failed`] naming both the declared and the installed value when either differs.
pub fn validate_identity(identity: &Identity, describe: &Describe) -> Result<(), CaseError> {
    if describe.component != identity.component || describe.version != identity.version {
        return Err(CaseError::failed(format!(
            "the component describes itself as {:?} {}, but it was installed as {:?} {}",
            describe.component, describe.version, identity.component, identity.version
        )));
    }
    if describe.protocol != PROTOCOL_VERSION {
        return Err(CaseError::failed(format!(
            "the component declares protocol {}, the host speaks {PROTOCOL_VERSION}",
            describe.protocol
        )));
    }
    Ok(())
}
