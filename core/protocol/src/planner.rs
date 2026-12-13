//! Limits shared by the browser, gateway and host planning bridge. Attachment
//! limits count original bytes. The Unix HTTP limit counts the full JSON body.
const MIB: usize = 1024 * 1024;
pub const MAX_REFERENCES: usize = 6;
pub const MAX_REFERENCE_BYTES: usize = 5 * MIB;
pub const MAX_TOTAL_REFERENCE_BYTES: usize = 20 * MIB;
pub const MAX_SCREEN_BYTES: usize = 6 * MIB;

pub const fn base64_bytes(bytes: usize) -> usize {
    bytes.div_ceil(3) * 4
}

// A resumed turn carries both full content (for a fresh-thread fallback) and
// a compact follow-up, each with the phone image. Each reference is padded
// separately. Allow 5 MiB for prompts, history, OCR, correction and JSON framing.
const IMAGE_BUDGET: usize =
    base64_bytes(MAX_TOTAL_REFERENCE_BYTES) + 4 * (MAX_REFERENCES - 1) + 2 * base64_bytes(MAX_SCREEN_BYTES);
pub const MAX_BRIDGE_BODY: usize = (IMAGE_BUDGET + 5 * MIB).div_ceil(MIB) * MIB;

/// Bridge model names occupy one CLI argument. Allow the extended-context
/// suffix without accepting arbitrary bracket syntax or option-like names.
pub fn valid_bridge_model(name: &str) -> bool {
    let base = name.strip_suffix("[1m]").unwrap_or(name);
    name.len() <= 200
        && base.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && base.bytes().all(|b| b.is_ascii_alphanumeric() || b"._:/-".contains(&b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn complete_bridge_envelope_fits_encoded_references_and_both_screens() {
        let parts = [MAX_REFERENCE_BYTES - 1, MAX_REFERENCE_BYTES - 1, MAX_REFERENCE_BYTES, MAX_REFERENCE_BYTES, 1, 1];
        assert_eq!(parts.iter().sum::<usize>(), MAX_TOTAL_REFERENCE_BYTES);
        let bytes = parts.into_iter().map(base64_bytes).sum::<usize>() + 2 * base64_bytes(MAX_SCREEN_BYTES);
        assert!(bytes + 5 * MIB <= MAX_BRIDGE_BODY);
        assert_eq!(MAX_BRIDGE_BODY, 48 * MIB);
    }

    #[test]
    fn bridge_model_contract_covers_the_complete_cli_argument() {
        for name in ["default", "vendor:lab/model-1.0", "sonnet[1m]", &"x".repeat(200)] {
            assert!(valid_bridge_model(name));
        }
        for name in ["", "[1m]", "--option", "one two", "a\n", "model[]", "a[1m][1m]", "x[1m]y", &"x".repeat(201)] {
            assert!(!valid_bridge_model(name));
        }
    }
}
