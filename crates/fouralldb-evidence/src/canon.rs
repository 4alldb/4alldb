// SPDX-License-Identifier: AGPL-3.0-only
//! Canonical JSON (RFC 8785, JCS) and the hashes that commit to a record (ADR-0034).

use crate::Hash;
use serde_json::{Map, Number, Value};

/// Why a value has no canonical form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CanonError {
    /// A number JSON cannot hold (the document came from outside `serde_json`).
    Number,
}

fn utf16_key(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn write_string(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\u{c}' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// ECMAScript `Number::toString` for a finite double (RFC 8785 §3.2.2.3).
fn write_f64(out: &mut String, f: f64) -> Result<(), CanonError> {
    if !f.is_finite() {
        return Err(CanonError::Number);
    }
    if f == 0.0 {
        out.push('0');
        return Ok(());
    }
    if f < 0.0 {
        out.push('-');
    }
    // Shortest round-trip digits and exponent: `d.ddddde<exp>`.
    let sci = format!("{:e}", f.abs());
    let (mant, exp) = sci.split_once('e').ok_or(CanonError::Number)?;
    let exp: i32 = exp.parse().map_err(|_| CanonError::Number)?;
    let digits: String = mant.chars().filter(|c| *c != '.').collect();
    let k = digits.len() as i32;
    let n = exp + 1; // the decimal point sits after n digits
    if k <= n && n <= 21 {
        out.push_str(&digits);
        out.extend(std::iter::repeat_n('0', (n - k) as usize));
    } else if 0 < n && n <= 21 {
        out.push_str(&digits[..n as usize]);
        out.push('.');
        out.push_str(&digits[n as usize..]);
    } else if -6 < n && n <= 0 {
        out.push_str("0.");
        out.extend(std::iter::repeat_n('0', (-n) as usize));
        out.push_str(&digits);
    } else {
        out.push_str(&digits[..1]);
        if k > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        out.push('e');
        out.push(if n - 1 < 0 { '-' } else { '+' });
        out.push_str(&(n - 1).abs().to_string());
    }
    Ok(())
}

fn write_number(out: &mut String, n: &Number) -> Result<(), CanonError> {
    if let Some(i) = n.as_i64() {
        out.push_str(&i.to_string());
        Ok(())
    } else if let Some(u) = n.as_u64() {
        out.push_str(&u.to_string());
        Ok(())
    } else {
        write_f64(out, n.as_f64().ok_or(CanonError::Number)?)
    }
}

fn write(out: &mut String, v: &Value) -> Result<(), CanonError> {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => write_number(out, n)?,
        Value::String(s) => write_string(out, s),
        Value::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write(out, x)?;
            }
            out.push(']');
        }
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort_by_key(|k| utf16_key(k));
            out.push('{');
            for (i, k) in keys.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_string(out, k);
                out.push(':');
                write(out, &m[*k])?;
            }
            out.push('}');
        }
    }
    Ok(())
}

/// The RFC 8785 serialization of `v`.
///
/// # Errors
/// [`CanonError::Number`] for a number with no JSON form.
pub fn canonical_json(v: &Value) -> Result<Vec<u8>, CanonError> {
    let mut s = String::new();
    write(&mut s, v)?;
    Ok(s.into_bytes())
}

/// `BLAKE3(domain || bytes)`: every hash of this crate names what it commits to.
#[must_use]
pub fn domain_hash(domain: &str, bytes: &[u8]) -> Hash {
    let mut h = blake3::Hasher::new();
    h.update(domain.as_bytes());
    h.update(bytes);
    *h.finalize().as_bytes()
}

/// Domain tags of the record format v1.
pub mod domain {
    /// The record commitment.
    pub const RECORD: &str = "4alldb/evidence/record/v1";
    /// The user document.
    pub const DOC: &str = "4alldb/evidence/doc/v1";
    /// The note.
    pub const NOTE: &str = "4alldb/evidence/note/v1";
    /// The owned graph.
    pub const GRAPH: &str = "4alldb/evidence/graph/v1";
    /// The binary metadata.
    pub const BINARY: &str = "4alldb/evidence/binary/v1";
}

/// NFC is the normal form of a note: the commitment must not depend on how a client composed
/// accents. This crate has no Unicode tables, so the caller normalizes and says so.
pub struct RecordParts<'a> {
    /// Collection name.
    pub collection: &'a str,
    /// Record ID, 36-character UUID.
    pub id: &'a str,
    /// `_version`.
    pub version: u64,
    /// `_created`, RFC 3339 UTC.
    pub created: &'a str,
    /// `_updated`, RFC 3339 UTC.
    pub updated: &'a str,
    /// The user document, without `_` keys.
    pub doc: &'a Value,
    /// The note, already in NFC.
    pub note_nfc: &'a str,
    /// The owned graph (see [`graph_value`]).
    pub graph: &'a Value,
    /// BLAKE3 of the binary, if any.
    pub binary_hash: Option<Hash>,
    /// The `_binary` object, if any.
    pub binary_meta: Option<&'a Value>,
}

/// The commitment object of a record (ADR-0034).
///
/// # Errors
/// [`CanonError`] when a value has no canonical form.
pub fn record_commitment(p: &RecordParts<'_>) -> Result<Value, CanonError> {
    let doc_hash = domain_hash(domain::DOC, &canonical_json(p.doc)?);
    let note_hash = domain_hash(domain::NOTE, p.note_nfc.as_bytes());
    let graph_hash = domain_hash(domain::GRAPH, &canonical_json(p.graph)?);
    let binary_meta_hash = match p.binary_meta {
        Some(m) => Value::String(crate::hex(&domain_hash(
            domain::BINARY,
            &canonical_json(m)?,
        ))),
        None => Value::Null,
    };
    let mut m = Map::new();
    m.insert("format".into(), Value::String(domain::RECORD.into()));
    m.insert("collection".into(), Value::String(p.collection.into()));
    m.insert("id".into(), Value::String(p.id.into()));
    m.insert("version".into(), Value::Number(p.version.into()));
    m.insert("created".into(), Value::String(p.created.into()));
    m.insert("updated".into(), Value::String(p.updated.into()));
    m.insert("doc_hash".into(), Value::String(crate::hex(&doc_hash)));
    m.insert("note_hash".into(), Value::String(crate::hex(&note_hash)));
    m.insert("graph_hash".into(), Value::String(crate::hex(&graph_hash)));
    m.insert(
        "binary_hash".into(),
        p.binary_hash
            .map_or(Value::Null, |h| Value::String(crate::hex(&h))),
    );
    m.insert("binary_meta_hash".into(), binary_meta_hash);
    Ok(Value::Object(m))
}

/// The record hash: `BLAKE3(record domain || canonical commitment)`.
///
/// # Errors
/// [`CanonError`] when a value has no canonical form.
pub fn record_hash(p: &RecordParts<'_>) -> Result<Hash, CanonError> {
    Ok(domain_hash(
        domain::RECORD,
        &canonical_json(&record_commitment(p)?)?,
    ))
}

/// The owned graph as a value whose canonical form does not depend on storage order: nodes and
/// relationships sorted by their own hash, endpoints named by `self` or by a node hash.
#[must_use]
pub fn graph_value(nodes: Vec<Value>, rels: Vec<Value>) -> Value {
    let by_hash = |mut v: Vec<Value>| {
        v.sort_by_key(|x| {
            canonical_json(x)
                .map(|b| domain_hash(domain::GRAPH, &b))
                .unwrap_or_default()
        });
        v
    };
    let mut m = Map::new();
    m.insert("nodes".into(), Value::Array(by_hash(nodes)));
    m.insert("relationships".into(), Value::Array(by_hash(rels)));
    Value::Object(m)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn c(v: Value) -> String {
        String::from_utf8(canonical_json(&v).unwrap()).unwrap()
    }

    // @id TEST-UNIT-evd-001 @fr FR-113 @type UNIT
    // RFC 8785 §3.2.3 and Appendix B.
    #[test]
    fn keys_sort_by_utf16_units_and_strings_escape_only_what_json_requires() {
        assert_eq!(c(json!({"b": 1, "a": 2, "": 0})), r#"{"":0,"a":2,"b":1}"#);
        // U+1F600 (surrogates D83D DE00) sorts before U+FB33 in UTF-16, after it in UTF-8.
        let v = json!({"\u{fb33}": 1, "\u{1f600}": 2});
        assert_eq!(c(v), "{\"\u{1f600}\":2,\"\u{fb33}\":1}");
        assert_eq!(c(json!("a\"b\\c\n\u{1}é/")), "\"a\\\"b\\\\c\\n\\u0001é/\"");
    }

    // @id TEST-UNIT-evd-002 @fr FR-113 @type UNIT
    // RFC 8785 Appendix B number samples.
    #[test]
    fn numbers_follow_ecmascript_number_to_string() {
        let cases: [(f64, &str); 14] = [
            (0.0, "0"),
            (-0.0, "0"),
            (1.0, "1"),
            (-1.5, "-1.5"),
            (4.5, "4.5"),
            (0.002, "0.002"),
            (1e21, "1e+21"),
            (1e-7, "1e-7"),
            (123456789e20, "1.23456789e+28"),
            (123456789e12, "123456789000000000000"),
            (1e23, "1e+23"),
            (0.000001, "0.000001"),
            (333_333_333.333_333_3, "333333333.3333333"),
            (5e-324, "5e-324"),
        ];
        for (f, want) in cases {
            let mut s = String::new();
            write_f64(&mut s, f).unwrap();
            assert_eq!(s, want, "{f:e}");
        }
        assert_eq!(c(json!(18446744073709551615u64)), "18446744073709551615");
        assert_eq!(c(json!(-9007199254740993i64)), "-9007199254740993");
        let mut s = String::new();
        assert!(write_f64(&mut s, f64::NAN).is_err());
    }

    fn parts<'a>(doc: &'a Value, graph: &'a Value, note: &'a str) -> RecordParts<'a> {
        RecordParts {
            collection: "books",
            id: "018f3a2b-7c4d-7e8f-9a0b-1c2d3e4f5a6b",
            version: 1,
            created: "2026-12-15T00:00:00Z",
            updated: "2026-12-15T00:00:00Z",
            doc,
            note_nfc: note,
            graph,
            binary_hash: None,
            binary_meta: None,
        }
    }

    // @id TEST-UNIT-evd-003 @fr FR-113 @type UNIT
    #[test]
    fn the_record_hash_ignores_key_order_and_changes_with_any_part() {
        let g = graph_value(vec![], vec![]);
        let a = json!({"title": "Duna", "year": 1965});
        let b = json!({"year": 1965, "title": "Duna"});
        let base = record_hash(&parts(&a, &g, "nota")).unwrap();
        assert_eq!(base, record_hash(&parts(&b, &g, "nota")).unwrap());
        let other_doc = json!({"title": "Duna", "year": 1966});
        assert_ne!(base, record_hash(&parts(&other_doc, &g, "nota")).unwrap());
        assert_ne!(base, record_hash(&parts(&a, &g, "nota2")).unwrap());
        let g2 = graph_value(vec![json!({"labels": ["Book"], "props": {}})], vec![]);
        assert_ne!(base, record_hash(&parts(&a, &g2, "nota")).unwrap());
        let mut p = parts(&a, &g, "nota");
        p.version = 2;
        assert_ne!(base, record_hash(&p).unwrap());
        let meta = json!({"size": 3});
        let mut p = parts(&a, &g, "nota");
        p.binary_hash = Some([7; 32]);
        p.binary_meta = Some(&meta);
        assert_ne!(base, record_hash(&p).unwrap());
    }

    // @id TEST-UNIT-evd-004 @fr FR-113 @type UNIT
    #[test]
    fn the_graph_value_does_not_depend_on_the_order_of_nodes_and_relationships() {
        let n1 = json!({"labels": ["A"], "props": {"k": 1}});
        let n2 = json!({"labels": ["B"], "props": {}});
        let r1 = json!({"type": "X", "from": "self", "to": "h1", "props": {}});
        let r2 = json!({"type": "Y", "from": "self", "to": "h2", "props": {}});
        let one = graph_value(vec![n1.clone(), n2.clone()], vec![r1.clone(), r2.clone()]);
        let two = graph_value(vec![n2, n1], vec![r2, r1]);
        assert_eq!(canonical_json(&one).unwrap(), canonical_json(&two).unwrap());
    }

    // @id TEST-UNIT-evd-005 @fr FR-113 @type UNIT
    // Golden vector: any change to a byte of the format changes this value.
    #[test]
    fn the_record_hash_of_a_fixed_record_never_changes() {
        let doc = json!({"title": "Duna", "year": 1965, "tags": ["ficção"]});
        let g = graph_value(vec![], vec![]);
        let h = record_hash(&parts(&doc, &g, "Política e ecologia.")).unwrap();
        assert_eq!(crate::hex(&h), GOLDEN_RECORD_HASH);
    }

    // Set on 2026-12-15 from the first run of this format (v1); a failure means the format changed.
    const GOLDEN_RECORD_HASH: &str =
        "39ad3b179d836241d1994768b4f46bd79b05c31d49c0f6f6af4258a1fd17788f";
}
