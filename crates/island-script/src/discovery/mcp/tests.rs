use super::*;
use crate::{DiscoveryError, PluginSpec, discovery::package_header};

fn header(id: &str, body: &str) -> Result<PluginSpec, DiscoveryError> {
    package_header(&format!(
        "--[=[\n==IslandPlugin==\n@id {id}\n@name 示例\n@version 1.0.0\n@api 1\n==/IslandPlugin==\n==MCP==\n{body}\n==/MCP==\n]=]\nerror('must not run')"
    ).replace('\n', "\r\n"))
}

const TOOL: &str = r##"[adjust]
kind = "tool"
title = "Adjust"
description = "Adjust the value."
inputSchema = '''
{
    "$schema":"https://json-schema.org/draft/2020-12/schema",
    "type":"object",
    "$defs":{"n":{"type":"integer","minimum":1}},
    "properties":{"amount":{"$ref":"#/$defs/n"}},
    "required":["amount"],
    "unevaluatedProperties":false
}'''
outputSchema = '{"type":"object","required":["ok"],"properties":{"ok":{"const":true}}}'
annotations = { readOnlyHint = false, openWorldHint = true }
"##;

#[test]
fn same_local_name_uses_each_plugins_contract_and_only_public_error_paths() {
    let first = header("first", TOOL).unwrap();
    let second = header("second", &TOOL.replace("minimum", "maximum")).unwrap();
    let first = &first.mcp[0];
    let second = &second.mcp[0];
    assert_eq!(first.kind, McpKind::Tool);
    let item = first.descriptor("first");
    assert_eq!(item["name"], "first.adjust");
    assert_eq!(item["title"], "Adjust");
    assert_eq!(
        item["annotations"],
        json!({"readOnlyHint":false,"openWorldHint":true})
    );
    assert_eq!(
        item["inputSchema"]["properties"]["amount"]["$ref"],
        "#/$defs/n"
    );
    assert_eq!(item["outputSchema"]["properties"]["ok"]["const"], true);
    assert!(item.get("kind").is_none());
    let negative = json!({"amount":-5});
    second.validate_input(&negative).unwrap();
    first.validate_input(&json!({"amount":2})).unwrap();
    for bad in [negative, json!({"amount":"private"}), json!({})] {
        let error = first.validate_input(&bad).unwrap_err();
        assert!(error.contains("amount"), "{error}");
        assert!(
            !error.contains("private") && !error.contains("-5"),
            "{error}"
        );
    }
    let extra = first
        .validate_input(&json!({"amount":2,"private":"secret"}))
        .unwrap_err();
    assert!(
        !extra.contains("private") && !extra.contains("secret"),
        "{extra}"
    );
    assert!(!first.validate_output(None));
    assert!(!first.validate_output(Some(&json!({"ok":1}))));
    assert!(first.validate_output(Some(&json!({"ok":true}))));
}

#[test]
fn local_anchors_and_literal_ref_named_fields_are_distinct() {
    let spec = header("test", r##"
        [echo]
        kind='tool'
        description='Echo'
        inputSchema='{"type":"object","$defs":{"s":{"$anchor":"str","type":"string"}},"properties":{"$ref":{"$ref":"#str"},"other":{"const":{"$ref":"data"}}}}'
    "##).unwrap();
    let item = &spec.mcp[0];
    let large = json!({"$ref":"x".repeat(256 * 1024),"other":{"$ref":"data"}});
    item.validate_input(&large).unwrap();
    assert!(item.validate_input(&json!({"$ref":5})).is_err());
    assert!(item.validate_output(None));
    assert!(item.validate_output(Some(&large)));
    assert!(!item.validate_output(Some(&json!([]))));
}

#[test]
fn resource_and_prompt_descriptors_only_include_declared_fields() {
    let spec = header("test", r#"
        Current = {kind='resource',description='当前',mimeType='text/plain; charset=UTF-8'}
        review = {kind='prompt',description='复盘',arguments=[{name='topic',description='主题',required=true},{name='tone',description='语气',required=false}]}
        empty = {kind='prompt',description='预览'}
    "#).unwrap();
    let [resource, prompt, empty] = &*spec.mcp else {
        panic!("wrong item count")
    };
    assert_eq!(resource.kind, McpKind::Resource);
    assert_eq!(
        resource.descriptor("test"),
        json!({
            "name":"test.Current","uri":"island://plugins/test/Current",
            "description":"当前","mimeType":"text/plain; charset=UTF-8"
        })
    );
    assert_eq!(prompt.kind, McpKind::Prompt);
    assert_eq!(
        prompt.descriptor("test")["arguments"][0],
        json!({"name":"topic","description":"主题","required":true})
    );
    assert!(empty.descriptor("test").get("arguments").is_none());
    for item in [resource, empty] {
        item.validate_input(&json!({})).unwrap();
        assert!(item.validate_input(&json!({"x":"y"})).is_err());
        assert!(item.validate_input(&json!([])).is_err());
    }
    prompt.validate_input(&json!({"topic":""})).unwrap();
    prompt
        .validate_input(&json!({"topic":"x","tone":"y"}))
        .unwrap();
    for invalid in [
        json!({}),
        json!({"topic":null}),
        json!({"topic":"x","tone":false}),
        json!({"topic":"x","extra":"y"}),
    ] {
        assert!(prompt.validate_input(&invalid).is_err());
    }
}

#[test]
fn fingerprint_is_independent_of_packaging_and_sensitive_to_all_declared_fields() {
    let fingerprint = |id: &str, body: &str| header(id, body).unwrap().mcp[0].fingerprint();
    let original = fingerprint("a", TOOL);
    assert_eq!(original.len(), 64);
    assert_eq!(
        original,
        fingerprint(
            "b",
            &TOOL.replace(
                r#""type":"integer","minimum":1"#,
                r#""minimum":1, "type": "integer""#
            )
        )
    );
    for (from, to) in [
        ("[adjust]", "[Adjust]"),
        ("Adjust the value.", "new"),
        ("title = \"Adjust\"", "title = \"Foo\""),
        ("minimum", "maximum"),
        (r#""const":true"#, r#""const":false"#),
        ("readOnlyHint = false", "readOnlyHint = true"),
    ] {
        assert_ne!(
            original,
            fingerprint("a", &TOOL.replace(from, to)),
            "{from}"
        );
    }
}

#[test]
fn rejects_unknown_or_ambiguous_declarations_on_their_source_line() {
    let prompt = "kind='prompt'\ndescription='说明'";
    let resource = "kind='resource'\ndescription='说明'";
    let arg = "{name='topic',description='主题',required=false}";
    for (body, line) in [
        (format!("[bad]\n{prompt}\nunknown=1"), 12),
        (format!("[bad]\n{prompt}\nmimeType='text/plain'"), 12),
        (format!("[bad]\n{prompt}\narguments=[{arg},{arg}]"), 12),
        (
            format!(
                "[bad]\n{prompt}\narguments=[{{name='a',description='A',required=false,extra=1}}]"
            ),
            12,
        ),
        (format!("[bad]\n{resource}\nmimeType='image/png'"), 12),
        (
            format!("[bad]\n{resource}\nmimeType='text/plain;charset=gbk'"),
            12,
        ),
        (format!("[bad]\n{resource}\nmimeType=1"), 12),
        (
            format!("[bad]\n{prompt}\n[bad]\n{resource}\nmimeType='text/plain'"),
            12,
        ),
        (format!("[bad]\n{prompt}\n==/MCP==\n==MCP=="), 13),
        (String::from("bad={kind='tool',description='x'}"), 9),
        (
            String::from(
                "bad={kind='tool',description='x',inputSchema='{\"type\":\"object\"}',annotations={readOnlyHint='yes'}}",
            ),
            9,
        ),
        (
            String::from(
                "bad={kind='tool',description='x',inputSchema='{\"type\":\"object\"}',annotations={untrusted=true}}",
            ),
            9,
        ),
    ] {
        let err = header("demo", &body).unwrap_err();
        assert_eq!(err.line(), Some(line), "{body}: {err}");
    }
}

#[test]
fn rejects_bad_drafts_references_and_excessive_schema_work_before_execution() {
    let nesting = (0..24).fold(json!(true), |v, _| json!({"not":v}));
    for schema in [
        "false",
        "[]",
        "{}",
        "{",
        r#"{"type":"array"}"#,
        r#"{"type":"object","$schema":"http://json-schema.org/draft-07/schema#"}"#,
        r#"{"type":"object","required":"x"}"#,
        r#"{"type":"object","properties":{"x":{"type":"bad"}}}"#,
        r#"{"type":"object","properties":{"x":{"pattern":"["}}}"#,
        r#"{"type":"object","$ref":"https://example.org/other.json"}"#,
        r#"{"type":"object","$defs":{"x":{"$ref":"file:///C:/schema.json"}}}"#,
        r#"{"type":"object","$dynamicRef":"other.json#data"}"#,
        r##"{"type":"object","$ref":"#/$defs/missing"}"##,
        r##"{"type":"object","$ref":"#"}"##,
        &json!({"type":"object","allOf":[nesting]}).to_string(),
        &json!({"type":"object","allOf":vec![true; 1024]}).to_string(),
        &json!({"type":"object","description":"x".repeat(32 * 1024)}).to_string(),
    ] {
        let body = format!("[bad]\nkind='tool'\ndescription='x'\ninputSchema='{schema}'");
        let err = header("test", &body).unwrap_err();
        assert_eq!(err.line(), Some(12), "{err}");
        assert!(err.to_string().contains("\"bad\".inputSchema"), "{err}");
    }
}

#[test]
fn item_count_name_and_section_size_are_bounded() {
    let entry = |name| format!("{name}={{kind='prompt',description='x'}}\n");
    let name = "A_9-".repeat(15) + "abc";
    let mut body: String = (1..64).map(|n| entry(n.to_string())).collect();
    body.push_str(&entry(name.clone()));
    let plugin = "x".repeat(64);
    assert_eq!(header(&plugin, &body).unwrap().mcp.len(), 64);
    assert_eq!(
        header("demo", &(body.clone() + &entry("last".into())))
            .unwrap_err()
            .line(),
        Some(73)
    );
    assert!(header(&(plugin + "x"), &body).is_err());
    for bad in ["''", "'a.b'", "'岛'", &(name + "x")] {
        assert!(header("demo", &entry(bad.to_owned())).is_err());
    }
    assert!(header("demo", &entry("x".into()).repeat(8192)).is_err());
}
