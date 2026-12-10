//! Who the component under test claims to be, and the `component.json` that tells alef so.
//!
//! The suite spawns the binary directly instead of installing a verified archive, so it writes the
//! manifest alef would have installed. It is built from alef's own manifest types rather than a
//! hand-written JSON string: a field alef adds or renames then breaks this crate at compile time
//! instead of failing at the component's handshake.

use alef_component_abi::{ABI_MAJOR_V1, ABI_MINOR_V1};
use alef_component_runtime::stdio::{STDIO_BINARY_PROTOCOL_VERSION, STDIO_PROTOCOL_VERSION};
use alef_component_runtime::{
    COMPONENT_ABI_VERSION, COMPONENT_MANIFEST_SCHEMA, ComponentIdentity, ComponentLibrary, ComponentManifest,
    ComponentProvidedContract,
};
use basemind_component_protocol::sidecar::CONTRACT;
use basemind_component_protocol::{Describe, PROTOCOL_VERSION};

use alef_component_runtime::stdio::StdioDescriptor;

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
pub fn manifest(identity: &Identity) -> ComponentManifest {
    let digest = |byte: &str| byte.repeat(32);
    ComponentManifest {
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
    }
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

/// The rule alef's handshake applies to a component's descriptor, mirrored here over the `component.json`
/// this crate wrote: what `alef-component-runtime`'s `validate_descriptor` refuses is refused here,
/// with the same comparison (a decoded feature hash, not its text, and the whole `provides` list).
///
/// # Errors
///
/// [`CaseError::Failed`] naming the descriptor field that differs from the manifest, or a hash that
/// is not 32 decoded bytes.
pub fn validate_descriptor(manifest: &ComponentManifest, descriptor: &StdioDescriptor) -> Result<(), CaseError> {
    if descriptor.protocol_version != STDIO_PROTOCOL_VERSION
        && descriptor.protocol_version != STDIO_BINARY_PROTOCOL_VERSION
    {
        return Err(CaseError::failed(format!(
            "the descriptor declares protocol {}, and alef speaks {} or {}",
            descriptor.protocol_version, STDIO_PROTOCOL_VERSION, STDIO_BINARY_PROTOCOL_VERSION
        )));
    }
    if descriptor.abi_major != ABI_MAJOR_V1 || descriptor.abi_minor > ABI_MINOR_V1 {
        return Err(CaseError::failed(format!(
            "the descriptor declares ABI {}.{}, and alef loads {ABI_MAJOR_V1}.{ABI_MINOR_V1}",
            descriptor.abi_major, descriptor.abi_minor
        )));
    }
    if descriptor.component_id != manifest.identity.component {
        return Err(CaseError::failed(format!(
            "the descriptor names component {:?}, the manifest {:?}",
            descriptor.component_id, manifest.identity.component
        )));
    }
    if descriptor.component_version != manifest.identity.version {
        return Err(CaseError::failed(format!(
            "the descriptor declares version {:?}, the manifest {:?}",
            descriptor.component_version, manifest.identity.version
        )));
    }
    if decoded_hash(&descriptor.feature_set_hash)? != decoded_hash(&manifest.identity.feature_hash)? {
        return Err(CaseError::failed(format!(
            "the descriptor's feature_set_hash {:?} is not the manifest's {:?}",
            descriptor.feature_set_hash, manifest.identity.feature_hash
        )));
    }
    if descriptor.provides != manifest.provides {
        return Err(CaseError::failed(format!(
            "the descriptor provides {:?}, the manifest declares {:?}",
            descriptor.provides, manifest.provides
        )));
    }
    Ok(())
}

/// Decode a 32-byte digest written as 64 hex characters, the way alef compares them: two encodings of
/// the same bytes are equal, and anything that is not one is a descriptor alef would refuse.
fn decoded_hash(value: &str) -> Result<[u8; 32], CaseError> {
    let malformed = || CaseError::failed(format!("{value:?} is not a 32-byte hex digest"));
    let bytes = value.as_bytes();
    if bytes.len() != 64 {
        return Err(malformed());
    }
    let mut digest = [0_u8; 32];
    for (index, byte) in digest.iter_mut().enumerate() {
        let high = hex_digit(bytes[index * 2]).ok_or_else(malformed)?;
        let low = hex_digit(bytes[index * 2 + 1]).ok_or_else(malformed)?;
        *byte = high << 4 | low;
    }
    Ok(digest)
}

/// The value of one hexadecimal digit.
fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The descriptor a well-behaved producer of ``identity`` answers, so one field can be broken.
    fn descriptor(identity: &Identity) -> StdioDescriptor {
        let manifest = manifest(identity);
        StdioDescriptor {
            protocol_version: STDIO_BINARY_PROTOCOL_VERSION,
            abi_major: manifest.abi_version,
            abi_minor: 0,
            component_id: manifest.identity.component.clone(),
            component_version: manifest.identity.version.clone(),
            feature_set_hash: manifest.identity.feature_hash.clone(),
            provides: manifest.provides.clone(),
        }
    }

    fn identity() -> Identity {
        Identity::new("demo", "1.2.3")
    }

    #[test]
    fn a_faithful_descriptor_passes() {
        let identity = identity();
        validate_descriptor(&manifest(&identity), &descriptor(&identity)).expect("a faithful descriptor");
    }

    #[test]
    fn the_same_hash_in_another_case_is_the_same_digest() {
        let identity = identity();
        let mut descriptor = descriptor(&identity);
        // The manifest writes lower-case hex; alef compares decoded bytes, so an upper-case encoding of
        // the same thirty-two bytes is the same feature set.
        descriptor.feature_set_hash = descriptor.feature_set_hash.to_uppercase();
        validate_descriptor(&manifest(&identity), &descriptor).expect("an equivalent encoding");
    }

    #[test]
    fn a_descriptor_alef_would_refuse_fails_the_case() {
        let identity = identity();
        let manifest = manifest(&identity);

        let mut wrong_hash = descriptor(&identity);
        wrong_hash.feature_set_hash = "ab".repeat(31) + "cd";
        assert!(
            validate_descriptor(&manifest, &wrong_hash).is_err(),
            "a different feature hash"
        );

        let mut short_hash = descriptor(&identity);
        short_hash.feature_set_hash = "ab".repeat(31);
        assert!(
            validate_descriptor(&manifest, &short_hash).is_err(),
            "a hash that is not 32 bytes"
        );

        let mut not_hex = descriptor(&identity);
        not_hex.feature_set_hash = "zz".repeat(32);
        assert!(
            validate_descriptor(&manifest, &not_hex).is_err(),
            "a hash that is not hex"
        );

        let mut new_abi = descriptor(&identity);
        new_abi.abi_minor = ABI_MINOR_V1 + 1;
        assert!(
            validate_descriptor(&manifest, &new_abi).is_err(),
            "an ABI minor alef cannot load"
        );

        let mut renamed = descriptor(&identity);
        renamed.component_id = "other".to_owned();
        assert!(
            validate_descriptor(&manifest, &renamed).is_err(),
            "another component's identity"
        );

        let mut fewer = descriptor(&identity);
        fewer.provides.clear();
        assert!(
            validate_descriptor(&manifest, &fewer).is_err(),
            "a missing provided contract"
        );
    }
}
