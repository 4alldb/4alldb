// SPDX-License-Identifier: AGPL-3.0-only
//! Documents (D): validation, reserved keys and dot paths (FR-05..FR-10).

use serde_json::{Map, Value};

/// Reserved top-level keys (FR-07). Every key starting with `_` is reserved.
pub const RESERVED_KEYS: [&str; 5] = ["_id", "_created", "_updated", "_version", "_binary"];

/// Document limits (FR-10, gap L5 / ADR-0008).
#[derive(Debug, Clone, Copy)]
pub struct DocLimits {
    /// Maximum serialized size in bytes (default 16 MiB).
    pub max_size: usize,
    /// Maximum nesting depth (default 64).
    pub max_depth: usize,
    /// Maximum number of keys and array items in total (default 10 000).
    pub max_fields: usize,
}

impl Default for DocLimits {
    fn default() -> Self {
        DocLimits {
            max_size: 16 << 20,
            max_depth: 64,
            max_fields: 10_000,
        }
    }
}

/// Document validation error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocError {
    /// Not a JSON object at the top level (`4QL-DOC-NOT-OBJECT`).
    NotObject,
    /// Top-level key reserved for 4alldb (`4QL-DOC-RESERVED-KEY`).
    ReservedKey(String),
    /// Larger than the size limit (`4QL-DOC-TOO-LARGE`).
    TooLarge {
        /// Actual size.
        size: usize,
        /// Limit.
        limit: usize,
    },
    /// Too deep or too many fields (`4QL-DOC-LIMIT`).
    Limit(&'static str),
    /// Invalid path (`4QL-PATH`).
    Path(String),
}

/// A dot path such as `author.name`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DocPath(pub Vec<String>);

impl DocPath {
    /// Parses `a.b.c`; segments must be non-empty.
    pub fn parse(s: &str) -> Result<DocPath, DocError> {
        let parts: Vec<String> = s.split('.').map(str::to_owned).collect();
        if s.is_empty() || parts.iter().any(String::is_empty) {
            return Err(DocError::Path(s.to_owned()));
        }
        Ok(DocPath(parts))
    }

    /// Text form.
    pub fn as_string(&self) -> String {
        self.0.join(".")
    }
}

/// Validates a user document (object, reserved keys, limits) and returns its map.
pub fn validate_user(v: Value, lim: &DocLimits) -> Result<Map<String, Value>, DocError> {
    let Value::Object(m) = v else {
        return Err(DocError::NotObject);
    };
    if let Some(k) = m.keys().find(|k| k.starts_with('_')) {
        return Err(DocError::ReservedKey(k.clone()));
    }
    let size = serde_json::to_vec(&m)
        .map(|b| b.len())
        .unwrap_or(usize::MAX);
    if size > lim.max_size {
        return Err(DocError::TooLarge {
            size,
            limit: lim.max_size,
        });
    }
    let mut fields = 0usize;
    check_shape(&Value::Object(m.clone()), 1, lim, &mut fields)?;
    Ok(m)
}

fn check_shape(
    v: &Value,
    depth: usize,
    lim: &DocLimits,
    fields: &mut usize,
) -> Result<(), DocError> {
    let children: Box<dyn Iterator<Item = &Value>> = match v {
        Value::Object(m) => Box::new(m.values()),
        Value::Array(a) => Box::new(a.iter()),
        _ => return Ok(()),
    };
    if depth > lim.max_depth {
        return Err(DocError::Limit("depth"));
    }
    for c in children {
        *fields += 1;
        if *fields > lim.max_fields {
            return Err(DocError::Limit("fields"));
        }
        check_shape(c, depth + 1, lim, fields)?;
    }
    Ok(())
}

/// Values reached by a path; arrays along the way are traversed element by element.
pub fn get_path<'a>(doc: &'a Map<String, Value>, path: &DocPath) -> Vec<&'a Value> {
    let Some((first, rest)) = path.0.split_first() else {
        return Vec::new();
    };
    let mut cur: Vec<&Value> = doc.get(first).into_iter().collect();
    for seg in rest {
        let mut next = Vec::new();
        for v in cur {
            match v {
                Value::Object(m) => next.extend(m.get(seg)),
                Value::Array(a) => next.extend(
                    a.iter()
                        .filter_map(|x| x.as_object().and_then(|m| m.get(seg))),
                ),
                _ => {}
            }
        }
        cur = next;
    }
    cur
}

/// Sets a value at a path, creating intermediate objects; fails when a non-object is in the way.
pub fn set_path(
    doc: &mut Map<String, Value>,
    path: &DocPath,
    value: Value,
) -> Result<(), DocError> {
    let Some((last, init)) = path.0.split_last() else {
        return Err(DocError::Path(String::new()));
    };
    let mut cur = doc;
    for seg in init {
        let entry = cur
            .entry(seg.clone())
            .or_insert_with(|| Value::Object(Map::new()));
        cur = match entry {
            Value::Object(m) => m,
            _ => return Err(DocError::Path(path.as_string())),
        };
    }
    cur.insert(last.clone(), value);
    Ok(())
}

/// Removes the value at a path; returns whether something was removed.
pub fn unset_path(doc: &mut Map<String, Value>, path: &DocPath) -> bool {
    let Some((last, init)) = path.0.split_last() else {
        return false;
    };
    let mut cur = doc;
    for seg in init {
        cur = match cur.get_mut(seg) {
            Some(Value::Object(m)) => m,
            _ => return false,
        };
    }
    cur.remove(last).is_some()
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::unwrap_used,
        reason = "test code: a failed unwrap/expect is the test failure"
    )]
    use super::*;
    use serde_json::json;

    fn obj(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    // @id TEST-UNIT-doc-001 @fr FR-05 @surface UC-03-EXCEPTION-3A @type UNIT
    #[test]
    fn only_objects_are_documents() {
        for v in [
            json!([1, 2]),
            json!("x"),
            json!(null),
            json!(3),
            json!(true),
        ] {
            assert_eq!(
                validate_user(v.clone(), &DocLimits::default()),
                Err(DocError::NotObject),
                "{v}"
            );
        }
        assert!(
            validate_user(json!({}), &DocLimits::default())
                .unwrap()
                .is_empty()
        );
    }

    // @id TEST-UNIT-doc-002 @fr FR-07 @surface UC-03-EXCEPTION-3C @type UNIT
    #[test]
    fn top_level_underscore_keys_are_reserved_but_nested_ones_are_not() {
        for k in ["_id", "_x", "_binary", "_"] {
            let e = validate_user(json!({ k: 1, "ok": 2 }), &DocLimits::default()).unwrap_err();
            assert_eq!(e, DocError::ReservedKey(k.to_owned()));
        }
        assert!(validate_user(json!({"a": {"_b": 1}, "x_y": 2}), &DocLimits::default()).is_ok());
    }

    // @id TEST-UNIT-doc-003 @fr FR-10 @surface UC-03-EXCEPTION-3D @type UNIT
    #[test]
    fn documents_above_the_size_limit_are_rejected_at_the_exact_boundary() {
        let lim = DocLimits {
            max_size: 1024,
            ..DocLimits::default()
        };
        let make = |n: usize| json!({ "s": "x".repeat(n) });
        let base = serde_json::to_vec(&make(0)).unwrap().len();
        assert!(validate_user(make(1024 - base), &lim).is_ok());
        assert_eq!(
            validate_user(make(1025 - base), &lim),
            Err(DocError::TooLarge {
                size: 1025,
                limit: 1024
            })
        );
    }

    // @id TEST-UNIT-doc-004 @fr FR-08 @type UNIT
    #[test]
    fn paths_reach_nested_fields_and_traverse_arrays() {
        let d = obj(
            json!({"author": {"name": "Frank"}, "tags": ["a", "b"], "eds": [{"y": 1}, {"y": 2}, {"z": 3}], "n": null}),
        );
        let p = |s: &str| DocPath::parse(s).unwrap();
        assert_eq!(get_path(&d, &p("author.name")), vec![&json!("Frank")]);
        assert_eq!(get_path(&d, &p("tags")), vec![&json!(["a", "b"])]);
        assert_eq!(get_path(&d, &p("eds.y")), vec![&json!(1), &json!(2)]);
        assert!(get_path(&d, &p("author.missing")).is_empty());
        assert_eq!(
            get_path(&d, &p("n")),
            vec![&Value::Null],
            "present null differs from absent"
        );
        for bad in ["", "a..b", ".a", "a."] {
            assert!(
                matches!(DocPath::parse(bad), Err(DocError::Path(_))),
                "{bad:?}"
            );
        }
    }

    // @id TEST-UNIT-doc-005 @type UNIT
    #[test]
    fn depth_and_field_count_limits_apply() {
        let lim = DocLimits {
            max_depth: 3,
            max_fields: 5,
            ..DocLimits::default()
        };
        assert!(validate_user(json!({"a": {"b": {"c": 1}}}), &lim).is_ok());
        assert!(matches!(
            validate_user(json!({"a": {"b": {"c": {"d": 1}}}}), &lim),
            Err(DocError::Limit(_))
        ));
        assert!(matches!(
            validate_user(json!({"a": [1, 2, 3, 4, 5]}), &lim),
            Err(DocError::Limit(_))
        ));
    }

    #[test]
    fn set_and_unset_paths_create_and_remove_nested_values() {
        let mut d = obj(json!({"a": {"b": 1}, "s": "x"}));
        let p = |s: &str| DocPath::parse(s).unwrap();
        set_path(&mut d, &p("a.c.d"), json!(2)).unwrap();
        set_path(&mut d, &p("year"), json!(1965)).unwrap();
        assert_eq!(
            Value::Object(d.clone()),
            json!({"a": {"b": 1, "c": {"d": 2}}, "s": "x", "year": 1965})
        );
        assert!(matches!(
            set_path(&mut d, &p("s.t"), json!(1)),
            Err(DocError::Path(_))
        ));
        assert!(unset_path(&mut d, &p("a.b")));
        assert!(!unset_path(&mut d, &p("a.zz")));
        assert_eq!(
            Value::Object(d),
            json!({"a": {"c": {"d": 2}}, "s": "x", "year": 1965})
        );
    }

    // @id TEST-PROP-doc-006 @fr FR-06 @type PROPERTY
    proptest::proptest! {
        #[test]
        fn valid_objects_round_trip(keys in proptest::collection::vec("[a-z][a-z0-9_]{0,8}", 0..20), n in 0i64..1000) {
            let mut m = Map::new();
            for (i, k) in keys.iter().enumerate() {
                m.insert(k.clone(), json!({"v": n + i as i64, "l": [k]}));
            }
            let v = Value::Object(m.clone());
            let out = validate_user(v, &DocLimits::default()).unwrap();
            let text = serde_json::to_string(&out).unwrap();
            let back: Map<String, Value> = serde_json::from_str(&text).unwrap();
            proptest::prop_assert_eq!(back, m);
        }
    }
}
