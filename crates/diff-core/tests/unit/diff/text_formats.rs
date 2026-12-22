//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;
use serde_json::json;

// ---------------------------------------------------------------------------
// JSON Lines
// ---------------------------------------------------------------------------

#[test]
fn jsonl_parses_objects_arrays_and_skips_blank_lines() {
    let input = b"\xEF\xBB\xBF{\"a\":1}\r\n\r\n[1,2]\n\"text\"\n\n";
    let value = parse_json_lines(input).unwrap();
    assert_eq!(value, json!([{"a": 1}, [1, 2], "text"]));
}

#[test]
fn jsonl_empty_or_blank_input_is_empty_array() {
    assert_eq!(parse_json_lines(b"").unwrap(), json!([]));
    assert_eq!(parse_json_lines(b" \r\n\t\n").unwrap(), json!([]));
}

#[test]
fn jsonl_invalid_json_reports_line_number() {
    let error = parse_json_lines(b"{\"a\":1}\n\n{bad}\n").unwrap_err();
    assert!(error.contains("line 3"), "{error}");
}

#[test]
fn jsonl_rejects_invalid_utf8() {
    assert!(parse_json_lines(&[0xff, 0xfe]).is_err());
}

// ---------------------------------------------------------------------------
// Properties / .env
// ---------------------------------------------------------------------------

#[test]
fn properties_supports_separators_comments_export_and_duplicates() {
    let input = b"\xEF\xBB\xBF# comment\n! bang\n\n  plain = value  \ncolon: http://x\nspace value with spaces\nexport ENV_KEY=env value\nWITHOUT_SEP\ndup=first\ndup=second\ncolor=#fff\nexported=1\n";
    let value = parse_properties(input).unwrap();
    assert_eq!(value["plain"], "value");
    assert_eq!(value["colon"], "http://x");
    assert_eq!(value["space"], "value with spaces");
    assert_eq!(value["ENV_KEY"], "env value");
    assert_eq!(value["WITHOUT_SEP"], "");
    assert_eq!(value["dup"], "second");
    assert_eq!(value["color"], "#fff");
    assert_eq!(value["exported"], "1");
    assert!(value.get("comment").is_none());
    assert!(value.get("bang").is_none());
}

#[test]
fn properties_empty_input_is_empty_object() {
    assert_eq!(parse_properties(b"").unwrap(), json!({}));
    assert_eq!(parse_properties(b"\xEF\xBB\xBF").unwrap(), json!({}));
}

#[test]
fn properties_decodes_escapes_quotes_continuations_and_keys() {
    let input = br#"
escaped = line\nbreak\ttab\rreturn\\slash\=\:\u0041
emoji = \uD83D\uDE00
unknown = \q
quoted = "hello \"world\"\nnext"
single = 'it\'s #1'
trailing = value\ 
# comment\
after_comment = kept
key\ with\ space = ok
a\=b = eqkey
continuation = one\
    two\
	three
"#;
    let value = parse_properties(input).unwrap();
    assert_eq!(value["escaped"], "line\nbreak\ttab\rreturn\\slash=:A");
    assert_eq!(value["emoji"], "😀");
    assert_eq!(value["unknown"], "q");
    assert_eq!(value["quoted"], "hello \"world\"\nnext");
    assert_eq!(value["single"], "it's #1");
    assert_eq!(value["trailing"], "value ");
    assert_eq!(value["after_comment"], "kept");
    assert_eq!(value["key with space"], "ok");
    assert_eq!(value["a=b"], "eqkey");
    assert_eq!(value["continuation"], "onetwothree");
}

#[test]
fn properties_rejects_malformed_lines() {
    let error = parse_properties(b"ok=1\nbad=\\u12G4\n").unwrap_err();
    assert!(error.contains("line 2"), "{error}");
    assert!(parse_properties(b"quoted=\"unterminated").is_err());
    assert!(parse_properties(b"=missing_key").is_err());
    assert!(parse_properties(b"quoted=\"ok\" garbage").is_err());
    assert!(parse_properties(b"bad=\\uD83D").is_err());
    assert!(parse_properties(b"bad=\\uDE00").is_err());
    assert!(parse_properties(&[0xff]).is_err());
}

// ---------------------------------------------------------------------------
// Subtitles
// ---------------------------------------------------------------------------

#[test]
fn subtitles_parses_srt_with_crlf_and_normalized_timestamps() {
    let srt = b"1\r\n00:00:01,000 --> 00:00:03,500\r\nHello\r\nworld\r\n\r\n2\r\n00:01:00.250 --> 00:01:02.000\r\nSecond\r\n";
    let value = parse_subtitles(srt).unwrap();
    assert!(value.get("format").is_none());
    let cues = value["cues"].as_array().unwrap();
    assert_eq!(cues.len(), 2);
    assert_eq!(
        cues[0],
        json!({
            "start": "00:00:01.000",
            "end": "00:00:03.500",
            "text": "Hello\nworld"
        })
    );
    assert_eq!(cues[1]["start"], "00:01:00.250");
    assert_eq!(cues[1]["end"], "00:01:02.000");
    assert_eq!(cues[1]["text"], "Second");
}

#[test]
fn subtitles_parses_srt_without_cue_index() {
    let srt = b"00:00:00,500 --> 00:00:01,000\nNo index\n";
    let value = parse_subtitles(srt).unwrap();
    assert_eq!(
        value["cues"][0],
        json!({
            "start": "00:00:00.500",
            "end": "00:00:01.000",
            "text": "No index"
        })
    );
}

#[test]
fn subtitles_parses_vtt_header_metadata_notes_settings_and_voice() {
    let vtt = b"WEBVTT - demo\nKind: captions\n\nSTYLE\n::cue { color: red; }\n\nNOTE this is a note\nspanning lines\n\ncue-id\n00:01.000 --> 00:03.500 align:start position:10%\n<v Alice>Hi</v>\nthere\n\n00:00:04.000 --> 00:00:05.000\n<i>last</i>\n";
    let value = parse_subtitles(vtt).unwrap();
    let cues = value["cues"].as_array().unwrap();
    assert_eq!(cues.len(), 2);
    assert_eq!(cues[0]["start"], "00:00:01.000");
    assert_eq!(cues[0]["end"], "00:00:03.500");
    assert_eq!(cues[0]["text"], "Hi\nthere");
    assert_eq!(cues[0]["speaker"], "Alice");
    assert_eq!(
        cues[0]["settings"],
        json!({"align": "start", "position": "10%"})
    );
    assert_eq!(cues[1]["start"], "00:00:04.000");
    assert_eq!(cues[1]["text"], "<i>last</i>");
    assert!(cues[1].get("speaker").is_none());
    assert!(cues[1].get("settings").is_none());
}

#[test]
fn subtitles_parses_ass_events_and_cleans_override_tags() {
    let ass = br#"[Script Info]
Title: Test

[V4+ Styles]
Format: Name, Fontname, Fontsize
Style: Default,Arial,20

[Events]
Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text
Dialogue: 0,0:00:01.00,0:00:03.50,Default,Alice,0,0,0,,{\i1}Hello,\Nworld{\i0}\h!
Comment: 0,0:00:04.00,0:00:05.00,Default,Bob,0,0,0,,ignored
Dialogue: 0,0:00:06.00,0:00:07.25,,,0,0,0,,Plain, with comma
"#;
    let value = parse_subtitles(ass).unwrap();
    let cues = value["cues"].as_array().unwrap();
    assert_eq!(cues.len(), 2);
    assert_eq!(
        cues[0],
        json!({
            "start": "00:00:01.000",
            "end": "00:00:03.500",
            "text": "Hello,\nworld !",
            "speaker": "Alice",
            "style": "Default"
        })
    );
    assert_eq!(
        cues[1],
        json!({
            "start": "00:00:06.000",
            "end": "00:00:07.250",
            "text": "Plain, with comma"
        })
    );
}

#[test]
fn subtitles_cross_format_cues_are_equal() {
    let srt = b"1\n00:00:01,000 --> 00:00:03,500\nHello\nworld\n";
    let vtt = b"WEBVTT\n\n00:01.000 --> 00:03.500\nHello\nworld\n";
    let ass = b"[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\nDialogue: 0,0:00:01.00,0:00:03.50,,,0,0,0,,Hello\\Nworld\n";
    let srt_value = parse_subtitles(srt).unwrap();
    let vtt_value = parse_subtitles(vtt).unwrap();
    let ass_value = parse_subtitles(ass).unwrap();
    assert_eq!(srt_value, vtt_value);
    assert_eq!(srt_value, ass_value);
}

#[test]
fn subtitles_rejects_empty_and_malformed_input() {
    assert!(parse_subtitles(b"").is_err());
    assert!(parse_subtitles(b"just some text\n").is_err());
    assert!(parse_subtitles(b"1\n00:00:01,000 --> not-a-time\ntext\n").is_err());
    assert!(parse_subtitles(b"1\nnot timing\ntext\n").is_err());
    assert!(parse_subtitles(b"1\n00:00:05,000 --> 00:00:01,000\ntext\n").is_err());
    assert!(parse_subtitles(b"WEBVTT\n\nNOTE only\n").is_err());
    assert!(parse_subtitles(b"WEBVTT\n00:00.000 --> oops\ntext\n").is_err());
    assert!(parse_subtitles(b"[Events]\nFormat: Layer, Start, End, Text\n").is_err());
    assert!(parse_subtitles(b"[Events]\nDialogue: 0,0:00:01.00\n").is_err());
    assert!(parse_subtitles(&[0xff, 0xfe]).is_err());
}

// ---------------------------------------------------------------------------
// Markdown
// ---------------------------------------------------------------------------

#[test]
fn markdown_empty_input_and_front_matter_and_headings() {
    assert_eq!(parse_markdown(b"").unwrap(), json!({"blocks": []}));
    assert_eq!(
        parse_markdown(b" \r\n\t\r\n").unwrap(),
        json!({"blocks": []})
    );

    let md =
        b"---\ntitle: Demo\ntags: [a, b]\n---\n# Heading 1 #\n\n###### Six\n\n#not a heading\n";
    let value = parse_markdown(md).unwrap();
    assert_eq!(value["front_matter"], "title: Demo\ntags: [a, b]");
    let blocks = value["blocks"].as_array().unwrap();
    assert_eq!(
        blocks,
        &vec![
            json!({"type": "heading", "level": 1, "text": "Heading 1"}),
            json!({"type": "heading", "level": 6, "text": "Six"}),
            json!({"type": "paragraph", "text": "#not a heading"}),
        ]
    );
}

#[test]
fn markdown_paragraphs_merge_soft_wraps_and_preserve_hard_breaks() {
    let md = b"First line\nsecond line  \nthird line\\\nfourth\n\nNext paragraph\n";
    let value = parse_markdown(md).unwrap();
    let blocks = value["blocks"].as_array().unwrap();
    assert_eq!(
        blocks,
        &vec![
            json!({
                "type": "paragraph",
                "text": "First line second line\nthird line\nfourth"
            }),
            json!({"type": "paragraph", "text": "Next paragraph"}),
        ]
    );
}

#[test]
fn markdown_parses_fenced_code_blocks_and_preserves_body() {
    let md = b"```rust\nfn main() {\n    println!(\"hi\");\n}\n```\n\n~~~\nplain\n\ntext\n~~~\n\n```inline```\n";
    let value = parse_markdown(md).unwrap();
    let blocks = value["blocks"].as_array().unwrap();
    assert_eq!(
        blocks,
        &vec![
            json!({
                "type": "code",
                "language": "rust",
                "text": "fn main() {\n    println!(\"hi\");\n}"
            }),
            json!({"type": "code", "text": "plain\n\ntext"}),
            json!({"type": "paragraph", "text": "```inline```"}),
        ]
    );
}

#[test]
fn markdown_rejects_invalid_utf8_and_unclosed_fence() {
    assert!(parse_markdown(&[0xff, 0xfe]).is_err());
    let error = parse_markdown(b"```rust\nfn main() {}\n").unwrap_err();
    assert!(error.contains("unclosed"), "{error}");
}

#[test]
fn markdown_parses_lists_quotes_and_rules() {
    let md = b"- one\n  continued\n  - nested\n- two\n\n1. first\n2. second\n\n> quote one\n> quote two\n>\n\n---\n\n* * *\n";
    let value = parse_markdown(md).unwrap();
    let blocks = value["blocks"].as_array().unwrap();
    assert_eq!(
        blocks,
        &vec![
            json!({
                "type": "list",
                "ordered": false,
                "items": ["one\ncontinued\nnested", "two"]
            }),
            json!({
                "type": "list",
                "ordered": true,
                "items": ["first", "second"]
            }),
            json!({"type": "quote", "text": "quote one\nquote two"}),
            json!({"type": "rule"}),
            json!({"type": "rule"}),
        ]
    );
}

#[test]
fn markdown_parses_pipe_tables_with_alignment_and_escaped_pipes() {
    let md = b"| Name | Value |\n| :--- | ---: |\n| alpha | 1 |\n| beta \\| gamma | 2 |\n| short |\n\nAfter table\n";
    let value = parse_markdown(md).unwrap();
    let blocks = value["blocks"].as_array().unwrap();
    assert_eq!(
        blocks,
        &vec![
            json!({
                "type": "table",
                "header": ["Name", "Value"],
                "rows": [
                    ["alpha", "1"],
                    ["beta | gamma", "2"],
                    ["short", ""]
                ]
            }),
            json!({"type": "paragraph", "text": "After table"}),
        ]
    );

    let compact = b"A | B\n--- | ---\n1 | 2\n";
    let value = parse_markdown(compact).unwrap();
    assert_eq!(
        value["blocks"][0],
        json!({
            "type": "table",
            "header": ["A", "B"],
            "rows": [["1", "2"]]
        })
    );
}
