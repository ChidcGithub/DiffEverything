//! Unit tests for the HCL subset parser, compiled as a child of `diff::config_formats`.
use super::*;
use serde_json::{Value, json};

fn parse(text: &str) -> Value {
    parse_hcl(text.as_bytes()).expect("HCL should parse")
}

fn parse_err(text: &str) -> String {
    parse_hcl(text.as_bytes()).expect_err("HCL should fail to parse")
}

#[test]
fn empty_document_has_stable_shape() {
    let doc = parse_hcl(b"").unwrap();
    assert_eq!(doc, json!({"attributes": {}, "blocks": {}}));
    let only_comments = parse("# a comment\n// another\n/* block */\n");
    assert_eq!(only_comments, json!({"attributes": {}, "blocks": {}}));
}

#[test]
fn parses_attributes_blocks_and_literals() {
    let src = r#"
# line comment
// another line comment
/* block
   comment */
terraform {
  required_version = ">= 1.5"
  required_providers {
    aws = {
      source  = "hashicorp/aws"
      version = "~> 5.0"
    }
  }
}

resource "aws_instance" "web" {
  ami     = "ami-123"
  count   = 2
  zero    = 0
  neg_int = -42
  ratio   = -1.5
  sci     = 1e3
  enabled = true
  disabled = false
  nothing = null
  tags = {
    Name = "web-${var.env}"
    "owner:team" = "ops"
  }
  ports = [80, 443, var.extra_port,]
  vpc   = var.vpc_id
  subnet = aws_subnet.main[0].id
  merged = merge({ a = 1 }, var.other)
}

dynamic ident_label {
  content {
    x = 1
  }
}
"#;
    let doc = parse(src);
    let attrs = &doc["attributes"];
    assert_eq!(attrs, &json!({}));
    let blocks = &doc["blocks"];

    let tf = &blocks["terraform"][0];
    assert_eq!(tf["labels"], json!([]));
    let tf_body = &tf["body"];
    assert_eq!(tf_body["attributes"]["required_version"], json!(">= 1.5"));
    let providers = &tf_body["blocks"]["required_providers"][0];
    let aws = &providers["body"]["attributes"]["aws"];
    assert_eq!(aws["source"], json!("hashicorp/aws"));
    assert_eq!(aws["version"], json!("~> 5.0"));

    let instances = blocks["resource"].as_array().unwrap();
    assert_eq!(instances.len(), 1);
    assert_eq!(instances[0]["labels"], json!(["aws_instance", "web"]));
    let body = &instances[0]["body"];
    let body_attrs = &body["attributes"];
    assert_eq!(body_attrs["ami"], json!("ami-123"));
    assert_eq!(body_attrs["count"], json!(2));
    assert_eq!(body_attrs["zero"], json!(0));
    assert_eq!(body_attrs["neg_int"], json!(-42));
    assert_eq!(body_attrs["ratio"], json!(-1.5));
    assert_eq!(body_attrs["sci"].as_f64(), Some(1000.0));
    assert_eq!(body_attrs["enabled"], json!(true));
    assert_eq!(body_attrs["disabled"], json!(false));
    assert_eq!(body_attrs["nothing"], json!(null));
    assert_eq!(
        body_attrs["tags"],
        json!({"Name": "web-${var.env}", "owner:team": "ops"})
    );
    assert_eq!(
        body_attrs["ports"],
        json!([80, 443, {"$expr": "var.extra_port"}])
    );
    assert_eq!(body_attrs["vpc"], json!({"$expr": "var.vpc_id"}));
    assert_eq!(
        body_attrs["subnet"],
        json!({"$expr": "aws_subnet.main[0].id"})
    );
    assert_eq!(
        body_attrs["merged"],
        json!({"$expr": "merge({ a = 1 }, var.other)"})
    );
    assert_eq!(body["blocks"], json!({}));

    let dynamic = &blocks["dynamic"][0];
    assert_eq!(dynamic["labels"], json!(["ident_label"]));
    let content = &dynamic["body"]["blocks"]["content"][0];
    assert_eq!(content["labels"], json!([]));
    assert_eq!(content["body"]["attributes"]["x"], json!(1));
    assert_eq!(content["body"]["blocks"], json!({}));
}

#[test]
fn multiple_blocks_of_same_type_preserve_order_and_merge_into_one_array() {
    let src = r#"
resource "a" "one" { x = 1 }
resource "a" "two" { x = 2 }
"#;
    let doc = parse(src);
    let list = doc["blocks"]["resource"].as_array().unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0]["labels"], json!(["a", "one"]));
    assert_eq!(list[0]["body"]["attributes"]["x"], json!(1));
    assert_eq!(list[1]["labels"], json!(["a", "two"]));
    assert_eq!(list[1]["body"]["attributes"]["x"], json!(2));
}

#[test]
fn parses_heredocs_plain_indented_and_empty() {
    let src = r#"
locals {
  plain = <<EOF
line1
  line2
EOF
  indented = <<-EOT
    alpha
      beta
    gamma
  EOT
  empty = <<EOF
EOF
  in_list = [<<-TXT
    one
    two
    TXT
  ]
}
"#;
    let doc = parse(src);
    let attrs = &doc["blocks"]["locals"][0]["body"]["attributes"];
    assert_eq!(attrs["plain"], json!("line1\n  line2\n"));
    assert_eq!(attrs["indented"], json!("alpha\n  beta\ngamma\n"));
    assert_eq!(attrs["empty"], json!(""));
    assert_eq!(attrs["in_list"], json!(["one\ntwo\n"]));
}

#[test]
fn decodes_string_escapes_and_preserves_interpolation_literally() {
    let src = r#"
a = "tab\there\nline \"quoted\" \\ \u0041 \U0001F600 ${var.x} ${format("%s", var.y)}"
b = "$${not_an_escape}"
"#;
    let doc = parse(src);
    let attrs = doc["attributes"].as_object().unwrap();
    assert_eq!(
        attrs["a"],
        json!("tab\there\nline \"quoted\" \\ A \u{1F600} ${var.x} ${format(\"%s\", var.y)}")
    );
    assert_eq!(attrs["b"], json!("$${not_an_escape}"));
}

#[test]
fn preserves_raw_expressions_and_nested_multiline_calls() {
    let src = r#"
a = var.foo
b = aws_instance.web.id
c = var.x ? "yes" : "no"
d = foo(1, 2)[0]
e = (1 + 2) * 3
f = -var.count
g = !var.flag
h = var.list[*].id
i = "x" == "y"
j = merge(
  { a = 1 },
  var.b
)
k = local.x + 1
"#;
    let doc = parse(src);
    let attrs = doc["attributes"].as_object().unwrap();
    assert_eq!(attrs["a"], json!({"$expr": "var.foo"}));
    assert_eq!(attrs["b"], json!({"$expr": "aws_instance.web.id"}));
    assert_eq!(attrs["c"], json!({"$expr": "var.x ? \"yes\" : \"no\""}));
    assert_eq!(attrs["d"], json!({"$expr": "foo(1, 2)[0]"}));
    assert_eq!(attrs["e"], json!({"$expr": "(1 + 2) * 3"}));
    assert_eq!(attrs["f"], json!({"$expr": "-var.count"}));
    assert_eq!(attrs["g"], json!({"$expr": "!var.flag"}));
    assert_eq!(attrs["h"], json!({"$expr": "var.list[*].id"}));
    assert_eq!(attrs["i"], json!({"$expr": "\"x\" == \"y\""}));
    assert_eq!(
        attrs["j"],
        json!({"$expr": "merge(\n  { a = 1 },\n  var.b\n)"})
    );
    assert_eq!(attrs["k"], json!({"$expr": "local.x + 1"}));
}

#[test]
fn handles_comments_crlf_and_bom() {
    let src = "\u{feff}a = 1 # trailing\r\n// next\r\nb = [1, /* inline */ 2]\r\nc = 3 /* multi\r\nline */\r\nd = true\r\n";
    let doc = parse_hcl(src.as_bytes()).unwrap();
    assert_eq!(
        doc,
        json!({
            "attributes": {"a": 1, "b": [1, 2], "c": 3, "d": true},
            "blocks": {}
        })
    );
}

#[test]
fn parses_objects_with_mixed_keys_and_colons() {
    let src = r#"
map = {
  a = 1
  "b": [2, 3]
  nested = { x = true, y = "z" },
}
"#;
    let doc = parse(src);
    assert_eq!(
        doc["attributes"]["map"],
        json!({"a": 1, "b": [2, 3], "nested": {"x": true, "y": "z"}})
    );
}

#[test]
fn rejects_malformed_inputs() {
    assert!(parse_hcl(&[0xff, 0xfe]).is_err());

    for bad in [
        "a = \"unterminated",
        "a = \"bad \\q escape\"",
        "a = \"bad \\uD800 surrogate\"",
        "a = \"multi\nline\"",
        "resource \"x\" { a = 1",
        "a = <<EOF\nhello\n",
        "a = <<EOF not_a_newline\n",
        "a = [1, 2",
        "a = { x = 1",
        "a = foo(",
        "a = { x = 1 y = 2 }",
        "a = 1, b = 2",
        "= 1",
        "a = 1\n}",
        "a = 1\na = 2",
        "a =",
        "block_name",
        "a = 1 /* unterminated",
        "a = \"\\U00110000\"",
    ] {
        let err = parse_err(bad);
        assert!(!err.is_empty(), "expected error for {bad:?}");
    }
}

#[test]
fn rejects_excessive_nesting_depth() {
    let mut src = String::from("a = ");
    for _ in 0..MAX_DEPTH + 5 {
        src.push('[');
    }
    src.push('1');
    for _ in 0..MAX_DEPTH + 5 {
        src.push(']');
    }
    assert!(parse_hcl(src.as_bytes()).is_err());

    let mut blocks = String::new();
    for _ in 0..MAX_DEPTH + 5 {
        blocks.push_str("b {\n");
    }
    for _ in 0..MAX_DEPTH + 5 {
        blocks.push_str("}\n");
    }
    assert!(parse_hcl(blocks.as_bytes()).is_err());
}

#[test]
fn rejects_oversized_input() {
    let big = vec![b' '; MAX_INPUT_BYTES + 1];
    assert!(parse_hcl(&big).is_err());
}

#[test]
fn handles_raw_comments_and_heredoc_in_expressions() {
    let src = r#"
a = merge(
  # comment inside call
  { x = 1 }, // trailing comment in call
  var.y
)
b = merge(<<EOF
hello
EOF
, var.z)
"#;
    let doc = parse(src);
    let attrs = doc["attributes"].as_object().unwrap();
    assert_eq!(
        attrs["a"],
        json!({"$expr": "merge(\n  # comment inside call\n  { x = 1 }, // trailing comment in call\n  var.y\n)"})
    );
    assert_eq!(
        attrs["b"],
        json!({"$expr": "merge(<<EOF\nhello\nEOF\n, var.z)"})
    );
}
