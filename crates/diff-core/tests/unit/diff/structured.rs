//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;

#[test]
fn aligns_inserted_array_items_without_cascading_changes() {
    let left: Value = serde_json::from_str(
        r#"[{"id":1,"name":"alpha"},{"id":2,"name":"beta"},{"id":3,"name":"gamma"}]"#,
    )
    .unwrap();
    let right: Value = serde_json::from_str(
        r#"[{"id":0,"name":"zero"},{"id":1,"name":"alpha"},{"id":2,"name":"beta"},{"id":3,"name":"gamma"}]"#,
    )
    .unwrap();
    let diff = compare_values("json", &left, &right, 100);
    assert_eq!(diff.changes.len(), 1, "{:?}", diff.changes);
    assert_eq!(diff.changes[0].kind, StructuredChangeKind::Added);
    assert_eq!(diff.changes[0].path, "$[0]");
}

#[test]
fn aligns_removed_array_items_without_cascading_changes() {
    let left: Value = serde_json::from_str(r#"["alpha","beta","gamma"]"#).unwrap();
    let right: Value = serde_json::from_str(r#"["alpha","gamma"]"#).unwrap();
    let diff = compare_values("json", &left, &right, 100);
    assert_eq!(diff.changes.len(), 1, "{:?}", diff.changes);
    assert_eq!(diff.changes[0].kind, StructuredChangeKind::Removed);
    assert_eq!(diff.changes[0].left, Some(Value::String("beta".into())));
}

#[test]
fn keeps_in_place_scalar_array_changes() {
    let left: Value = serde_json::from_str(r#"[1,2,3]"#).unwrap();
    let right: Value = serde_json::from_str(r#"[1,9,3]"#).unwrap();
    let diff = compare_values("json", &left, &right, 100);
    assert_eq!(diff.changes.len(), 1, "{:?}", diff.changes);
    assert_eq!(diff.changes[0].path, "$[1]");
}

#[test]
fn reports_array_reordering_instead_of_hiding_it() {
    let left: Value = serde_json::from_str(r#"[{"id":1},{"id":2}]"#).unwrap();
    let right: Value = serde_json::from_str(r#"[{"id":2},{"id":1}]"#).unwrap();
    let diff = compare_values("json", &left, &right, 100);
    assert_eq!(diff.changes.len(), 2, "{:?}", diff.changes);
    assert!(
        diff.changes
            .iter()
            .all(|change| change.kind == StructuredChangeKind::Changed)
    );
    assert!(
        diff.changes
            .iter()
            .any(|change| change.left == Some(Value::from(1))
                && change.right == Some(Value::from(2)))
    );
    assert!(
        diff.changes
            .iter()
            .any(|change| change.left == Some(Value::from(2))
                && change.right == Some(Value::from(1)))
    );
}

#[test]
fn reports_nested_json_paths() {
    let left: Value = serde_json::from_str(r#"{"a":1,"b":[1,2],"c":{"d":true}}"#).unwrap();
    let right: Value = serde_json::from_str(r#"{"a":1,"b":[1,3],"c":{"d":false}}"#).unwrap();
    let diff = compare_values("json", &left, &right, 100);
    let paths: Vec<_> = diff.changes.iter().map(|c| c.path.as_str()).collect();
    assert!(paths.contains(&"$.b[1]"));
    assert!(paths.contains(&"$.c.d"));
}

#[test]
fn reports_added_and_removed_keys() {
    let left: Value = serde_json::from_str(r#"{"a":1,"b":2}"#).unwrap();
    let right: Value = serde_json::from_str(r#"{"a":1,"c":3}"#).unwrap();
    let diff = compare_values("json", &left, &right, 100);
    assert_eq!(diff.changes.len(), 2);
    assert!(
        diff.changes
            .iter()
            .any(|c| c.path == "$.b" && c.kind == StructuredChangeKind::Removed)
    );
    assert!(
        diff.changes
            .iter()
            .any(|c| c.path == "$.c" && c.kind == StructuredChangeKind::Added)
    );
}

#[test]
fn identical_json_has_no_changes() {
    let left: Value = serde_json::from_str(r#"{"a":[1,2]}"#).unwrap();
    let diff = compare_values("json", &left, &left, 100);
    assert!(diff.changes.is_empty());
}

#[test]
fn large_json_array_fast_path_matches_full_tree_diff() {
    let mut left = String::from("[");
    let mut right = String::from("[");
    let pad = "x".repeat(96);
    for index in 0..3_000 {
        if index > 0 {
            left.push(',');
            right.push(',');
        }
        let left_value = index * 3;
        let right_value = if index == 1_500 { -1 } else { index * 3 };
        left.push_str(&format!(
            r#"{{"id":{index},"name":"record-{index}","value":{left_value},"tags":["a","b"],"pad":"{pad}"}}"#
        ));
        let tags = if index == 2_999 {
            r#"["a","b","changed"]"#
        } else {
            r#"["a","b"]"#
        };
        right.push_str(&format!(
            r#"{{"id":{index},"name":"record-{index}","value":{right_value},"tags":{tags},"pad":"{pad}"}}"#
        ));
    }
    left.push(']');
    right.push(']');
    let fast = try_compare_large_json_arrays(left.as_bytes(), right.as_bytes(), 500)
        .expect("large sparse JSON array should use the streaming path");
    let left_value: Value = serde_json::from_str(&left).unwrap();
    let right_value: Value = serde_json::from_str(&right).unwrap();
    let full = compare_values("json", &left_value, &right_value, 500);
    assert_eq!(
        serde_json::to_value(&fast).unwrap(),
        serde_json::to_value(&full).unwrap()
    );
    assert_eq!(fast.changes.len(), 2);

    let extended = format!("{},{{}}]", left.trim_end_matches(']'));
    assert!(try_compare_large_json_arrays(left.as_bytes(), extended.as_bytes(), 500).is_none());
}

#[test]
fn large_disjoint_arrays_report_bounded_changes() {
    let left = Value::Array(
        (0..2_000)
            .map(|index| serde_json::json!({"id": index, "old": "left"}))
            .collect(),
    );
    let right = Value::Array(
        (0..2_000)
            .map(|index| serde_json::json!({"id": index, "new": "right"}))
            .collect(),
    );
    let diff = compare_values("json", &left, &right, 100);
    assert_eq!(diff.changes.len(), 100);
    assert!(diff.truncated);
}

#[test]
fn rejects_deeply_nested_pickle_conversion() {
    let depth = MAX_STRUCTURED_DEPTH + 44;
    let mut bytes = vec![0x80, 0x02];
    bytes.extend(std::iter::repeat_n(0x5d, depth));
    bytes.extend(std::iter::repeat_n(0x61, depth - 1));
    bytes.push(0x2e);
    let error = parse_pickle(&bytes).unwrap_err();
    assert!(error.contains("Pickle: nesting exceeds"), "{error}");
}

#[test]
fn rejects_excessive_yaml_documents() {
    let mut yaml = String::new();
    for _ in 0..=MAX_YAML_DOCUMENTS {
        yaml.push_str("--- 1\n");
    }
    let error = parse_yaml(yaml.as_bytes()).unwrap_err();
    assert!(error.contains("document count"), "{error}");
}

#[test]
fn rejects_deeply_nested_xml_and_html() {
    let xml = format!(
        "{}value{}",
        "<a>".repeat(MAX_STRUCTURED_DEPTH + 10),
        "</a>".repeat(MAX_STRUCTURED_DEPTH + 10)
    );
    assert!(parse_xml(xml.as_bytes()).is_err());

    let html = format!(
        "{}value{}",
        "<div>".repeat(MAX_STRUCTURED_DEPTH + 10),
        "</div>".repeat(MAX_STRUCTURED_DEPTH + 10)
    );
    assert!(parse_html(html.as_bytes()).is_err());
}

#[test]
fn parses_yaml_and_toml() {
    let yaml = b"name: demo\nitems:\n  - a\n  - b\n";
    let yaml_value = parse_structured(FileKind::Yaml, yaml).unwrap();
    assert_eq!(yaml_value["items"][1], Value::String("b".into()));

    let toml = b"name = \"demo\"\n[server]\nport = 8080\n";
    let toml_value = parse_structured(FileKind::Toml, toml).unwrap();
    assert_eq!(toml_value["server"]["port"], Value::from(8080));

    let ini = b"name = demo\n[server]\nport = 8080\nenabled = true\n";
    let ini_value = parse_structured(FileKind::Ini, ini).unwrap();
    assert_eq!(ini_value["server"]["port"], Value::from(8080));
    assert_eq!(ini_value["server"]["enabled"], Value::Bool(true));
}

#[test]
fn html_formatting_is_semantic() {
    let left = parse_html(b"<html><body><p>Hello <b>world</b></p></body></html>").unwrap();
    let right = parse_html(
        b"<html>\n  <body>\n    <p>\n      Hello\n      <b>world</b>\n    </p>\n  </body>\n</html>",
    )
    .unwrap();
    let diff = compare_values("html", &left, &right, 100);
    assert!(diff.changes.is_empty());
}

#[test]
fn parses_json5() {
    let json5 = b"{name: 'demo', list: [1, 2, 3,], trailing: true}";
    let value = parse_structured(FileKind::Json, json5).unwrap();
    assert_eq!(value["name"], Value::String("demo".into()));
    assert_eq!(value["list"][2], Value::from(3));
}

#[test]
fn parses_xml_and_finds_text_change() {
    let left = parse_xml(b"<root id=\"1\"><item>a</item><item>b</item></root>").unwrap();
    let right = parse_xml(b"<root id=\"1\"><item>a</item><item>c</item></root>").unwrap();
    let diff = compare_values("xml", &left, &right, 100);
    assert!(diff.changes.iter().any(|change| {
        change.path.contains("children[1]") && change.left == Some(Value::String("b".into()))
    }));
}

#[test]
fn yaml_resolves_merge_keys_anchors_and_non_string_keys() {
    let yaml = b"\
base: &base
  host: localhost
  port: 8080
  mode: safe
extra: &extra
  mode: fast
  tls: true
service:
  <<: [*base, *extra]
  port: 9090
copy: *base
numeric:
  1: one
  true: yes
  null: none
tagged: !Thing value
";
    let value = parse_structured(FileKind::Yaml, yaml).unwrap();
    assert_eq!(value["service"]["host"], Value::String("localhost".into()));
    assert_eq!(value["service"]["port"], Value::from(9090));
    assert_eq!(value["service"]["mode"], Value::String("safe".into()));
    assert_eq!(value["service"]["tls"], Value::Bool(true));
    assert_eq!(value["copy"]["port"], Value::from(8080));
    assert_eq!(value["numeric"]["1"], Value::String("one".into()));
    assert_eq!(value["numeric"]["true"], Value::String("yes".into()));
    assert_eq!(value["numeric"]["null"], Value::String("none".into()));
    assert_eq!(value["tagged"]["!Thing"], Value::String("value".into()));

    let expanded = b"\
service:
  host: localhost
  port: 9090
  mode: safe
  tls: true
";
    let expanded_value = parse_structured(FileKind::Yaml, expanded).unwrap();
    let left = value.get("service").unwrap();
    let right = expanded_value.get("service").unwrap();
    assert!(compare_values("yaml", left, right, 100).changes.is_empty());
}

#[test]
fn yaml_supports_multiple_documents_and_non_finite_numbers() {
    let docs = parse_structured(FileKind::Yaml, b"a: 1\n---\na: 2\n").unwrap();
    assert_eq!(docs, serde_json::json!([{"a": 1}, {"a": 2}]));
    assert_eq!(parse_structured(FileKind::Yaml, b"").unwrap(), Value::Null);

    let value = parse_structured(FileKind::Yaml, b"pos: .inf\nneg: -.inf\nnan: .nan\n").unwrap();
    assert_eq!(value["pos"]["$float"], Value::String("inf".into()));
    assert_eq!(value["neg"]["$float"], Value::String("-inf".into()));
    assert_eq!(value["nan"]["$float"], Value::String("nan".into()));
    assert_eq!(
        parse_structured(FileKind::Yaml, b"big: 18446744073709551615\n").unwrap()["big"],
        Value::from(u64::MAX)
    );
}

#[test]
fn toml_normalizes_datetimes_and_non_finite_floats() {
    let left = parse_structured(
        FileKind::Toml,
        b"rollover = 1979-05-27T00:32:00+01:00\nwhen = 1979-05-27T08:32:00+01:00\nfraction = 1979-05-27T07:32:00.500Z\nlocal = 1979-05-27T07:32:00\n",
    )
    .unwrap();
    let right = parse_structured(
        FileKind::Toml,
        b"rollover = 1979-05-26T23:32:00Z\nwhen = 1979-05-27T07:32:00Z\nfraction = 1979-05-27T07:32:00.5Z\nlocal = 1979-05-27T07:32:00.000\n",
    )
    .unwrap();
    assert_eq!(
        left["rollover"],
        Value::String("1979-05-26T23:32:00Z".into())
    );
    assert_eq!(left["when"], Value::String("1979-05-27T07:32:00Z".into()));
    assert_eq!(
        left["fraction"],
        Value::String("1979-05-27T07:32:00.5Z".into())
    );
    assert_eq!(left["local"], Value::String("1979-05-27T07:32:00".into()));
    assert!(
        compare_values("toml", &left, &right, 100)
            .changes
            .is_empty()
    );

    let special = parse_structured(FileKind::Toml, b"a = inf\nb = -inf\nc = nan\n").unwrap();
    assert_eq!(special["a"]["$float"], Value::String("inf".into()));
    assert_eq!(special["b"]["$float"], Value::String("-inf".into()));
    assert_eq!(special["c"]["$float"], Value::String("nan".into()));
}

#[test]
fn ini_handles_quotes_comments_and_colon_delimiters() {
    let ini = b"\
; full-line comment
url: https://example.com/a:b
color = #ff00aa
note = \"semi;colon # hash\" ; trailing
single = 'a;b' # trailing
enabled = True
root = raw;comment
[server] ; section comment
host: localhost
";
    let value = parse_structured(FileKind::Ini, ini).unwrap();
    assert_eq!(
        value["url"],
        Value::String("https://example.com/a:b".into())
    );
    assert_eq!(value["color"], Value::String("#ff00aa".into()));
    assert_eq!(value["note"], Value::String("semi;colon # hash".into()));
    assert_eq!(value["single"], Value::String("a;b".into()));
    assert_eq!(value["enabled"], Value::Bool(true));
    assert_eq!(value["root"], Value::String("raw".into()));
    assert_eq!(value["server"]["host"], Value::String("localhost".into()));
}

#[test]
fn xml_resolves_entities_and_keeps_contiguous_text_together() {
    let value = parse_xml(b"<root>AT&amp;T &#x2603; <![CDATA[<raw>]]> ok</root>").unwrap();
    assert_eq!(
        value["text"],
        Value::String("AT&T \u{2603} <raw> ok".into())
    );
    let entity = parse_xml(b"<root>A &lt; B &amp;&amp; C &gt; D</root>").unwrap();
    assert_eq!(entity["text"], Value::String("A < B && C > D".into()));
    let plain = parse_xml(b"<root>A &amp; B</root>").unwrap();
    let escaped = parse_xml(b"<root>A &amp;amp; B</root>").unwrap();
    assert_ne!(plain["text"], escaped["text"]);
    assert!(parse_xml(b"<root>&unknown;</root>").is_err());
    assert!(parse_xml(b"<a><b></a></b>").is_err());
}

#[test]
fn html_collapses_text_whitespace_and_preserves_preformatted_text() {
    let left = parse_html(b"<html><body><p>Hello world</p><pre>a  b</pre></body></html>").unwrap();
    let right = parse_html(
        b"<html>\n  <body>\n    <p>Hello\n      world</p>\n    <pre>a  b</pre>\n  </body>\n</html>",
    )
    .unwrap();
    assert!(
        compare_values("html", &left, &right, 100)
            .changes
            .is_empty()
    );

    let spaced = parse_html(b"<pre>a  b</pre>").unwrap();
    let single = parse_html(b"<pre>a b</pre>").unwrap();
    assert!(
        !compare_values("html", &spaced, &single, 100)
            .changes
            .is_empty()
    );
}

#[test]
fn escapes_ambiguous_object_keys_in_paths() {
    let left = serde_json::json!({
        "a.b": 1,
        "normal-key": 1,
        "space key": 1,
        "quote\"key": 1,
        "nested": {"x[0]": 1}
    });
    let right = serde_json::json!({
        "a.b": 2,
        "normal-key": 1,
        "space key": 2,
        "quote\"key": 2,
        "nested": {"x[0]": 2}
    });
    let diff = compare_values("json", &left, &right, 100);
    let paths: Vec<_> = diff
        .changes
        .iter()
        .map(|change| change.path.as_str())
        .collect();
    assert_eq!(paths.len(), 4, "{paths:?}");
    assert!(paths.contains(&r#"$["a.b"]"#));
    assert!(paths.contains(&r#"$["space key"]"#));
    assert!(paths.contains(&r#"$["quote\"key"]"#));
    assert!(paths.contains(&r#"$.nested["x[0]"]"#));
    assert!(!paths.iter().any(|path| path.contains("normal-key")));
}

#[test]
fn openapi_breaking_rules_cover_parameters_inline_schemas_and_constraints() {
    let left: Value = serde_json::from_str(
        r#"{
          "openapi": "3.0.0",
          "paths": {
            "/pets/{id}": {
              "get": {
                "parameters": [
                  {"name": "id", "in": "path", "required": true, "schema": {"type": "integer", "minimum": 1}},
                  {"name": "verbose", "in": "query", "required": false, "schema": {"type": "boolean"}}
                ],
                "responses": {
                  "200": {
                    "description": "ok",
                    "content": {"application/json": {"schema": {"type": "object", "properties": {"id": {"type": "string"}, "extra": {"type": "string"}}}}}
                  }
                }
              }
            }
          },
          "components": {
            "schemas": {
              "Pet": {"type": "object", "required": ["id"], "properties": {"id": {"type": "string"}}}
            }
          }
        }"#,
    )
    .unwrap();
    let right: Value = serde_json::from_str(
        r#"{
          "openapi": "3.0.0",
          "paths": {
            "/pets/{id}": {
              "get": {
                "parameters": [
                  {"name": "id", "in": "query", "required": false, "schema": {"type": "integer", "minimum": 5}},
                  {"name": "optional", "in": "query", "required": false, "schema": {"type": "boolean"}}
                ],
                "responses": {
                  "200": {
                    "description": "ok",
                    "content": {"application/json": {"schema": {"type": "object", "properties": {"id": {"type": "string"}}}}}
                  }
                }
              }
            }
          },
          "components": {
            "schemas": {
              "Pet": {"type": "object", "required": ["id"], "properties": {"id": {"type": "string"}, "tag": {"type": "string"}}}
            }
          }
        }"#,
    )
    .unwrap();
    let diff = compare_openapi(&left, &right, 500);
    let breaking = |path: &str| {
        diff.changes
            .iter()
            .find(|change| change.path == path)
            .unwrap_or_else(|| panic!("missing change {path}: {:?}", diff.changes))
            .breaking
    };
    assert!(breaking("$.paths./pets/{id}.get.parameters[0].in"));
    assert!(breaking(
        "$.paths./pets/{id}.get.parameters[0].schema.minimum"
    ));
    assert!(breaking("$.paths./pets/{id}.get.parameters[1].name"));
    assert!(breaking(
        "$.paths./pets/{id}.get.responses.200.content.application/json.schema.properties.extra"
    ));
    assert!(!breaking("$.paths./pets/{id}.get.parameters[0].required"));
    assert!(!breaking("$.components.schemas.Pet.properties.tag"));
}

#[test]
fn openapi_breaking_rules_mark_enum_removal_and_constraint_tightening_only() {
    let left: Value = serde_json::from_str(
        r#"{
          "openapi": "3.0.0",
          "paths": {"/items": {"get": {"responses": {"200": {"description": "ok"}}}}},
          "components": {
            "schemas": {
              "Item": {
                "type": "string",
                "enum": ["a", "b"],
                "maxLength": 10,
                "additionalProperties": true
              }
            }
          }
        }"#,
    )
    .unwrap();
    let right: Value = serde_json::from_str(
        r#"{
          "openapi": "3.0.0",
          "paths": {"/items": {"get": {"responses": {"200": {"description": "ok"}}}}},
          "components": {
            "schemas": {
              "Item": {
                "type": "string",
                "enum": ["a"],
                "maxLength": 20,
                "minLength": 2,
                "pattern": "^a",
                "additionalProperties": false
              }
            }
          }
        }"#,
    )
    .unwrap();
    let diff = compare_openapi(&left, &right, 500);
    let breaking = |path: &str| {
        diff.changes
            .iter()
            .find(|change| change.path == path)
            .unwrap_or_else(|| panic!("missing change {path}: {:?}", diff.changes))
            .breaking
    };
    assert!(breaking("$.components.schemas.Item.enum[1]"));
    assert!(breaking("$.components.schemas.Item.minLength"));
    assert!(breaking("$.components.schemas.Item.pattern"));
    assert!(breaking("$.components.schemas.Item.additionalProperties"));
    assert!(!breaking("$.components.schemas.Item.maxLength"));
}

#[test]
fn structured_diff_marks_truncation_only_when_changes_are_omitted() {
    let left = serde_json::json!({"a": 1, "b": 1, "c": 1});
    let right = serde_json::json!({"a": 2, "b": 2, "c": 2});
    let diff = compare_values("json", &left, &right, 2);
    assert_eq!(diff.changes.len(), 2);
    assert!(diff.truncated);

    let equal = compare_values("json", &left, &left, 0);
    assert!(equal.changes.is_empty());
    assert!(!equal.truncated);

    let zero = compare_values("json", &left, &right, 0);
    assert!(zero.changes.is_empty());
    assert!(zero.truncated);
}

#[test]
fn xml_preserves_whitespace_mixed_content_and_rejects_duplicate_attributes() {
    let whitespace = parse_xml(b"<root>  lead\n  trail  </root>").unwrap();
    assert_eq!(
        whitespace["text"],
        Value::String("  lead\n  trail  ".into())
    );

    let blank = parse_xml(b"<root> \n\t </root>").unwrap();
    assert_eq!(blank["text"], Value::String(" \n\t ".into()));
    assert!(blank.get("content").is_none());

    let mixed = parse_xml(b"<p>Hello <b>world</b>!</p>").unwrap();
    assert_eq!(mixed["text"], Value::String("Hello !".into()));
    assert_eq!(mixed["children"][0]["name"], Value::String("b".into()));
    assert_eq!(mixed["children"][0]["text"], Value::String("world".into()));
    assert_eq!(mixed["content"], serde_json::json!(["Hello ", 0, "!"]));

    let trailing = parse_xml(b"<p><b>a</b> tail </p>").unwrap();
    assert_eq!(trailing["content"], serde_json::json!([0, " tail "]));

    let error = parse_xml(b"<root a=\"1\" a=\"2\"/>").unwrap_err();
    assert!(error.contains("duplicate XML attribute"), "{error}");
}

#[test]
fn openapi_pattern_and_other_constraint_changes_are_breaking() {
    let left: Value = serde_json::from_str(
        r#"{
          "openapi": "3.0.0",
          "paths": {"/items": {"get": {"responses": {"200": {"description": "ok"}}}}},
          "components": {
            "schemas": {
              "Item": {
                "type": "string",
                "pattern": "^a",
                "format": "uuid",
                "multipleOf": 2,
                "exclusiveMinimum": false,
                "minContains": 1,
                "const": "x"
              }
            }
          }
        }"#,
    )
    .unwrap();
    let right: Value = serde_json::from_str(
        r#"{
          "openapi": "3.0.0",
          "paths": {"/items": {"get": {"responses": {"200": {"description": "ok"}}}}},
          "components": {
            "schemas": {
              "Item": {
                "type": "string",
                "pattern": "^b",
                "format": "date-time",
                "multipleOf": 3,
                "exclusiveMinimum": true,
                "minContains": 2,
                "const": "y"
              }
            }
          }
        }"#,
    )
    .unwrap();
    let diff = compare_openapi(&left, &right, 500);
    for path in [
        "$.components.schemas.Item.pattern",
        "$.components.schemas.Item.format",
        "$.components.schemas.Item.multipleOf",
        "$.components.schemas.Item.exclusiveMinimum",
        "$.components.schemas.Item.minContains",
        "$.components.schemas.Item.const",
    ] {
        let change = diff
            .changes
            .iter()
            .find(|change| change.path == path)
            .unwrap_or_else(|| panic!("missing change {path}: {:?}", diff.changes));
        assert!(change.breaking, "{path} must be breaking");
    }
}

fn large_json_array(count: usize) -> Vec<Value> {
    (0..count)
        .map(|index| {
            serde_json::json!({
                "id": index,
                "text": format!("item-{index}-[]{{}}\\\"-,{}", "x".repeat(170)),
                "nested": {
                    "flag": index % 2 == 0,
                    "values": [index, index + 1, {"label": "café 雪"}]
                }
            })
        })
        .collect()
}

fn json_bytes(values: &[Value]) -> Vec<u8> {
    serde_json::to_vec(values).unwrap()
}

fn assert_fast_path_matches_full(
    left: &[u8],
    right: &[u8],
    max_changes: usize,
    expect_fast: bool,
) -> bool {
    let fast = try_compare_large_json_arrays(left, right, max_changes);
    if fast.is_some() {
        assert!(expect_fast, "fast path unexpectedly accepted the input");
    } else if expect_fast {
        panic!("fast path unexpectedly declined the input");
    }
    let left_value: Value = serde_json::from_slice(left).unwrap();
    let right_value: Value = serde_json::from_slice(right).unwrap();
    let full = compare_values("json", &left_value, &right_value, max_changes);
    if let Some(fast) = fast {
        assert_eq!(
            serde_json::to_value(&fast.changes).unwrap(),
            serde_json::to_value(&full.changes).unwrap(),
            "fast-path changes differ from full comparison"
        );
        assert_eq!(fast.truncated, full.truncated);
        true
    } else {
        false
    }
}

#[test]
fn json_fast_path_matches_full_comparison_for_supported_edits() {
    let base = large_json_array(1_100);
    let left_bytes = json_bytes(&base);
    assert!(left_bytes.len() * 2 > 256 * 1024);
    assert_fast_path_matches_full(&left_bytes, &left_bytes, 100, true);

    let mut changed = base.clone();
    changed[5]["nested"]["label"] = serde_json::json!("changed 雪");
    changed[1_050]["text"] = serde_json::json!("tail changed");
    changed[77]["nested"]["values"][1] = serde_json::json!(9_999);
    let right_bytes = json_bytes(&changed);
    assert_fast_path_matches_full(&left_bytes, &right_bytes, 100, true);

    // Escaped vs raw Unicode is semantically equal but differs byte-wise.
    let mut escaped = String::from_utf8(left_bytes.clone()).unwrap();
    escaped = escaped.replacen("\"café 雪\"", "\"caf\\u00e9 \\u96ea\"", 1);
    let escaped_bytes = escaped.into_bytes();
    let fast = try_compare_large_json_arrays(&left_bytes, &escaped_bytes, 100)
        .expect("raw formatting difference should still use fast path");
    assert!(fast.changes.is_empty());
    assert!(!fast.truncated);

    // Pretty-printed JSON with a nested change parses element ranges through
    // whitespace correctly.
    let pretty_left = serde_json::to_vec_pretty(&base).unwrap();
    let pretty_right = serde_json::to_vec_pretty(&changed).unwrap();
    assert_fast_path_matches_full(&pretty_left, &pretty_right, 100, true);
}

#[test]
fn json_fast_path_declines_moves_insertions_deletions_and_boundaries() {
    let base = large_json_array(1_100);
    let left_bytes = json_bytes(&base);

    let mut inserted = base.clone();
    inserted.insert(500, serde_json::json!({"id": "inserted", "text": "new"}));
    assert_fast_path_matches_full(&left_bytes, &json_bytes(&inserted), 100, false);

    let mut removed = base.clone();
    removed.remove(500);
    assert_fast_path_matches_full(&left_bytes, &json_bytes(&removed), 100, false);

    let mut moved = base.clone();
    let value = moved.remove(500);
    moved.insert(900, value);
    assert_fast_path_matches_full(&left_bytes, &json_bytes(&moved), 100, false);

    // Moving and editing an element in the same document must still be
    // recognized as a moved-value case and deferred to the full diff.
    let mut moved_changed = base.clone();
    let mut value = moved_changed.remove(500);
    value["text"] = serde_json::json!("moved and changed");
    moved_changed.insert(900, value);
    assert_fast_path_matches_full(&left_bytes, &json_bytes(&moved_changed), 100, false);

    // Boundary: 1023 elements must use the full path; 1024 is the minimum.
    let small = large_json_array(1_023);
    assert!(try_compare_large_json_arrays(&json_bytes(&small), &json_bytes(&small), 100).is_none());
    let minimum = large_json_array(1_024);
    let minimum_bytes = json_bytes(&minimum);
    assert_fast_path_matches_full(&minimum_bytes, &minimum_bytes, 100, true);

    // Too many differing positions must decline the fast path.
    let mut many = base.clone();
    for (index, value) in many.iter_mut().enumerate().take(1_025) {
        value["text"] = serde_json::json!(format!("many-{index}"));
    }
    assert_fast_path_matches_full(&left_bytes, &json_bytes(&many), 2_000, false);
}

#[test]
fn json_fast_path_matches_full_comparison_for_truncation() {
    let base = large_json_array(1_100);
    let left_bytes = json_bytes(&base);
    let mut changed = base.clone();
    for index in [3usize, 17, 40, 88, 200, 777] {
        changed[index]["text"] = serde_json::json!(format!("changed-{index}"));
    }
    let right_bytes = json_bytes(&changed);
    for max_changes in [0usize, 1, 2, 5, 100] {
        assert_fast_path_matches_full(&left_bytes, &right_bytes, max_changes, true);
    }
}

#[test]
fn myers_deadline_fallback_keeps_all_differences_complete() {
    let left: Vec<Value> = (0..200).map(|index| serde_json::json!(index)).collect();
    let mut right = left.clone();
    right[10] = serde_json::json!("changed-10");
    right[100] = serde_json::json!("changed-100");

    let mut changes = Vec::new();
    let mut truncated = false;
    let mut sink = ChangeSink {
        changes: &mut changes,
        max_changes: 100,
        truncated: &mut truncated,
    };
    // An already-expired deadline forces the conservative delete+insert
    // fallback in similar; every unequal element must still be reported.
    diff_array_myers_with_deadline("$", &left, &right, 0, 0, &mut sink, Some(Instant::now()));
    assert!(!truncated);
    assert_eq!(changes.len(), 2, "{changes:?}");
    assert!(changes.iter().all(|change| {
        change.kind == StructuredChangeKind::Changed
            && matches!(change.path.as_str(), "$[10]" | "$[100]")
    }));

    let mut limited_changes = Vec::new();
    let mut limited_truncated = false;
    let mut limited_sink = ChangeSink {
        changes: &mut limited_changes,
        max_changes: 1,
        truncated: &mut limited_truncated,
    };
    diff_array_myers_with_deadline(
        "$",
        &left,
        &right,
        0,
        0,
        &mut limited_sink,
        Some(Instant::now()),
    );
    assert!(limited_truncated);
    assert_eq!(limited_changes.len(), 1);
}

#[test]
fn openapi_additional_constraints_and_nullable_removal_are_conservative() {
    let left: Value = serde_json::from_str(
        r#"{
          "openapi": "3.0.0",
          "paths": {"/items": {"get": {"responses": {"200": {"description": "ok"}}}}},
          "components": {
            "schemas": {
              "Item": {
                "nullable": true,
                "properties": {"kind": {"description": "kind"}}
              }
            }
          }
        }"#,
    )
    .unwrap();
    let right: Value = serde_json::from_str(
        r#"{
          "openapi": "3.0.0",
          "paths": {"/items": {"get": {"responses": {"200": {"description": "ok"}}}}},
          "components": {
            "schemas": {
              "Item": {
                "type": "object",
                "properties": {
                  "kind": {"type": "string", "enum": ["a", "b"]}
                },
                "oneOf": [{"type": "object"}]
              }
            }
          }
        }"#,
    )
    .unwrap();
    let diff = compare_openapi(&left, &right, 500);
    for path in [
        "$.components.schemas.Item.nullable",
        "$.components.schemas.Item.type",
        "$.components.schemas.Item.properties.kind.type",
        "$.components.schemas.Item.properties.kind.enum",
        "$.components.schemas.Item.oneOf",
    ] {
        let change = diff
            .changes
            .iter()
            .find(|change| change.path == path)
            .unwrap_or_else(|| panic!("missing change {path}: {:?}", diff.changes));
        assert!(change.breaking, "{path} must be breaking");
    }
}
