// SPDX-License-Identifier: AGPL-3.0-only
//! Record identifiers (FR-04): monotonic UUIDv7 (ADR-0016).

pub use uuid::Uuid;

/// Returns a new UUIDv7, strictly greater than every one returned before by this process.
pub fn new_id() -> Uuid {
    Uuid::now_v7()
}

fn parse_hyphenated(s: &str) -> Option<Uuid> {
    // `parse_str` also accepts simple, braced and URN forms; ids have exactly one text form.
    if s.len() != 36 {
        return None;
    }
    Uuid::parse_str(s).ok()
}

/// Parses a record id: hyphenated UUIDv7 text (case-insensitive), `None` when invalid.
pub fn parse_id(s: &str) -> Option<Uuid> {
    parse_hyphenated(s).filter(|u| u.get_version_num() == 7)
}

/// Parses a graph `owner`: a record id or the free-element sentinel (`Uuid::nil()`).
pub fn parse_owner(s: &str) -> Option<Uuid> {
    parse_hyphenated(s).filter(|u| u.is_nil() || u.get_version_num() == 7)
}

#[cfg(test)]
mod tests {
    use super::*;

    // @id TEST-UNIT-id-007 @fr FR-04 @type UNIT
    // Por quê: ULID -> UUIDv7 (ADR-0016); mesma invariante (ordem estrita), novo formato.
    #[test]
    fn ids_are_strictly_increasing_uuidv7_and_invalid_strings_are_rejected() {
        let ids: Vec<Uuid> = (0..1000).map(|_| new_id()).collect();
        assert!(
            ids.windows(2).all(|w| w[0] < w[1]),
            "byte order = time order"
        );
        assert!(
            ids.windows(2).all(|w| w[0].to_string() < w[1].to_string()),
            "string order = time order"
        );
        assert!(ids.iter().all(|i| i.get_version_num() == 7));
        assert!(
            ids.iter()
                .all(|i| i.get_variant() == uuid::Variant::RFC4122)
        );
        let s = ids[0].to_string();
        assert_eq!(s.len(), 36);
        assert_eq!(parse_id(&s), Some(ids[0]));
        assert_eq!(parse_id(&s.to_uppercase()), Some(ids[0]));
    }

    // @id TEST-UNIT-id-008 @fr FR-04 @type UNIT
    #[test]
    fn only_hyphenated_uuidv7_text_is_a_valid_record_id() {
        let ok = new_id().to_string();
        let simple = ok.replace('-', "");
        let braced = format!("{{{ok}}}");
        let urn = format!("urn:uuid:{ok}");
        let v4 = uuid::Uuid::new_v4().to_string();
        for bad in [
            "",
            "abc",
            "01JE3K5Q7P8XRZ4M2N6T9VBCWD",
            simple.as_str(),
            braced.as_str(),
            urn.as_str(),
            v4.as_str(),
            "00000000-0000-0000-0000-000000000000",
        ] {
            assert_eq!(parse_id(bad), None, "{bad:?}");
        }
    }

    // @id TEST-UNIT-id-009 @fr FR-71 @type UNIT
    #[test]
    fn the_nil_sentinel_has_a_fixed_text_and_parses_only_as_an_owner() {
        let nil = "00000000-0000-0000-0000-000000000000";
        assert_eq!(Uuid::nil().to_string(), nil);
        assert_eq!(parse_owner(nil), Some(Uuid::nil()));
        let id = new_id();
        assert_eq!(parse_owner(&id.to_string()), Some(id));
        assert_eq!(parse_owner("01JE3K5Q7P8XRZ4M2N6T9VBCWD"), None);
    }
}
